mod bot;

pub(crate) use bot::{BotAdapter, BotSnapshot, validate_bot_command};

use std::{collections::BTreeMap, sync::Arc};

use qf_content::bsp::Bsp;
use qf_math::Vec3;
use qf_protocol::{NetGameEvent, SlotId};
use qf_sim::{
    combat::{Team, WeaponId},
    entities::{FiredSimTimer, MovementRestriction, MoverWorld, PlayerRead, SimTimerSpec, TimerId},
    movement::{
        bsp_world::BspWorld,
        pmove::{CONTENTS_SOLID, PLAYER_STAND_MAXS, PLAYER_STAND_MINS, PmTrace, PmoveWorld},
        walk::WalkCommand,
    },
    rng::Rng,
    sim::Sim,
};

use super::{GameModels, GameWorld, SlotKind, awards::WeaponComboTracker, facade::SlotRecord};
use crate::{
    ServerError, ServerResult,
    bot::{BotAccess, BotContext, BotDecision},
    gametype::{GametypeAccess, GametypeContext, ScriptValue, movement_restriction},
    settings::{CvarValue, EffectiveSettings},
};

const MAX_COORDINATE: f64 = 1.0e9;
const MAX_COMMANDS: usize = 8;

pub(crate) struct BspWorldAdapter(pub(crate) Arc<Bsp>);

impl PmoveWorld for BspWorldAdapter {
    fn trace(&self, start: Vec3, mins: Vec3, maxs: Vec3, end: Vec3, mask: u32) -> PmTrace {
        BspWorld::new(&self.0).trace(start, mins, maxs, end, mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        BspWorld::new(&self.0).point_contents(point)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DamageAttribution {
    pub(crate) attacker: Option<u8>,
    pub(crate) weapon: WeaponId,
}

pub(crate) struct GameAccess<'a> {
    pub(crate) sim: &'a mut Sim,
    pub(crate) world: &'a dyn GameWorld,
    pub(crate) models: &'a dyn GameModels,
    pub(crate) catalog: &'a crate::gametype::EntityCatalog,
    pub(crate) rng: &'a mut Rng,
    pub(crate) settings: &'a EffectiveSettings,
    pub(crate) due_timers: &'a mut Vec<FiredSimTimer>,
    pub(crate) emitted: &'a mut Vec<NetGameEvent>,
    pub(crate) slot_revisions: &'a mut [u64; qf_protocol::types::MAX_SLOTS as usize],
    pub(crate) kill_candidates: &'a mut Vec<(u8, Option<u8>, WeaponId)>,
    pub(crate) weapon_combos: &'a mut WeaponComboTracker,
    pub(crate) attribution: Option<DamageAttribution>,
    pub(crate) movement_restriction: &'a mut Option<MovementRestriction>,
    pub(crate) read_only: bool,
    pub(crate) viewer_slot: Option<u8>,
    pub(crate) disallow_player_spatial: bool,
    pub(crate) team_based: bool,
    pub(crate) team_limit: &'a mut usize,
    pub(crate) declared_team_limit: usize,
    pub(crate) team_change_rejected: &'a mut bool,
    pub(crate) slots: &'a BTreeMap<u8, SlotRecord>,
    pub(crate) in_init: bool,
    pub(crate) objective_sites: &'a mut Vec<(String, Vec3)>,
}

impl<'a> GameAccess<'a> {
    pub(crate) fn context(&mut self) -> GametypeContext<'_> {
        let viewer_slot = self.viewer_slot;
        let in_init = self.in_init;
        GametypeContext::with_viewer(self, viewer_slot, in_init)
    }

    fn set_movement_locked(&mut self, locked: bool) {
        *self.movement_restriction = locked.then_some(MovementRestriction::LEGACY);
    }

    fn ensure_mutable(&self, name: &str) -> ServerResult<()> {
        if self.read_only && (name == "rand" || is_mutating(name)) {
            Err(ServerError::new(format!(
                "`g.{name}` is not available in a read-only hook"
            )))
        } else {
            Ok(())
        }
    }

    fn slot(&self, value: &ScriptValue, field: &str) -> ServerResult<u8> {
        let slot = expect_int(value, field)?;
        u8::try_from(slot)
            .ok()
            .filter(|slot| *slot < 64)
            .ok_or_else(|| ServerError::new(format!("{field} must be in 0..64")))
    }

    fn player(&self, slot: u8) -> ServerResult<Option<PlayerRead<'_>>> {
        Ok(self.sim.map().try_player_read(slot)?)
    }

    fn position_visible_from(&self, viewer: PlayerRead<'_>, target: PlayerRead<'_>) -> bool {
        viewer.slot == target.slot
            || viewer.team.is_spectator()
            || (self.team_based && viewer.team == target.team && viewer.team.is_playing())
            || self
                .spatial_trace(
                    viewer.movement.eye_position(),
                    target.movement.eye_position(),
                    Vec3::ZERO,
                    Vec3::ZERO,
                )
                .fraction
                >= 1.0
    }

