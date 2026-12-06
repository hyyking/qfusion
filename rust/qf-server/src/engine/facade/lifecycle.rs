use super::*;

impl Impl {
    pub(super) fn apply_queued_operations(&mut self) -> ServerResult<()> {
        while let Some(operation) = self.queued.pop_front() {
            match operation {
                QueuedOperation::AddHuman { slot, name, team } => {
                    self.apply_add(slot, name, team, None)?
                }
                QueuedOperation::AddBot { slot, name, bot } => {
                    let team = self.choose_any_team(slot).unwrap_or(Team::Spectator);
                    self.apply_add(slot, name, team, Some(bot))?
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
                    self.with_gametype_access(None, false, |program, context| {
                        program.start_match(context)
                    })?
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
        let rejected_initial_team =
            self.filter.team_based && team.is_playing() && self.team_full(team);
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
        if self.movement_locked {
            set_player_movement_locked(&mut self.sim, &mut self.unlocked_stats, slot, true);
        }
        let _ = self
            .sim
            .map_mut()
            .with_player_mut(usize::from(slot), |player| player.team = effective_team);
        let is_bot = bot.is_some();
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
        self.with_gametype_access(None, false, |program, context| {
            program.on_player_joined(context, slot)
        })?;
        if rejected_initial_team {
            let team_name = match team {
                Team::Alpha => "Alpha",
                Team::Beta => "Beta",
                Team::Spectator => "Spectator",
            };
            self.events.push(NetGameEvent::Announcement {
                text: format!("Team {team_name} is FULL"),
            });
        }
        if is_bot {
            let hud_values = self.with_gametype_access_for(
                Some(slot),
                None,
                true,
                false,
                |program, context| program.hud(context, slot),
            )?;
            let can_shoot = self
                .sim
                .map()
                .get_player(usize::from(slot))
                .is_some_and(|player| {
                    hud_bool(&hud_values, "can_shoot")
                        && authoritative_can_shoot(&player, self.sim.noclip(slot))
                });
            let fallback = self.bot_init_snapshot(slot, can_shoot);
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
        let _ = self.authorized_active_loops.get_mut().remove(&slot);
        self.sim.remove_player(slot);
        self.unlocked_stats.remove(&slot);
        self.slots.remove(&slot);
        self.unready_bots_without_active_human()?;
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
        if is_bot
            && (name.eq_ignore_ascii_case("ready") || name.eq_ignore_ascii_case("toggleready"))
        {
            let has_active_human = self.slots.iter().any(|(&human_slot, record)| {
                record.kind == SlotKind::Human
                    && self
                        .sim
                        .map()
                        .get_player(usize::from(human_slot))
                        .is_some_and(|player| matches!(player.team, Team::Alpha | Team::Beta))
            });
            if !has_active_human {
                return Ok(false);
            }
        }

        let capped_team_mode = self.filter.team_based && self.filter.max_players_in_team > 0;
        if name == "join"
            && (args.trim().eq_ignore_ascii_case("any")
                || (capped_team_mode && args.trim().is_empty()))
        {
            let Some(team) = self.choose_any_team(slot) else {
                return Ok(false);
            };
            args = if team == Team::Alpha { "alpha" } else { "beta" }.to_owned();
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
                && self
                    .sim
                    .map()
                    .get_player(usize::from(slot))
                    .is_some_and(|player| player.team != target)
                && self.team_full(target)
            {
                let team_name = if target == Team::Alpha {
                    "Alpha"
                } else {
                    "Beta"
                };
                self.events.push(NetGameEvent::Announcement {
                    text: format!("Team {team_name} is FULL"),
                });
                return Ok(false);
            }
        }

        let accepted = self.with_gametype_access(None, false, move |program, context| {
            program.on_command(context, slot, &name, &args)
        })?;
        if accepted && !is_bot {
            self.unready_bots_without_active_human()?;
        }
        Ok(accepted)
    }

    pub(super) fn unready_bots_without_active_human(&mut self) -> ServerResult<()> {
        let has_active_human = self.slots.iter().any(|(&slot, record)| {
            record.kind == SlotKind::Human
                && self
                    .sim
                    .map()
                    .get_player(usize::from(slot))
                    .is_some_and(|player| matches!(player.team, Team::Alpha | Team::Beta))
        });
        if has_active_human {
            return Ok(());
        }

        let bot_slots = self
            .slots
            .iter()
            .filter_map(|(&slot, record)| (record.kind == SlotKind::Bot).then_some(slot))
            .collect::<Vec<_>>();
        for slot in bot_slots {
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

    pub(super) fn choose_any_team(&self, joining: u8) -> Option<Team> {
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
        let cap = self.filter.max_players_in_team as usize;
        let available = [cap == 0 || counts[0] < cap, cap == 0 || counts[1] < cap];
        match available {
            [false, false] => None,
            [true, false] => Some(Team::Alpha),
            [false, true] => Some(Team::Beta),
            [true, true] => Some(if counts[1] < counts[0] {
                Team::Beta
            } else {
                Team::Alpha
            }),
        }
    }

    pub(super) fn team_count(&self, team: Team) -> usize {
        self.slots
            .keys()
            .filter_map(|&slot| self.sim.map().get_player(usize::from(slot)))
            .filter(|player| player.team == team)
            .count()
    }

    pub(super) fn team_full(&self, team: Team) -> bool {
        if !self.filter.team_based {
            return false;
        }
        let cap = self.filter.max_players_in_team as usize;
        cap > 0 && self.team_count(team) >= cap
    }

    pub(crate) fn take_initial_team_rejection(&mut self, slot: u8) -> Option<Team> {
        self.initial_team_rejections.remove(&slot)
    }
}
