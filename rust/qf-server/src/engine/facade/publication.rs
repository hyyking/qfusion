use super::*;

impl Impl {
    pub(super) fn freeze_metadata(
        &mut self,
        prestep_huds: Option<&BTreeMap<u8, HudValues>>,
        actions: Option<&BTreeMap<u8, SampledActions>>,
        verified_carrier_slot: Option<u8>,
    ) -> ServerResult<FrozenMetadata> {
        profiling::scope!("qf-server::match::publish_metadata");
        if prestep_huds.is_some() {
            return self.freeze_metadata_in_batch(prestep_huds, actions, verified_carrier_slot);
        }
        self.gametype.begin_read_batch();
        let result = self.freeze_metadata_in_batch(None, None, None);
        self.gametype.end_read_batch();
        result
    }

    pub(super) fn freeze_metadata_in_batch(
        &mut self,
        prestep_huds: Option<&BTreeMap<u8, HudValues>>,
        actions: Option<&BTreeMap<u8, SampledActions>>,
        verified_carrier_slot: Option<u8>,
    ) -> ServerResult<FrozenMetadata> {
        let slot_ids = self.slots.keys().copied().collect::<Vec<_>>();
        let missing_hud_slots = slot_ids
            .iter()
            .copied()
            .filter(|slot| {
                prestep_huds.is_none_or(|huds| !huds.contains_key(slot))
                    || actions.is_none_or(|actions| !actions.contains_key(slot))
            })
            .collect::<Vec<_>>();
        let mut queried_huds = BTreeMap::new();
        let mut queried_actions = BTreeMap::new();
        for slot in missing_hud_slots {
            let (action, values) = self.sample_player_actions(slot)?;
            queried_actions.insert(slot, action);
            queried_huds.insert(slot, values);
        }
        let projections = self.live_player_projections();
        let replication = self.sim.collect_replication_baseline();
        let movers = self.sim.map().mover_poses().to_vec();
        let strict_player_los = self.strict_player_los_matrix(&projections, &movers);
        let (wire_visibility, wire_lookahead) = self.wire_visibility_matrix(&projections, &movers);
        let verified_carrier_slot = if prestep_huds.is_some() {
            verified_carrier_slot
        } else {
            find_verified_carrier_slot(
                &queried_huds,
                projections
                    .iter()
                    .map(|(&slot, player)| (slot, player.alive, player.pmove.origin)),
            )
        };
        let projectiles = self.sim.map().projectiles();
        let mut locals = Vec::new();
        let mut roster = Vec::new();
        let mut hud = Vec::new();
        let mut bot_snapshots = BTreeMap::new();

        for &slot in &slot_ids {
            let Some(projection) = projections.get(&slot) else {
                continue;
            };
            let is_bot = self
                .slots
                .get(&slot)
                .is_some_and(|record| record.kind == SlotKind::Bot);
            let mut hud_values = prestep_huds
                .and_then(|huds| huds.get(&slot))
                .cloned()
                .or_else(|| queried_huds.remove(&slot))
                .unwrap_or_default();
            let sampled = actions
                .and_then(|actions| actions.get(&slot))
                .or_else(|| queried_actions.get(&slot))
                .copied()
                .unwrap_or_default();
            let effective = sampled.effective;
            let can_shoot = effective.can_shoot;
            sampled.apply_hud(&mut hud_values);
            let mut objectives = if is_bot {
                self.with_gametype_access_for(Some(slot), None, true, false, |program, context| {
                    program.public_objectives(context, slot)
                })?
            } else {
                Vec::new()
            };
            self.sanitize_bomb_observations(
                slot,
                projection,
                &projections,
                &movers,
                &replication.dynamic_models,
                verified_carrier_slot,
                &strict_player_los,
                &mut hud_values,
                &mut objectives,
            );
            let ready = effective.ready;
            let can_ready = effective.can_ready;
            let slot_id =
                SlotId::new(slot).map_err(|_| ServerError::new("invalid published slot"))?;
            let health = wire_stat(projection.health);
            let armor = wire_stat(projection.armor);
            // The intervening objective hook is read-only, so this is the same live boundary.
            let inventory = self.sim.inventory(slot).ok_or_else(|| {
                ServerError::new("roster player inventory disappeared during publication")
            })?;
            let inventory_wire = InventoryWire::Present(inventory.clone());
            locals.push((
                slot_id,
                LocalPlayerSnap {
                    pmove: projection.pmove,
                    noclip: projection.noclip,
                    alive: projection.alive,
                    team: projection.team,
                    health,
                    armor,
                    can_shoot,
                    movement_locked: !projection.team.is_spectator()
                        && (self.movement_restriction.is_some() || !projection.alive),
                    is_ready: ready,
                    can_ready,
                    teleport_seq: self.sim.player_teleport_seq(slot).unwrap_or(0),
                    inventory: inventory_wire.clone(),
                },
            ));
            let firing_laser = replication
                .players
                .iter()
                .find(|player| player.slot == slot)
                .is_some_and(|player| player.firing_laser);
            roster.push(PlayerRosterEntry {
                slot: slot_id,
                name: Some(
                    self.slots
                        .get(&slot)
                        .map_or_else(String::new, |record| record.name.clone()),
                ),
                is_bot,
                team: projection.team,
                alive: projection.alive,
                ready,
                is_carrier: hud_bool(&hud_values, "carrying"),
                teleport_seq: self.sim.player_teleport_seq(slot).unwrap_or(0),
                pose: Some(PlayerRosterPose {
                    origin: projection.pmove.origin,
                    velocity: projection.pmove.velocity,
                    yaw: projection.view_angles.yaw,
                    pitch: projection.view_angles.pitch,
                    held_weapon: inventory.selected(),
                    weapon_phase: Some(inventory.state()),
                    crouch: projection.pmove.maxs == PLAYER_CROUCH_MAXS,
                    firing_laser,
                    health,
                    armor,
                    inventory: inventory_wire,
                }),
            });
            hud.push((slot_id, wire_hud(&hud_values, can_shoot)));
            if is_bot {
                let snapshot = self.make_bot_snapshot(BotSnapshotProjection {
                    slot,
                    owner: projection,
                    actions: sampled,
                    inventory,
                    players: &projections,
                    hud: &hud_values,
                    objectives: &objectives,
                    projectiles: &projectiles,
                    movers: &movers,
                });
                bot_snapshots.insert(slot, snapshot);
            }
        }
        let projectile_views =
            Arc::new(self.project_projectile_views(&slot_ids, &projections, &projectiles, &movers));
        let identities = projections
            .iter()
            .filter_map(|(&slot, projection)| {
                self.visibility_identity(slot, projection)
                    .map(|identity| (slot, identity))
            })
            .collect::<BTreeMap<_, _>>();
        let roster_disclosures = Self::project_roster_views(RosterProjectionContext {
            slots: &slot_ids,
            roster: &roster,
            players: &projections,
            identities: &identities,
            team_based: self.filter.team_based,
            strict_player_los: &strict_player_los,
            wire_visibility: &wire_visibility,
            wire_lookahead: &wire_lookahead,
            holds: &mut self.visibility_holds,
            tick: replication.server_tick,
        });
        let frame = Publication {
            server_tick: replication.server_tick,
            replication,
            locals,
            roster,
            roster_disclosures,
            hud,
            projectile_views,
        };
        Ok(FrozenMetadata {
            frame,
            bots: bot_snapshots,
        })
    }