    fn player_position_visible(&self, target: PlayerRead<'_>) -> ServerResult<bool> {
        let Some(slot) = self.viewer_slot else {
            return Ok(true);
        };
        if slot == target.slot {
            return Ok(true);
        }
        Ok(self
            .player(slot)?
            .is_some_and(|viewer| self.position_visible_from(viewer, target)))
    }

    fn viewer_can_observe_point(&self, viewer_slot: u8, origin: Vec3) -> ServerResult<bool> {
        let Some(viewer) = self.player(viewer_slot)? else {
            return Ok(false);
        };
        if viewer.team.is_spectator()
            || self
                .spatial_trace(
                    viewer.movement.eye_position(),
                    origin,
                    Vec3::ZERO,
                    Vec3::ZERO,
                )
                .fraction
                >= 1.0
            || self
                .objective_sites
                .iter()
                .any(|(_, site)| (*site - origin).length_squared() <= 1.0)
            || self
                .sim
                .dynamic_models()
                .iter()
                .any(|model| (model.origin - origin).length_squared() <= 1.0)
        {
            return Ok(true);
        }
        for slot in self.sim.map().iter_player_slots() {
            if let Some(target) = self.player(slot)?
                && (target.movement.state.origin - origin).length_squared() <= 1.0
                && self.position_visible_from(viewer, target)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn time_ms(&self) -> i64 {
        self.sim.map().tick().saturating_mul(8).min(i64::MAX as u64) as i64
    }

    fn spatial_trace(&self, start: Vec3, end: Vec3, mins: Vec3, maxs: Vec3) -> PmTrace {
        let movers = self.sim.map().mover_poses();
        MoverWorld::new(self.world, self.models, movers).trace(
            start,
            mins,
            maxs,
            end,
            CONTENTS_SOLID,
        )
    }

    fn bump_slot_revision(&mut self, slot: u8) {
        let revision = &mut self.slot_revisions[usize::from(slot)];
        *revision = revision.wrapping_add(1);
    }

    fn set_team(&mut self, slot: u8, team: Team) -> ServerResult<bool> {
        let Some(previous_team) = self.player(slot)?.map(|player| player.team) else {
            return Ok(false);
        };
        if !team_available(self.sim, self.team_based, *self.team_limit, slot, team)? {
            *self.team_change_rejected = true;
            self.emitted.push(NetGameEvent::Announcement {
                text: team_full_message(team).into(),
            });
            return Ok(false);
        }
        *self.team_change_rejected = false;
        if previous_team != team {
            self.bump_slot_revision(slot);
        }
        let _ = self
            .sim
            .map_mut()
            .with_player_mut(usize::from(slot), |player| {
                player.team = team;
                if team.is_spectator() {
                    player.alive = false;
                }
            });
        Ok(true)
    }

    fn set_float(&mut self, slot: u8, value: f32, health: bool) -> ServerResult<()> {
        let before = self
            .player(slot)?
            .map(|player| (player.health, player.armor));
        let _ = self
            .sim
            .map_mut()
            .with_player_mut(usize::from(slot), |player| {
                if health {
                    player.health = value.max(0.0);
                } else {
                    player.armor = value.max(0.0);
                }
            });
        if self.attribution.is_some()
            && let Some(((health_before, armor_before), (health_after, armor_after))) = before.zip(
                self.player(slot)?
                    .map(|player| (player.health, player.armor)),
            )
        {
            let applied =
                (health_before - health_after).max(0.0) + (armor_before - armor_after).max(0.0);
            self.emit_damage_feedback(slot, applied, false)?;
        }
        Ok(())
    }

    fn emit_damage_feedback(
        &mut self,
        victim: u8,
        applied_damage: f32,
        killed: bool,
    ) -> ServerResult<()> {
        if !applied_damage.is_finite() || applied_damage <= 0.0 {
            if killed {
                self.weapon_combos.clear_target(victim);
            }
            return Ok(());
        }
        let mut combo_award = None;
        let mut tracked_hit = false;
        if let Some(attribution) = self.attribution
            && let Some(attacker) = attribution.attacker
            && attacker != victim
        {
            let time_ms = self.time_ms();
            let attacker_player = self.player(attacker)?;
            let victim_player = self.player(victim)?;
            let valid_hit = match (attacker_player, victim_player) {
                (Some(attacker_player), Some(victim_player)) => {
                    let teammates = self.team_based
                        && attacker_player.team == victim_player.team
                        && attacker_player.team.is_playing();
                    !teammates
                }
                _ => false,
            };
            if valid_hit {
                tracked_hit = true;
                combo_award = self
                    .weapon_combos
                    .record_hit(attacker, victim, attribution.weapon, time_ms, killed)
                    .map(|classification| (attacker, classification));
            }
        }
        if killed && !tracked_hit {
            self.weapon_combos.clear_target(victim);
        }
        let victim_id = SlotId::new(victim).map_err(|error| ServerError::new(error.to_string()))?;
        if let Ok(event) = NetGameEvent::victim_damage_feedback(victim_id, applied_damage) {
            self.emitted.push(event);
        }
        if let Some(origin) = self
            .player(victim)?
            .map(|player| player.movement.state.origin)
        {
            self.emitted
                .push(NetGameEvent::attributed_pain(victim_id, origin));
        } else {
            tracing::warn!(victim, "cannot emit pain animation without player origin");
        }
        if let Some(attacker) = self
            .attribution
            .and_then(|attribution| attribution.attacker)
            .filter(|attacker| *attacker != victim)
            && let Ok(attacker_id) = SlotId::new(attacker)
            && let Ok(event) =
                NetGameEvent::hit_confirmation(attacker_id, victim_id, applied_damage)
        {
            self.emitted.push(event);
        }
        if let Some((attacker, classification)) = combo_award {
            let player =
                SlotId::new(attacker).map_err(|error| ServerError::new(error.to_string()))?;
            self.emitted.push(NetGameEvent::Award {
                player,
                classification,
            });
        }
        Ok(())
    }

    fn emit(&mut self, kind: &str, fields: &BTreeMap<String, ScriptValue>) -> ServerResult<()> {
        match kind {
            "explosion" => {
                let origin = fields
                    .get("origin")
                    .map(|v| expect_vec3(v, "origin"))
                    .transpose()?
                    .unwrap_or(Vec3::ZERO);
                self.emitted.push(NetGameEvent::Explosion { origin });
            }
            "killed" => {
                let victim = fields
                    .get("victim")
                    .map(|v| self.slot(v, "victim"))
                    .transpose()?
                    .ok_or_else(|| ServerError::new("killed event requires victim"))?;
                self.weapon_combos.clear_target(victim);
                let attacker = fields
                    .get("attacker")
                    .map(|v| expect_int(v, "attacker"))
                    .transpose()?
                    .and_then(|value| u8::try_from(value).ok())
                    .filter(|slot| *slot < 64);
                let weapon = match (self.attribution, attacker) {
                    (Some(attribution), _) => attribution.weapon,
                    (None, Some(slot)) => self
                        .player(slot)?
                        .and_then(|player| player.inventory.selected())
                        .unwrap_or(WeaponId::Gunblade),
                    (None, None) => WeaponId::Gunblade,
                };
                if let Some(candidate) = self
                    .kill_candidates
                    .iter_mut()
                    .find(|candidate| candidate.0 == victim)
                {
                    *candidate = (victim, attacker, weapon);
                } else {
                    self.kill_candidates.push((victim, attacker, weapon));
                }
            }
            "announcement" => {
                let text = fields
                    .get("text")
                    .map(|v| expect_string(v, "text"))
                    .transpose()?
                    .unwrap_or_default();
                self.emitted.push(NetGameEvent::Announcement { text });
            }
            _ => self.emitted.push(NetGameEvent::Announcement {
                text: kind.to_owned(),
            }),
        }
        Ok(())
    }
}

pub(crate) fn team_available(
    sim: &Sim,
    team_based: bool,
    limit: usize,
    slot: u8,
    team: Team,
) -> ServerResult<bool> {
    if !team_based || !team.is_playing() || limit == 0 {
        return Ok(true);
    }
    if sim
        .map()
        .try_player_read(slot)?
        .is_some_and(|player| player.team == team)
    {
        return Ok(true);
    }
    let mut count = 0;
    for candidate in sim.map().iter_player_slots() {
        if sim
            .map()
            .try_player_read(candidate)?
            .is_some_and(|player| player.team == team)
        {
            count += 1;
        }
    }
    Ok(count < limit)
}

pub(crate) fn team_full_message(team: Team) -> &'static str {
    match team {
        Team::Alpha => "Team Alpha is FULL",
        Team::Beta => "Team Beta is FULL",
        Team::Spectator => "Team Spectator is FULL",
    }
}

impl GametypeAccess for GameAccess<'_> {
    fn set_in_init(&mut self, in_init: bool) {
        self.in_init = in_init;
    }

