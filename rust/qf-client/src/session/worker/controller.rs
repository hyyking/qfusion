//! Window-thread controller and background owner for an installed network session.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use qf_content::assets::AssetManager;
use qf_sim::combat::PlayerInput;
use qf_sim::movement::pmove::PmoveWorld;
use qf_sim::movement::walk::WalkCommand;

use crate::content::LoadedMap;
use crate::session::net::ConnectionUiStatus;
use crate::session::{RecorderEvent, SessionInput, SessionSnapshot, SessionStepOutput};
use crate::session_factory::SessionLaunch;

mod pending_output;
use pending_output::*;
const COMMAND_CAPACITY: usize = 64;
const PUMP_INTERVAL: Duration = Duration::from_millis(4);
const RPC_TIMEOUT: Duration = Duration::from_secs(2);
const STALE_INPUT_LIMIT: Duration = Duration::from_millis(250);
const MAX_FRAME_CATCHUP: Duration = Duration::from_millis(64);
const MAX_PENDING_MOVEMENT_EVENTS: usize = 2_048;
const MAX_PENDING_COSMETIC_WEAPON_ECHOES: usize = 2_048;
const MAX_PENDING_PRESENTATION_EVENTS: usize = 16_384;

/// Renderer-safe immutable copy of the active session's shared presentation inputs.
pub struct SessionActiveView {
    pub snapshot: SessionSnapshot,
    pub map: Arc<LoadedMap>,
    pub assets: Arc<AssetManager>,
    pub audio: crate::session::AudioInitData,
    pub visibility: Vec<(usize, bool)>,
    pub network_players: Vec<crate::session::NetPlayerView>,
    pub options_schema: Vec<qf_protocol::GametypeOptionDef>,
    pub options_values: std::collections::BTreeMap<String, String>,
    pub server_info: std::collections::BTreeMap<String, String>,
    pub spawn_count: qf_protocol::SpawnCount,
    pub local_walk_state: Option<qf_sim::movement::pmove::PmoveState>,
}

impl SessionActiveView {
    pub fn snapshot(&self) -> SessionSnapshot {
        self.snapshot.clone()
    }
    pub fn loaded_map(&self) -> &LoadedMap {
        &self.map
    }
    pub fn assets(&self) -> &Arc<AssetManager> {
        &self.assets
    }
    pub fn audio_init_data(&self) -> &crate::session::AudioInitData {
        &self.audio
    }
    pub fn visibility(&self) -> &[(usize, bool)] {
        &self.visibility
    }
    pub fn spawn_count(&self) -> qf_protocol::SpawnCount {
        self.spawn_count
    }
    pub fn local_walk_pmove_state(&self) -> Option<qf_sim::movement::pmove::PmoveState> {
        self.local_walk_state
    }
    pub fn trace_solid(
        &self,
        start: qf_math::Vec3,
        mins: qf_math::Vec3,
        maxs: qf_math::Vec3,
        end: qf_math::Vec3,
    ) -> qf_sim::movement::pmove::PmTrace {
        let world = qf_sim::movement::bsp_world::BspWorld::new(&self.map.bsp);
        qf_sim::entities::MoverWorld::new(&world, self.map.bsp.as_ref(), &self.snapshot.movers)
            .trace(
                start,
                mins,
                maxs,
                end,
                qf_sim::movement::pmove::CONTENTS_SOLID,
            )
    }
    pub fn network_players(&self) -> Vec<crate::session::NetPlayerView> {
        self.network_players
            .iter()
            .map(|player| crate::session::NetPlayerView {
                slot: player.slot,
                is_bot: player.is_bot,
                is_carrier: player.is_carrier,
                firing_laser: player.firing_laser,
                teleport_seq: player.teleport_seq,
                held_weapon: player.held_weapon,
                weapon_phase: player.weapon_phase,
                crouch: player.crouch,
                velocity: player.velocity,
                health: player.health,
                armor: player.armor,
                inventory: player.inventory.clone(),
            })
            .collect()
    }
}