    pub(super) fn bot_init_snapshot(
        &self,
        slot: u8,
        sampled: SampledActions,
    ) -> ServerResult<BotSnapshot> {
        let actions = sampled.effective;
        let mut values = BTreeMap::new();
        let map = self.sim.map();
        let current = map.try_roster_player_read(slot)?;
        let mut counts = [0_i64; 3];
        for id in map.iter_player_slots() {
            let player = if id == slot {
                current
            } else {
                map.try_roster_player_read(id)?
            };
            if let Some(player) = player {
                counts[player.team.index()] += 1;
            }
        }
        let team_counts = [
            ("alpha", counts[Team::Alpha.index()]),
            ("beta", counts[Team::Beta.index()]),
            ("spectator", counts[Team::Spectator.index()]),
        ]
        .into_iter()
        .map(|(key, count)| (key.to_owned(), ScriptValue::Int(count)))
        .collect();
        if let Some(player) = current {
            let walk = player.movement;
            values.insert("slot".into(), ScriptValue::Int(i64::from(slot)));
            values.insert("team".into(), ScriptValue::Int(player.team.index() as i64));
            values.insert("alive".into(), ScriptValue::Bool(player.alive));
            values.insert("origin".into(), vec3_script(walk.state.origin));
            values.insert("velocity".into(), vec3_script(walk.state.velocity));
            values.insert(
                "view_angles".into(),
                ScriptValue::Array(vec![
                    ScriptValue::Float(f64::from(walk.view_angles.pitch)),
                    ScriptValue::Float(f64::from(walk.view_angles.yaw)),
                    ScriptValue::Float(f64::from(walk.view_angles.roll)),
                ]),
            );
            values.insert(
                "health".into(),
                ScriptValue::Float(f64::from(player.health)),
            );
            values.insert("armor".into(), ScriptValue::Float(f64::from(player.armor)));
            values.insert("can_shoot".into(), ScriptValue::Bool(actions.can_shoot));
            values.insert(
                "inventory".into(),
                ScriptValue::Array(
                    player
                        .inventory
                        .owned()
                        .map(|(weapon, ammo)| {
                            let mut fields = BTreeMap::new();
                            fields.insert(
                                "name".into(),
                                ScriptValue::String(weapon.def().short_name.into()),
                            );
                            fields.insert("ammo".into(), ScriptValue::Int(i64::from(ammo)));
                            ScriptValue::Map(fields)
                        })
                        .collect(),
                ),
            );
        }
        values.insert(
            "now".into(),
            ScriptValue::Int(
                i64::try_from(self.sim.map().tick().saturating_mul(8)).unwrap_or(i64::MAX),
            ),
        );
        values.insert(
            "is_ready".into(),
            ScriptValue::Bool(sampled.explicit && actions.ready),
        );
        values.insert(
            "can_ready".into(),
            ScriptValue::Bool(sampled.explicit && actions.can_ready),
        );
        values.insert("team_counts".into(), ScriptValue::Map(team_counts));
        let mut hud = BTreeMap::from([("can_shoot".into(), ScriptValue::Bool(actions.can_shoot))]);
        if sampled.explicit {
            hud.insert("can_ready".into(), ScriptValue::Bool(actions.can_ready));
            hud.insert("ready".into(), ScriptValue::Bool(actions.ready));
        }
        for (key, value) in [
            ("teammates", ScriptValue::Array(Vec::new())),
            ("visible_enemies", ScriptValue::Array(Vec::new())),
            ("visible_pickups", ScriptValue::Array(Vec::new())),
            ("visible_projectiles", ScriptValue::Array(Vec::new())),
            ("hud", ScriptValue::Map(hud)),
            ("objectives", ScriptValue::Array(Vec::new())),
        ] {
            values.insert(key.into(), value);
        }
        Ok(BotSnapshot {
            values,
            movers: self.sim.map().mover_poses().to_vec(),
        })
    }
    pub(super) fn make_bot_snapshot(&self, projection: BotSnapshotProjection<'_>) -> BotSnapshot {
        let BotSnapshotProjection {
            slot,
            owner,
            actions,
            inventory,
            players,
            hud,
            objectives,
            projectiles,
            movers,
        } = projection;
        let mut values = BTreeMap::new();
        let team = owner.team;
        let visible_slots = self
            .sim
            .map()
            .iter_players_in_los_radius(
                self.world.as_ref(),
                self.models.as_ref(),
                owner.eye_position(),
                1_000_000_000.0,
                None,
            )
            .fold(0_u64, |slots, id| slots | (1_u64 << id));
        let observed_player = |id: u8, value: &PlayerProjection| {
            let mut fields = BTreeMap::new();
            fields.insert("id".into(), ScriptValue::Int(i64::from(id)));
            fields.insert("team".into(), ScriptValue::Int(value.team.index() as i64));
            fields.insert("alive".into(), ScriptValue::Bool(value.alive));
            fields.insert("origin".into(), vec3_script(value.pmove.origin));
            fields.insert("velocity".into(), vec3_script(value.pmove.velocity));
            ScriptValue::Map(fields)
        };
        let teammates = players
            .iter()
            .filter(|(id, player)| **id != slot && self.are_teammates(player.team, team))
            .map(|(&id, player)| observed_player(id, player))
            .collect::<Vec<_>>();
        let visible_enemies = players
            .iter()
            .filter(|(id, player)| {
                let id = **id;
                let enemy = id != slot
                    && player.alive
                    && !player.noclip
                    && !player.team.is_spectator()
                    && !self.are_teammates(player.team, team);
                enemy && id < qf_protocol::types::MAX_SLOTS && visible_slots & (1_u64 << id) != 0
            })
            .map(|(&id, player)| observed_player(id, player))
            .collect::<Vec<_>>();
        let mut counts = BTreeMap::new();
        counts.insert(
            "alpha".into(),
            ScriptValue::Int(players.values().filter(|p| p.team == Team::Alpha).count() as i64),
        );
        counts.insert(
            "beta".into(),
            ScriptValue::Int(players.values().filter(|p| p.team == Team::Beta).count() as i64),
        );
        counts.insert(
            "spectator".into(),
            ScriptValue::Int(
                players
                    .values()
                    .filter(|p| p.team == Team::Spectator)
                    .count() as i64,
            ),
        );

        let inventory = inventory
            .owned()
            .map(|(weapon, ammo)| {
                let mut item = BTreeMap::new();
                item.insert(
                    "name".into(),
                    ScriptValue::String(weapon.def().short_name.into()),
                );
                item.insert("ammo".into(), ScriptValue::Int(i64::from(ammo)));
                ScriptValue::Map(item)
            })
            .collect();
        let objectives = objectives.iter().map(objective_script).collect();
        let visible_pickups = self
            .catalog
            .pickup_landmarks()
            .iter()
            .filter_map(|landmark| {
                let classname = landmark.classname.as_str();
                let origin = landmark.origin;
                if !self.trace_los(owner.eye_position(), origin, movers) {
                    return None;
                }
                let mut marker = BTreeMap::new();
                marker.insert("kind".into(), ScriptValue::String(classname.to_owned()));
                marker.insert("label".into(), ScriptValue::String(classname.to_owned()));
                marker.insert("origin".into(), vec3_script(origin));
                Some(ScriptValue::Map(marker))
            })
            .collect();
        let visible_projectiles = projectiles
            .iter()
            .filter_map(|projectile| {
                let authorized = projectile.owner == usize::from(slot)
                    || self.trace_los(owner.eye_position(), projectile.origin, movers);
                if !authorized {
                    return None;
                }
                let mut marker = BTreeMap::new();
                marker.insert(
                    "kind".into(),
                    ScriptValue::String(projectile.weapon.def().short_name.into()),
                );
                marker.insert("origin".into(), vec3_script(projectile.origin));
                marker.insert("velocity".into(), vec3_script(projectile.velocity));
                Some(ScriptValue::Map(marker))
            })
            .collect();
        let hud_map = bot_hud_map(hud);

        values.insert("slot".into(), ScriptValue::Int(i64::from(slot)));
        values.insert("team".into(), ScriptValue::Int(team.index() as i64));
        values.insert("alive".into(), ScriptValue::Bool(owner.alive));
        values.insert("origin".into(), vec3_script(owner.pmove.origin));
        values.insert("velocity".into(), vec3_script(owner.pmove.velocity));
        values.insert(
            "view_angles".into(),
            ScriptValue::Array(vec![
                ScriptValue::Float(f64::from(owner.view_angles.pitch)),
                ScriptValue::Float(f64::from(owner.view_angles.yaw)),
                ScriptValue::Float(f64::from(owner.view_angles.roll)),
            ]),
        );
        values.insert("health".into(), ScriptValue::Float(f64::from(owner.health)));
        values.insert("armor".into(), ScriptValue::Float(f64::from(owner.armor)));
        let can_shoot = if actions.explicit {
            actions.effective.can_shoot
        } else {
            // The legacy frozen observation rechecks the post-step owner.
            hud_bool(hud, "can_shoot")
                && authoritative_can_shoot(owner.team, owner.alive, owner.noclip)
        };
        let (ready, can_ready) = actions.bot_readiness(team, hud);
        values.insert("can_shoot".into(), ScriptValue::Bool(can_shoot));
        values.insert("is_ready".into(), ScriptValue::Bool(ready));
        values.insert("can_ready".into(), ScriptValue::Bool(can_ready));
        values.insert("inventory".into(), ScriptValue::Array(inventory));
        values.insert(
            "now".into(),
            ScriptValue::Int(
                i64::try_from(self.sim.map().tick().saturating_mul(8)).unwrap_or(i64::MAX),
            ),
        );
        values.insert("team_counts".into(), ScriptValue::Map(counts));
        values.insert("teammates".into(), ScriptValue::Array(teammates));
        values.insert(
            "visible_enemies".into(),
            ScriptValue::Array(visible_enemies),
        );
        values.insert(
            "visible_pickups".into(),
            ScriptValue::Array(visible_pickups),
        );
        values.insert(
            "visible_projectiles".into(),
            ScriptValue::Array(visible_projectiles),
        );
        values.insert("hud".into(), ScriptValue::Map(hud_map));
        values.insert("objectives".into(), ScriptValue::Array(objectives));
        BotSnapshot {
            values,
            movers: movers.to_vec(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sanitize_bomb_observations(
        &self,
        recipient_slot: u8,
        recipient: &PlayerProjection,
        players: &BTreeMap<u8, PlayerProjection>,
        movers: &[qf_sim::entities::MoverPose],
        dynamic_models: &[qf_sim::entities::DynamicModelView],
        verified_carrier_slot: Option<u8>,
        strict_player_los: &[bool; PLAYER_LOS_CELLS],
        hud: &mut HudValues,
        objectives: &mut Vec<ObjectiveMarker>,
    ) {
        sanitize_hud_string(hud, "gametype", |value| {
            matches!(value, "bomb" | "freeplay")
        });
        sanitize_hud_string(hud, "match_state", |value| {
            matches!(value, "warmup" | "countdown" | "playing" | "postmatch")
        });
        sanitize_hud_string(hud, "round_state", |value| {
            matches!(value, "pre" | "round" | "finished" | "post" | "")
        });
        sanitize_hud_string(hud, "bomb", |value| {
            matches!(
                value,
                "idle"
                    | "carried"
                    | "dropping"
                    | "dropped"
                    | "planting"
                    | "planted"
                    | "armed"
                    | "defused"
                    | "exploded"
                    | ""
            )
        });
        for key in ["site", "bomb_site", "plant_site"] {
            sanitize_hud_string(hud, key, |value| {
                value.is_empty() || self.objective_sites.iter().any(|(label, _)| label == value)
            });
            hud.entry(key.to_owned())
                .or_insert_with(|| Value::Str(String::new()));
        }
        objectives.retain_mut(|marker| {
            if marker.kind == "bomb_site" {
                marker.kind = "site".to_owned();
            }
            if !matches!(
                marker.kind.as_str(),
                "site" | "bomb" | "objective" | "capture" | "point"
            ) {
                return false;
            }
            if !marker.label.is_empty()
                && marker.label != "BOMB"
                && !self
                    .objective_sites
                    .iter()
                    .any(|(label, _)| label == &marker.label)
            {
                marker.label = if marker.kind == "bomb" {
                    "BOMB".to_owned()
                } else {
                    String::new()
                };
            }
            true
        });

        if hud_string(hud, "bomb") == "carried" {
            let carried_origin = verified_carrier_slot.and_then(|carrier_slot| {
                let carrier = players.get(&carrier_slot)?;
                let authorized = recipient_slot == carrier_slot
                    || recipient.team.is_spectator()
                    || self.are_teammates(recipient.team, carrier.team)
                    || (recipient.alive
                        && carrier.alive
                        && strict_player_los[usize::from(recipient_slot)
                            * qf_protocol::types::MAX_SLOTS as usize
                            + usize::from(carrier_slot)]);
                authorized.then_some(carrier.pmove.origin)
            });
            if let Some(origin) = carried_origin {
                hud.insert("bomb_origin".into(), Value::Vec3(origin));
            } else {
                hud.remove("bomb_origin");
            }
        } else {
            let carrier_slot = match hud.get("bomb_carrier") {
                Some(Value::Int(slot)) => u8::try_from(*slot).ok(),
                _ => None,
            };
            let carrier_visible = carrier_slot
                .and_then(|slot| players.get(&slot).map(|carrier| (slot, carrier)))
                .is_some_and(|(slot, carrier)| {
                    recipient.team.is_spectator()
                        || slot == recipient_slot
                        || self.are_teammates(recipient.team, carrier.team)
                        || (recipient.alive
                            && self.trace_los(
                                recipient.eye_position(),
                                carrier.eye_position(),
                                movers,
                            ))
                });
            let public_bomb_origin = matches!(
                hud_string(hud, "bomb"),
                "dropped" | "planting" | "planted" | "armed" | "defused"
            );
            let bomb_origin_has_provenance = match hud.get("bomb_origin") {
                Some(Value::Vec3(origin)) => {
                    let within_one_unit =
                        |candidate: Vec3| (candidate - *origin).length_squared() <= 1.0;
                    dynamic_models
                        .iter()
                        .any(|model| within_one_unit(model.origin))
                        || self
                            .objective_sites
                            .iter()
                            .any(|(_, site)| within_one_unit(*site))
                        || players.iter().any(|(&slot, player)| {
                            within_one_unit(player.pmove.origin)
                                && (slot == recipient_slot
                                    || self.are_teammates(recipient.team, player.team)
                                    || (recipient.alive
                                        && self.trace_los(
                                            recipient.eye_position(),
                                            player.eye_position(),
                                            movers,
                                        )))
                        })
                }
                _ => false,
            };
            if !recipient.team.is_spectator()
                && (!(public_bomb_origin || carrier_visible) || !bomb_origin_has_provenance)
            {
                hud.remove("bomb_origin");
            }
        }
        objectives.retain(|marker| {
            if recipient.team.is_spectator() {
                return true;
            }
            let marker_matches = |origin: Vec3| (origin - marker.origin).length_squared() <= 1.0;
            let registered_site = self
                .objective_sites
                .iter()
                .any(|(_, origin)| marker_matches(*origin));
            let static_capture_indicator = self
                .catalog
                .capture_indicator_origins()
                .iter()
                .any(|origin| marker_matches(*origin));
            let dynamic_model = dynamic_models
                .iter()
                .any(|model| marker_matches(model.origin));
            let visible_player = players.iter().any(|(&slot, player)| {
                marker_matches(player.pmove.origin)
                    && (slot == recipient_slot
                        || self.are_teammates(recipient.team, player.team)
                        || (recipient.alive
                            && self.trace_los(
                                recipient.eye_position(),
                                player.eye_position(),
                                movers,
                            )))
            });
            registered_site || static_capture_indicator || dynamic_model || visible_player
        });
        hud.remove("bomb_carrier");
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod bot_commit_tests;
