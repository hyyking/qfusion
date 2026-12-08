//! Nonblocking UDP runtime owner for the client connection phases.

use super::*;
/// Runtime owner that pumps one connected nonblocking UDP socket and optional HTTP worker.
pub struct NetworkSession {
    pub(super) phase: ClientPhase,
    pub(super) socket: UdpSocket,
    pub(super) resources: ClientResources,
    pub(super) worker: Option<PackDownloadWorker>,
    pub(super) worker_request_id: Option<u64>,
    pub(super) recorder: MovementRecorder,
    pub(super) local_server: Option<crate::session::local_server::lifecycle::LocalServerProcess>,
    pub(super) clock_origin: Instant,
    pub(super) shutdown: bool,
}

impl NetworkSession {
    /// Creates a runtime around an already bound UDP socket and Sans-I/O phase machine.
    pub fn new(
        socket: UdpSocket,
        phase: ClientPhase,
        resources: ClientResources,
        local_server: Option<crate::session::local_server::lifecycle::LocalServerProcess>,
    ) -> Result<Self, ConnectionError> {
        let address = phase.peer_addr().ok_or_else(|| {
            ConnectionError::InvalidServerData("cannot run a disconnected phase".into())
        })?;
        socket
            .connect(address)
            .map_err(|error| ConnectionError::Io(error.to_string()))?;
        socket
            .set_nonblocking(true)
            .map_err(|error| ConnectionError::Io(error.to_string()))?;
        Ok(Self {
            phase,
            socket,
            resources,
            worker: None,
            worker_request_id: None,
            recorder: MovementRecorder::default(),
            local_server,
            clock_origin: Instant::now(),
            shutdown: false,
        })
    }