/// Latest state from the single network-session owner.
pub struct SessionWorkerView {
    pub status: ConnectionUiStatus,
    pub active: Option<Arc<SessionActiveView>>,
    pub next_network_deadline: Option<qf_protocol::MonoTime>,
    pub recording: bool,
    pub recording_path: Option<PathBuf>,
    pub recording_ticks: usize,
    pub stopped: bool,
    pub version: u64,
}

impl Default for SessionWorkerView {
    fn default() -> Self {
        Self {
            status: ConnectionUiStatus::Disconnected,
            active: None,
            next_network_deadline: None,
            recording: false,
            recording_path: None,
            recording_ticks: 0,
            stopped: false,
            version: 0,
        }
    }
}

/// One UI step result. Input is consumed only if a fresh fixed-tick command used it.
struct WorkerStepOutput {
    pub output: SessionStepOutput,
    pub weapon_input_consumed: bool,
    pub view: Arc<SessionWorkerView>,
}

/// Owns the client-side command channel; the underlying `NetworkSession` exists only on its thread.
struct SessionWorker {
    clock_origin: Instant,
    commands: SyncSender<WorkerCommand>,
    view: Arc<RwLock<Arc<SessionWorkerView>>>,
    thread: Option<JoinHandle<()>>,
}

/// Window-thread controller; it never owns or borrows the live `NetworkSession`.
pub struct SessionController {
    worker: Option<SessionWorker>,
    empty_view: Arc<SessionWorkerView>,
}
impl SessionController {
    pub fn new() -> Self {
        Self {
            worker: None,
            empty_view: Arc::new(SessionWorkerView::default()),
        }
    }

    /// Transfer the launch session exactly once to its dedicated network thread.
    pub fn install(&mut self, launch: SessionLaunch) -> Result<(), String> {
        if self.worker.is_some() {
            let mut launch = launch;
            launch.session.shutdown();
            return Err("a network session is already installed".into());
        }
        self.worker = Some(SessionWorker::start(launch)?);
        Ok(())
    }

    pub fn latest(&self) -> Arc<SessionWorkerView> {
        self.worker
            .as_ref()
            .map_or_else(|| Arc::clone(&self.empty_view), SessionWorker::latest)
    }

    pub fn active(&self) -> Option<Arc<SessionActiveView>> {
        self.latest().active.as_ref().map(Arc::clone)
    }

    pub fn status(&self) -> ConnectionUiStatus {
        self.latest().status.clone()
    }
    pub fn is_installed(&self) -> bool {
        self.worker.is_some()
    }

    pub fn next_network_deadline(&self) -> Option<qf_protocol::MonoTime> {
        self.latest().next_network_deadline
    }

    /// Protocol time derived from the exact origin passed to the connection handshake.
    pub fn protocol_time_at(&self, instant: Instant) -> qf_protocol::MonoTime {
        self.worker
            .as_ref()
            .map_or(qf_protocol::MonoTime::ZERO, |worker| {
                qf_protocol::MonoTime(instant.saturating_duration_since(worker.clock_origin))
            })
    }
    pub fn protocol_elapsed_at(&self, instant: Instant) -> Duration {
        self.worker.as_ref().map_or(Duration::ZERO, |worker| {
            instant.saturating_duration_since(worker.clock_origin)
        })
    }

    /// Returns an error if the background session has failed.
    pub fn check_status(&self) -> Result<(), String> {
        match self.status() {
            ConnectionUiStatus::Error(error) => Err(error),
            _ => Ok(()),
        }
    }

    /// Advance and return output with the immutable view published in that same worker transaction.
    pub fn step_with_input(
        &self,
        elapsed: Duration,
        input: SessionInput,
        take_weapon_input: &mut dyn FnMut() -> PlayerInput,
    ) -> Result<(SessionStepOutput, Arc<SessionWorkerView>), String> {
        let result = self.worker_ref()?.step_with_input(elapsed, input)?;
        if result.weapon_input_consumed {
            let _ = take_weapon_input();
        }
        Ok((result.output, result.view))
    }

