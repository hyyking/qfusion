//! Sans-I/O client connection phases and active-session behavior.

use super::content::{
    ContentError, ServerContentSpec, VerifiedClientContent, map_matches_server_spec,
    normalize_map_entry, validate_content_spec, verify_server_content,
};
use super::world;
mod active;
mod resources;
mod runtime;
use active::*;
pub use resources::ClientResources;
pub use runtime::NetworkSession;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::error::Error;
use std::fmt;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use qf_content::assets::{AssetManager, EntityModelReference};
use qf_math::{Vec3, ViewAngles};
use qf_protocol::driver::{ReliableSnapshotAssembler, SessionEndpoint, UnreliableBody};
use qf_protocol::messages::{
    C2SReliable, GametypeWire, HandshakeMsg, NetGameEvent, S2CReliable, SnapshotPacket,
};
use qf_protocol::{
    ClientId, MAX_DATAGRAM, MonoTime, NetStats, PacketHeader, PacketKind, RejectReason,
    SessionToken, SlotId, SpawnCount, sequence_is_newer,
};
use qf_sim::combat::{PlayerInput, Team, WeaponEvent, WeaponId, firing::advance_shooter_weapon};
use qf_sim::entities::MoverWorld;
use qf_sim::entities::{DynamicModelView, MoverPose};
use qf_sim::movement::bsp_world::BspWorld;
use qf_sim::movement::pmove::{PmoveRules, PmoveState, PmoveWorld, pmove};
use qf_sim::movement::walk::WalkCommand;
use qf_sim::recording::TickResult;

use super::download::{DownloadError, DownloadPoll, DownloadProgress, PackDownloadWorker};
use crate::content::LoadedMap;
use crate::session::interp::{InterpolatedWorld, SnapshotInterpolator};
use crate::session::predict::{ClientPrediction, PredictionError};
use crate::session::types::{
    AttributedMovementEvent, AudioInitData, AuthoritativeWorldState, BombHud, ClientNetMetrics,
    CombatFeedback, GametypeKind, NetPlayerView, RoleState, SessionInput, SessionPlayer,
    SessionRosterEntry, SessionSnapshot, SessionStepOutput, SpectatorMode,
};
use crate::session::{MovementRecorder, SessionStepOutput as StepOutput};

const MAX_PRINTS: usize = 256;
const MAX_DATAGRAMS_PER_PUMP: usize = 32;
const MAX_RELIABLE_EVENTS_QUEUED: usize = 4096;
const MAX_PENDING_USERCMD_BATCHES: usize = 128;
const MAX_CATCH_UP: Duration = Duration::from_millis(64);
const MAX_CATCH_UP_TICKS: usize = 8;
const MAX_SHOT_ECHO_CREDITS: usize = 64;
const MAX_ACTION_EDGE_INTENTS: usize = 128;
const SHOT_ECHO_LIFETIME: Duration = Duration::from_secs(1);
const SHOT_ECHO_TICK_WINDOW: u32 = 125;
const SHOT_ECHO_ORIGIN_TOLERANCE: f32 = 1.0;
const FIXED_TICK: Duration = Duration::from_millis(8);
/// A value-consuming connection typestate wrapper.
pub struct ClientConn<S> {
    state: S,
}

/// Initial client handshake state.
pub struct Connecting {
    handshake: qf_protocol::ClientHandshake,
    config: ConnectConfig,
    last_now: MonoTime,
    started: MonoTime,
}

/// Established protocol endpoint and immutable handshake identity.
struct EstablishedCore {
    endpoint: SessionEndpoint<C2SReliable, S2CReliable>,
    client_id: ClientId,
    token: SessionToken,
    slot: SlotId,
    sim_hz: u16,
    snapshot_hz: u16,
    config: ConnectConfig,
    last_now: MonoTime,
    last_receive: MonoTime,
    timed_out: bool,
    disconnected: Option<String>,
    tick: u32,
    reliable: VecDeque<S2CReliable>,
    snapshots: VecDeque<ReceivedSnapshot>,
    snapshot_assembler: ReliableSnapshotAssembler,
    pending_snapshot_ack: Option<(u32, SpawnCount, u32)>,
    outbound: VecDeque<qf_protocol::UserCmdBatch>,
    queued_cmd_seq: Option<u32>,
    recent_usercmds: VecDeque<qf_protocol::UserCmd>,
    redundant_tail: u8,
    pending_usercmd_handoff: bool,
    pending_usercmd_count: usize,
    last_handed_off_cmd_seq: Option<u32>,
    full_snapshot_retry_pending: bool,
    #[cfg(test)]
    force_usercmd_buffer_full: bool,
    full_snapshot_requested: bool,
}

struct ReceivedSnapshot {
    packet: SnapshotPacket,
    transfer_id: Option<u32>,
}

/// Connected but still awaiting the authoritative ServerData contract.
pub struct AwaitingServerData {
    core: EstablishedCore,
}

/// Required manifest content is being resolved or downloaded.
pub struct DownloadingContent {
    core: EstablishedCore,
    spec: ServerContentSpec,
    missing: VecDeque<qf_protocol::PakDescriptor>,
    waiting_request: Option<u64>,
    progress: Option<(String, DownloadProgress, usize, usize)>,
}

/// All required packs are mounted; map validation is now performed locally.
pub struct Loading {
    core: EstablishedCore,
    spec: ServerContentSpec,
}

/// Begin has been queued and the first complete authoritative baseline is pending.
pub struct ReadyForFirstSnap {
    core: EstablishedCore,
    spec: ServerContentSpec,
    content: VerifiedClientContent,
    history: world::WorldHistory,
    interp: SnapshotInterpolator,
    metrics: ClientNetMetrics,
    options_values: BTreeMap<String, String>,
    server_info: BTreeMap<String, String>,
    prints: VecDeque<(qf_protocol::PrintKind, String)>,
    effects: SessionStepOutput,
    camera: SpectatorMode,
}