    /// Processes bounded UDP input, phase work, download progress, and pending output.
    pub fn pump(&mut self, now: MonoTime) -> Result<(), ConnectionError> {
        if self.shutdown {
            return Ok(());
        }
        if let Some(server) = self.local_server.as_mut()
            && let Err(server_error) = server.check_alive()
        {
            let error = ConnectionError::LocalServerCrashed(server_error.to_string());
            self.phase = ClientPhase::Failed(error.clone());
            flush_generation_recording(&mut self.recorder, &error);
            self.cancel_worker();
            return Err(error);
        }
        let mut buffer = [0_u8; MAX_DATAGRAM + 1];
        for _ in 0..MAX_DATAGRAMS_PER_PUMP {
            match self.socket.recv(&mut buffer) {
                Ok(length) if length <= MAX_DATAGRAM => {
                    if let Err(error) = self.phase.handle_datagram(now, &buffer[..length]) {
                        flush_generation_recording(&mut self.recorder, &error);
                        self.cancel_worker();
                        return Err(error);
                    }
                }
                Ok(_) => {}
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock) => break,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::Interrupted | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(ConnectionError::Io(error.to_string())),
            }
        }
        if let Err(error) = self.phase.advance(now, &mut self.resources) {
            flush_generation_recording(&mut self.recorder, &error);
            self.cancel_worker();
            return Err(error);
        }
        if let Err(error) = self.poll_download_worker() {
            flush_generation_recording(&mut self.recorder, &error);
            self.cancel_worker();
            return Err(error);
        }
        if let Err(error) = self.phase.advance(now, &mut self.resources) {
            flush_generation_recording(&mut self.recorder, &error);
            self.cancel_worker();
            return Err(error);
        }
        let mut scratch = [0_u8; MAX_DATAGRAM];
        for _ in 0..MAX_DATAGRAMS_PER_PUMP {
            let length = match self.phase.poll_transmit(now, &mut scratch) {
                Ok(length) => length,
                Err(error) => {
                    flush_generation_recording(&mut self.recorder, &error);
                    self.cancel_worker();
                    return Err(error);
                }
            };
            let Some(length) = length else {
                break;
            };
            match self.socket.send(&scratch[..length]) {
                Ok(sent) if sent == length => self.phase.confirm_transmit(true),
                Ok(_) => {
                    self.phase.confirm_transmit(false);
                    return Err(ConnectionError::Io("partial UDP datagram send".into()));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    self.phase.confirm_transmit(false);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    self.phase.confirm_transmit(false);
                    continue;
                }
                Err(error) => {
                    self.phase.confirm_transmit(false);
                    return Err(ConnectionError::Io(error.to_string()));
                }
            }
        }
        let _elapsed = self.clock_origin.elapsed();
        Ok(())
    }

    fn poll_download_worker(&mut self) -> Result<(), ConnectionError> {
        if self.worker.is_none()
            && let Some(request) = self.resources.take_download_request()
        {
            let id = request.request_id;
            match PackDownloadWorker::start(request) {
                Ok(worker) => {
                    self.worker = Some(worker);
                    self.worker_request_id = Some(id);
                }
                Err(error) => self.resources.complete_download(id, Err(error))?,
            }
        }
        let Some(worker) = self.worker.as_mut() else {
            return Ok(());
        };
        let id = self.worker_request_id.ok_or_else(|| {
            ConnectionError::InvalidServerData("download worker lost its request id".into())
        })?;
        match worker.poll() {
            DownloadPoll::Pending(progress) => {
                self.resources.report_download_progress(id, progress)
            }
            DownloadPoll::Complete(path) => {
                self.resources.complete_download(id, Ok(path))?;
                self.worker = None;
                self.worker_request_id = None;
                Ok(())
            }
            DownloadPoll::Failed(error) => {
                self.resources.complete_download(id, Err(error))?;
                self.worker = None;
                self.worker_request_id = None;
                Ok(())
            }
        }
    }

    /// Returns the active server spawn generation, if a session has reached Active.
    pub fn spawn_count(&self) -> Option<SpawnCount> {
        self.active().map(|active| active.spawn_count())
    }

    /// Returns the current coarse connection status.
    pub fn status(&self) -> ConnectionUiStatus {
        self.phase.status()
    }
    /// Borrows the active session, if available.
    pub fn active(&self) -> Option<&ClientConn<Active>> {
        self.phase.active()
    }
    /// Mutably borrows the active session, if available.
    pub fn active_mut(&mut self) -> Option<&mut ClientConn<Active>> {
        self.phase.active_mut()
    }

    /// Pumps networking and drains authoritative output without advancing prediction.
    pub fn pump_with_output(
        &mut self,
        now: MonoTime,
    ) -> Result<SessionStepOutput, ConnectionError> {
        self.pump(now)?;
        let active = self
            .phase
            .active_mut()
            .ok_or_else(|| ConnectionError::InvalidServerData("session is not active".into()))?;
        Ok(drain_active_effects(&mut active.state))
    }
    /// Pumps networking, then advances the active session and its owned recorder.
    pub fn step(
        &mut self,
        now: MonoTime,
        elapsed: Duration,
        walk: WalkCommand,
        take_weapon_input: &mut dyn FnMut() -> PlayerInput,
    ) -> Result<StepOutput, ConnectionError> {
        self.step_with_input(
            now,
            elapsed,
            SessionInput::from_walk(walk),
            take_weapon_input,
        )
    }

    /// Worker-facing frame step with edge-aware input and presentation-only no-tick preview.
    pub fn step_with_input(
        &mut self,
        now: MonoTime,
        elapsed: Duration,
        input: SessionInput,
        take_weapon_input: &mut dyn FnMut() -> PlayerInput,
    ) -> Result<StepOutput, ConnectionError> {
        self.pump(now)?;
        let mut output = {
            let active = self.phase.active_mut().ok_or_else(|| {
                ConnectionError::InvalidServerData("session is not active".into())
            })?;
            active.step_with_input(now, elapsed, input, take_weapon_input, &mut self.recorder)?
        };
        self.pump(now)?;
        let post_pump_discontinuity = if let Some(active) = self.phase.active_mut() {
            merge_step_output(&mut output, drain_active_effects(&mut active.state));
            output.input_reset |= std::mem::take(&mut active.state.input_reset_pending);
            let handed_off = action_edge_handoff_complete(&mut active.state);
            output.committed_action_edges.0 |= handed_off.0;
            output.committed_action_edges.1 |= handed_off.1;
            let discontinuity = std::mem::take(&mut active.state.recording_discontinuity_pending);
            let active_spawn_count = active.state.spec.spawn_count;
            let walking = active.state.prediction.is_walking();
            Some((discontinuity, active_spawn_count, walking))
        } else {
            None
        };
        if let Some((discontinuity, active_spawn_count, walking)) = post_pump_discontinuity
            && self.recorder.is_recording()
            && (discontinuity
                || self.recorder.spawn_count() != Some(active_spawn_count)
                || !walking)
        {
            output.recorder_event = Some(self.recorder.stop_recording());
        }
        Ok(output)
    }

    /// Returns the next protocol-owned wakeup for a background network worker.
    pub fn next_network_deadline(&self) -> Option<MonoTime> {
        self.phase.poll_timeout()
    }
    /// Borrows the network session's movement recorder.
    pub fn recorder_mut(&mut self) -> &mut MovementRecorder {
        &mut self.recorder
    }

    /// Sends a token-bound Disconnect, cancels downloads, and shuts down the child process.
    pub fn shutdown(&mut self) {
        if self.shutdown {
            return;
        }
        if self.recorder.is_recording() {
            let event = self.recorder.stop_recording();
            tracing::info!(?event, "recording flushed during network shutdown");
        }
        if let Some(message) = self.phase.disconnect_handshake() {
            let header = PacketHeader {
                kind: PacketKind::Handshake,
                payload_len: 0,
                sequence: 0,
                ack: 0,
                ack_bits: 0,
                session_token: match &message {
                    HandshakeMsg::Disconnect { session_token, .. } => session_token.get(),
                    _ => 0,
                },
                tick: 0,
            };
            let mut datagram = [0_u8; MAX_DATAGRAM];
            if let Ok(length) =
                qf_protocol::encode_handshake_datagram(header, &message, &mut datagram)
            {
                let _ = self.socket.send(&datagram[..length]);
            }
        }
        self.cancel_worker();
        if let Some(server) = self.local_server.as_mut() {
            server.shutdown(Duration::from_millis(250));
        }
        self.local_server = None;
        self.shutdown = true;
    }

    fn cancel_worker(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.cancel();
        }
        if let Some(id) = self.worker_request_id.take() {
            self.resources.invalidate_request(id);
        }
        self.resources.cancel_all();
    }
}

impl Drop for NetworkSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}