    pub fn take_pending_action_edges(&self) -> Result<(bool, bool), String> {
        self.worker_ref()?.take_pending_action_edges()
    }
    pub fn drain_pending_output(&self) -> Result<SessionStepOutput, String> {
        self.worker_ref()?.drain_pending_output()
    }

    pub fn join_team(&self, team: qf_protocol::messages::TeamChoiceWire) -> Result<(), String> {
        self.worker_ref()?.join_team(team)
    }
    pub fn toggle_ready(&self) -> Result<(), String> {
        self.worker_ref()?.toggle_ready()
    }
    pub fn set_option(&self, command: String, args: String) -> Result<(), String> {
        self.worker_ref()?.set_option(command, args)
    }
    pub fn send_game_command(&self, name: String, args: String) -> Result<(), String> {
        self.worker_ref()?.send_game_command(name, args)
    }
    pub fn cycle_spectate_target(&self) -> Result<(), String> {
        self.worker_ref()?.cycle_spectate_target()
    }
    pub fn toggle_spectate_mode(&self) -> Result<(), String> {
        self.worker_ref()?.toggle_spectate_mode()
    }
    pub fn start_recording(&self, path: Option<PathBuf>) -> Result<RecorderEvent, String> {
        self.worker_ref()?.start_recording(path)
    }
    pub fn stop_recording(&self) -> Result<RecorderEvent, String> {
        self.worker_ref()?.stop_recording()
    }
    pub fn trace_solid(
        &self,
        start: qf_math::Vec3,
        mins: qf_math::Vec3,
        maxs: qf_math::Vec3,
        end: qf_math::Vec3,
    ) -> Result<qf_sim::movement::pmove::PmTrace, String> {
        self.worker_ref()?.trace_solid(start, mins, maxs, end)
    }
    fn worker_ref(&self) -> Result<&SessionWorker, String> {
        self.worker
            .as_ref()
            .ok_or_else(|| "session launch has not completed".into())
    }
    /// Stop the worker and let its unique session owner send disconnect/reap the local child.
    pub fn shutdown(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.shutdown();
        }
    }
}

