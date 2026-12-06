use super::*;

impl Impl {
    pub(super) fn handle_session(
        &mut self,
        now: MonoTime,
        addr: SocketAddr,
        header: PacketHeader,
        bytes: &[u8],
    ) -> ServerResult<()> {
        let (timed_out, packet_data) = {
            let Some(peer) = self.peer_mut(addr) else {
                return Ok(());
            };
            if peer.reliable_overflowed || header.session_token != peer.session_token.get() {
                return Ok(());
            }
            let before = peer.endpoint.stats().rx_packets;
            let events = match peer.endpoint.handle_datagram(now, bytes) {
                Ok(events) => events,
                Err(_) => return Ok(()),
            };
            if events.timed_out {
                (true, None)
            } else if peer.endpoint.stats().rx_packets == before {
                (false, None)
            } else {
                peer.last_seen = now;
                let slot = peer.slot;
                let ack = (bytes.len() > qf_protocol::types::HEADER_LEN
                    && bytes[qf_protocol::types::HEADER_LEN] & 1 != 0)
                    .then_some((header.ack, header.ack_bits));
                (false, Some((slot, ack, events.unreliable, events.reliable)))
            }
        };
        if timed_out {
            return self.remove_peer(addr, DisconnectReason::Timeout, now, true);
        }
        let Some((slot, ack, body, reliable)) = packet_data else {
            return Ok(());
        };
        if let Some((latest, bits)) = ack
            && let Some(index) = self.peers.get(&addr).copied()
            && let Some(ServerSlot::Human(peer)) = self.slots.get_mut(index)
            && let Some(active) = peer.active_mut()
        {
            acknowledge_snapshots(active, latest, bits, &self.frames);
        }
        let mut remaining_reliable = Vec::with_capacity(reliable.len());
        for message in reliable {
            if matches!(message, C2SReliable::Begin { .. }) {
                self.handle_reliable(addr, slot, message)?;
            } else {
                remaining_reliable.push(message);
            }
        }
        if let Some(UnreliableBody::UserCmdBatch(batch)) = body
            && let Some(peer) = self.peer_mut(addr)
            && !peer.reliable_overflowed
            && let Some(active) = peer.active_mut()
        {
            accept_usercmds(active, batch);
        }
        for message in remaining_reliable {
            self.handle_reliable(addr, slot, message)?;
            if self.peer(addr).is_some_and(|peer| peer.reliable_overflowed) {
                break;
            }
        }
        self.flush_deferred_reliable_peer(addr)?;
        Ok(())
    }
    pub(super) fn handle_reliable(
        &mut self,
        addr: SocketAddr,
        slot: SlotId,
        message: C2SReliable,
    ) -> ServerResult<()> {
        match message {
            C2SReliable::Begin { spawn_count } => {
                if spawn_count != self.config_spawn_count {
                    self.queue_peer_message(
                        addr,
                        S2CReliable::ServerPrint {
                            kind: PrintKind::Warning,
                            text: "Begin spawn_count does not match this server".into(),
                        },
                    )?;
                    return Ok(());
                }
                let (name, team, awaiting) = match self.peer(addr) {
                    Some(peer) => match &peer.phase {
                        PeerPhase::ConnectedAwaitingBegin(state)
                            if state.addr == addr
                                && state.nonce == peer.client_nonce
                                && state.cookie == peer.server_challenge =>
                        {
                            (peer.name.clone(), peer.initial_team, true)
                        }
                        PeerPhase::ConnectedAwaitingBegin(_) => return Ok(()),
                        PeerPhase::Active(_) => (String::new(), Team::Alpha, false),
                    },
                    None => return Ok(()),
                };
                if awaiting {
                    self.game.add_human(slot, name, team)?;
                    if let Some(peer) = self.peer_mut(addr) {
                        let fallback = PeerPhase::Active(ActivePeer::new(peer.server_challenge));
                        let previous = std::mem::replace(&mut peer.phase, fallback);
                        if let PeerPhase::ConnectedAwaitingBegin(connected) = previous {
                            let mut active = connected.activate();
                            active.options_status_due = true;
                            peer.phase = PeerPhase::Active(active);
                        }
                    }
                    if team.is_playing() {
                        self.pending_initial_team_feedback
                            .push_back((addr, slot, team));
                    }
                }
            }
            C2SReliable::RequestFullSnapshot => {
                if let Some(peer) = self.peer_mut(addr)
                    && let Some(active) = peer.active_mut()
                {
                    active.confirmed_base_tick = None;
                    active.force_full_snapshot = true;
                    active.snapshot_due = true;
                    active.transfer = None;
                    active.pinned_base = None;
                    for candidate in &mut active.candidates {
                        candidate.invalidated = true;
                    }
                }
            }
            C2SReliable::SnapshotApplied {
                transfer_id,
                spawn_count,
                server_tick,
            } => {
                let expected_spawn = self.config_spawn_count;
                if let Some(peer) = self.peer_mut(addr)
                    && let PeerSession {
                        endpoint,
                        phase: PeerPhase::Active(active),
                        ..
                    } = peer
                    && let Some(transfer) = &mut active.transfer
                    && spawn_count == expected_spawn
                    && transfer.id == transfer_id
                    && transfer.frame.server_tick == server_tick
                    && transfer.next_offset == transfer.bytes.len()
                    && transfer
                        .last_message
                        .is_some_and(|id| !endpoint.reliable_message_pending(id))
                {
                    transfer.applied = true;
                }
            }
            C2SReliable::UpdateUserInfo { changed } => {
                self.update_user_info(addr, changed)?;
            }
            C2SReliable::JoinTeam(team) => {
                let args = match team {
                    qf_protocol::TeamChoiceWire::Alpha => "alpha",
                    qf_protocol::TeamChoiceWire::Beta => "beta",
                    qf_protocol::TeamChoiceWire::AnyTeam => "any",
                    qf_protocol::TeamChoiceWire::Spectator => "spec",
                };
                self.run_game_command(addr, slot, "join", args, true)?;
            }
            C2SReliable::ToggleReady => {
                self.run_game_command(addr, slot, "toggleready", "", true)?
            }
            C2SReliable::SetOption { command, args } => {
                self.run_game_command(addr, slot, &command, &args, true)?
            }
            C2SReliable::GameCommand { name, args } => {
                if name.eq_ignore_ascii_case("noclip") {
                    self.run_noclip_command(addr, slot, &args)?;
                } else {
                    self.run_game_command(addr, slot, &name, &args, false)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn update_user_info(
        &mut self,
        addr: SocketAddr,
        changed: Vec<(String, String)>,
    ) -> ServerResult<()> {
        let Some((slot, old_name, mut prospective)) = self
            .peer(addr)
            .filter(|peer| peer.is_active())
            .map(|peer| (peer.slot, peer.name.clone(), peer.user_info.clone()))
        else {
            return Ok(());
        };
        if !valid_user_info(&changed) {
            return self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: "invalid user information update".into(),
                },
            );
        }

        for (key, value) in changed {
            prospective.insert(key, value);
        }
        let name = prospective
            .get("name")
            .cloned()
            .unwrap_or_else(|| old_name.clone());
        let prospective = prospective.into_iter().collect::<Vec<_>>();
        if !valid_user_info(&prospective) || !valid_player_name(&name) {
            return self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: "invalid user information update".into(),
                },
            );
        }
        if name != old_name {
            self.game.rename_player(slot, name.clone())?;
        }
        let user_info = prospective.into_iter().collect();
        if let Some(peer) = self.peer_mut(addr) {
            peer.name = name;
            peer.user_info = user_info;
        }
        Ok(())
    }