    fn call(&mut self, name: &str, args: &[ScriptValue]) -> ServerResult<ScriptValue> {
        validate_gametype_args(name, args)?;
        self.ensure_mutable(name)?;
        if self.disallow_player_spatial
            && matches!(
                name,
                "origin" | "velocity" | "forward" | "players_in_los_radius"
            )
        {
            return Err(ServerError::new(format!(
                "`g.{name}` is not available in a spatially restricted hook"
            )));
        }
        use ScriptValue::{Array, Bool, Float, Int, Map, String, Unit};
        let result = match name {
            "now" => Int(self.time_ms()),
            "rand" => {
                let count = usize::try_from(expect_int(&args[0], "count")?)
                    .map_err(|_| ServerError::new("rand count is too large"))?;
                Int(self.rng.below(count) as i64)
            }
            "cvar" => {
                let key = expect_string(&args[0], "key")?;
                String(
                    self.settings
                        .legacy()
                        .get(&key)
                        .cloned()
                        .unwrap_or_default(),
                )
            }
            "setting" => {
                let key = expect_string(&args[0], "key")?;
                match self.settings.get(&key) {
                    Some(CvarValue::Bool(value)) => Bool(value),
                    Some(CvarValue::Integer(value)) => Int(value),
                    Some(CvarValue::Float(value)) => Float(value),
                    None => {
                        return Err(ServerError::new(format!(
                            "unknown declared startup setting `{key}`"
                        )));
                    }
                }
            }
            "entities_by_classname" | "entities_by_targetname" => {
                let key = expect_string(&args[0], "name")?;
                let indices = if name == "entities_by_classname" {
                    self.catalog.by_classname(&key)
                } else {
                    self.catalog.by_targetname(&key)
                };
                Array(
                    indices
                        .into_iter()
                        .filter_map(|index| {
                            self.catalog.get(index).map(|entry| entry.script_value())
                        })
                        .collect(),
                )
            }
            "explosives" => Array(self.catalog.explosives(&expect_string(&args[0], "target")?)),
            "trace" | "trace_standing" => {
                let start = expect_vec3(&args[0], "start")?;
                let end = expect_vec3(&args[1], "end")?;
                let (mins, maxs) = if name == "trace_standing" {
                    (PLAYER_STAND_MINS, PLAYER_STAND_MAXS)
                } else {
                    (
                        expect_vec3(&args[2], "mins")?,
                        expect_vec3(&args[3], "maxs")?,
                    )
                };
                validate_bounds(mins, maxs)?;
                let trace = self.spatial_trace(start, end, mins, maxs);
                let mut fields = BTreeMap::new();
                fields.insert(
                    "fraction".into(),
                    Float(f64::from(trace.fraction.clamp(0.0, 1.0))),
                );
                fields.insert("end".into(), vec3_value(trace.end_position));
                fields.insert("normal".into(), vec3_value(trace.plane_normal));
                fields.insert("start_solid".into(), Bool(trace.start_solid));
                Map(fields)
            }
            "standing_bounds" => {
                let origin = expect_vec3(&args[0], "origin")?;
                Map(BTreeMap::from([
                    ("mins".into(), vec3_value(origin + PLAYER_STAND_MINS)),
                    ("maxs".into(), vec3_value(origin + PLAYER_STAND_MAXS)),
                ]))
            }
            "los" => {
                let start = expect_vec3(&args[0], "start")?;
                let end = expect_vec3(&args[1], "end")?;
                Bool(
                    self.spatial_trace(start, end, Vec3::ZERO, Vec3::ZERO)
                        .fraction
                        >= 1.0,
                )
            }
            "in_world" => Bool(self.in_world(expect_vec3(&args[0], "point")?)),
            "box_overlaps" => {
                let a_min = expect_vec3(&args[0], "a_mins")?;
                let a_max = expect_vec3(&args[1], "a_maxs")?;
                let b_min = expect_vec3(&args[2], "b_mins")?;
                let b_max = expect_vec3(&args[3], "b_maxs")?;
                validate_bounds(a_min, a_max)?;
                validate_bounds(b_min, b_max)?;
                Bool((0..3).all(|axis| a_min[axis] <= b_max[axis] && a_max[axis] >= b_min[axis]))
            }
            "players_in_los_radius" => {
                let origin = expect_vec3(&args[0], "origin")?;
                let radius = expect_number(&args[1], "radius")? as f32;
                let team_id = expect_int(&args[2], "team")?;
                let team = if team_id == -1 {
                    None
                } else {
                    Team::from_index(team_id)
                };
                if team_id != -1 && team.is_none() {
                    return Err(ServerError::new("team must be -1..=2"));
                }
                if let Some(viewer) = self.viewer_slot
                    && !self.viewer_can_observe_point(viewer, origin)?
                {
                    return Ok(Array(Vec::new()));
                }
                let mut visible = Vec::new();
                for slot in self.sim.map().iter_players_in_los_radius(
                    self.world,
                    self.models,
                    origin,
                    radius,
                    team,
                ) {
                    if let Some(player) = self.player(slot)?
                        && self.player_position_visible(player)?
                    {
                        visible.push(Int(i64::from(slot)));
                    }
                }
                Array(visible)
            }
            "players" => Array(
                self.sim
                    .map()
                    .iter_player_slots()
                    .map(|slot| {
                        let mut fields = BTreeMap::new();
                        fields.insert("id".into(), Int(i64::from(slot)));
                        Map(fields)
                    })
                    .collect(),
            ),
            "team" | "alive" | "is_spectator" | "is_bot" => {
                let slot = self.slot(&args[0], "id")?;
                let player = self.player(slot)?;
                match name {
                    "team" => Int(player.map_or(2, |player| player.team.index() as i64)),
                    "alive" => Bool(player.is_some_and(|player| player.alive)),
                    "is_spectator" => Bool(player.is_none_or(|player| player.team.is_spectator())),
                    "is_bot" => Bool(
                        self.slots
                            .get(&slot)
                            .is_some_and(|record| record.kind == SlotKind::Bot),
                    ),
                    _ => unreachable!(),
                }
            }
            "can_join_team" => {
                let slot = self.slot(&args[0], "id")?;
                let team = Team::from_index(expect_int(&args[1], "team")?)
                    .ok_or_else(|| ServerError::new("team must be 0..=2"))?;
                Bool(
                    self.player(slot)?.is_some()
                        && team_available(self.sim, self.team_based, *self.team_limit, slot, team)?,
                )
            }
            "origin" | "velocity" | "forward" | "health" | "armor" => {
                let slot = self.slot(&args[0], "id")?;
                let visible = match self.player(slot)? {
                    Some(player) if self.player_position_visible(player)? => Some(player),
                    _ => None,
                };
                match name {
                    "origin" => vec3_value(visible.map_or(Vec3::ZERO, |p| p.movement.state.origin)),
                    "velocity" => {
                        vec3_value(visible.map_or(Vec3::ZERO, |p| p.movement.state.velocity))
                    }
                    "forward" => vec3_value(visible.map_or(Vec3::ZERO, |p| {
                        let angles = p.movement.view_angles;
                        qf_math::Angles::new(angles.pitch, angles.yaw, 0.0)
                            .to_vectors()
                            .forward
                    })),
                    "health" => Float(f64::from(visible.map_or(0.0, |p| p.health))),
                    "armor" => Float(f64::from(visible.map_or(0.0, |p| p.armor))),
                    _ => unreachable!(),
                }
            }
            "stat" => {
                let slot = self.slot(&args[0], "id")?;
                let key = expect_str(&args[1], "key")?;
                let target = self.player(slot)?;
                let visible = match self.viewer_slot {
                    None => true,
                    Some(viewer) if viewer == slot => true,
                    Some(viewer) => self.player(viewer)?.is_some_and(|viewer| {
                        viewer.team.is_spectator()
                            || (self.team_based
                                && viewer.team.is_playing()
                                && target.is_some_and(|target| viewer.team == target.team))
                    }),
                };
                Int(if visible && target.is_some() {
                    self.sim.map().try_player_stat(slot, key)?.unwrap_or(0)
                } else {
                    0
                })
            }
            "register_objective_site" => {
                if !self.in_init {
                    return Err(ServerError::new(
                        "objective site registration is allowed only during gametype init",
                    ));
                }
                let label = expect_string(&args[0], "label")?;
                let origin = expect_vec3(&args[1], "origin")?;
                if !self.catalog.is_static_objective_origin(origin) {
                    return Err(ServerError::new(
                        "objective site origin is not derived from a static catalog entity",
                    ));
                }
                if label.is_empty() || label.len() > 64 {
                    return Err(ServerError::new(
                        "objective site label must contain 1..=64 bytes",
                    ));
                }
                if let Some((_, stored)) = self
                    .objective_sites
                    .iter_mut()
                    .find(|(stored_label, _)| *stored_label == label)
                {
                    *stored = origin;
                } else {
                    if self.objective_sites.len() >= 256 {
                        return Err(ServerError::new("objective site limit exceeded"));
                    }
                    self.objective_sites.push((label, origin));
                }
                Unit
            }
            "set_team" | "try_set_team" => {
                let slot = self.slot(&args[0], "id")?;
                let team = Team::from_index(expect_int(&args[1], "team")?)
                    .ok_or_else(|| ServerError::new("team must be 0..=2"))?;
                let accepted = self.set_team(slot, team)?;
                if name == "try_set_team" {
                    Bool(accepted)
                } else {
                    Unit
                }
            }
            "set_team_limit" => {
                if !self.in_init {
                    return Err(ServerError::new(
                        "`g.set_team_limit` is only available in init",
                    ));
                }
                let requested = usize::try_from(expect_int(&args[0], "limit")?)
                    .ok()
                    .filter(|limit| *limit <= 64)
                    .ok_or_else(|| ServerError::new("team limit must be in 0..=64"))?;
                *self.team_limit = match (self.declared_team_limit, requested) {
                    (declared, 0) => declared,
                    (0, requested) => requested,
                    (declared, requested) => declared.min(requested),
                };
                Unit
            }
            "spawn_at" => {
                let slot = self.slot(&args[0], "id")?;
                let origin = expect_vec3(&args[1], "origin")?;
                let yaw = expect_number(&args[2], "yaw")? as f32;
                self.weapon_combos.clear_target(slot);
                self.sim.map_mut().reset_player_weapon_reactions(slot);
                self.sim.set_alive(slot, true);
                if self.player(slot)?.is_some() {
                    self.bump_slot_revision(slot);
                }
                self.sim
                    .map_mut()
                    .set_player_motion(slot, origin, Vec3::ZERO, yaw, 0.0);
                Unit
            }
            "ghost" => {
                let slot = self.slot(&args[0], "id")?;
                if self.player(slot)?.is_some_and(|player| player.alive) {
                    self.bump_slot_revision(slot);
                }
                self.weapon_combos.clear_target(slot);
                self.sim.set_alive(slot, false);
                Unit
            }
            "set_noclip" => {
                let slot = self.slot(&args[0], "id")?;
                let noclip = expect_bool(&args[1], "noclip")?;
                if self.sim.noclip(slot) != noclip {
                    self.bump_slot_revision(slot);
                }
                self.sim.set_noclip(slot, noclip);
                Unit
            }
            "set_health" | "set_armor" => {
                let slot = self.slot(&args[0], "id")?;
                let value = expect_number(&args[1], "amount")? as f32;
                self.set_float(slot, value, name == "set_health")?;
                Unit
            }
            "apply_damage" => {
                let slot = self.slot(&args[0], "id")?;
                let amount = expect_number(&args[1], "amount")? as f32;
                let before = self
                    .player(slot)?
                    .map(|player| (player.health, player.armor));
                let killed = self
                    .sim
                    .apply_player_damage(usize::from(slot), amount)
                    .unwrap_or(false);
                let applied_damage = before
                    .zip(
                        self.player(slot)?
                            .map(|player| (player.health, player.armor)),
                    )
                    .map(
                        |((health_before, armor_before), (health_after, armor_after))| {
                            (health_before - health_after).max(0.0)
                                + (armor_before - armor_after).max(0.0)
                        },
                    )
                    .unwrap_or(0.0);
                self.emit_damage_feedback(slot, applied_damage, killed)?;
                if killed {
                    self.bump_slot_revision(slot);
                    let attribution = self.attribution.unwrap_or(DamageAttribution {
                        attacker: None,
                        weapon: WeaponId::Gunblade,
                    });
                    self.kill_candidates
                        .push((slot, attribution.attacker, attribution.weapon));
                }
                Bool(killed)
            }
            "radius_damage" => {
                let origin = expect_vec3(&args[0], "origin")?;
                let radius = expect_number(&args[1], "radius")?;
                let damage = expect_number(&args[2], "damage")?;
                let falloff = expect_number(&args[3], "falloff")? != 0.0;
                Array(
                    self.sim
                        .iter_radius_damage(
                            self.world,
                            self.models,
                            origin,
                            radius,
                            damage,
                            falloff,
                        )
                        .map(|(victim, amount)| {
                            let mut fields = BTreeMap::new();
                            fields.insert("victim".into(), Int(victim as i64));
                            fields.insert("amount".into(), Float(amount));
                            Map(fields)
                        })
                        .collect(),
                )
            }
            "give_weapon" => {
                let slot = self.slot(&args[0], "id")?;
                let name = expect_string(&args[1], "weapon")?;
                let weapon =
                    WeaponId::from_name(&name).ok_or_else(|| ServerError::new("unknown weapon"))?;
                let ammo = u32::try_from(expect_int(&args[2], "ammo")?)
                    .map_err(|_| ServerError::new("ammo must be non-negative"))?;
                if let Some(inventory) = self.sim.map_mut().inventory_mut(slot) {
                    inventory.give_weapon(weapon, ammo);
                }
                Unit
            }
            "clear_weapons" => {
                let slot = self.slot(&args[0], "id")?;
                if let Some(inventory) = self.sim.map_mut().inventory_mut(slot) {
                    inventory.clear();
                }
                Unit
            }
            "select_weapon" => {
                let slot = self.slot(&args[0], "id")?;
                let name = expect_string(&args[1], "weapon")?;
                let weapon =
                    WeaponId::from_name(&name).ok_or_else(|| ServerError::new("unknown weapon"))?;
                if let Some(inventory) = self.sim.map_mut().inventory_mut(slot) {
                    inventory.request_select(weapon);
                }
                Unit
            }
            "set_infinite_ammo" => {
                let slot = self.slot(&args[0], "id")?;
                let value = expect_bool(&args[1], "enabled")?;
                if let Some(inventory) = self.sim.map_mut().inventory_mut(slot) {
                    inventory.set_infinite_ammo(value);
                }
                Unit
            }
            "set_movement_locked" => {
                let locked = expect_bool(&args[0], "locked")?;
                self.set_movement_locked(locked);
                Unit
            }
            "set_movement_restriction" => {
                *self.movement_restriction = Some(movement_restriction(&args[0])?);
                Unit
            }
            "set_stat" => {
                let slot = self.slot(&args[0], "id")?;
                let key = expect_string(&args[1], "key")?;
                let value = expect_int(&args[2], "value")?;
                let _ = self
                    .sim
                    .map_mut()
                    .with_player_mut(usize::from(slot), |player| {
                        player.stats.insert(key, value);
                    });
                Unit
            }
            "set_world_model" => {
                let id = u32::from(self.slot(&args[0], "id")?);
                let model = expect_string(&args[1], "model")?;
                let origin = expect_vec3(&args[2], "origin")?;
                let yaw = expect_number(&args[3], "yaw")? as f32;
                self.sim
                    .set_dynamic_model_with_skin(id, &model, None, origin, yaw);
                Unit
            }
            "clear_world_model" => {
                let id = u32::from(self.slot(&args[0], "id")?);
                self.sim.clear_dynamic_model(id);
                Unit
            }
            "schedule_timer" => {
                let delay = expect_int(&args[0], "delay_ms")?;
                let repeat = expect_int(&args[1], "repeat_ms")?;
                let tag = expect_string(&args[2], "tag")?;
                let payload = expect_int(&args[3], "payload")?;
                if delay < 0 || repeat < 0 || delay > 1_000_000_000 || repeat > 1_000_000_000 {
                    return Err(ServerError::new("timer intervals are out of range"));
                }
                let id = self.sim.schedule_sim_timer(SimTimerSpec {
                    delay_ms: delay,
                    repeat_ms: (repeat > 0).then_some(repeat),
                    tag,
                    payload,
                });
                Int(i64::from(id.0))
            }
            "cancel_timer" => {
                let id = u32::try_from(expect_int(&args[0], "timer id")?)
                    .map_err(|_| ServerError::new("timer id is out of range"))?;
                let cancelled = self.sim.cancel_sim_timer(TimerId(id));
                self.due_timers.retain(|timer| timer.id != TimerId(id));
                Bool(cancelled)
            }
            "clear_timers" => {
                self.sim.clear_sim_timers();
                self.due_timers.clear();
                Unit
            }
            "take_due_timers" => {
                self.due_timers
                    .sort_by_key(|timer| (timer.id, timer.due_ms));
                Array(
                    std::mem::take(self.due_timers)
                        .into_iter()
                        .map(|timer| {
                            let mut fields = BTreeMap::new();
                            fields.insert("id".into(), Int(i64::from(timer.id.0)));
                            fields.insert("tag".into(), String(timer.tag));
                            fields.insert("payload".into(), Int(timer.payload));
                            fields.insert("due_ms".into(), Int(timer.due_ms));
                            Map(fields)
                        })
                        .collect(),
                )
            }
            "destroy_mover" => {
                let lump = usize::try_from(expect_int(&args[0], "lump")?)
                    .map_err(|_| ServerError::new("lump is out of range"))?;
                Bool(self.sim.map_mut().destroy_explosive(lump))
            }
            "reset_movers" => {
                self.sim.map_mut().reset_explosives();
                Unit
            }
            "use_entity" => {
                let lump = usize::try_from(expect_int(&args[0], "lump")?)
                    .map_err(|_| ServerError::new("lump is out of range"))?;
                let now = self.time_ms();
                self.sim.map_mut().activate(lump, now);
                Unit
            }
            "emit" => {
                let kind = expect_string(&args[0], "kind")?;
                let ScriptValue::Map(fields) = &args[1] else {
                    return Err(ServerError::new("emit payload must be a map"));
                };
                self.emit(&kind, fields)?;
                Unit
            }
            _ => return Err(ServerError::new(format!("unknown gametype API `g.{name}`"))),
        };
        validate_gametype_result(name, &result)?;
        Ok(result)
    }
}

