use super::*;

#[derive(Clone, Copy, Default)]
struct WirePlayerTrace {
    valid_origin: Option<bool>,
    lookahead_eye: Option<Vec3>,
}

impl Impl {
    pub(super) fn are_teammates(&self, left: Team, right: Team) -> bool {
        self.filter.team_based && left == right && left.is_playing()
    }

    pub(crate) fn filter_events_for_recipient(
        &self,
        slot: SlotId,
        events: &[NetGameEvent],
    ) -> Vec<NetGameEvent> {
        let recipient_slot = slot.as_u8();
        let Some(recipient) = self.sim.map().get_player(usize::from(recipient_slot)) else {
            self.authorized_active_loops
                .borrow_mut()
                .remove(&recipient_slot);
            return Vec::new();
        };
        let Some(recipient_walk) = self.sim.map().player(recipient_slot) else {
            self.authorized_active_loops
                .borrow_mut()
                .remove(&recipient_slot);
            return Vec::new();
        };
        let movers = self.sim.map().mover_poses().to_vec();
        for event in events {
            self.update_active_world_loop(event);
        }

        let mut explicit_stops = BTreeSet::new();
        let mut local_loop_starts = BTreeSet::new();
        let mut projected = Vec::new();

        for (event_index, event) in events.iter().enumerate() {
            match event {
                NetGameEvent::Sound(
                    sound_event @ qf_sim::sound::SoundEvent::LoopStart {
                        key,
                        position: qf_sim::sound::SoundPosition::World { .. },
                        ..
                    },
                ) => {
                    let mut stopped_before_restart = false;
                    for following in events.iter().skip(event_index + 1) {
                        match following {
                            NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
                                key: next_key,
                                ..
                            }) if next_key == key => break,
                            NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop {
                                key: stopped_key,
                            }) if stopped_key == key => {
                                stopped_before_restart = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    if stopped_before_restart
                        && self.sound_event_visible(
                            &recipient,
                            recipient_walk,
                            sound_event,
                            &movers,
                        )
                    {
                        projected.push(event.clone());
                    }
                    continue;
                }
                NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
                    key,
                    position: qf_sim::sound::SoundPosition::Local,
                    ..
                }) => {
                    local_loop_starts.insert(*key);
                }
                NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop { key }) => {
                    explicit_stops.insert(*key);
                    projected.push(event.clone());
                    continue;
                }
                _ => {}
            }
            let visible = match event {
                NetGameEvent::Pmove { actor, origin, .. } => self.actor_spatial_origin_visible(
                    recipient_slot,
                    &recipient,
                    recipient_walk,
                    actor.as_u8(),
                    *origin,
                    &movers,
                ),
                NetGameEvent::Pain { actor, origin } => self.actor_spatial_origin_visible(
                    recipient_slot,
                    &recipient,
                    recipient_walk,
                    actor.as_u8(),
                    *origin,
                    &movers,
                ),
                NetGameEvent::Trigger(event) => self.trigger_event_visible(
                    recipient_slot,
                    &recipient,
                    recipient_walk,
                    event,
                    &movers,
                ),
                NetGameEvent::VictimDamage { victim, .. } => recipient_slot == victim.as_u8(),
                NetGameEvent::HitConfirm { attacker, .. } => recipient_slot == attacker.as_u8(),
                NetGameEvent::Weapon(WeaponEvent::Damage { .. }) => false,
                NetGameEvent::Weapon(WeaponEvent::Fired { player, origin, .. }) => self
                    .weapon_event_visible(
                        recipient_slot,
                        &recipient,
                        recipient_walk,
                        &movers,
                        *player,
                        *origin,
                    ),
                NetGameEvent::Weapon(
                    WeaponEvent::Projectile { origin, .. } | WeaponEvent::Impact { origin, .. },
                ) => self.world_origin_visible(&recipient, recipient_walk, *origin, &movers),
                NetGameEvent::Weapon(WeaponEvent::Tracer { player, from, .. }) => self
                    .weapon_event_visible(
                        recipient_slot,
                        &recipient,
                        recipient_walk,
                        &movers,
                        *player,
                        *from,
                    ),
                NetGameEvent::Explosion { origin } => {
                    self.world_origin_visible(&recipient, recipient_walk, *origin, &movers)
                }
                NetGameEvent::Sound(event) => {
                    self.sound_event_visible(&recipient, recipient_walk, event, &movers)
                }
                NetGameEvent::Pickup { event, origin } => self.pickup_event_visible(
                    recipient_slot,
                    &recipient,
                    recipient_walk,
                    event,
                    *origin,
                    &movers,
                ),
                NetGameEvent::KillFeed { .. } | NetGameEvent::Announcement { .. } => true,
            };
            if visible {
                projected.push(event.clone());
            }
        }

        projected.extend(self.project_active_world_loops(
            recipient_slot,
            &recipient,
            recipient_walk,
            &movers,
            &explicit_stops,
            &local_loop_starts,
        ));
        projected
    }

    pub(super) fn update_active_world_loop(&self, event: &NetGameEvent) {
        let NetGameEvent::Sound(sound) = event else {
            return;
        };
        let mut active = self.active_world_loops.borrow_mut();
        match sound {
            qf_sim::sound::SoundEvent::LoopStart {
                key,
                position: qf_sim::sound::SoundPosition::World { .. },
                ..
            } => {
                active.insert(*key, sound.clone());
            }
            qf_sim::sound::SoundEvent::LoopStart { key, .. }
            | qf_sim::sound::SoundEvent::LoopStop { key } => {
                active.remove(key);
            }
            qf_sim::sound::SoundEvent::Play { .. } => {}
        }
    }

    pub(super) fn project_active_world_loops(
        &self,
        recipient_slot: u8,
        recipient: &qf_sim::combat::player::Player,
        recipient_walk: &WalkPlayer,
        movers: &[qf_sim::entities::MoverPose],
        explicit_stops: &BTreeSet<u32>,
        local_loop_starts: &BTreeSet<u32>,
    ) -> Vec<NetGameEvent> {
        let active = self.active_world_loops.borrow().clone();
        let visibility = active
            .iter()
            .filter_map(|(&key, event)| {
                let qf_sim::sound::SoundEvent::LoopStart {
                    position: qf_sim::sound::SoundPosition::World { origin, .. },
                    ..
                } = event
                else {
                    return None;
                };
                Some((
                    key,
                    event.clone(),
                    self.world_origin_visible(recipient, recipient_walk, *origin, movers),
                ))
            })
            .collect::<Vec<_>>();

        let replaced_keys = explicit_stops
            .union(local_loop_starts)
            .copied()
            .collect::<BTreeSet<_>>();
        let mut authorized_by_recipient = self.authorized_active_loops.borrow_mut();
        let previous = authorized_by_recipient
            .remove(&recipient_slot)
            .unwrap_or_default();
        let mut current = BTreeMap::new();
        let mut transitions = Vec::new();
        for (key, event, visible) in visibility {
            if visible {
                if previous.get(&key) != Some(&event) || replaced_keys.contains(&key) {
                    transitions.push(NetGameEvent::Sound(event.clone()));
                }
                current.insert(key, event);
            } else if previous.contains_key(&key) && !replaced_keys.contains(&key) {
                transitions.push(NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop {
                    key,
                }));
            }
        }
        for key in previous.keys() {
            if !active.contains_key(key) && !replaced_keys.contains(key) {
                transitions.push(NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop {
                    key: *key,
                }));
            }
        }
        if !current.is_empty() {
            authorized_by_recipient.insert(recipient_slot, current);
        }
        transitions
    }

    pub(super) fn clear_active_world_loops(&self) -> Vec<NetGameEvent> {
        let mut keys = self
            .active_world_loops
            .borrow()
            .keys()
            .copied()
            .collect::<BTreeSet<_>>();
        {
            let authorized = self.authorized_active_loops.borrow();
            keys.extend(authorized.values().flat_map(|loops| loops.keys().copied()));
        }
        self.active_world_loops.borrow_mut().clear();
        self.authorized_active_loops.borrow_mut().clear();
        keys.into_iter()
            .map(|key| NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop { key }))
            .collect()
    }

    pub(super) fn actor_spatial_origin_visible(
        &self,
        recipient_slot: u8,
        recipient: &qf_sim::combat::player::Player,
        recipient_walk: &WalkPlayer,
        actor_slot: u8,
        origin: Vec3,
        movers: &[qf_sim::entities::MoverPose],
    ) -> bool {
        recipient_slot == actor_slot
            || recipient.team.is_spectator()
            || self.trace_los(recipient_walk.eye_position(), origin, movers)
    }

    pub(super) fn world_origin_visible(
        &self,
        recipient: &qf_sim::combat::player::Player,
        recipient_walk: &WalkPlayer,
        origin: Vec3,
        movers: &[qf_sim::entities::MoverPose],
    ) -> bool {
        recipient.team.is_spectator()
            || self.trace_los(recipient_walk.eye_position(), origin, movers)
    }

    pub(super) fn sound_event_visible(
        &self,
        recipient: &qf_sim::combat::player::Player,
        recipient_walk: &WalkPlayer,
        event: &qf_sim::sound::SoundEvent,
        movers: &[qf_sim::entities::MoverPose],
    ) -> bool {
        match event {
            qf_sim::sound::SoundEvent::LoopStop { .. } => true,
            qf_sim::sound::SoundEvent::Play { position, .. }
            | qf_sim::sound::SoundEvent::LoopStart { position, .. } => match position {
                qf_sim::sound::SoundPosition::Local => true,
                qf_sim::sound::SoundPosition::World { origin, .. } => {
                    self.world_origin_visible(recipient, recipient_walk, *origin, movers)
                }
            },
        }
    }

    /// Snapshot lump visibility still carries pickup state; this gates event presentation only.
    pub(super) fn pickup_event_visible(
        &self,
        recipient_slot: u8,
        recipient: &qf_sim::combat::player::Player,
        recipient_walk: &WalkPlayer,
        event: &qf_sim::combat::pickups::PickupEvent,
        origin: Vec3,
        movers: &[qf_sim::entities::MoverPose],
    ) -> bool {
        match event {
            qf_sim::combat::pickups::PickupEvent::PickedUp { player, .. } => {
                let Ok(actor_slot) = u8::try_from(*player) else {
                    return false;
                };
                if actor_slot >= qf_protocol::types::MAX_SLOTS {
                    return false;
                }
                let Some(actor) = self.sim.map().get_player(usize::from(actor_slot)) else {
                    return false;
                };
                recipient_slot == actor_slot
                    || recipient.team.is_spectator()
                    || (self.trace_los(recipient_walk.eye_position(), actor.origin, movers)
                        && self.trace_los(recipient_walk.eye_position(), origin, movers))
            }
            qf_sim::combat::pickups::PickupEvent::Respawned { .. } => {
                self.world_origin_visible(recipient, recipient_walk, origin, movers)
            }
        }
    }

    pub(super) fn trigger_event_visible(
        &self,
        recipient_slot: u8,
        recipient: &qf_sim::combat::player::Player,
        recipient_walk: &WalkPlayer,
        event: &qf_sim::entities::TriggerEvent,
        movers: &[qf_sim::entities::MoverPose],
    ) -> bool {
        let (actor, origin) = match event {
            qf_sim::entities::TriggerEvent::JumpPad { actor, origin, .. }
            | qf_sim::entities::TriggerEvent::Teleport { actor, origin, .. } => {
                let Some(actor) = *actor else {
                    return false;
                };
                (actor, *origin)
            }
            qf_sim::entities::TriggerEvent::Hurt {
                victim: Some(actor),
                ..
            }
            | qf_sim::entities::TriggerEvent::Kill {
                victim: Some(actor),
                ..
            }
            | qf_sim::entities::TriggerEvent::Crush {
                victim: Some(actor),
                ..
            } => {
                let Some(player) = self.sim.map().get_player(usize::from(*actor)) else {
                    return false;
                };
                (*actor, player.origin)
            }
            qf_sim::entities::TriggerEvent::Telefrag {
                victim: qf_sim::entities::Victim::Slot(actor),
                ..
            } => {
                let actor = *actor;
                let Some(player) = self.sim.map().get_player(usize::from(actor)) else {
                    return false;
                };
                (actor, player.origin)
            }
            _ => return true,
        };
        let actor_visible = self.actor_spatial_origin_visible(
            recipient_slot,
            recipient,
            recipient_walk,
            actor,
            origin,
            movers,
        );
        if !actor_visible {
            return false;
        }
        let Some(NetGameEvent::Trigger(_)) =
            NetGameEvent::trigger_for_recipient(event.clone(), actor_visible)
        else {
            return false;
        };
        match event {
            qf_sim::entities::TriggerEvent::Teleport { destination, .. } => self
                .actor_spatial_origin_visible(
                    recipient_slot,
                    recipient,
                    recipient_walk,
                    actor,
                    destination.origin,
                    movers,
                ),
            _ => true,
        }
    }

    pub(super) fn weapon_event_visible(
        &self,
        recipient_slot: u8,
        recipient: &qf_sim::combat::player::Player,
        recipient_walk: &WalkPlayer,
        movers: &[qf_sim::entities::MoverPose],
        shooter: usize,
        origin: Vec3,
    ) -> bool {
        if recipient.team.is_spectator() || shooter == usize::from(recipient_slot) {
            return true;
        }
        let Some(shooter_player) = self.sim.map().get_player(shooter) else {
            return false;
        };
        if self.are_teammates(recipient.team, shooter_player.team) {
            return true;
        }
        self.trace_los(recipient_walk.eye_position(), origin, movers)
    }
    pub(super) fn visibility_identity(
        &self,
        slot: u8,
        projection: &PlayerProjection,
    ) -> Option<VisibilityIdentity> {
        Some(VisibilityIdentity {
            revision: self.slot_revisions[usize::from(slot)],
            team: projection.team,
            kind: self.slots.get(&slot)?.kind,
            alive: projection.alive,
            noclip: projection.noclip,
            teleport_seq: self.sim.player_teleport_seq(slot).unwrap_or(0),
        })
    }

    pub(super) fn project_roster_views(
        &self,
        mut context: RosterProjectionContext<'_>,
    ) -> Vec<(SlotId, Vec<PlayerRosterEntry>)> {
        let slots = context.slots;
        let identities = context
            .players
            .iter()
            .filter_map(|(&slot, projection)| {
                self.visibility_identity(slot, projection)
                    .map(|identity| (slot, identity))
            })
            .collect::<BTreeMap<_, _>>();
        slots
            .iter()
            .filter_map(|&recipient_slot| {
                let slot = SlotId::new(recipient_slot).ok()?;
                Some((
                    slot,
                    self.project_roster_for_recipient(recipient_slot, &mut context, &identities)?,
                ))
            })
            .collect()
    }

    pub(super) fn project_roster_for_recipient(
        &self,
        recipient_slot: u8,
        context: &mut RosterProjectionContext<'_>,
        identities: &BTreeMap<u8, VisibilityIdentity>,
    ) -> Option<Vec<PlayerRosterEntry>> {
        let roster = context.roster;
        let players = context.players;
        let strict_player_los = context.strict_player_los;
        let wire_visibility = context.wire_visibility;
        let wire_lookahead = context.wire_lookahead;
        let holds = &mut *context.holds;
        let tick = context.tick;
        let recipient = players.get(&recipient_slot)?;
        let recipient_identity = identities.get(&recipient_slot).copied();
        Some(
            roster
                .iter()
                .map(|entry| {
                    let mut projected = entry.clone();
                    let target_slot = entry.slot.as_u8();
                    let target = players.get(&target_slot);
                    let same_slot = target_slot == recipient_slot;
                    let same_team = target
                        .is_some_and(|target| self.are_teammates(recipient.team, target.team));
                    let key = usize::from(recipient_slot) * qf_protocol::types::MAX_SLOTS as usize
                        + usize::from(target_slot);
                    let enemy_pair = !same_slot
                        && entry.alive
                        && recipient.alive
                        && !recipient.team.is_spectator()
                        && !same_team;
                    let visible_enemy = if enemy_pair {
                        match (recipient_identity, identities.get(&target_slot).copied()) {
                            (Some(viewer), Some(target_identity)) if wire_visibility[key] => {
                                holds[key] = Some(VisibilityRecord {
                                    last_visible_tick: tick,
                                    viewer,
                                    target: target_identity,
                                });
                                true
                            }
                            (Some(viewer), Some(target_identity)) => {
                                let held = holds[key].is_some_and(|record| {
                                    record.viewer == viewer
                                        && record.target == target_identity
                                        && visibility_hold_is_recent(tick, record.last_visible_tick)
                                });
                                if !held {
                                    holds[key] = None;
                                }
                                held || wire_lookahead[key]
                            }
                            _ => {
                                holds[key] = None;
                                false
                            }
                        }
                    } else {
                        holds[key] = None;
                        false
                    };
                    let authorized =
                        !same_slot && entry.alive && (recipient.team.is_spectator() || same_team);
                    let strict_visible_enemy = enemy_pair && strict_player_los[key];
                    if authorized || visible_enemy {
                        if !same_slot
                            && !same_team
                            && let Some(pose) = &mut projected.pose
                        {
                            pose.inventory = InventoryWire::Absent;
                        }
                    } else {
                        projected.pose = None;
                    }
                    if !authorized
                        && !strict_visible_enemy
                        && !same_slot
                        && !same_team
                        && !recipient.team.is_spectator()
                    {
                        projected.is_carrier = false;
                    }
                    projected
                })
                .collect(),
        )
    }

    pub(super) fn strict_player_los_matrix(
        &self,
        players: &BTreeMap<u8, PlayerProjection>,
        movers: &[qf_sim::entities::MoverPose],
    ) -> [bool; PLAYER_LOS_CELLS] {
        let mut result = [false; PLAYER_LOS_CELLS];
        let slots = players.keys().copied().collect::<Vec<_>>();
        let width = qf_protocol::types::MAX_SLOTS as usize;
        for (index, &left_slot) in slots.iter().enumerate() {
            result[usize::from(left_slot) * width + usize::from(left_slot)] = true;
            let left = &players[&left_slot];
            for &right_slot in slots.iter().skip(index + 1) {
                let right = &players[&right_slot];
                let visible = left.team.is_spectator()
                    || right.team.is_spectator()
                    || self.are_teammates(left.team, right.team)
                    || self.trace_los(left.eye_position(), right.eye_position(), movers);
                result[usize::from(left_slot) * width + usize::from(right_slot)] = visible;
                result[usize::from(right_slot) * width + usize::from(left_slot)] = visible;
            }
        }
        result
    }

    pub(super) fn wire_visibility_matrix(
        &self,
        players: &BTreeMap<u8, PlayerProjection>,
        movers: &[qf_sim::entities::MoverPose],
    ) -> ([bool; PLAYER_LOS_CELLS], [bool; PLAYER_LOS_CELLS]) {
        let mut current = [false; PLAYER_LOS_CELLS];
        let mut lookahead = [false; PLAYER_LOS_CELLS];
        let mut traces = [WirePlayerTrace::default(); qf_protocol::types::MAX_SLOTS as usize];
        let width = qf_protocol::types::MAX_SLOTS as usize;
        for (&viewer_slot, viewer) in players {
            if !viewer.alive || viewer.team.is_spectator() {
                continue;
            }
            let viewer_id = SlotId::new(viewer_slot).expect("valid wire visibility viewer slot");
            for (&target_slot, target) in players {
                if viewer_slot == target_slot
                    || !target.alive
                    || self.are_teammates(viewer.team, target.team)
                {
                    continue;
                }
                let target_id =
                    SlotId::new(target_slot).expect("valid wire visibility target slot");
                let key = viewer_id.as_usize() * width + target_id.as_usize();
                (current[key], lookahead[key]) = self.wire_pair_visibility(
                    viewer,
                    target,
                    movers,
                    &mut traces,
                    viewer_id,
                    target_id,
                );
            }
        }
        (current, lookahead)
    }

    fn wire_pair_visibility(
        &self,
        viewer: &PlayerProjection,
        target: &PlayerProjection,
        movers: &[qf_sim::entities::MoverPose],
        traces: &mut [WirePlayerTrace; qf_protocol::types::MAX_SLOTS as usize],
        viewer_id: SlotId,
        target_id: SlotId,
    ) -> (bool, bool) {
        let viewer_eye = viewer.eye_position();
        let target_eye = target.eye_position();
        if self.trace_los(viewer_eye, target_eye, movers) {
            return (true, false);
        }
        if !*traces[viewer_id.as_usize()]
            .valid_origin
            .get_or_insert_with(|| self.valid_trace_origin(viewer_eye, movers))
            || !*traces[target_id.as_usize()]
                .valid_origin
                .get_or_insert_with(|| self.valid_trace_origin(target_eye, movers))
        {
            return (false, false);
        }

        // The slow path is capped at seven hull traces and five lookahead rays.
        let target_samples = Self::wire_hull_sample_points(&target.pmove);
        for point in target_samples {
            if self.trace_los(viewer_eye, point, movers) {
                return (true, false);
            }
        }

        let viewer_future = *traces[viewer_id.as_usize()]
            .lookahead_eye
            .get_or_insert_with(|| {
                self.clamped_lookahead(viewer_eye, viewer.pmove.velocity, movers)
            });
        let target_future = *traces[target_id.as_usize()]
            .lookahead_eye
            .get_or_insert_with(|| {
                self.clamped_lookahead(target_eye, target.pmove.velocity, movers)
            });
        let viewer_offset = viewer_future - viewer_eye;
        let target_offset = target_future - target_eye;
        if viewer_offset.length_squared() <= f32::EPSILON
            && target_offset.length_squared() <= f32::EPSILON
        {
            return (false, false);
        }
        if self.trace_los(viewer_future, target_future, movers) {
            return (false, true);
        }
        let lookahead_visible = target_samples[3..]
            .iter()
            .any(|point| self.trace_los(viewer_future, *point + target_offset, movers));
        (false, lookahead_visible)
    }

    pub(super) fn wire_hull_sample_points(pmove: &PmoveState) -> [Vec3; 7] {
        let origin = pmove.origin;
        let mins = pmove.mins;
        let maxs = pmove.maxs;
        let mid_z = (mins[2] + maxs[2]) * 0.5;
        [
            origin + Vec3::new(0.0, 0.0, mins[2] + 2.0),
            origin + Vec3::new(0.0, 0.0, mid_z),
            origin + Vec3::new(0.0, 0.0, maxs[2] - 2.0),
            origin + Vec3::new(mins[0] + 2.0, 0.0, mid_z),
            origin + Vec3::new(maxs[0] - 2.0, 0.0, mid_z),
            origin + Vec3::new(0.0, mins[1] + 2.0, mid_z),
            origin + Vec3::new(0.0, maxs[1] - 2.0, mid_z),
        ]
    }

    pub(super) fn valid_trace_origin(
        &self,
        point: Vec3,
        movers: &[qf_sim::entities::MoverPose],
    ) -> bool {
        point
            .to_array()
            .iter()
            .all(|coordinate| coordinate.is_finite())
            && self.trace_fraction(point, point, movers) >= 1.0
    }

    pub(super) fn clamped_lookahead(
        &self,
        origin: Vec3,
        velocity: Vec3,
        movers: &[qf_sim::entities::MoverPose],
    ) -> Vec3 {
        if !velocity
            .to_array()
            .iter()
            .all(|coordinate| coordinate.is_finite())
        {
            return origin;
        }
        let mut offset = velocity * WIRE_LOOKAHEAD_SECONDS;
        let distance = offset.length();
        if !distance.is_finite() {
            return origin;
        }
        if distance > WIRE_LOOKAHEAD_MAX_DISTANCE {
            offset *= WIRE_LOOKAHEAD_MAX_DISTANCE / distance;
        }
        let distance = offset.length();
        if distance <= f32::EPSILON {
            return origin;
        }
        let fraction = self.trace_fraction(origin, origin + offset, movers);
        let safe_fraction = if fraction >= 1.0 {
            1.0
        } else {
            (fraction - 0.25 / distance).max(0.0)
        };
        origin + offset * safe_fraction
    }

    pub(super) fn trace_fraction(
        &self,
        start: Vec3,
        end: Vec3,
        movers: &[qf_sim::entities::MoverPose],
    ) -> f32 {
        if !start
            .to_array()
            .iter()
            .all(|coordinate| coordinate.is_finite())
            || !end
                .to_array()
                .iter()
                .all(|coordinate| coordinate.is_finite())
        {
            return 0.0;
        }
        let world_trace = self
            .world
            .trace(start, Vec3::ZERO, Vec3::ZERO, end, CONTENTS_SOLID);
        if world_trace.start_solid || !world_trace.fraction.is_finite() {
            return 0.0;
        }
        let mut fraction = world_trace.fraction.clamp(0.0, 1.0);
        for mover in movers {
            let angles = Angles::from_array(mover.angles.to_array());
            let pose = ModelPose {
                origin: mover.origin,
                axis: (!angles.is_zero()).then(|| angles.to_axis()),
            };
            if let Some((mins, maxs)) = self.models.model_bounds(mover.model) {
                let local_center = (mins + maxs) * 0.5;
                let center = pose.local_to_world_point(local_center);
                let radius = (maxs - local_center).length();
                if segment_distance_squared(start, end, center) > radius * radius {
                    continue;
                }
            }
            if let Some(trace) = self.models.trace_model(
                mover.model,
                &pose,
                (start, end, Vec3::ZERO, Vec3::ZERO),
                CONTENTS_SOLID,
            ) {
                if trace.start_solid || !trace.fraction.is_finite() {
                    return 0.0;
                }
                fraction = fraction.min(trace.fraction.clamp(0.0, 1.0));
            }
        }
        fraction
    }

    pub(super) fn project_projectile_views(
        &self,
        slots: &[u8],
        players: &BTreeMap<u8, PlayerProjection>,
        projectiles: &[qf_sim::combat::Projectile],
        movers: &[qf_sim::entities::MoverPose],
    ) -> Vec<(SlotId, Vec<qf_sim::combat::Projectile>)> {
        slots
            .iter()
            .filter_map(|&recipient_slot| {
                let slot = SlotId::new(recipient_slot).ok()?;
                let recipient = players.get(&recipient_slot)?;
                let visible = projectiles
                    .iter()
                    .filter(|projectile| {
                        if recipient.team.is_spectator()
                            || projectile.owner == usize::from(recipient_slot)
                        {
                            return true;
                        }
                        self.trace_los(recipient.eye_position(), projectile.origin, movers)
                    })
                    .cloned()
                    .collect();
                Some((slot, visible))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