    pub(super) fn run_game_command(
        &mut self,
        addr: SocketAddr,
        slot: SlotId,
        name: &str,
        args: &str,
        refresh_options: bool,
    ) -> ServerResult<()> {
        let result_id = self.next_command_id;
        self.next_command_id = self.next_command_id.wrapping_add(1).max(1);
        match self.game.command_with_result_id(
            MatchCommand {
                slot,
                name: name.to_owned(),
                args: args.to_owned(),
            },
            result_id,
        ) {
            Ok(true) => {
                self.pending_command_replies
                    .insert(result_id, (addr, slot, refresh_options));
            }
            Ok(false) => self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: "game command was rejected".into(),
                },
            )?,
            Err(error) => self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: error.to_string(),
                },
            )?,
        }
        Ok(())
    }

    pub(super) fn run_noclip_command(
        &mut self,
        addr: SocketAddr,
        slot: SlotId,
        args: &str,
    ) -> ServerResult<()> {
        let cheats_enabled = matches!(
            &self.server_data,
            S2CReliable::ServerData { flags, .. } if flags.cheats
        );
        if !cheats_enabled {
            return self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: "noclip is disabled on this server".into(),
                },
            );
        }
        if !args.trim().is_empty() {
            return self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: "noclip does not accept arguments".into(),
                },
            );
        }
        let result_id = self.next_command_id;
        self.next_command_id = self.next_command_id.wrapping_add(1).max(1);
        match self.game.toggle_noclip_with_result_id(slot, result_id) {
            Ok(true) => {
                self.pending_command_replies
                    .insert(result_id, (addr, slot, false));
                Ok(())
            }
            Ok(false) => self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: "game command was rejected".into(),
                },
            ),
            Err(error) => self.queue_peer_message(
                addr,
                S2CReliable::ServerPrint {
                    kind: PrintKind::CommandError,
                    text: error.to_string(),
                },
            ),
        }
    }
    pub(super) fn resolve_game_command_results(&mut self) -> ServerResult<()> {
        for (result_id, accepted) in self.game.drain_command_results() {
            let Some((addr, _slot, refresh_options)) =
                self.pending_command_replies.remove(&result_id)
            else {
                continue;
            };
            if accepted {
                if refresh_options
                    && let Some(peer) = self.peer_mut(addr)
                    && let Some(active) = peer.active_mut()
                {
                    active.options_status_due = true;
                }
            } else {
                self.queue_peer_message(
                    addr,
                    S2CReliable::ServerPrint {
                        kind: PrintKind::CommandError,
                        text: "game command was rejected".into(),
                    },
                )?;
            }
        }
        Ok(())
    }

    pub(super) fn queue_options_status(
        &mut self,
        addr: SocketAddr,
        slot: SlotId,
    ) -> ServerResult<()> {
        let values = self.game.option_values(slot)?;
        self.queue_peer_message(addr, S2CReliable::OptionsStatus { values })
    }

    pub(super) fn queue_peer_message(
        &mut self,
        addr: SocketAddr,
        message: S2CReliable,
    ) -> ServerResult<()> {
        if let Some(peer) = self.peer_mut(addr) {
            queue_reliable_or_mark_overflow(peer, &message)?;
        }
        Ok(())
    }

    pub(super) fn flush_deferred_reliable(&mut self) -> ServerResult<()> {
        let addresses = self.peers.keys().copied().collect::<Vec<_>>();
        for addr in addresses {
            self.flush_deferred_reliable_peer(addr)?;
        }
        Ok(())
    }

    pub(super) fn flush_deferred_reliable_peer(&mut self, addr: SocketAddr) -> ServerResult<()> {
        let Some(peer) = self.peer_mut(addr) else {
            return Ok(());
        };
        if peer.reliable_overflowed {
            return Ok(());
        }
        loop {
            let admission = {
                let Some(pending) = peer.deferred_reliable.front() else {
                    break;
                };
                peer.endpoint
                    .queue_reliable_with_class(&pending.message, pending.class)
                    .map_err(protocol_error)?
            };
            match admission {
                ReliableAdmission::Queued => {
                    let pending = peer
                        .deferred_reliable
                        .pop_front()
                        .expect("front deferred message was present");
                    peer.deferred_reliable_bytes = peer
                        .deferred_reliable_bytes
                        .saturating_sub(pending.encoded_bytes);
                }
                ReliableAdmission::Backpressure => break,
            }
        }
        Ok(())
    }

    pub(super) fn disconnect_message(
        &mut self,
        now: MonoTime,
        addr: SocketAddr,
        client_id: ClientId,
        session_token: SessionToken,
    ) -> ServerResult<()> {
        if self
            .peer(addr)
            .is_some_and(|peer| peer.client_id == client_id && peer.session_token == session_token)
        {
            self.queue_handshake(
                addr,
                HandshakeMsg::Disconnected {
                    client_id,
                    reason: DisconnectReason::ClientQuit,
                    message: "disconnected".into(),
                },
                session_token.get(),
            )?;
            self.remove_peer(addr, DisconnectReason::ClientQuit, now, false)?;
        } else if let Some(reason) = self
            .recent_disconnects
            .iter()
            .rev()
            .find(|record| {
                record.addr == addr
                    && record.client_id == client_id
                    && record.session_token == session_token
                    && record.expires.0 >= now.0
            })
            .map(|record| record.reason)
        {
            self.queue_handshake(
                addr,
                HandshakeMsg::Disconnected {
                    client_id,
                    reason,
                    message: "disconnect already processed".into(),
                },
                session_token.get(),
            )?;
        }
        Ok(())
    }

    pub(super) fn remove_reliable_overflowed_peers(&mut self, now: MonoTime) -> ServerResult<()> {
        let overflowed = self
            .peers
            .iter()
            .filter_map(|(addr, index)| {
                self.slot_peer(*index)
                    .filter(|peer| peer.reliable_overflowed)
                    .map(|_| *addr)
            })
            .collect::<Vec<_>>();
        for addr in overflowed {
            self.remove_peer(addr, DisconnectReason::ProtocolViolation, now, true)?;
        }
        Ok(())
    }

    pub(super) fn expire_idle_peers(&mut self, now: MonoTime) -> ServerResult<()> {
        let expired = self
            .peers
            .iter()
            .filter_map(|(addr, index)| {
                self.slot_peer(*index)
                    .filter(|peer| now.saturating_sub(peer.last_seen) >= PEER_IDLE)
                    .map(|_| *addr)
            })
            .collect::<Vec<_>>();
        for addr in expired {
            self.remove_peer(addr, DisconnectReason::Timeout, now, true)?;
        }
        Ok(())
    }

    pub(super) fn remove_peer(
        &mut self,
        addr: SocketAddr,
        reason: DisconnectReason,
        now: MonoTime,
        send_notice: bool,
    ) -> ServerResult<()> {
        let Some(index) = self.peers.remove(&addr) else {
            return Ok(());
        };
        let peer = match self.slots.get_mut(index) {
            Some(slot) => match std::mem::replace(slot, ServerSlot::Empty) {
                ServerSlot::Human(peer) => *peer,
                other => {
                    *slot = other;
                    return Ok(());
                }
            },
            None => return Ok(()),
        };
        if peer.is_active() {
            let _ = self.game.remove(peer.slot);
        }
        self.sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(peer.client_id.get(), peer.session_token.get()));
        self.recent_disconnects.push_back(RecentDisconnect {
            addr,
            client_id: peer.client_id,
            session_token: peer.session_token,
            reason,
            expires: now.checked_add(RECENT_DISCONNECT_TTL).unwrap_or(now),
        });
        while self.recent_disconnects.len() > MAX_RECENT_DISCONNECTS {
            self.recent_disconnects.pop_front();
        }
        if send_notice {
            let message = match reason {
                DisconnectReason::Timeout => "connection timed out",
                DisconnectReason::ProtocolViolation => "reliable message queue overflow",
                DisconnectReason::ServerShutdown => "server shutting down",
                DisconnectReason::SnapshotTooLarge => "snapshot exceeds the 64 KiB server limit",
                _ => "disconnected",
            };
            self.queue_handshake(
                addr,
                HandshakeMsg::Disconnected {
                    client_id: peer.client_id,
                    reason,
                    message: message.into(),
                },
                peer.session_token.get(),
            )?;
        }
        Ok(())
    }
    pub(super) fn prune_recent_disconnects(&mut self, now: MonoTime) {
        self.recent_disconnects
            .retain(|record| record.expires.0 >= now.0);
    }

    pub(super) fn allocate_credentials(&mut self) -> ServerResult<(ClientId, SessionToken)> {
        let active = self
            .peers
            .values()
            .filter_map(|index| self.slot_peer(*index))
            .collect::<Vec<_>>();
        let mut ids = active
            .iter()
            .map(|peer| peer.client_id.get())
            .chain(
                self.recent_disconnects
                    .iter()
                    .map(|record| record.client_id.get()),
            )
            .collect::<HashSet<_>>();
        let mut tokens = active
            .iter()
            .map(|peer| peer.session_token.get())
            .chain(
                self.recent_disconnects
                    .iter()
                    .map(|record| record.session_token.get()),
            )
            .collect::<HashSet<_>>();
        {
            let sessions = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for &(id, token) in sessions.iter() {
                ids.insert(id);
                tokens.insert(token);
            }
        }
        let client_id = self.secure_nonzero(&ids)?;
        let mut token_exclusions = tokens;
        token_exclusions.insert(client_id.get());
        let token = self.secure_nonzero(&token_exclusions)?;
        Ok((ClientId(client_id), SessionToken(token)))
    }
    pub(super) fn secure_nonzero(
        &mut self,
        exclusions: &HashSet<u32>,
    ) -> ServerResult<std::num::NonZeroU32> {
        for _ in 0..64 {
            let mut bytes = [0_u8; 4];
            getrandom::fill(&mut bytes)
                .map_err(|error| ServerError::new(format!("OS random source failed: {error}")))?;
            let seed_index = ((self.credential_counter as usize) % 8) * 4;
            self.credential_counter = self.credential_counter.wrapping_add(1);
            let seed = u32::from_be_bytes(
                self.token_seed[seed_index..seed_index + 4]
                    .try_into()
                    .expect("token seed chunk"),
            );
            if let Some(value) = std::num::NonZeroU32::new(u32::from_be_bytes(bytes) ^ seed)
                && !exclusions.contains(&value.get())
            {
                return Ok(value);
            }
        }
        Err(ServerError::new(
            "could not allocate unique secure session credentials",
        ))
    }
}