impl GameAccess<'_> {
    fn in_world(&self, point: Vec3) -> bool {
        if !point.to_array().into_iter().all(f32::is_finite) {
            return false;
        }
        self.models.model_bounds(0).is_none_or(|(mins, maxs)| {
            (0..3).all(|axis| point[axis] >= mins[axis] - 64.0 && point[axis] <= maxs[axis] + 64.0)
        })
    }
}

fn is_mutating(name: &str) -> bool {
    matches!(
        name,
        "register_objective_site"
            | "set_team"
            | "try_set_team"
            | "set_team_limit"
            | "spawn_at"
            | "ghost"
            | "set_noclip"
            | "set_health"
            | "set_armor"
            | "apply_damage"
            | "give_weapon"
            | "clear_weapons"
            | "select_weapon"
            | "set_infinite_ammo"
            | "set_movement_locked"
            | "set_movement_restriction"
            | "set_stat"
            | "set_world_model"
            | "clear_world_model"
            | "schedule_timer"
            | "cancel_timer"
            | "clear_timers"
            | "take_due_timers"
            | "destroy_mover"
            | "reset_movers"
            | "use_entity"
            | "emit"
    )
}

fn validate_gametype_args(name: &str, args: &[ScriptValue]) -> ServerResult<()> {
    use ScriptValue::{Bool, Int, Map, String};
    let valid = match (name, args) {
        ("now" | "players" | "clear_timers" | "take_due_timers" | "reset_movers", []) => true,
        ("rand", [Int(n)]) => *n > 0,
        (
            "cvar" | "setting" | "entities_by_classname" | "entities_by_targetname" | "explosives",
            [String(_)],
        ) => true,
        ("trace", [_, _, _, _])
        | ("box_overlaps", [_, _, _, _])
        | ("radius_damage", [_, _, _, _])
        | ("set_world_model", [_, _, _, _])
        | ("schedule_timer", [Int(_), Int(_), String(_), Int(_)]) => true,
        ("los" | "trace_standing", [_, _])
        | ("stat", [_, String(_)])
        | ("set_team" | "try_set_team" | "can_join_team", [_, Int(_)])
        | ("set_noclip" | "set_infinite_ammo", [_, Bool(_)])
        | ("set_health" | "set_armor" | "apply_damage", [_, _])
        | ("select_weapon", [_, String(_)])
        | ("set_stat", [_, String(_), Int(_)])
        | ("cancel_timer" | "destroy_mover" | "use_entity", [Int(_)])
        | ("emit", [String(_), Map(_)]) => true,
        ("in_world" | "standing_bounds", [_])
        | (
            "team" | "alive" | "is_spectator" | "is_bot" | "origin" | "velocity" | "forward"
            | "health" | "armor" | "ghost" | "clear_weapons" | "clear_world_model",
            [_],
        ) => true,

        ("players_in_los_radius", [_, _, Int(team)]) => (-1..=2).contains(team),
        ("spawn_at", [_, _, _]) | ("give_weapon", [_, String(_), Int(_)]) => true,
        ("register_objective_site", [String(_), _]) => true,
        ("set_movement_locked", [Bool(_)]) => true,
        ("set_team_limit", [Int(limit)]) => (0..=64).contains(limit),
        ("set_movement_restriction", [value]) => {
            movement_restriction(value)?;
            true
        }
        _ => false,
    };
    if !valid {
        return Err(ServerError::new(format!(
            "invalid arguments for `g.{name}`"
        )));
    }
    Ok(())
}