/// One sub-tick local camera sample.
#[derive(Clone, Copy, Debug)]
struct PresentationPose {
    eye: [f32; 3],
    angles: [f32; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ShotEchoKind {
    Fired,
    Tracer,
}

#[derive(Clone, Copy, Debug)]
struct ShotEchoCredit {
    weapon: WeaponId,
    kind: ShotEchoKind,
    origin: Vec3,
    server_tick: u32,
    emitted_at: MonoTime,
    speculative: bool,
}

#[derive(Clone, Copy, Debug)]
struct PendingShotPreview {
    weapon: WeaponId,
    input: PlayerInput,
    command_seq: u32,
    teleport_seq: u8,
}

#[derive(Clone, Copy, Debug)]
struct ActionEdgeIntent {
    sequence: u32,
    jump: bool,
    special: bool,
}

/// Fully initialized network session with prediction and presentation history.
pub struct Active {
    core: EstablishedCore,
    spec: ServerContentSpec,
    content: VerifiedClientContent,
    world: AuthoritativeWorldState,
    history: world::WorldHistory,
    interp: SnapshotInterpolator,
    presentation: Option<InterpolatedWorld>,
    prediction: ClientPrediction,
    metrics: ClientNetMetrics,
    options_values: BTreeMap<String, String>,
    server_info: BTreeMap<String, String>,
    prints: VecDeque<(qf_protocol::PrintKind, String)>,
    effects: SessionStepOutput,
    accumulator: Duration,
    next_cmd_seq: u32,
    local_tick: u32,
    recording_discontinuity_pending: bool,
    camera: SpectatorMode,
    initial_visibility_pending: bool,
    presented_visibility: BTreeMap<u16, (bool, u32, bool)>,
    local_presentation_from: Option<PresentationPose>,
    local_presentation_to: Option<PresentationPose>,
    shot_echo_credits: VecDeque<ShotEchoCredit>,
    pending_shot_preview: Option<PendingShotPreview>,
    action_edge_intents: VecDeque<ActionEdgeIntent>,
    input_reset_pending: bool,
}

/// User-visible connection phase and its owned typestate value.
#[allow(clippy::large_enum_variant)]
pub enum ClientPhase {
    /// No active connection.
    Disconnected,
    /// Sending Hello/Connect messages.
    Connecting(ClientConn<Connecting>),
    /// Waiting for the server content contract.
    AwaitingServerData(ClientConn<AwaitingServerData>),
    /// Resolving required server packs.
    DownloadingContent(ClientConn<DownloadingContent>),
    /// Preparing and verifying map content.
    Loading(ClientConn<Loading>),
    /// Waiting for the first complete snapshot baseline.
    ReadyForFirstSnap(ClientConn<ReadyForFirstSnap>),
    /// Running the active network session.
    Active(ClientConn<Active>),
    /// Terminal connection error.
    Failed(ConnectionError),
}

/// Coarse connection status for UI presentation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionUiStatus {
    /// No connection exists.
    Disconnected,
    /// Handshake is in progress.
    Connecting { addr: SocketAddr },
    /// One required pack is downloading.
    Downloading {
        pak_name: String,
        bytes_done: u64,
        bytes_total: u64,
        pak_index: usize,
        pak_count: usize,
    },
    /// A verified local map is being loaded.
    Loading { map_name: String },
    /// Waiting for first state after Begin.
    WaitingForSnapshot { map_name: String },
    /// The session is active.
    Active,
    /// Connection failed.
    Error(String),
}

/// Client connection configuration, copied into the initial handshake state.
#[derive(Clone, Debug)]
pub struct ConnectConfig {
    /// Remote server address.
    pub addr: SocketAddr,
    /// Unique client handshake nonce.
    pub nonce: u64,
    /// Display name.
    pub name: String,
    /// Initial user-information pairs.
    pub user_info: Vec<(String, String)>,
    /// Optional server password.
    pub password: Option<String>,
    /// Optional initial team selection.
    pub initial_team: Option<Team>,
    /// Whether manifest-driven downloads are disabled.
    pub no_downloads: bool,
    /// Directory for verified downloaded packs.
    pub downloads_dir: Option<PathBuf>,
}

/// Owned failure from networking, protocol decoding, content, or prediction.
#[derive(Clone, Debug)]
pub enum ConnectionError {
    /// Required content is missing and cannot be downloaded.
    MissingContent,
    /// The managed local server exited unexpectedly.
    LocalServerCrashed(String),
    /// The server rejected the handshake.
    Rejected {
        /// Machine-readable server reason.
        reason: RejectReason,
        /// Server-provided explanation.
        message: String,
    },
    /// A handshake or endpoint deadline elapsed.
    Timeout,
    /// The established server session sent a token-bound disconnect.
    Disconnected(String),
    /// Protocol parsing or endpoint failure.
    Protocol(qf_protocol::ProtocolError),
    /// Content verification or loading failure.
    Content(ContentError),
    /// Pack download failure.
    Download(DownloadError),
    /// Prediction or replay failure.
    Prediction(PredictionError),
    /// Socket or local runtime I/O failure.
    Io(String),
    /// Caller-supplied monotonic time moved backwards.
    ClockRegression,
    /// The server advanced to a different authenticated spawn generation.
    GenerationChanged {
        /// Generation owned by this active client phase.
        expected: SpawnCount,
        /// Generation announced by the newest authenticated server packet.
        received: SpawnCount,
    },
    /// The configured simulation or snapshot rate is unsupported.
    UnsupportedRate { sim_hz: u16, snapshot_hz: u16 },
    /// The server did not send ServerData or the data is inconsistent.
    InvalidServerData(String),
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContent => f.write_str("required server content is unavailable"),
            Self::LocalServerCrashed(message) => write!(f, "local server crashed: {message}"),
            Self::Rejected { reason, message } => {
                write!(f, "server rejected connection ({reason:?}): {message}")
            }
            Self::Timeout => f.write_str("network session timed out"),
            Self::Disconnected(message) => write!(f, "server disconnected: {message}"),
            Self::Protocol(error) => write!(f, "protocol error: {error}"),
            Self::Content(error) => write!(f, "content error: {error}"),
            Self::Download(error) => write!(f, "download error: {error}"),
            Self::Prediction(error) => write!(f, "prediction error: {error}"),
            Self::Io(message) => write!(f, "network I/O error: {message}"),
            Self::ClockRegression => f.write_str("caller supplied a regressing monotonic time"),
            Self::GenerationChanged { expected, received } => write!(
                f,
                "server spawn generation changed ({expected:?} -> {received:?})"
            ),
            Self::UnsupportedRate {
                sim_hz,
                snapshot_hz,
            } => write!(
                f,
                "unsupported network rates: simulation {sim_hz} Hz, snapshots {snapshot_hz} Hz"
            ),
            Self::InvalidServerData(message) => write!(f, "invalid server data: {message}"),
        }
    }
}

impl Error for ConnectionError {}

