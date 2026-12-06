use super::*;

impl Impl {
    pub(super) fn handle_handshake(
        &mut self,
        now: MonoTime,
        addr: SocketAddr,
        message: HandshakeMsg,
    ) -> ServerResult<()> {
        match message {
            HandshakeMsg::Hello {
                client_nonce,
                version,
                name,
            } => {
                if version != qf_protocol::types::PROTOCOL_VERSION {
                    return self.send_rejection(
                        addr,
                        client_nonce,
                        RejectReason::VersionMismatch,
                        "unsupported protocol version",
                    );
                }
                if client_nonce == 0
                    || name.is_empty()
                    || name.len() > 64
                    || name.chars().any(char::is_control)
                {
                    return self.send_rejection(
                        addr,
                        client_nonce.max(1),
                        RejectReason::InvalidRequest,
                        "invalid client identity",
                    );
                }
                let challenged = Challenged {
                    addr,
                    nonce: client_nonce,
                    cookie: self
                        .cookie
                        .generate(addr, client_nonce, cookie_bucket(now))
                        .map_err(protocol_error)?,
                };
                self.queue_handshake(
                    challenged.addr,
                    HandshakeMsg::Challenge {
                        client_nonce: challenged.nonce,
                        server_challenge: challenged.cookie,
                    },
                    0,
                )?;
            }
            HandshakeMsg::Connect {
                client_nonce,
                server_challenge,
                user_info,
                password,
                initial_team,
            } => {
                self.accept_connect(
                    now,
                    Challenged {
                        addr,
                        nonce: client_nonce,
                        cookie: server_challenge,
                    },
                    user_info,
                    password,
                    initial_team,
                )?;
            }
            HandshakeMsg::Disconnect {
                client_id,
                session_token,
            } => {
                self.disconnect_message(now, addr, client_id, session_token)?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn accept_connect(
        &mut self,
        now: MonoTime,
        challenged: Challenged,
        user_info: Vec<(String, String)>,
        password: Option<String>,
        initial_team: Option<Team>,
    ) -> ServerResult<()> {
        let addr = challenged.addr;
        let client_nonce = challenged.nonce;
        let server_challenge = challenged.cookie;
        if !self.cookie.verify(
            challenged.addr,
            challenged.nonce,
            cookie_bucket(now),
            challenged.cookie,
        ) {
            return self.send_rejection(
                addr,
                client_nonce.max(1),
                RejectReason::InvalidRequest,
                "challenge expired or invalid",
            );
        }
        if let Some((known_nonce, known_challenge, client_id, slot, token)) =
            self.peer(addr).map(|peer| {
                (
                    peer.client_nonce,
                    peer.server_challenge,
                    peer.client_id,
                    peer.slot,
                    peer.session_token,
                )
            })
        {
            if known_nonce == client_nonce && known_challenge == server_challenge {
                return self.send_welcome(addr, client_id, slot, token);
            }
            return self.send_rejection(
                addr,
                client_nonce,
                RejectReason::InvalidRequest,
                "address already has an established session",
            );
        }
        if self
            .password
            .as_ref()
            .is_some_and(|expected| password.as_deref() != Some(expected.as_str()))
        {
            return self.send_rejection(
                addr,
                client_nonce,
                RejectReason::BadPassword,
                "incorrect server password",
            );
        }
        if !valid_user_info(&user_info) {
            return self.send_rejection(
                addr,
                client_nonce,
                RejectReason::InvalidRequest,
                "invalid user information",
            );
        }
        let name = user_info
            .iter()
            .find(|(key, _)| key == "name")
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| format!("player-{client_nonce}"));
        if !valid_player_name(&name) {
            return self.send_rejection(
                addr,
                client_nonce,
                RejectReason::InvalidRequest,
                "invalid player name",
            );
        }
        if self.outbound.len() >= MAX_QUEUED_OUTBOUND {
            return Ok(());
        }
        let Some(slot_index) = self
            .slots
            .iter()
            .position(|slot| matches!(slot, ServerSlot::Empty))
        else {
            return self.send_rejection(
                addr,
                client_nonce,
                RejectReason::ServerFull,
                "server is full",
            );
        };
        let slot = SlotId::new(slot_index as u8).map_err(protocol_error)?;
        let (client_id, session_token) = self.allocate_credentials()?;
        let mut endpoint = ServerEndpoint::new(session_token, now);
        let mut server_data = self.server_data.clone();
        if let S2CReliable::ServerData {
            spawn_count,
            local_slot,
            content_http_url,
            ..
        } = &mut server_data
        {
            *spawn_count = self.config_spawn_count;
            *local_slot = slot;
            let external_url = content_http_url.clone();
            *content_http_url = content_http_url_for_peer(
                external_url.as_deref(),
                self.builtin_content_listener,
                addr,
            );
        }
        endpoint
            .queue_reliable(&server_data)
            .map_err(protocol_error)?;
        let mut info = BTreeMap::new();
        for (key, value) in user_info {
            info.insert(key, value);
        }
        self.sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((client_id.get(), session_token.get()));
        self.slots[slot_index] = ServerSlot::Human(Box::new(PeerSession {
            client_id,
            session_token,
            slot,
            client_nonce,
            server_challenge,
            name,
            user_info: info,
            reliable_overflowed: false,
            deferred_reliable: VecDeque::new(),
            deferred_reliable_bytes: 0,
            initial_team: initial_team.unwrap_or(Team::Spectator),
            endpoint,
            phase: PeerPhase::ConnectedAwaitingBegin(challenged.into_connected()),
            last_seen: now,
        }));
        self.peers.insert(addr, slot_index);
        self.ever_had_human = true;
        self.send_welcome(addr, client_id, slot, session_token)
    }

    pub(super) fn send_welcome(
        &mut self,
        addr: SocketAddr,
        client_id: ClientId,
        slot: SlotId,
        session_token: SessionToken,
    ) -> ServerResult<()> {
        self.queue_handshake(
            addr,
            HandshakeMsg::Welcome {
                client_id,
                slot,
                session_token,
                sim_hz: 125,
                snapshot_hz: self.snapshot_hz,
            },
            session_token.get(),
        )
    }

    pub(super) fn send_rejection(
        &mut self,
        addr: SocketAddr,
        client_nonce: u64,
        reason: RejectReason,
        message: &str,
    ) -> ServerResult<()> {
        if client_nonce == 0 {
            return Ok(());
        }
        self.queue_handshake(
            addr,
            HandshakeMsg::ConnectRejected {
                client_nonce,
                reason,
                message: message.to_owned(),
            },
            0,
        )
    }

    pub(super) fn queue_handshake(
        &mut self,
        addr: SocketAddr,
        message: HandshakeMsg,
        session_token: u32,
    ) -> ServerResult<()> {
        if self.outbound.len() >= MAX_QUEUED_OUTBOUND {
            return Ok(());
        }
        let mut bytes = [0_u8; MAX_DATAGRAM];
        let length = encode_handshake_datagram(
            PacketHeader {
                kind: PacketKind::Handshake,
                payload_len: 0,
                sequence: 0,
                ack: 0,
                ack_bits: 0,
                session_token,
                tick: self.frames.back().map_or(0, |frame| frame.server_tick),
            },
            &message,
            &mut bytes,
        )
        .map_err(protocol_error)?;
        let datagram = BoundedDatagram::from_slice(&bytes[..length]).map_err(protocol_error)?;
        self.outbound.push_back(Outbound { addr, datagram });
        Ok(())
    }
}