fn validate_gametype_result(name: &str, value: &ScriptValue) -> ServerResult<()> {
    use ScriptValue::{Array, Bool, Float, Int, Map, String, Unit};
    let valid = match name {
        "now" | "rand" | "stat" | "schedule_timer" => matches!(value, Int(_)),
        "team" => matches!(value, Int(value) if (0..=2).contains(value)),
        "cvar" => matches!(value, String(_)),
        "setting" => matches!(value, Bool(_) | Int(_) | Float(_)),
        "entities_by_classname"
        | "entities_by_targetname"
        | "explosives"
        | "players_in_los_radius"
        | "radius_damage"
        | "take_due_timers"
        | "players" => matches!(value, Array(_)),
        "trace" | "trace_standing" | "standing_bounds" => matches!(value, Map(_)),
        "los" | "in_world" | "box_overlaps" | "alive" | "is_spectator" | "is_bot"
        | "can_join_team" | "try_set_team" | "cancel_timer" | "destroy_mover" | "apply_damage" => {
            matches!(value, Bool(_))
        }
        "origin" | "velocity" | "forward" => matches!(value, Array(values) if values.len() == 3),
        "health" | "armor" => matches!(value, Float(_) | Int(_)),
        "register_objective_site"
        | "set_team"
        | "set_team_limit"
        | "spawn_at"
        | "ghost"
        | "set_noclip"
        | "set_health"
        | "set_armor"
        | "give_weapon"
        | "clear_weapons"
        | "select_weapon"
        | "set_infinite_ammo"
        | "set_movement_locked"
        | "set_movement_restriction"
        | "set_stat"
        | "set_world_model"
        | "clear_world_model"
        | "clear_timers"
        | "reset_movers"
        | "use_entity"
        | "emit" => matches!(value, Unit),
        _ => false,
    };
    if !valid {
        return Err(ServerError::new(format!(
            "invalid return value from `g.{name}`"
        )));
    }
    Ok(())
}