impl From<qf_protocol::ProtocolError> for ConnectionError {
    fn from(error: qf_protocol::ProtocolError) -> Self {
        Self::Protocol(error)
    }
}
impl From<ContentError> for ConnectionError {
    fn from(error: ContentError) -> Self {
        Self::Content(error)
    }
}
impl From<DownloadError> for ConnectionError {
    fn from(error: DownloadError) -> Self {
        Self::Download(error)
    }
}
impl From<PredictionError> for ConnectionError {
    fn from(error: PredictionError) -> Self {
        Self::Prediction(error)
    }
}
impl ClientConn<Connecting> {
    /// Validates a negotiated Welcome and creates the token-bound session endpoint.
    pub fn on_welcome(
        mut self,
        welcome: HandshakeMsg,
        now: MonoTime,
    ) -> Result<ClientConn<AwaitingServerData>, ConnectionError> {
        if now.0 < self.state.last_now.0 {
            return Err(ConnectionError::ClockRegression);
        }
        let (client_id, slot, token, sim_hz, snapshot_hz) = match welcome {
            HandshakeMsg::Welcome {
                client_id,
                slot,
                session_token,
                sim_hz,
                snapshot_hz,
            } => (client_id, slot, session_token, sim_hz, snapshot_hz),
            _ => {
                return Err(ConnectionError::InvalidServerData(
                    "expected Welcome".into(),
                ));
            }
        };
        if sim_hz != 125 || snapshot_hz == 0 || snapshot_hz > sim_hz {
            return Err(ConnectionError::UnsupportedRate {
                sim_hz,
                snapshot_hz,
            });
        }
        self.state.handshake.handle(
            now,
            &HandshakeMsg::Welcome {
                client_id,
                slot,
                session_token: token,
                sim_hz,
                snapshot_hz,
            },
        )?;
        self.state.last_now = now;
        let endpoint = SessionEndpoint::<C2SReliable, S2CReliable>::new(token, now);
        Ok(ClientConn {
            state: AwaitingServerData {
                core: EstablishedCore {
                    endpoint,
                    client_id,
                    token,
                    slot,
                    sim_hz,
                    snapshot_hz,
                    config: self.state.config,
                    last_now: now,
                    last_receive: now,
                    timed_out: false,
                    disconnected: None,
                    tick: 0,
                    reliable: VecDeque::new(),
                    snapshots: VecDeque::new(),
                    snapshot_assembler: ReliableSnapshotAssembler::new(),
                    pending_snapshot_ack: None,
                    outbound: VecDeque::with_capacity(MAX_PENDING_USERCMD_BATCHES),
                    queued_cmd_seq: None,
                    recent_usercmds: VecDeque::with_capacity(4),
                    redundant_tail: 0,
                    pending_usercmd_handoff: false,
                    pending_usercmd_count: 0,
                    last_handed_off_cmd_seq: None,
                    full_snapshot_retry_pending: false,
                    #[cfg(test)]
                    force_usercmd_buffer_full: false,
                    full_snapshot_requested: false,
                },
            },
        })
    }
}

impl ClientConn<Loading> {
    /// Queues Begin only when the verification witness matches this exact session contract.
    ///
    /// ```compile_fail
    /// use qf_client::session::net::{ClientConn, Loading};
    /// fn cannot_read_active_api(loading: &ClientConn<Loading>) {
    ///     let _ = loading.snapshot();
    /// }
    /// ```
    pub fn send_begin(
        mut self,
        content: VerifiedClientContent,
    ) -> Result<ClientConn<ReadyForFirstSnap>, ConnectionError> {
        if content.client_id != self.state.core.client_id
            || content.token != self.state.core.token
            || content.spec != self.state.spec
            || content.spec.spawn_count != self.state.spec.spawn_count
        {
            return Err(ConnectionError::Content(ContentError::StaleWitness));
        }
        self.state
            .core
            .endpoint
            .queue_reliable(&C2SReliable::Begin {
                spawn_count: content.spec.spawn_count,
            })?;
        let options_values = BTreeMap::new();
        let server_info = self.state.spec.server_info.iter().cloned().collect();
        let history = world::WorldHistory::new(self.state.spec.spawn_count);
        let interp = SnapshotInterpolator::new(self.state.core.snapshot_hz);
        Ok(ClientConn {
            state: ReadyForFirstSnap {
                core: self.state.core,
                spec: self.state.spec,
                content,
                history,
                interp,
                metrics: ClientNetMetrics::default(),
                options_values,
                server_info,
                prints: VecDeque::new(),
                effects: SessionStepOutput::default(),
                camera: SpectatorMode::FreeFly,
            },
        })
    }
}

impl ClientPhase {
    /// Starts a Sans-I/O client handshake using an explicit monotonic timestamp.
    pub fn connect(config: ConnectConfig, now: MonoTime) -> Result<Self, ConnectionError> {
        if config.nonce == 0 {
            return Err(ConnectionError::InvalidServerData(
                "client nonce must be nonzero".into(),
            ));
        }
        let hello = HandshakeMsg::Hello {
            client_nonce: config.nonce,
            version: qf_protocol::PROTOCOL_VERSION,
            name: config.name.clone(),
        };
        let mut user_info = config.user_info.clone();
        user_info.retain(|(key, _)| key != "name");
        user_info.push(("name".into(), config.name.clone()));
        let connect = HandshakeMsg::Connect {
            client_nonce: config.nonce,
            server_challenge: 1,
            user_info,
            password: config.password.clone(),
            initial_team: config.initial_team,
        };
        let handshake = qf_protocol::ClientHandshake::new(now, hello, connect)?;
        Ok(Self::Connecting(ClientConn {
            state: Connecting {
                handshake,
                config,
                last_now: now,
                started: now,
            },
        }))
    }

    /// Returns a coarse UI status without exposing typestate internals.
    pub fn status(&self) -> ConnectionUiStatus {
        match self {
            Self::Disconnected => ConnectionUiStatus::Disconnected,
            Self::Connecting(conn) => ConnectionUiStatus::Connecting {
                addr: conn.state.config.addr,
            },
            Self::AwaitingServerData(conn) => ConnectionUiStatus::Connecting {
                addr: conn.state.core.config.addr,
            },
            Self::DownloadingContent(conn) => {
                let state = &conn.state;
                if let Some((name, progress, index, count)) = &state.progress {
                    ConnectionUiStatus::Downloading {
                        pak_name: name.clone(),
                        bytes_done: progress.bytes_done,
                        bytes_total: progress.bytes_total,
                        pak_index: *index,
                        pak_count: *count,
                    }
                } else if let Some(pak) = state.missing.front() {
                    ConnectionUiStatus::Downloading {
                        pak_name: pak.pak_name.clone(),
                        bytes_done: 0,
                        bytes_total: pak.size_bytes,
                        pak_index: 0,
                        pak_count: state.missing.len(),
                    }
                } else {
                    ConnectionUiStatus::Downloading {
                        pak_name: String::new(),
                        bytes_done: 0,
                        bytes_total: 0,
                        pak_index: 0,
                        pak_count: 0,
                    }
                }
            }
            Self::Loading(conn) => ConnectionUiStatus::Loading {
                map_name: conn.state.spec.map_name.clone(),
            },
            Self::ReadyForFirstSnap(conn) => ConnectionUiStatus::WaitingForSnapshot {
                map_name: conn.state.spec.map_name.clone(),
            },
            Self::Active(_) => ConnectionUiStatus::Active,
            Self::Failed(error) => ConnectionUiStatus::Error(error.to_string()),
        }
    }