impl Default for SessionController {
    fn default() -> Self {
        Self::new()
    }
}
impl Drop for SessionController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl SessionWorker {
    fn start(launch: SessionLaunch) -> Result<Self, String> {
        let clock_origin = launch.clock_origin;
        let (commands, receiver) = mpsc::sync_channel(COMMAND_CAPACITY);
        let view = Arc::new(RwLock::new(Arc::new(SessionWorkerView::default())));
        let thread_view = Arc::clone(&view);
        let panic_view = Arc::clone(&view);
        let worker = thread::Builder::new()
            .name("qf-client-network-session".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_network_worker(launch, receiver, thread_view)
                }));
                if result.is_err() {
                    let version = panic_view
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .version
                        .saturating_add(1);
                    *panic_view
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Arc::new(SessionWorkerView {
                            status: ConnectionUiStatus::Error(
                                "network session worker terminated unexpectedly".into(),
                            ),
                            stopped: true,
                            version,
                            ..SessionWorkerView::default()
                        });
                }
            })
            .map_err(|error| format!("cannot start network session worker: {error}"))?;
        Ok(Self {
            clock_origin,
            commands,
            view,
            thread: Some(worker),
        })
    }

    pub fn latest(&self) -> Arc<SessionWorkerView> {
        Arc::clone(
            &self
                .view
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    fn send(&self, command: WorkerCommand) -> Result<(), String> {
        self.commands
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => "network worker command queue is full".into(),
                TrySendError::Disconnected(_) => "network worker has stopped".into(),
            })
    }

    fn step_with_input(
        &self,
        elapsed: Duration,
        input: SessionInput,
    ) -> Result<WorkerStepOutput, String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(WorkerCommand::Step {
            elapsed,
            input,
            sent_at: Instant::now(),
            reply,
        })?;
        result
            .recv_timeout(RPC_TIMEOUT)
            .map_err(|error| format!("network worker step did not complete: {error}"))?
    }

    fn take_pending_action_edges(&self) -> Result<(bool, bool), String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(WorkerCommand::TakeActionEdges { reply })?;
        result
            .recv_timeout(RPC_TIMEOUT)
            .map_err(|error| format!("worker action-edge acknowledgement failed: {error}"))
    }
    fn drain_pending_output(&self) -> Result<SessionStepOutput, String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(WorkerCommand::DrainOutput { reply })?;
        result
            .recv_timeout(RPC_TIMEOUT)
            .map_err(|error| format!("network worker output drain failed: {error}"))
    }

    fn call_simple(
        &self,
        command: impl FnOnce(SyncSender<Result<(), String>>) -> WorkerCommand,
    ) -> Result<(), String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(command(reply))?;
        result
            .recv_timeout(RPC_TIMEOUT)
            .map_err(|error| format!("network worker command failed: {error}"))?
    }
    fn join_team(&self, team: qf_protocol::messages::TeamChoiceWire) -> Result<(), String> {
        self.call_simple(|reply| WorkerCommand::JoinTeam { team, reply })
    }
    fn toggle_ready(&self) -> Result<(), String> {
        self.call_simple(|reply| WorkerCommand::ToggleReady { reply })
    }
    fn set_option(&self, command: String, args: String) -> Result<(), String> {
        self.call_simple(|reply| WorkerCommand::SetOption {
            command,
            args,
            reply,
        })
    }
    fn send_game_command(&self, name: String, args: String) -> Result<(), String> {
        self.call_simple(|reply| WorkerCommand::GameCommand { name, args, reply })
    }
    fn cycle_spectate_target(&self) -> Result<(), String> {
        self.call_simple(|reply| WorkerCommand::CycleSpectateTarget { reply })
    }
    fn toggle_spectate_mode(&self) -> Result<(), String> {
        self.call_simple(|reply| WorkerCommand::ToggleSpectateMode { reply })
    }
    fn start_recording(&self, path: Option<PathBuf>) -> Result<RecorderEvent, String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(WorkerCommand::StartRecording { path, reply })?;
        result
            .recv_timeout(RPC_TIMEOUT)
            .map_err(|error| format!("recording start failed: {error}"))?
    }
    fn stop_recording(&self) -> Result<RecorderEvent, String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(WorkerCommand::StopRecording { reply })?;
        result
            .recv_timeout(RPC_TIMEOUT)
            .map_err(|error| format!("recording stop failed: {error}"))?
    }
    fn trace_solid(
        &self,
        start: qf_math::Vec3,
        mins: qf_math::Vec3,
        maxs: qf_math::Vec3,
        end: qf_math::Vec3,
    ) -> Result<qf_sim::movement::pmove::PmTrace, String> {
        let (reply, result) = mpsc::sync_channel(1);
        self.send(WorkerCommand::TraceSolid {
            start,
            mins,
            maxs,
            end,
            reply,
        })?;
        result
            .recv_timeout(RPC_TIMEOUT)
            .map_err(|error| format!("collision trace failed: {error}"))?
    }
    fn shutdown(&mut self) {
        let _ = self.commands.send(WorkerCommand::Shutdown);
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for SessionWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

enum WorkerCommand {
    Step {
        elapsed: Duration,
        input: SessionInput,
        sent_at: Instant,
        reply: SyncSender<Result<WorkerStepOutput, String>>,
    },
    DrainOutput {
        reply: SyncSender<SessionStepOutput>,
    },
    TakeActionEdges {
        reply: SyncSender<(bool, bool)>,
    },
    JoinTeam {
        team: qf_protocol::messages::TeamChoiceWire,
        reply: SyncSender<Result<(), String>>,
    },
    ToggleReady {
        reply: SyncSender<Result<(), String>>,
    },
    SetOption {
        command: String,
        args: String,
        reply: SyncSender<Result<(), String>>,
    },
    GameCommand {
        name: String,
        args: String,
        reply: SyncSender<Result<(), String>>,
    },
    CycleSpectateTarget {
        reply: SyncSender<Result<(), String>>,
    },
    ToggleSpectateMode {
        reply: SyncSender<Result<(), String>>,
    },
    StartRecording {
        path: Option<PathBuf>,
        reply: SyncSender<Result<RecorderEvent, String>>,
    },
    StopRecording {
        reply: SyncSender<Result<RecorderEvent, String>>,
    },
    TraceSolid {
        start: qf_math::Vec3,
        mins: qf_math::Vec3,
        maxs: qf_math::Vec3,
        end: qf_math::Vec3,
        reply: SyncSender<Result<qf_sim::movement::pmove::PmTrace, String>>,
    },
    Shutdown,
}

fn suppress_already_reported_edges(input: &mut SessionInput, committed: (bool, bool)) {
    if committed.0 && input.action_edges.0 {
        input.action_edges.0 = false;
        input.walk.up = input.held_walk.up;
    }
    if committed.1 && input.action_edges.1 {
        input.action_edges.1 = false;
        input.walk.special = input.held_walk.special;
    }
}
fn neutral_input() -> SessionInput {
    SessionInput {
        walk: WalkCommand::default(),
        held_walk: WalkCommand::default(),
        action_edges: (false, false),
        fire_held: Some(false),
        preview_weapon: PlayerInput::default(),
    }
}

fn protocol_time_at(origin: Instant, instant: Instant) -> qf_protocol::MonoTime {
    qf_protocol::MonoTime(instant.saturating_duration_since(origin))
}

fn protocol_now(origin: Instant) -> qf_protocol::MonoTime {
    protocol_time_at(origin, Instant::now())
}

trait BackgroundSessionPump {
    fn has_active_session(&self) -> bool;
    fn pump_active(&mut self, now: qf_protocol::MonoTime) -> Result<SessionStepOutput, String>;
    fn pump_other_phase(&mut self, now: qf_protocol::MonoTime) -> Result<(), String>;
}

impl BackgroundSessionPump for crate::session::NetworkSession {
    fn has_active_session(&self) -> bool {
        self.active().is_some()
    }

    fn pump_active(&mut self, now: qf_protocol::MonoTime) -> Result<SessionStepOutput, String> {
        self.pump_with_output(now)
            .map_err(|error| error.to_string())
    }

    fn pump_other_phase(&mut self, now: qf_protocol::MonoTime) -> Result<(), String> {
        self.pump(now).map_err(|error| error.to_string())
    }
}

fn pump_background_session(
    session: &mut impl BackgroundSessionPump,
    now: qf_protocol::MonoTime,
) -> Result<SessionStepOutput, String> {
    if session.has_active_session() {
        session.pump_active(now)
    } else {
        session
            .pump_other_phase(now)
            .map(|()| SessionStepOutput::default())
    }
}

fn next_wait(session: &crate::session::NetworkSession, origin: Instant) -> Duration {
    let now = protocol_now(origin);
    session
        .next_network_deadline()
        .map(|deadline| deadline.0.saturating_sub(now.0).min(PUMP_INTERVAL))
        .unwrap_or(PUMP_INTERVAL)
}

fn capture_step_transaction(
    pending: &mut PendingOutput,
    shared: &Arc<RwLock<Arc<SessionWorkerView>>>,
    weapon_input_consumed: bool,
) -> WorkerStepOutput {
    WorkerStepOutput {
        output: pending.take(),
        weapon_input_consumed,
        view: Arc::clone(
            &shared
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        ),
    }
}

fn publish_view(
    session: &mut crate::session::NetworkSession,
    shared: &Arc<RwLock<Arc<SessionWorkerView>>>,
    error: Option<String>,
    stopped: bool,
) {
    let version = shared
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .version
        .saturating_add(1);
    let active = session.active().map(|active| {
        Arc::new(SessionActiveView {
            snapshot: active.snapshot(),
            map: active.loaded_map_arc(),
            assets: Arc::clone(active.assets()),
            audio: active.audio_init_data().clone(),
            visibility: active.visibility(),
            network_players: active.network_players(),
            options_schema: active.options_schema().to_vec(),
            options_values: active.options_values().clone(),
            server_info: active.server_info().clone(),
            spawn_count: active.spawn_count(),
            local_walk_state: active.local_walk_pmove_state(),
        })
    });
    let status = error.map_or_else(|| session.status(), ConnectionUiStatus::Error);
    let next_network_deadline = session.next_network_deadline();
    let (recording, recording_path, recording_ticks) = {
        let recorder = session.recorder_mut();
        (
            recorder.is_recording(),
            recorder.path().map(PathBuf::from),
            recorder.tick_count(),
        )
    };
    let view = Arc::new(SessionWorkerView {
        status,
        active,
        next_network_deadline,
        recording,
        recording_path,
        recording_ticks,
        stopped,
        version,
    });
    *shared
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = view;
}

fn run_network_worker(
    launch: SessionLaunch,
    receiver: Receiver<WorkerCommand>,
    shared: Arc<RwLock<Arc<SessionWorkerView>>>,
) {
    let SessionLaunch {
        mut session,
        clock_origin,
    } = launch;
    let mut pending = PendingOutput::default();
    let mut fatal = None;
    let mut stopping = false;

    while !stopping && fatal.is_none() {
        let wait = next_wait(&session, clock_origin);
        let mut command_processed = false;
        match receiver.recv_timeout(wait) {
            Ok(WorkerCommand::Shutdown) => stopping = true,
            Ok(command) => {
                command_processed = true;
                if let Err(error) =
                    process_command(command, &mut session, clock_origin, &mut pending, &shared)
                {
                    fatal = Some(error);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => stopping = true,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if stopping || fatal.is_some() {
            break;
        }
        if command_processed {
            continue;
        }

        let now = protocol_now(clock_origin);
        match pump_background_session(&mut session, now) {
            Ok(output) => {
                if pending.append(output).is_err() {
                    fatal = Some(
                        "network presentation event backlog exceeded its bounded capacity".into(),
                    );
                } else {
                    publish_view(&mut session, &shared, None, false);
                }
            }
            Err(error) => fatal = Some(error),
        }
    }

    session.shutdown();
    publish_view(&mut session, &shared, fatal, true);
}

fn process_command(
    command: WorkerCommand,
    session: &mut crate::session::NetworkSession,
    origin: Instant,
    pending: &mut PendingOutput,
    shared: &Arc<RwLock<Arc<SessionWorkerView>>>,
) -> Result<(), String> {
    match command {
        WorkerCommand::Step {
            elapsed,
            mut input,
            sent_at,
            reply,
        } => {
            let committed_before = pending.output.committed_action_edges;
            suppress_already_reported_edges(&mut input, committed_before);
            let stale = elapsed > STALE_INPUT_LIMIT
                || Instant::now().saturating_duration_since(sent_at) > STALE_INPUT_LIMIT
                || pending.output.input_reset;
            let elapsed = if stale {
                Duration::ZERO
            } else {
                elapsed.min(MAX_FRAME_CATCHUP)
            };
            if stale {
                input = neutral_input();
            }
            let weapon = input.preview_weapon;
            let mut weapon_input_consumed = false;
            let mut output =
                match session.step_with_input(protocol_now(origin), elapsed, input, &mut || {
                    weapon_input_consumed = true;
                    weapon
                }) {
                    Ok(output) => output,
                    Err(error) => {
                        let message = error.to_string();
                        let _ = reply.send(Err(message.clone()));
                        return Err(message);
                    }
                };
            output.input_reset |= stale;
            if pending.append(output).is_err() {
                let message = "network presentation event backlog exceeded its bounded capacity";
                let _ = reply.send(Err(message.into()));
                return Err(message.into());
            }
            publish_view(session, shared, None, false);
            let result = capture_step_transaction(pending, shared, weapon_input_consumed);
            let _ = reply.send(Ok(result));
        }
        WorkerCommand::DrainOutput { reply } => {
            let _ = reply.send(pending.take());
        }
        WorkerCommand::TakeActionEdges { reply } => {
            let edges = take_committed_action_edges(&mut pending.output);
            let _ = reply.send(edges);
        }
        WorkerCommand::JoinTeam { team, reply } => {
            let result = match session.active_mut() {
                Some(active) => active.join_team(team).map_err(|error| error.to_string()),
                None => Err("session is not active".into()),
            };
            let _ = reply.send(result);
        }
        WorkerCommand::ToggleReady { reply } => {
            let result = match session.active_mut() {
                Some(active) => active.toggle_ready().map_err(|error| error.to_string()),
                None => Err("session is not active".into()),
            };
            let _ = reply.send(result);
        }
        WorkerCommand::SetOption {
            command,
            args,
            reply,
        } => {
            let result = match session.active_mut() {
                Some(active) => active
                    .set_option(command, args)
                    .map_err(|error| error.to_string()),
                None => Err("session is not active".into()),
            };
            let _ = reply.send(result);
        }
        WorkerCommand::GameCommand { name, args, reply } => {
            let result = match session.active_mut() {
                Some(active) => active
                    .send_game_command(name, args)
                    .map_err(|error| error.to_string()),
                None => Err("session is not active".into()),
            };
            let _ = reply.send(result);
        }
        WorkerCommand::CycleSpectateTarget { reply } => {
            let result = session
                .active_mut()
                .ok_or_else(|| "session is not active".to_owned())
                .map(|active| active.cycle_spectate_target())
                .map_err(|error| error.to_string());
            let _ = reply.send(result);
        }
        WorkerCommand::ToggleSpectateMode { reply } => {
            let result = session
                .active_mut()
                .ok_or_else(|| "session is not active".to_owned())
                .map(|active| active.toggle_spectate_mode())
                .map_err(|error| error.to_string());
            let _ = reply.send(result);
        }
        WorkerCommand::StartRecording { path, reply } => {
            let recording_info = session.active().map(|active| {
                (
                    active.loaded_map().identity.clone(),
                    active.local_walk_pmove_state(),
                    active.spawn_count(),
                )
            });
            let result = if let Some((identity, initial, spawn_count)) = recording_info {
                let event = session.recorder_mut().start_for_generation(
                    identity,
                    initial,
                    path,
                    spawn_count,
                );
                if event == RecorderEvent::Started
                    && let Some(active) = session.active_mut()
                {
                    active.clear_pending_recording_discontinuity();
                }
                Ok(event)
            } else {
                Ok(RecorderEvent::NeedWalkMode)
            };
            publish_view(session, shared, None, false);
            let _ = reply.send(result);
        }
        WorkerCommand::StopRecording { reply } => {
            let result = if session.recorder_mut().is_recording() {
                Ok(session.recorder_mut().stop_recording())
            } else {
                Ok(RecorderEvent::NeedWalkMode)
            };
            publish_view(session, shared, None, false);
            let _ = reply.send(result);
        }
        WorkerCommand::TraceSolid {
            start,
            mins,
            maxs,
            end,
            reply,
        } => {
            let result = session
                .active()
                .ok_or_else(|| "session is not active".to_owned())
                .map(|active| active.trace_solid(start, mins, maxs, end))
                .map_err(|error| error.to_string());
            let _ = reply.send(result);
        }
        WorkerCommand::Shutdown => return Ok(()),
    }
    Ok(())
}

#[cfg(test)]
mod tests;