fn expect_int(value: &ScriptValue, field: &str) -> ServerResult<i64> {
    if let ScriptValue::Int(value) = value {
        Ok(*value)
    } else {
        Err(ServerError::new(format!("{field} must be an integer")))
    }
}

fn expect_number(value: &ScriptValue, field: &str) -> ServerResult<f64> {
    let value = match value {
        ScriptValue::Int(v) => *v as f64,
        ScriptValue::Float(v) => *v,
        _ => return Err(ServerError::new(format!("{field} must be numeric"))),
    };
    if !value.is_finite() || value.abs() > MAX_COORDINATE {
        return Err(ServerError::new(format!(
            "{field} must be finite and bounded"
        )));
    }
    Ok(value)
}

fn expect_bool(value: &ScriptValue, field: &str) -> ServerResult<bool> {
    if let ScriptValue::Bool(value) = value {
        Ok(*value)
    } else {
        Err(ServerError::new(format!("{field} must be a boolean")))
    }
}

fn expect_str<'a>(value: &'a ScriptValue, field: &str) -> ServerResult<&'a str> {
    if let ScriptValue::String(value) = value {
        Ok(value)
    } else {
        Err(ServerError::new(format!("{field} must be a string")))
    }
}

fn expect_string(value: &ScriptValue, field: &str) -> ServerResult<String> {
    expect_str(value, field).map(str::to_owned)
}

fn expect_vec3(value: &ScriptValue, field: &str) -> ServerResult<Vec3> {
    let ScriptValue::Array(values) = value else {
        return Err(ServerError::new(format!("{field} must be a vector")));
    };
    if values.len() != 3 {
        return Err(ServerError::new(format!(
            "{field} must have three components"
        )));
    }
    let mut out = [0.0; 3];
    for (index, value) in values.iter().enumerate() {
        let component = expect_number(value, field)? as f32;
        if !component.is_finite() {
            return Err(ServerError::new(format!("{field} is out of range")));
        }
        out[index] = component;
    }
    Ok(Vec3::from_array(out))
}

fn validate_bounds(mins: Vec3, maxs: Vec3) -> ServerResult<()> {
    if (0..3).any(|axis| mins[axis] > maxs[axis] || maxs[axis] - mins[axis] > 4096.0) {
        Err(ServerError::new("trace bounds are invalid or too large"))
    } else {
        Ok(())
    }
}

fn vec3_value(value: Vec3) -> ScriptValue {
    ScriptValue::Array(
        value
            .to_array()
            .into_iter()
            .map(|v| ScriptValue::Float(f64::from(v)))
            .collect(),
    )
}