    /// Supplies a raw datagram to the phase machine; malformed or oversized packets are ignored.
    pub fn handle_datagram(&mut self, now: MonoTime, bytes: &[u8]) -> Result<(), ConnectionError> {
        let last_now = match self {
            Self::Connecting(conn) => Some(conn.state.last_now),
            Self::AwaitingServerData(conn) => Some(conn.state.core.last_now),
            Self::DownloadingContent(conn) => Some(conn.state.core.last_now),
            Self::Loading(conn) => Some(conn.state.core.last_now),
            Self::ReadyForFirstSnap(conn) => Some(conn.state.core.last_now),
            Self::Active(conn) => Some(conn.state.core.last_now),
            _ => None,
        };
        if last_now.is_some_and(|last| now.0 < last.0) {
            *self = Self::Failed(ConnectionError::ClockRegression);
            return Err(ConnectionError::ClockRegression);
        }
        if bytes.len() > MAX_DATAGRAM {
            match self {
                Self::Connecting(conn) => conn.state.last_now = now,
                Self::AwaitingServerData(conn) => conn.state.core.last_now = now,
                Self::DownloadingContent(conn) => conn.state.core.last_now = now,
                Self::Loading(conn) => conn.state.core.last_now = now,
                Self::ReadyForFirstSnap(conn) => conn.state.core.last_now = now,
                Self::Active(conn) => conn.state.core.last_now = now,
                _ => {}
            }
            return Ok(());
        }
        let phase = std::mem::replace(self, Self::Disconnected);
        *self = match phase {
            Self::Connecting(mut conn) => {
                if now.0 < conn.state.last_now.0 {
                    *self = Self::Failed(ConnectionError::ClockRegression);
                    return Err(ConnectionError::ClockRegression);
                }
                match qf_protocol::decode_handshake_datagram(bytes, None) {
                    Ok((_, message)) => match message {
                        welcome @ HandshakeMsg::Welcome { .. } => {
                            match conn.on_welcome(welcome, now) {
                                Ok(next) => Self::AwaitingServerData(next),
                                Err(error) => Self::Failed(error),
                            }
                        }
                        rejected @ HandshakeMsg::ConnectRejected { .. } => {
                            match conn.state.handshake.handle(now, &rejected) {
                                Ok(()) => {
                                    let (reason, message) = conn
                                        .state
                                        .handshake
                                        .rejection()
                                        .expect("rejected status carries details");
                                    Self::Failed(ConnectionError::Rejected {
                                        reason,
                                        message: message.to_owned(),
                                    })
                                }
                                Err(_) => Self::Connecting(conn),
                            }
                        }
                        other => {
                            let _ = conn.state.handshake.handle(now, &other);
                            conn.state.last_now = now;
                            Self::Connecting(conn)
                        }
                    },
                    Err(_) => Self::Connecting(conn),
                }
            }
            Self::AwaitingServerData(mut conn) => {
                if let Err(error) = conn.state.core.receive_datagram(now, bytes) {
                    let returned = error.clone();
                    *self = Self::Failed(error);
                    return Err(returned);
                }
                Self::AwaitingServerData(conn)
            }
            Self::DownloadingContent(mut conn) => {
                if let Err(error) = conn.state.core.receive_datagram(now, bytes) {
                    let returned = error.clone();
                    *self = Self::Failed(error);
                    return Err(returned);
                }
                Self::DownloadingContent(conn)
            }
            Self::Loading(mut conn) => {
                if let Err(error) = conn.state.core.receive_datagram(now, bytes) {
                    let returned = error.clone();
                    *self = Self::Failed(error);
                    return Err(returned);
                }
                Self::Loading(conn)
            }
            Self::ReadyForFirstSnap(mut conn) => {
                if let Err(error) = conn.state.core.receive_datagram(now, bytes) {
                    let returned = error.clone();
                    *self = Self::Failed(error);
                    return Err(returned);
                }
                Self::ReadyForFirstSnap(conn)
            }
            Self::Active(mut conn) => {
                if let Err(error) = conn.state.core.receive_datagram(now, bytes) {
                    let returned = error.clone();
                    *self = Self::Failed(error);
                    return Err(returned);
                }
                if let Some(error) = active_generation_error(&conn.state) {
                    let returned = error.clone();
                    *self = Self::Failed(error);
                    return Err(returned);
                }
                Self::Active(conn)
            }
            other => other,
        };
        Ok(())
    }

    /// Performs bounded local phase work, never starting a worker or blocking on HTTP.
    pub fn advance(
        &mut self,
        now: MonoTime,
        resources: &mut ClientResources,
    ) -> Result<(), ConnectionError> {
        let phase = std::mem::replace(self, Self::Disconnected);
        let result = match phase {
            Self::Disconnected => Ok(Self::Disconnected),
            Self::Failed(error) => Ok(Self::Failed(error)),
            Self::Connecting(mut conn) => {
                if now.0 < conn.state.last_now.0 {
                    Err(ConnectionError::ClockRegression)
                } else {
                    conn.state.last_now = now;
                    if now.saturating_sub(conn.state.started) >= Duration::from_secs(5) {
                        Err(ConnectionError::Timeout)
                    } else {
                        Ok(Self::Connecting(conn))
                    }
                }
            }
            Self::AwaitingServerData(conn) => advance_awaiting(conn, now, resources),
            Self::DownloadingContent(conn) => advance_download(conn, now, resources),
            Self::Loading(conn) => advance_loading(conn, now, resources),
            Self::ReadyForFirstSnap(conn) => advance_first_snapshot(conn, now),
            Self::Active(conn) => advance_active(conn, now),
        };
        match result {
            Ok(next) => {
                *self = next;
                Ok(())
            }
            Err(error) => {
                let returned = error.clone();
                *self = Self::Failed(error);
                Err(returned)
            }
        }
    }
    /// Produces one handshake or established-session datagram into caller storage.
    /// Call `confirm_transmit` after the socket handoff to commit any user-command batch.
    pub fn poll_transmit(
        &mut self,
        now: MonoTime,
        scratch: &mut [u8; MAX_DATAGRAM],
    ) -> Result<Option<usize>, ConnectionError> {
        if matches!(self, Self::ReadyForFirstSnap(_) | Self::Active(_)) {
            let phase = std::mem::replace(self, Self::Disconnected);
            let updated = match phase {
                Self::ReadyForFirstSnap(conn) => advance_first_snapshot(conn, now),
                Self::Active(conn) => advance_active(conn, now),
                other => Ok(other),
            };
            match updated {
                Ok(next) => *self = next,
                Err(error) => {
                    let returned = error.clone();
                    *self = Self::Failed(error);
                    return Err(returned);
                }
            }
        }
        match self {
            Self::Connecting(conn) => {
                if now.0 < conn.state.last_now.0 {
                    return Err(ConnectionError::ClockRegression);
                }
                let message = conn.state.handshake.poll_transmit(now)?;
                conn.state.last_now = now;
                let Some(message) = message else {
                    return Ok(None);
                };
                let header = PacketHeader {
                    kind: PacketKind::Handshake,
                    payload_len: 0,
                    sequence: 0,
                    ack: 0,
                    ack_bits: 0,
                    session_token: 0,
                    tick: 0,
                };
                qf_protocol::encode_handshake_datagram(header, &message, scratch)
                    .map(Some)
                    .map_err(Into::into)
            }
            Self::AwaitingServerData(conn) => conn.state.core.poll_transmit(now, scratch),
            Self::DownloadingContent(conn) => conn.state.core.poll_transmit(now, scratch),
            Self::Loading(conn) => conn.state.core.poll_transmit(now, scratch),
            Self::ReadyForFirstSnap(conn) => conn.state.core.poll_transmit(now, scratch),
            Self::Active(conn) => conn.state.core.poll_transmit(now, scratch),
            Self::Disconnected | Self::Failed(_) => Ok(None),
        }
    }
    /// Confirms whether the most recently polled datagram was handed to the socket.
    /// A failed handoff preserves its user-command batch for retry.
    pub fn confirm_transmit(&mut self, socket_handoff: bool) {
        match self {
            Self::AwaitingServerData(conn) => conn.state.core.confirm_transmit(socket_handoff),
            Self::DownloadingContent(conn) => conn.state.core.confirm_transmit(socket_handoff),
            Self::Loading(conn) => conn.state.core.confirm_transmit(socket_handoff),
            Self::ReadyForFirstSnap(conn) => conn.state.core.confirm_transmit(socket_handoff),
            Self::Active(conn) => conn.state.core.confirm_transmit(socket_handoff),
            Self::Disconnected | Self::Connecting(_) | Self::Failed(_) => {}
        }
    }

