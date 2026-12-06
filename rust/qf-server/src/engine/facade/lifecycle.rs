use super::*;

impl Impl {
    pub(super) fn apply_queued_operations(&mut self) -> ServerResult<()> {
        while let Some(operation) = self.queued.pop_front() {
            match operation {
                QueuedOperation::AddHuman { slot, name, team } => {
                    self.apply_add(slot, name, team, None)?
                }
                QueuedOperation::AddBot { slot, name, bot } => {
                    self.apply_add(slot, name, Team::Spectator, Some(bot))?
                }
                QueuedOperation::Remove { slot } => self.apply_remove(slot)?,
                QueuedOperation::Rename { slot, name } => {
                    let Some(record) = self.slots.get_mut(&slot) else {
                        return Err(ServerError::new("slot is empty"));
                    };
                    record.name = name;
                }
                QueuedOperation::Command { command, result_id } => {
                    let accepted = self.apply_command(command)?;
                    if let Some(result_id) = result_id {
                        self.command_results.push_back((result_id, accepted));
                    }
                }
                QueuedOperation::ToggleNoclip { slot, result_id } => {
                    let accepted = self.slots.contains_key(&slot);
                    if accepted {
                        let noclip = !self.sim.noclip(slot);
                        self.sim.set_noclip(slot, noclip);
                        self.bump_slot_revision(slot);
                    }
                    self.command_results.push_back((result_id, accepted));
                }
                QueuedOperation::StartMatch => {
                    let previous_teams = self.roster_teams();
                    self.with_gametype_access(None, false, |program, context| {
                        program.start_match(context)
                    })?;
                    if previous_teams != self.roster_teams() {
                        self.notify_roster_changed(true)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn apply_add(
        &mut self,
        slot: u8,
        name: String,
        team: Team,
        bot: Option<Box<dyn BotProgram>>,
    ) -> ServerResult<()> {
        if self.slots.contains_key(&slot) {
            return Err(ServerError::new("slot is already occupied"));
        }
        self.weapon_combos.forget_player(slot);
        let is_bot = bot.is_some();
        let rejected_initial_team = !is_bot
            && !team_available(
                &self.sim,
                self.filter.team_based,
                self.team_limit,
                slot,
                team,
            )?;
        let effective_team = if rejected_initial_team {
            Team::Spectator
        } else {
            team
        };
        if rejected_initial_team {
            self.initial_team_rejections.insert(slot, team);
        } else {
            self.initial_team_rejections.remove(&slot);
        }
        self.bump_slot_revision(slot);
        let _ = self.authorized_active_loops.get_mut().remove(&slot);
        let mut player = WalkPlayer::from_noclip(&qf_sim::movement::player::NoclipPlayer {
            position: Vec3::ZERO,
            view_angles: ViewAngles::ZERO,
        });
        player.rules.fall_damage = true;
        self.sim.add_player(slot, player);
        if let Some(restriction) = self.movement_restriction {
            self.sim
                .map_mut()
                .set_player_movement_restriction(slot, Some(restriction));
        }
        let _ = self
            .sim
            .map_mut()
            .with_player_mut(usize::from(slot), |player| player.team = effective_team);
        let bot_rng = bot
            .as_ref()
            .map(|_| Rng::substream(self.config.seed, u64::from(slot), BOT_RNG_PURPOSE));
        self.slots.insert(
            slot,
            SlotRecord {
                name,
                kind: if is_bot {
                    SlotKind::Bot
                } else {
                    SlotKind::Human
                },
                bot,
                bot_rng,
                last_cmd_seq: None,
            },
        );
        if is_bot {
            let selected = self.choose_any_team(slot)?.unwrap_or(Team::Spectator);
            let selected = if team_available(
                &self.sim,
                self.filter.team_based,
                self.team_limit,
                slot,
                selected,
            )? {
                selected
            } else {
                Team::Spectator
            };
            let _ = self
                .sim
                .map_mut()
                .with_player_mut(usize::from(slot), |player| {
                    player.team = selected;
                    if selected.is_playing() {
                        player.alive = true;
                    }
                });
        }
        self.with_gametype_access(None, false, |program, context| {
            program.on_player_joined(context, slot)
        })?;
        if rejected_initial_team {
            self.events.push(NetGameEvent::Announcement {
                text: team_full_message(team).into(),
            });
        }
        self.notify_roster_changed(false)?;
        if is_bot {
            let (actions, _) = self.sample_player_actions(slot)?;
            let fallback = self.bot_init_snapshot(slot, actions)?;
            let record = self.slots.get_mut(&slot).expect("inserted slot");
            let mut adapter = BotAdapter::new(
                &fallback,
                self.world.as_ref(),
                self.models.as_ref(),
                record.bot_rng.as_mut().expect("bot RNG"),
            );
            let mut context = adapter.context();
            record
                .bot
                .as_mut()
                .expect("bot program")
                .init_bot(&mut context)?;
        }
        Ok(())
    }

    pub(super) fn apply_remove(&mut self, slot: u8) -> ServerResult<()> {
        if !self.slots.contains_key(&slot) {
            return Err(ServerError::new("slot is empty"));
        }
        self.initial_team_rejections.remove(&slot);
        self.with_gametype_access(None, false, |program, context| {
            program.on_player_left(context, slot)
        })?;
        self.bump_slot_revision(slot);
        self.weapon_combos.forget_player(slot);
        let _ = self.authorized_active_loops.get_mut().remove(&slot);
        self.sim.remove_player(slot);
        self.slots.remove(&slot);
        self.notify_roster_changed(true)?;
        Ok(())
    }

    pub(super) fn apply_command(&mut self, command: MatchCommand) -> ServerResult<bool> {
        let slot = command.slot.as_u8();
        if !self.slots.contains_key(&slot) {
            return Ok(false);
        }
        let name = command.name;
        let mut args = command.args;
        let is_bot = self
            .slots
            .get(&slot)
            .is_some_and(|record| record.kind == SlotKind::Bot);
        let ready_command = name.eq_ignore_ascii_case("ready");
        let toggle_ready = name.eq_ignore_ascii_case("toggleready");
        if ready_command || toggle_ready {
            let explicit = self.with_gametype_access_for(
                Some(slot),
                None,
                true,
                false,
                |program, context| program.action_permissions(context, slot),
            )?;
            if let Some(actions) = explicit {
                let can_ready = actions.can_ready
                    && self
                        .live_roster_player(slot)
                        .is_some_and(|player| player.team.is_playing());
                if !can_ready && (ready_command || !actions.ready) {
                    return Ok(false);
                }
            } else if is_bot && !self.roster_policy_owned && !self.has_active_human() {
                return Ok(false);
            }
        }

        let capped_team_mode = self.filter.team_based && self.team_limit > 0;
        if name == "join"
            && (args.trim().eq_ignore_ascii_case("any")
                || (capped_team_mode && args.trim().is_empty()))
        {
            let Some(team) = self.choose_any_team(slot)? else {
                return Ok(false);
            };
            args = match team {
                Team::Alpha => "alpha",
                Team::Beta => "beta",
                Team::Spectator => "spectator",
            }
            .to_owned();
        }

        if capped_team_mode {
            let target = if name.eq_ignore_ascii_case("joinalpha")
                || (name.eq_ignore_ascii_case("join") && args.trim().eq_ignore_ascii_case("alpha"))
            {
                Some(Team::Alpha)
            } else if name.eq_ignore_ascii_case("joinbeta")
                || (name.eq_ignore_ascii_case("join") && args.trim().eq_ignore_ascii_case("beta"))
            {
                Some(Team::Beta)
            } else {
                None
            };
            if let Some(target) = target
                && !team_available(
                    &self.sim,
                    self.filter.team_based,
                    self.team_limit,
                    slot,
                    target,
                )?
            {
                self.events.push(NetGameEvent::Announcement {
                    text: team_full_message(target).into(),
                });
                return Ok(false);
            }
        }

        let previous_teams = self.roster_teams();
        self.team_change_rejected = false;
        let accepted = self.with_gametype_access(None, false, move |program, context| {
            program.on_command(context, slot, &name, &args)
        })?;
        let accepted = accepted && !self.team_change_rejected;
        if previous_teams != self.roster_teams() {
            self.notify_roster_changed(true)?;
        } else if accepted && !is_bot && !self.has_active_human() && !self.roster_policy_owned {
            self.unready_bots_without_active_human()?;
        }
        Ok(accepted)
    }

    pub(super) fn roster_teams(&self) -> Vec<(u8, Team)> {
        self.slots
            .keys()
            .filter_map(|&slot| {
                self.live_roster_player(slot)
                    .map(|player| (slot, player.team))
            })
            .collect()
    }

    pub(super) fn notify_roster_changed(&mut self, legacy_cleanup: bool) -> ServerResult<()> {
        let handled = self.with_gametype_access(None, false, |program, context| {
            program.on_roster_changed(context)
        })?;
        self.roster_policy_owned = handled;
        if !handled && legacy_cleanup {
            self.unready_bots_without_active_human()?;
        }
        Ok(())
    }

    pub(super) fn unready_bots_without_active_human(&mut self) -> ServerResult<()> {
        if self.has_active_human() {
            return Ok(());
        }

        let bot_slots = self
            .slots
            .iter()
            .filter_map(|(&slot, record)| (record.kind == SlotKind::Bot).then_some(slot))
            .collect::<Vec<_>>();
        for slot in bot_slots {
            let explicit = self.with_gametype_access_for(
                Some(slot),
                None,
                true,
                false,
                |program, context| program.action_permissions(context, slot),
            )?;
            if explicit.is_some() {
                continue;
            }
            let hud = self.with_gametype_access_for(
                Some(slot),
                None,
                true,
                false,
                |program, context| program.hud(context, slot),
            )?;
            if !hud_bool(&hud, "ready")
                || !matches!(hud_string(&hud, "match_state"), "warmup" | "countdown")
            {
                continue;
            }
            let _ = self.with_gametype_access(None, false, |program, context| {
                program.on_command(context, slot, "notready", "")
            })?;
        }
        Ok(())
    }

    pub(super) fn choose_any_team(&mut self, joining: u8) -> ServerResult<Option<Team>> {
        let selection =
            self.with_gametype_access_for(Some(joining), None, true, false, |program, context| {
                program.select_team(context, joining)
            })?;
        if let Some(selection) = selection {
            return Ok(match selection {
                TeamSelection::Team(team) => Some(team),
                TeamSelection::Unavailable => None,
            });
        }
        let mut counts = [0_usize; 2];
        for &slot in self.slots.keys() {
            let Some(player) = self.sim.map().get_player(usize::from(slot)) else {
                continue;
            };
            if slot == joining {
                continue;
            }
            match player.team {
                Team::Alpha => counts[0] += 1,
                Team::Beta => counts[1] += 1,
                Team::Spectator => {}
            }
        }
        let cap = self.team_limit;
        let available = [cap == 0 || counts[0] < cap, cap == 0 || counts[1] < cap];
        Ok(match available {
            [false, false] => None,
            [true, false] => Some(Team::Alpha),
            [false, true] => Some(Team::Beta),
            [true, true] => Some(if counts[1] < counts[0] {
                Team::Beta
            } else {
                Team::Alpha
            }),
        })
    }

    pub(crate) fn take_join_feedback(&mut self, slot: u8) -> Option<&'static str> {
        self.initial_team_rejections
            .remove(&slot)
            .map(team_full_message)
    }
}