    /// Returns the next explicit-time wakeup, if any.
    pub fn poll_timeout(&self) -> Option<MonoTime> {
        match self {
            Self::Connecting(conn) => conn.state.handshake.poll_timeout(),
            Self::AwaitingServerData(conn) => conn.state.core.poll_timeout(),
            Self::DownloadingContent(conn) => conn.state.core.poll_timeout(),
            Self::Loading(conn) => conn.state.core.poll_timeout(),
            Self::ReadyForFirstSnap(conn) => conn.state.core.poll_timeout(),
            Self::Active(conn) => conn.state.core.poll_timeout(),
            Self::Disconnected | Self::Failed(_) => None,
        }
    }

    /// Borrows the active typestate value, if the full baseline has been received.
    pub fn active(&self) -> Option<&ClientConn<Active>> {
        if let Self::Active(active) = self {
            Some(active)
        } else {
            None
        }
    }

    /// Mutably borrows the active typestate value, if the full baseline has been received.
    pub fn active_mut(&mut self) -> Option<&mut ClientConn<Active>> {
        if let Self::Active(active) = self {
            Some(active)
        } else {
            None
        }
    }

    fn peer_addr(&self) -> Option<SocketAddr> {
        match self {
            Self::Connecting(conn) => Some(conn.state.config.addr),
            Self::AwaitingServerData(conn) => Some(conn.state.core.config.addr),
            Self::DownloadingContent(conn) => Some(conn.state.core.config.addr),
            Self::Loading(conn) => Some(conn.state.core.config.addr),
            Self::ReadyForFirstSnap(conn) => Some(conn.state.core.config.addr),
            Self::Active(conn) => Some(conn.state.core.config.addr),
            _ => None,
        }
    }

    fn disconnect_handshake(&self) -> Option<HandshakeMsg> {
        let (client_id, token) = match self {
            Self::AwaitingServerData(conn) => (conn.state.core.client_id, conn.state.core.token),
            Self::DownloadingContent(conn) => (conn.state.core.client_id, conn.state.core.token),
            Self::Loading(conn) => (conn.state.core.client_id, conn.state.core.token),
            Self::ReadyForFirstSnap(conn) => (conn.state.core.client_id, conn.state.core.token),
            Self::Active(conn) => (conn.state.core.client_id, conn.state.core.token),
            _ => return None,
        };
        Some(HandshakeMsg::Disconnect {
            client_id,
            session_token: token,
        })
    }
}

fn merge_usercmds(
    older: qf_protocol::UserCmd,
    newer: qf_protocol::UserCmd,
) -> qf_protocol::UserCmd {
    let mut merged = newer;
    merged.weapon.select = merged.weapon.select.or(older.weapon.select);
    merged.weapon.cycle = older
        .weapon
        .cycle
        .saturating_add(merged.weapon.cycle)
        .clamp(-10, 10);
    merged.weapon.fire |= older.weapon.fire;
    merged.walk.special |= older.walk.special;
    if older.walk.up > 0.0 && merged.walk.up <= 0.0 {
        merged.walk.up = older.walk.up;
    }
    merged
}

fn active_generation_error(active: &Active) -> Option<ConnectionError> {
    let expected = active.spec.spawn_count;
    let received = active
        .core
        .reliable
        .iter()
        .find_map(|message| match message {
            S2CReliable::ServerData { spawn_count, .. } if *spawn_count != expected => {
                Some(*spawn_count)
            }
            _ => None,
        })
        .or_else(|| {
            active.core.snapshots.iter().find_map(|received| {
                (received.packet.spawn_count != expected).then_some(received.packet.spawn_count)
            })
        })?;
    Some(ConnectionError::GenerationChanged { expected, received })
}
impl EstablishedCore {
    fn receive_datagram(&mut self, now: MonoTime, bytes: &[u8]) -> Result<(), ConnectionError> {
        if now.0 < self.last_now.0 {
            return Err(ConnectionError::ClockRegression);
        }
        self.last_now = now;
        if bytes.len() > MAX_DATAGRAM {
            return Ok(());
        }
        if let Ok((
            _,
            HandshakeMsg::Disconnected {
                client_id,
                reason,
                message,
            },
        )) = qf_protocol::decode_handshake_datagram(bytes, Some(self.token.get()))
        {
            if client_id == self.client_id {
                self.disconnected = Some(format!("{reason:?}: {message}"));
                self.last_receive = now;
            }
            return Ok(());
        }
        let events = match self.endpoint.handle_datagram(now, bytes) {
            Ok(events) => events,
            Err(_) => return Ok(()),
        };
        if events.timed_out {
            self.timed_out = true;
            return Ok(());
        }
        self.last_receive = now;
        if self.reliable.len().saturating_add(events.reliable.len()) > MAX_RELIABLE_EVENTS_QUEUED {
            return Err(ConnectionError::InvalidServerData(
                "reliable receive queue exceeded its bound".into(),
            ));
        }
        for message in events.reliable {
            match message {
                S2CReliable::SnapshotPart(part) => {
                    if let Some((id, snapshot)) = self.snapshot_assembler.push(part)? {
                        self.queue_snapshot(snapshot, Some(id))?;
                    }
                }
                message => self.reliable.push_back(message),
            }
        }
        if let Some(body) = events.unreliable {
            match body {
                UnreliableBody::Snapshot(snapshot) => {
                    self.queue_snapshot(snapshot, None)?;
                }
                UnreliableBody::SnapshotFragment(_) | UnreliableBody::UserCmdBatch(_) => {}
            }
        }
        Ok(())
    }

    fn queue_snapshot(
        &mut self,
        packet: SnapshotPacket,
        transfer_id: Option<u32>,
    ) -> Result<(), ConnectionError> {
        if self.snapshots.len() >= 512 {
            return Err(ConnectionError::InvalidServerData(
                "snapshot receive queue exceeded its bound".into(),
            ));
        }
        self.snapshots.push_back(ReceivedSnapshot {
            packet,
            transfer_id,
        });
        Ok(())
    }

    fn acknowledge_transfer(
        &mut self,
        transfer_id: u32,
        packet: &SnapshotPacket,
    ) -> Result<(), ConnectionError> {
        if self.pending_snapshot_ack.is_some() {
            return Err(ConnectionError::InvalidServerData(
                "multiple snapshot acknowledgments are pending".into(),
            ));
        }
        self.pending_snapshot_ack = Some((transfer_id, packet.spawn_count, packet.server_tick));
        self.retry_snapshot_ack()
    }

    fn retry_snapshot_ack(&mut self) -> Result<(), ConnectionError> {
        let Some((transfer_id, spawn_count, server_tick)) = self.pending_snapshot_ack else {
            return Ok(());
        };
        match self.endpoint.queue_reliable(&C2SReliable::SnapshotApplied {
            transfer_id,
            spawn_count,
            server_tick,
        }) {
            Ok(()) => self.pending_snapshot_ack = None,
            Err(qf_protocol::ProtocolError::BufferFull) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn poll_transmit(
        &mut self,
        now: MonoTime,
        scratch: &mut [u8; MAX_DATAGRAM],
    ) -> Result<Option<usize>, ConnectionError> {
        if now.0 < self.last_now.0 {
            return Err(ConnectionError::ClockRegression);
        }
        debug_assert_eq!(self.sim_hz, 125);
        self.last_now = now;
        self.retry_snapshot_ack()?;
        self.pending_usercmd_handoff = false;
        self.pending_usercmd_count = 0;
        if let Some(body) = self.next_usercmd_body() {
            #[cfg(test)]
            let attempted = if self.force_usercmd_buffer_full {
                self.force_usercmd_buffer_full = false;
                Err(qf_protocol::ProtocolError::BufferFull)
            } else {
                self.endpoint
                    .poll_transmit(now, self.tick, Some(&body), scratch)
            };
            #[cfg(not(test))]
            let attempted = self
                .endpoint
                .poll_transmit(now, self.tick, Some(&body), scratch);

            match attempted {
                Ok(Some(length)) => {
                    self.pending_usercmd_handoff = true;
                    self.pending_usercmd_count = self.outbound.len().min(4);
                    return Ok(Some(length));
                }
                Ok(None) => return Ok(None),
                Err(qf_protocol::ProtocolError::BufferFull) => {
                    return self
                        .endpoint
                        .poll_transmit(now, self.tick, None, scratch)
                        .map_err(Into::into);
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.endpoint
            .poll_transmit(now, self.tick, None, scratch)
            .map_err(Into::into)
    }

    fn enqueue_prediction_commands(
        &mut self,
        prediction: &ClientPrediction,
    ) -> Result<Option<u32>, ConnectionError> {
        let mut replay_gap = None;
        for batch in prediction.usercmd_batches_after(self.queued_cmd_seq) {
            if batch.cmds.len() != 1 {
                return Err(PredictionError::InvalidSequence.into());
            }
            while self.outbound.len() >= MAX_PENDING_USERCMD_BATCHES {
                let Some(older) = self
                    .outbound
                    .pop_front()
                    .and_then(|batch| batch.cmds.into_iter().next())
                else {
                    break;
                };
                let Some(newer) = self
                    .outbound
                    .pop_front()
                    .and_then(|batch| batch.cmds.into_iter().next())
                else {
                    self.outbound
                        .push_front(qf_protocol::UserCmdBatch { cmds: vec![older] });
                    break;
                };
                replay_gap = Some(replay_gap.map_or(older.cmd_seq, |previous| {
                    if sequence_is_newer(older.cmd_seq, previous) {
                        older.cmd_seq
                    } else {
                        previous
                    }
                }));
                self.outbound.push_front(qf_protocol::UserCmdBatch {
                    cmds: vec![merge_usercmds(older, newer)],
                });
            }
            self.queued_cmd_seq = batch.cmds.last().map(|cmd| cmd.cmd_seq);
            self.outbound.push_back(batch);
        }
        Ok(replay_gap)
    }

    fn next_usercmd_body(&self) -> Option<UnreliableBody> {
        let mut cmds = Vec::new();
        if !self.outbound.is_empty() {
            let fresh_count = self.outbound.len().min(4);
            let redundant_count = (4 - fresh_count).min(3).min(self.recent_usercmds.len());
            let redundant_start = self.recent_usercmds.len() - redundant_count;
            cmds.extend(self.recent_usercmds.iter().skip(redundant_start).cloned());
            for batch in self.outbound.iter().take(fresh_count) {
                cmds.extend(batch.cmds.iter().cloned());
            }
        } else if self.redundant_tail > 0 {
            let emitted_tail = 4 - usize::from(self.redundant_tail);
            let skip = emitted_tail.min(self.recent_usercmds.len().saturating_sub(1));
            cmds.extend(self.recent_usercmds.iter().skip(skip).cloned());
        } else {
            return None;
        }
        if cmds.is_empty() {
            return None;
        }
        debug_assert!(cmds.len() <= 4);
        Some(UnreliableBody::UserCmdBatch(qf_protocol::UserCmdBatch {
            cmds,
        }))
    }

    fn confirm_transmit(&mut self, socket_handoff: bool) {
        let included_usercmd = std::mem::take(&mut self.pending_usercmd_handoff);
        let fresh_count = std::mem::take(&mut self.pending_usercmd_count);
        if !included_usercmd || !socket_handoff {
            return;
        }
        if fresh_count > 0 {
            let mut last_handed_off = None;
            for _ in 0..fresh_count {
                let Some(batch) = self.outbound.pop_front() else {
                    break;
                };
                for cmd in batch.cmds {
                    last_handed_off = Some(cmd.cmd_seq);
                    self.recent_usercmds.push_back(cmd);
                    if self.recent_usercmds.len() > 4 {
                        self.recent_usercmds.pop_front();
                    }
                }
            }
            if let Some(sequence) = last_handed_off {
                self.last_handed_off_cmd_seq = Some(sequence);
            }
            if self.outbound.is_empty() {
                self.redundant_tail = 3;
            }
        } else {
            self.redundant_tail = self.redundant_tail.saturating_sub(1);
        }
    }

    fn poll_timeout(&self) -> Option<MonoTime> {
        if !self.outbound.is_empty()
            || self.redundant_tail > 0
            || !self.snapshots.is_empty()
            || !self.reliable.is_empty()
        {
            return Some(self.last_now);
        }
        let idle = self.last_receive.checked_add(Duration::from_secs(10));
        match (self.endpoint.poll_timeout(), idle) {
            (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
            (Some(a), None) => Some(a),
            (None, b) => b,
        }
    }
}
fn server_content_spec(
    message: S2CReliable,
    welcome_slot: SlotId,
) -> Result<ServerContentSpec, ConnectionError> {
    let S2CReliable::ServerData {
        spawn_count,
        gametype,
        flags,
        map_name,
        map_entry,
        map_sha256,
        content_manifest,
        content_http_url,
        server_info,
        max_clients,
        local_slot,
        options_schema,
    } = message
    else {
        return Err(ConnectionError::InvalidServerData(
            "expected ServerData".into(),
        ));
    };
    if local_slot.as_u8() != welcome_slot.as_u8() {
        return Err(ConnectionError::InvalidServerData(
            "ServerData local slot differs from Welcome".into(),
        ));
    }
    let spec = ServerContentSpec {
        spawn_count,
        gametype,
        flags,
        map_name,
        map_entry: normalize_map_entry(&map_entry),
        map_sha256,
        content_manifest,
        content_http_url,
        server_info,
        max_clients,
        local_slot,
        options_schema,
    };
    validate_content_spec(&spec)?;
    Ok(spec)
}

fn missing_required_paks(
    spec: &ServerContentSpec,
    resources: &ClientResources,
) -> Result<VecDeque<qf_protocol::PakDescriptor>, ConnectionError> {
    let assets = resources.assets.as_ref().ok_or_else(|| {
        ConnectionError::Content(ContentError::InvalidSpec(
            "asset manager already consumed".into(),
        ))
    })?;
    let mut missing = VecDeque::new();
    for descriptor in &spec.content_manifest {
        let mounted = assets.vfs().pak_by_sha256(&descriptor.sha256);
        if let Some(pak) = mounted {
            if pak.size_bytes != descriptor.size_bytes {
                return Err(ConnectionError::Content(ContentError::WrongPack(
                    descriptor.pak_name.clone(),
                )));
            }
        } else if spec.flags.pure || descriptor.required {
            missing.push_back(descriptor.clone());
        }
    }
    Ok(missing)
}

fn advance_awaiting(
    mut conn: ClientConn<AwaitingServerData>,
    now: MonoTime,
    resources: &mut ClientResources,
) -> Result<ClientPhase, ConnectionError> {
    if now.0 < conn.state.core.last_now.0 {
        return Err(ConnectionError::ClockRegression);
    }
    conn.state.core.last_now = now;
    if let Some(message) = conn.state.core.disconnected.clone() {
        return Err(ConnectionError::Disconnected(message));
    }
    if conn.state.core.timed_out
        || now.saturating_sub(conn.state.core.last_receive) >= Duration::from_secs(10)
    {
        return Err(ConnectionError::Timeout);
    }
    let mut server_data = None;
    let mut retained = VecDeque::new();
    while let Some(message) = conn.state.core.reliable.pop_front() {
        if matches!(message, S2CReliable::ServerData { .. }) {
            if server_data.is_some() {
                return Err(ConnectionError::InvalidServerData(
                    "duplicate ServerData".into(),
                ));
            }
            server_data = Some(message);
        } else {
            retained.push_back(message);
        }
    }
    conn.state.core.reliable = retained;
    let Some(message) = server_data else {
        return Ok(ClientPhase::AwaitingServerData(conn));
    };
    let spec = server_content_spec(message, conn.state.core.slot)?;
    let missing = missing_required_paks(&spec, resources)?;
    if missing.is_empty() {
        Ok(ClientPhase::Loading(ClientConn {
            state: Loading {
                core: conn.state.core,
                spec,
            },
        }))
    } else {
        if conn.state.core.config.no_downloads || spec.content_http_url.is_none() {
            return Err(ConnectionError::MissingContent);
        }
        let base_url = spec.content_http_url.as_deref().unwrap_or_default();
        if !base_url.starts_with("http://")
            || base_url.bytes().any(|b| b.is_ascii_control() || b == b' ')
        {
            return Err(ConnectionError::Content(ContentError::InvalidSpec(
                "invalid content HTTP URL".into(),
            )));
        }
        Ok(ClientPhase::DownloadingContent(ClientConn {
            state: DownloadingContent {
                core: conn.state.core,
                spec,
                missing,
                waiting_request: None,
                progress: None,
            },
        }))
    }
}

fn advance_download(
    conn: ClientConn<DownloadingContent>,
    now: MonoTime,
    resources: &mut ClientResources,
) -> Result<ClientPhase, ConnectionError> {
    let mut state = conn.state;
    if now.0 < state.core.last_now.0 {
        return Err(ConnectionError::ClockRegression);
    }
    state.core.last_now = now;
    if let Some(message) = state.core.disconnected.clone() {
        return Err(ConnectionError::Disconnected(message));
    }
    if state.core.timed_out
        || now.saturating_sub(state.core.last_receive) >= Duration::from_secs(10)
    {
        return Err(ConnectionError::Timeout);
    }
    if let Some(id) = state.waiting_request {
        if let Some((progress_id, progress)) = resources.progress
            && progress_id == id
            && let Some(pak) = state.missing.front()
        {
            state.progress = Some((pak.pak_name.clone(), progress, 1, state.missing.len()));
        }
        if let Some(result) = resources.take_completion(id) {
            let path = result?;
            let descriptor = state.missing.front().ok_or_else(|| {
                ConnectionError::InvalidServerData(
                    "download completed without a requested pack".into(),
                )
            })?;
            let assets = resources.assets.as_mut().ok_or_else(|| {
                ConnectionError::Content(ContentError::InvalidSpec(
                    "asset manager already consumed".into(),
                ))
            })?;
            assets.mount_pk3(&path).map_err(|_| {
                ConnectionError::Content(ContentError::WrongPack(descriptor.pak_name.clone()))
            })?;
            let mounted = assets
                .vfs()
                .pak_by_sha256(&descriptor.sha256)
                .ok_or_else(|| {
                    ConnectionError::Content(ContentError::WrongPack(descriptor.pak_name.clone()))
                })?;
            if mounted.size_bytes != descriptor.size_bytes {
                return Err(ConnectionError::Content(ContentError::WrongPack(
                    descriptor.pak_name.clone(),
                )));
            }
            state.missing.pop_front();
            state.waiting_request = None;
            state.progress = None;
        }
    }
    if state.missing.is_empty() {
        let DownloadingContent { core, spec, .. } = state;
        return Ok(ClientPhase::Loading(ClientConn {
            state: Loading { core, spec },
        }));
    }
    if state.waiting_request.is_none() {
        let descriptor = state
            .missing
            .front()
            .expect("missing queue checked")
            .clone();
        let url = state
            .spec
            .content_http_url
            .clone()
            .ok_or(ConnectionError::MissingContent)?;
        let directory = state
            .core
            .config
            .downloads_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("downloads"));
        let id = resources.issue_download(
            url,
            descriptor,
            state.core.client_id,
            state.core.token,
            directory,
        )?;
        state.waiting_request = Some(id);
    }
    Ok(ClientPhase::DownloadingContent(ClientConn { state }))
}
fn advance_loading(
    mut conn: ClientConn<Loading>,
    now: MonoTime,
    resources: &mut ClientResources,
) -> Result<ClientPhase, ConnectionError> {
    if now.0 < conn.state.core.last_now.0 {
        return Err(ConnectionError::ClockRegression);
    }
    conn.state.core.last_now = now;
    if let Some(message) = conn.state.core.disconnected.clone() {
        return Err(ConnectionError::Disconnected(message));
    }
    if conn.state.core.timed_out
        || now.saturating_sub(conn.state.core.last_receive) >= Duration::from_secs(10)
    {
        return Err(ConnectionError::Timeout);
    }
    let assets = resources.assets.take().ok_or_else(|| {
        ConnectionError::Content(ContentError::InvalidSpec(
            "asset manager already consumed".into(),
        ))
    })?;
    let preloaded = resources.preloaded.take();
    let verified = verify_server_content(
        &conn.state.spec,
        conn.state.core.client_id,
        conn.state.core.token,
        assets,
        preloaded,
    )
    .map_err(ConnectionError::Content)?;
    conn.send_begin(verified)
        .map(ClientPhase::ReadyForFirstSnap)
}

fn role_from_world(world: &AuthoritativeWorldState, camera: SpectatorMode) -> RoleState {
    if world.local_player.team == Team::Spectator {
        RoleState::Spectating(camera)
    } else {
        RoleState::Playing {
            alive: world.local_player.alive,
            can_shoot: world.local_player.can_shoot,
        }
    }
}

fn advance_first_snapshot(
    conn: ClientConn<ReadyForFirstSnap>,
    now: MonoTime,
) -> Result<ClientPhase, ConnectionError> {
    let mut state = conn.state;
    if now.0 < state.core.last_now.0 {
        return Err(ConnectionError::ClockRegression);
    }
    state.core.last_now = now;
    if let Some(message) = state.core.disconnected.clone() {
        return Err(ConnectionError::Disconnected(message));
    }
    if state.core.timed_out
        || now.saturating_sub(state.core.last_receive) >= Duration::from_secs(10)
    {
        return Err(ConnectionError::Timeout);
    }
    while let Some(ReceivedSnapshot {
        packet,
        transfer_id,
    }) = state.core.snapshots.pop_front()
    {
        match state.history.apply(&packet) {
            world::ApplySnapshot::Stale => {
                if transfer_id.is_some() {
                    state.core.full_snapshot_retry_pending = true;
                    retry_full_snapshot_request(&mut state.core)?;
                }
            }
            world::ApplySnapshot::NeedFullSnapshot => {
                if !state.core.full_snapshot_requested && !state.core.full_snapshot_retry_pending {
                    state.core.full_snapshot_retry_pending = true;
                    state.metrics.baseline_fallback_count =
                        state.metrics.baseline_fallback_count.saturating_add(1);
                }
                retry_full_snapshot_request(&mut state.core)?;
            }
            world::ApplySnapshot::Applied(world) => {
                if let Some(transfer_id) = transfer_id {
                    state.history.pin_applied(packet.server_tick);
                    state.core.acknowledge_transfer(transfer_id, &packet)?;
                }
                state.core.tick = world.server_tick;
                state.interp.push(now, &world);
                if packet.base_tick.is_none() {
                    state.core.full_snapshot_requested = false;
                    state.core.full_snapshot_retry_pending = false;
                    let ReadyForFirstSnap {
                        core,
                        spec,
                        content,
                        history,
                        interp,
                        metrics,
                        options_values,
                        server_info,
                        prints,
                        effects,
                        camera,
                    } = state;
                    let role = role_from_world(&world, camera);
                    let prediction = ClientPrediction::new(&world.local_player, role);
                    let presented_visibility =
                        initial_presented_visibility(&world, &content.candidate_lump_indices);
                    let mut active = Active {
                        core,
                        spec,
                        content,
                        world,
                        history,
                        interp,
                        presentation: None,
                        prediction,
                        metrics,
                        options_values,
                        server_info,
                        prints,
                        effects,
                        accumulator: Duration::ZERO,
                        next_cmd_seq: 0,
                        local_tick: 0,
                        recording_discontinuity_pending: false,
                        camera,
                        initial_visibility_pending: true,
                        presented_visibility,
                        local_presentation_from: None,
                        local_presentation_to: None,
                        shot_echo_credits: VecDeque::with_capacity(MAX_SHOT_ECHO_CREDITS),
                        pending_shot_preview: None,
                        action_edge_intents: VecDeque::with_capacity(MAX_ACTION_EDGE_INTENTS),
                        input_reset_pending: false,
                    };
                    active.next_cmd_seq = active.world.acked_cmd_seq.wrapping_add(1);
                    active.local_tick = active.world.server_tick;
                    let initial_pose = presentation_pose(&active.prediction);
                    active.local_presentation_from = Some(initial_pose);
                    active.local_presentation_to = Some(initial_pose);
                    active.presentation = active.interp.sample(now);
                    return Ok(ClientPhase::Active(ClientConn { state: active }));
                }
            }
        }
    }
    retry_full_snapshot_request(&mut state.core)?;
    Ok(ClientPhase::ReadyForFirstSnap(ClientConn { state }))
}
#[cfg(test)]
mod tests;
