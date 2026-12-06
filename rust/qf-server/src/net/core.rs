mod handshake;
mod peer;
mod snapshot_transfer;

use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    sync::Arc,
    time::Duration,
};

use qf_protocol::{
    BoundedDatagram, C2SReliable, ChallengeCookie, ClientId, DisconnectReason, HandshakeMsg,
    MAX_RELIABLE_EVENT_BATCH_BYTES, MAX_RELIABLE_EVENTS_PER_TICK, MAX_SNAPSHOT_BYTES,
    MAX_SNAPSHOT_PART_BYTES, MonoTime, PacketHeader, PacketKind, PrintKind, ProtocolError,
    RejectReason, ReliableAdmission, ReliableClass, ReliableMessageId, ReliableSnapshotPart,
    ReliableWire, S2CReliable, SessionEndpoint, SessionToken, SlotId, SpawnCount, UnreliableBody,
    UserCmd, UserCmdBatch, decode_handshake_datagram, decode_header, encode_handshake_datagram,
    encode_snapshot, encode_snapshot_or_fragments, sequence_is_newer, split_events_for_reliable,
};
use qf_sim::combat::Team;

use super::{ActiveSessions, Outbound};
use crate::{
    MatchCommand, MatchInput, PublishedFrame, ServerError, ServerMatch, ServerResult, SlotKind,
};

const SIM_STEP: Duration = Duration::from_millis(8);
const PEER_IDLE: Duration = Duration::from_secs(10);
const COOKIE_BUCKET: Duration = Duration::from_secs(10);
const RECENT_DISCONNECT_TTL: Duration = Duration::from_secs(60);
const MAX_RECENT_DISCONNECTS: usize = 128;
const MAX_QUEUED_OUTBOUND: usize = 1024;
const MAX_PENDING_USERCMDS: usize = 2;
const MAX_DEFERRED_RELIABLE_MESSAGES: usize = 256;
const MAX_DEFERRED_RELIABLE_BYTES: usize =
    MAX_DEFERRED_RELIABLE_MESSAGES * MAX_RELIABLE_EVENT_BATCH_BYTES;
const MAX_SNAPSHOT_CANDIDATES: usize = 64;
const MAX_SNAPSHOT_RELIABLE_MESSAGES: usize = 8;
const MAX_DATAGRAM: usize = qf_protocol::types::MAX_DATAGRAM;
type ServerEndpoint = SessionEndpoint<S2CReliable, C2SReliable>;
const LEGACY_PROTOCOL_VERSION: u8 = 2;
const LEGACY_PROTOCOL_V3: u8 = 3;
const LEGACY_PROTOCOL_V4: u8 = 4;
const LEGACY_VERSION_MISMATCH_TEXT: &str = "Server requires QFNP v5";

// Read only the stable legacy Hello envelope; never decode an old session body as v5.
fn legacy_hello_nonce(bytes: &[u8]) -> Option<u64> {
    let header_len = qf_protocol::types::HEADER_LEN;
    if bytes.len() < header_len + 12 || bytes.len() > MAX_DATAGRAM {
        return None;
    }
    if bytes.get(..4)? != &qf_protocol::types::PROTOCOL_MAGIC[..]
        || !matches!(
            bytes[4],
            LEGACY_PROTOCOL_VERSION | LEGACY_PROTOCOL_V3 | LEGACY_PROTOCOL_V4
        )
        || bytes[5] != PacketKind::Handshake as u8
    {
        return None;
    }
    let declared_payload_len = usize::from(u16::from_be_bytes([bytes[6], bytes[7]]));
    let session_token = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
    if session_token != 0 || declared_payload_len != bytes.len() - header_len {
        return None;
    }

    let payload = &bytes[header_len..];
    if payload[0] != 0 {
        return None;
    }
    let client_nonce = u64::from_be_bytes(payload.get(1..9)?.try_into().ok()?);
    if payload.get(9).copied()? != bytes[4] {
        return None;
    }
    let name_len = usize::from(u16::from_be_bytes(payload.get(10..12)?.try_into().ok()?));
    if client_nonce == 0 || payload.len() != 12 + name_len {
        return None;
    }
    std::str::from_utf8(payload.get(12..)?).ok()?;
    Some(client_nonce)
}

#[cfg(test)]
fn legacy_v2_hello_nonce(bytes: &[u8]) -> Option<u64> {
    if bytes.get(4).copied() == Some(LEGACY_PROTOCOL_VERSION) {
        legacy_hello_nonce(bytes)
    } else {
        None
    }
}

#[cfg(test)]
fn legacy_v2_version_mismatch_datagram(
    client_nonce: u64,
    max_reply_len: usize,
) -> Result<Option<BoundedDatagram>, ProtocolError> {
    legacy_version_mismatch_datagram(LEGACY_PROTOCOL_VERSION, client_nonce, max_reply_len)
}

fn legacy_version_mismatch_datagram(
    legacy_version: u8,
    client_nonce: u64,
    max_reply_len: usize,
) -> Result<Option<BoundedDatagram>, ProtocolError> {
    if !matches!(
        legacy_version,
        LEGACY_PROTOCOL_VERSION | LEGACY_PROTOCOL_V3 | LEGACY_PROTOCOL_V4
    ) {
        return Ok(None);
    }
    const REJECT_PREFIX_LEN: usize = 1 + 8 + 1 + 2;
    let header_len = qf_protocol::types::HEADER_LEN;
    if client_nonce == 0 || max_reply_len < header_len + REJECT_PREFIX_LEN {
        return Ok(None);
    }

    let available_message_len = max_reply_len.saturating_sub(header_len + REJECT_PREFIX_LEN);
    let message = if available_message_len >= LEGACY_VERSION_MISMATCH_TEXT.len() {
        LEGACY_VERSION_MISMATCH_TEXT
    } else if available_message_len >= "Use v5".len() {
        "Use v5"
    } else {
        ""
    };
    let message = message.as_bytes();
    let message_len = message.len();
    let payload_len = REJECT_PREFIX_LEN + message_len;
    let packet_len = header_len + payload_len;
    if packet_len > max_reply_len || packet_len > MAX_DATAGRAM {
        return Ok(None);
    }

    // Legacy ConnectRejected: tag 4, nonce, VersionMismatch tag 0, then a u16 string.
    let mut bytes = [0_u8; MAX_DATAGRAM];
    bytes[..4].copy_from_slice(&qf_protocol::types::PROTOCOL_MAGIC);
    bytes[4] = legacy_version;
    bytes[5] = PacketKind::Handshake as u8;
    bytes[6..8].copy_from_slice(&(payload_len as u16).to_be_bytes());
    let mut offset = header_len;
    bytes[offset] = 4;
    offset += 1;
    bytes[offset..offset + 8].copy_from_slice(&client_nonce.to_be_bytes());
    offset += 8;
    bytes[offset] = 0;
    offset += 1;
    bytes[offset..offset + 2].copy_from_slice(&(message_len as u16).to_be_bytes());
    offset += 2;
    bytes[offset..packet_len].copy_from_slice(&message[..message_len]);
    BoundedDatagram::from_slice(&bytes[..packet_len]).map(Some)
}

struct Challenged {
    addr: SocketAddr,
    nonce: u64,
    cookie: u64,
}
struct ConnectedAwaitingBegin {
    addr: SocketAddr,
    nonce: u64,
    cookie: u64,
}
struct ActivePeer {
    accepted_challenge: u64,
    last_cmd_received: Option<u32>,
    pending_cmds: VecDeque<UserCmd>,
    acked_cmd_seq: u32,
    confirmed_base_tick: Option<u32>,
    force_full_snapshot: bool,
    snapshot_due: bool,
    options_status_due: bool,
    emissions: VecDeque<SnapshotEmission>,
    candidates: VecDeque<SnapshotCandidate>,
    next_candidate_id: u64,
    transfer: Option<SnapshotTransfer>,
    next_transfer_id: u32,
    pinned_base: Option<Arc<PublishedFrame>>,
}
impl ActivePeer {
    fn new(accepted_challenge: u64) -> Self {
        Self {
            accepted_challenge,
            last_cmd_received: None,
            pending_cmds: VecDeque::new(),
            acked_cmd_seq: 0,
            confirmed_base_tick: None,
            force_full_snapshot: true,
            snapshot_due: false,
            options_status_due: false,
            emissions: VecDeque::new(),
            candidates: VecDeque::new(),
            next_candidate_id: 0,
            transfer: None,
            next_transfer_id: 0,
            pinned_base: None,
        }
    }
}
impl Challenged {
    fn into_connected(self) -> ConnectedAwaitingBegin {
        ConnectedAwaitingBegin {
            addr: self.addr,
            nonce: self.nonce,
            cookie: self.cookie,
        }
    }
}
impl ConnectedAwaitingBegin {
    fn activate(self) -> ActivePeer {
        ActivePeer::new(self.cookie)
    }
}
enum PeerPhase {
    ConnectedAwaitingBegin(ConnectedAwaitingBegin),
    Active(ActivePeer),
}
struct PeerSession {
    client_id: ClientId,
    session_token: SessionToken,
    slot: SlotId,
    client_nonce: u64,
    server_challenge: u64,
    name: String,
    user_info: BTreeMap<String, String>,
    reliable_overflowed: bool,
    deferred_reliable: VecDeque<DeferredReliable>,
    deferred_reliable_bytes: usize,
    initial_team: Team,
    endpoint: ServerEndpoint,
    phase: PeerPhase,
    last_seen: MonoTime,
}
struct DeferredReliable {
    message: S2CReliable,
    class: ReliableClass,
    encoded_bytes: usize,
}
impl PeerSession {
    fn is_active(&self) -> bool {
        matches!(&self.phase, PeerPhase::Active(active) if active.accepted_challenge == self.server_challenge)
    }
    fn active_mut(&mut self) -> Option<&mut ActivePeer> {
        match &mut self.phase {
            PeerPhase::Active(active) => Some(active),
            _ => None,
        }
    }
}
struct BotInstance;
enum ServerSlot {
    Empty,
    Human(Box<PeerSession>),
    Bot(BotInstance),
}
struct SnapshotEmission {
    candidate_id: u64,
    sequence: u32,
    datagram: BoundedDatagram,
}
struct CandidateSequence {
    sequence: u32,
    emitted: bool,
    acknowledged: bool,
}
struct SnapshotCandidate {
    id: u64,
    created_at: MonoTime,
    tick: u32,
    base_tick: Option<u32>,
    fragmented: bool,
    invalidated: bool,
    sequences: Vec<CandidateSequence>,
}
struct SnapshotTransfer {
    id: u32,
    frame: Arc<PublishedFrame>,
    bytes: Vec<u8>,
    next_offset: usize,
    last_message: Option<ReliableMessageId>,
    applied: bool,
}
impl SnapshotCandidate {
    fn complete(&self) -> bool {
        !self.sequences.is_empty() && self.sequences.iter().all(|s| s.emitted && s.acknowledged)
    }
}
struct ReplicationSnapshotCache {
    server_tick: u32,
    base_tick: Option<u32>,
    value: super::snapshot::ReplicationChanges,
}

struct RecentDisconnect {
    addr: SocketAddr,
    client_id: ClientId,
    session_token: SessionToken,
    reason: DisconnectReason,
    expires: MonoTime,
}

fn content_http_url_for_peer(
    external_url: Option<&str>,
    builtin_listener: Option<SocketAddr>,
    peer: SocketAddr,
) -> Option<String> {
    if let Some(url) = external_url {
        return Some(url.to_owned());
    }
    builtin_listener.and_then(|listener| builtin_content_url_for_peer(listener, peer))
}

fn builtin_content_url_for_peer(listener: SocketAddr, peer: SocketAddr) -> Option<String> {
    builtin_content_url_for_peer_with_route(listener, peer, route_ip_to)
}

fn builtin_content_url_for_peer_with_route(
    listener: SocketAddr,
    peer: SocketAddr,
    discover_route: impl FnOnce(SocketAddr) -> Option<IpAddr>,
) -> Option<String> {
    let listener_ip = listener.ip();
    if listener_ip.is_loopback() {
        return (listener.is_ipv6() == peer.is_ipv6() && peer.ip().is_loopback())
            .then(|| format!("http://{listener}"));
    }
    if !listener_ip.is_unspecified() {
        return (listener.is_ipv6() == peer.is_ipv6()).then(|| format!("http://{listener}"));
    }
    if listener.is_ipv6() != peer.is_ipv6() {
        return None;
    }

    let route_ip = discover_route(peer)
        .filter(|ip| {
            ip.is_ipv6() == peer.is_ipv6()
                && !ip.is_unspecified()
                && (peer.ip().is_loopback() || !ip.is_loopback())
        })
        .or_else(|| peer.ip().is_loopback().then(|| loopback_ip(peer.is_ipv6())))?;
    Some(format!(
        "http://{}",
        SocketAddr::new(route_ip, listener.port())
    ))
}

fn loopback_ip(ipv6: bool) -> IpAddr {
    if ipv6 {
        Ipv6Addr::LOCALHOST.into()
    } else {
        Ipv4Addr::LOCALHOST.into()
    }
}

fn route_ip_to(peer: SocketAddr) -> Option<IpAddr> {
    let bind: SocketAddr = if peer.is_ipv6() {
        "[::]:0".parse().ok()?
    } else {
        "0.0.0.0:0".parse().ok()?
    };
    let socket = UdpSocket::bind(bind).ok()?;
    socket.connect(peer).ok()?;
    socket.local_addr().ok().map(|addr| addr.ip())
}
pub(crate) struct Impl {
    cookie: ChallengeCookie,
    config_spawn_count: SpawnCount,
    snapshot_hz: u16,
    snapshot_accumulator: u16,
    server_data: S2CReliable,
    builtin_content_listener: Option<SocketAddr>,
    password: Option<String>,
    token_seed: [u8; 32],
    credential_counter: u64,
    sessions: ActiveSessions,
    slots: Vec<ServerSlot>,
    peers: BTreeMap<SocketAddr, usize>,
    recent_disconnects: VecDeque<RecentDisconnect>,
    outbound: VecDeque<Outbound>,
    game: ServerMatch,
    frames: VecDeque<Arc<PublishedFrame>>,
    lump_count: u16,
    snapshots_ready: bool,
    ever_had_human: bool,
    last_now: MonoTime,
    next_tick: Option<MonoTime>,
    poll_cursor: Option<SocketAddr>,
    next_command_id: u64,
    pending_command_replies: BTreeMap<u64, (SocketAddr, SlotId, bool)>,
    pending_initial_team_feedback: VecDeque<(SocketAddr, SlotId, Team)>,
    replication_snapshot_cache: Option<ReplicationSnapshotCache>,
}

impl Impl {
    pub(crate) fn new(
        config: super::NetConfig,
        game: ServerMatch,
        sessions: ActiveSessions,
    ) -> ServerResult<Self> {
        if !(1..=125).contains(&config.snapshot_hz) {
            return Err(ServerError::new("snapshot_hz must be in 1..=125"));
        }
        let max_clients = match &config.server_data {
            S2CReliable::ServerData { max_clients, .. } if (1..=64).contains(max_clients) => {
                *max_clients
            }
            S2CReliable::ServerData { .. } => {
                return Err(ServerError::new(
                    "server_data max_clients must be in 1..=64",
                ));
            }
            _ => {
                return Err(ServerError::new(
                    "server_data must be a ServerData template",
                ));
            }
        };
        let _configured_bind = config.bind;
        let initial_frame = game.frame(None)?;
        let lump_count = super::snapshot::highest_lump_count(&initial_frame)?;
        let mut frames = VecDeque::new();
        frames.push_back(Arc::new(initial_frame));
        let slots = (0..max_clients)
            .map(|index| {
                let slot = SlotId::new(index).expect("bounded slot count");
                match game.slot_kind(slot) {
                    SlotKind::Empty => ServerSlot::Empty,
                    SlotKind::Human | SlotKind::Bot => ServerSlot::Bot(BotInstance),
                }
            })
            .collect();
        Ok(Self {
            cookie: ChallengeCookie::new(config.cookie_secret),
            config_spawn_count: config.spawn_count,
            snapshot_hz: config.snapshot_hz,
            snapshot_accumulator: 0,
            server_data: config.server_data,
            builtin_content_listener: None,
            password: config.password,
            token_seed: config.token_seed,
            credential_counter: 0,
            sessions,
            slots,
            peers: BTreeMap::new(),
            recent_disconnects: VecDeque::new(),
            outbound: VecDeque::new(),
            game,
            frames,
            lump_count,
            snapshots_ready: false,
            ever_had_human: false,
            last_now: MonoTime::ZERO,
            next_tick: None,
            poll_cursor: None,
            next_command_id: 1,
            pending_command_replies: BTreeMap::new(),
            pending_initial_team_feedback: VecDeque::new(),
            replication_snapshot_cache: None,
        })
    }

    pub(crate) fn set_builtin_content_listener(&mut self, local_addr: SocketAddr) {
        self.builtin_content_listener = Some(local_addr);
    }

    pub(crate) fn handle_datagram(
        &mut self,
        now: MonoTime,
        addr: SocketAddr,
        bytes: &[u8],
    ) -> ServerResult<()> {
        self.check_time(now)?;
        self.last_now = now;
        self.prune_recent_disconnects(now);
        if bytes.len() > MAX_DATAGRAM {
            return Ok(());
        }
        let header = match decode_header(bytes) {
            Ok(header) => header,
            Err(ProtocolError::UnsupportedVersion(legacy_version))
                if matches!(
                    legacy_version,
                    LEGACY_PROTOCOL_VERSION | LEGACY_PROTOCOL_V3 | LEGACY_PROTOCOL_V4
                ) =>
            {
                if self.outbound.len() < MAX_QUEUED_OUTBOUND
                    && let Some(client_nonce) = legacy_hello_nonce(bytes)
                    && let Some(datagram) =
                        legacy_version_mismatch_datagram(legacy_version, client_nonce, bytes.len())
                            .map_err(protocol_error)?
                {
                    self.outbound.push_back(Outbound { addr, datagram });
                }
                return Ok(());
            }
            Err(_) => return Ok(()),
        };
        match header.kind {
            PacketKind::Handshake => {
                if let Ok((_, message)) = decode_handshake_datagram(bytes, None) {
                    self.handle_handshake(now, addr, message)?;
                }
            }
            PacketKind::Session => self.handle_session(now, addr, header, bytes)?,
        }
        Ok(())
    }

    pub(crate) fn tick(&mut self, now: MonoTime) -> ServerResult<()> {
        self.check_time(now)?;
        self.last_now = now;
        self.prune_recent_disconnects(now);
        self.remove_reliable_overflowed_peers(now)?;
        self.expire_idle_peers(now)?;
        self.flush_deferred_reliable()?;
        let Some(mut deadline) = self.next_tick else {
            self.next_tick = now.checked_add(SIM_STEP);
            return Ok(());
        };
        const MAX_CATCHUP_TICKS: usize = 8;
        let mut stepped = 0;
        while deadline.0 <= now.0 && stepped < MAX_CATCHUP_TICKS {
            self.step_game_tick()?;
            deadline = deadline
                .checked_add(SIM_STEP)
                .ok_or_else(|| ServerError::new("simulation clock overflow"))?;
            self.next_tick = Some(deadline);
            stepped += 1;
        }
        if deadline.0 <= now.0 {
            self.next_tick = Some(
                now.checked_add(SIM_STEP)
                    .ok_or_else(|| ServerError::new("simulation clock overflow"))?,
            );
        }
        Ok(())
    }

    pub(crate) fn poll_transmit(&mut self, now: MonoTime) -> ServerResult<Option<Outbound>> {
        self.check_time(now)?;
        self.last_now = now;
        if let Some(outbound) = self.outbound.pop_front() {
            return Ok(Some(outbound));
        }
        if self.peers.is_empty() {
            return Ok(None);
        }
        let addresses = self.peers.keys().copied().collect::<Vec<_>>();
        let start = self
            .poll_cursor
            .and_then(|cursor| addresses.iter().position(|addr| *addr > cursor))
            .unwrap_or(0);
        for offset in 0..addresses.len() {
            let addr = addresses[(start + offset) % addresses.len()];
            if matches!(
                self.prepare_snapshot(addr, now)?,
                snapshot_transfer::SnapshotPreparation::TooLarge
            ) {
                tracing::warn!(%addr, "snapshot exceeds the 64 KiB server limit");
                self.remove_peer(addr, DisconnectReason::SnapshotTooLarge, now, true)?;
                if let Some(outbound) = self.outbound.pop_front() {
                    return Ok(Some(outbound));
                }
                continue;
            }
            let tick = self.frames.back().map_or(0, |frame| frame.server_tick);
            let Some(index) = self.peers.get(&addr).copied() else {
                continue;
            };
            let Some(ServerSlot::Human(peer)) = self.slots.get_mut(index) else {
                continue;
            };
            if peer.reliable_overflowed {
                continue;
            }
            let emission = match &mut peer.phase {
                PeerPhase::Active(active) => active.emissions.pop_front(),
                PeerPhase::ConnectedAwaitingBegin(_) => None,
            };
            if let Some(emission) = emission {
                peer.endpoint
                    .register_emitted_packet(
                        now,
                        emission.sequence,
                        emission.datagram.as_slice().len(),
                    )
                    .map_err(protocol_error)?;
                if let PeerPhase::Active(active) = &mut peer.phase
                    && let Some(candidate) = active
                        .candidates
                        .iter_mut()
                        .find(|c| c.id == emission.candidate_id)
                    && let Some(sequence) = candidate
                        .sequences
                        .iter_mut()
                        .find(|s| s.sequence == emission.sequence)
                {
                    sequence.emitted = true;
                }
                self.poll_cursor = Some(addr);
                return Ok(Some(Outbound {
                    addr,
                    datagram: emission.datagram,
                }));
            }
            let mut scratch = [0_u8; MAX_DATAGRAM];
            match peer.endpoint.poll_transmit(now, tick, None, &mut scratch) {
                Ok(Some(length)) => {
                    let datagram =
                        BoundedDatagram::from_slice(&scratch[..length]).map_err(protocol_error)?;
                    self.poll_cursor = Some(addr);
                    return Ok(Some(Outbound { addr, datagram }));
                }
                Ok(None) => {}
                Err(ProtocolError::BufferFull) => {
                    let length = peer
                        .endpoint
                        .poll_transmit(now, tick, None, &mut scratch)
                        .map_err(protocol_error)?;
                    if let Some(length) = length {
                        let datagram = BoundedDatagram::from_slice(&scratch[..length])
                            .map_err(protocol_error)?;
                        self.poll_cursor = Some(addr);
                        return Ok(Some(Outbound { addr, datagram }));
                    }
                }
                Err(error) => return Err(protocol_error(error)),
            }
        }
        Ok(None)
    }

    pub(crate) fn poll_timeout(&self) -> Option<MonoTime> {
        let mut deadlines = Vec::new();
        deadlines.extend(self.next_tick);
        for index in self.peers.values() {
            if let Some(peer) = self.slot_peer(*index) {
                deadlines.extend(peer.endpoint.poll_timeout());
                deadlines.extend(peer.last_seen.checked_add(PEER_IDLE));
            }
        }
        deadlines.into_iter().min_by_key(|time| time.0)
    }

    pub(crate) fn human_count(&self) -> usize {
        self.peers.len()
    }
    pub(crate) fn ever_had_human(&self) -> bool {
        self.ever_had_human
    }
    pub(crate) fn game(&self) -> &ServerMatch {
        &self.game
    }

    pub(crate) fn shutdown(&mut self, now: MonoTime) {
        let addresses = self.peers.keys().copied().collect::<Vec<_>>();
        for addr in addresses {
            let _ = self.remove_peer(addr, DisconnectReason::ServerShutdown, now, false);
        }
        self.outbound.clear();
    }

    fn peer(&self, addr: SocketAddr) -> Option<&PeerSession> {
        let index = *self.peers.get(&addr)?;
        match self.slots.get(index)? {
            ServerSlot::Human(peer) => Some(peer.as_ref()),
            _ => None,
        }
    }

    fn peer_mut(&mut self, addr: SocketAddr) -> Option<&mut PeerSession> {
        let index = *self.peers.get(&addr)?;
        match self.slots.get_mut(index)? {
            ServerSlot::Human(peer) => Some(peer.as_mut()),
            _ => None,
        }
    }

    fn slot_peer(&self, index: usize) -> Option<&PeerSession> {
        match self.slots.get(index)? {
            ServerSlot::Human(peer) => Some(peer.as_ref()),
            _ => None,
        }
    }
    fn check_time(&self, now: MonoTime) -> ServerResult<()> {
        if now.0 < self.last_now.0 {
            Err(ServerError::new("network clock moved backwards"))
        } else {
            Ok(())
        }
    }

    fn step_game_tick(&mut self) -> ServerResult<()> {
        let mut inputs = Vec::new();
        let mut stepped = Vec::new();
        for (addr, index) in &self.peers {
            if let Some(ServerSlot::Human(peer)) = self.slots.get_mut(*index) {
                let slot = peer.slot;
                if !peer.reliable_overflowed
                    && let Some(active) = peer.active_mut()
                    && let Some(command) = active.pending_cmds.front()
                {
                    inputs.push(MatchInput {
                        slot,
                        walk: command.walk,
                        weapon: command.weapon,
                        cmd_seq: command.cmd_seq,
                    });
                    stepped.push((*addr, command.cmd_seq));
                }
            }
        }
        self.game.tick(&inputs)?;
        for (addr, sequence) in stepped {
            if let Some(peer) = self.peer_mut(addr)
                && let Some(active) = peer.active_mut()
                && active
                    .pending_cmds
                    .front()
                    .is_some_and(|command| command.cmd_seq == sequence)
            {
                active.pending_cmds.pop_front();
                active.acked_cmd_seq = sequence;
            }
        }
        let pending_initial_team_feedback = std::mem::take(&mut self.pending_initial_team_feedback);
        for (addr, slot, requested_team) in pending_initial_team_feedback {
            let peer_active = self
                .peer(addr)
                .is_some_and(|peer| peer.slot == slot && peer.is_active());
            if peer_active && let Some(rejected_team) = self.game.take_initial_team_rejection(slot)
            {
                let team_name = match rejected_team {
                    Team::Alpha => "Alpha",
                    Team::Beta => "Beta",
                    Team::Spectator => "Spectator",
                };
                debug_assert_eq!(rejected_team, requested_team);
                self.queue_peer_message(
                    addr,
                    S2CReliable::ServerPrint {
                        kind: PrintKind::CommandError,
                        text: format!("Team {team_name} is FULL"),
                    },
                )?;
            }
        }
        self.resolve_game_command_results()?;
        let frame = self.game.frame(None)?;
        if frame.server_tick != frame.replication.server_tick {
            return Err(ServerError::new(
                "published frame tick disagrees with replication tick",
            ));
        }
        self.lump_count = self
            .lump_count
            .max(super::snapshot::highest_lump_count(&frame)?);
        self.frames.push_back(Arc::new(frame));
        while self.frames.len() > 257 {
            self.frames.pop_front();
        }
        self.snapshots_ready = true;
        let option_targets = self
            .peers
            .iter()
            .filter_map(|(addr, index)| {
                let ServerSlot::Human(peer) = self.slots.get_mut(*index)? else {
                    return None;
                };
                if peer.reliable_overflowed {
                    return None;
                }
                let active = peer.active_mut()?;
                if !active.options_status_due {
                    return None;
                }
                active.options_status_due = false;
                Some((*addr, peer.slot))
            })
            .collect::<Vec<_>>();
        for (addr, slot) in option_targets {
            self.queue_options_status(addr, slot)?;
        }
        for slot in &mut self.slots {
            if let ServerSlot::Human(peer) = slot
                && !peer.reliable_overflowed
                && let Some(active) = peer.active_mut()
                && active.force_full_snapshot
                && active.confirmed_base_tick.is_none()
                && active.candidates.is_empty()
                && active.emissions.is_empty()
            {
                active.snapshot_due = true;
            }
        }
        let tick = self.frames.back().map_or(0, |frame| frame.server_tick);
        let mut events = self.game.drain_events();
        // Damage events are simulation-side inputs, not wire events.
        events.retain(|event| {
            !matches!(
                event,
                qf_protocol::NetGameEvent::Weapon(qf_sim::combat::WeaponEvent::Damage { .. })
            )
        });
        if !events.is_empty() {
            for slot in &mut self.slots {
                if let ServerSlot::Human(peer) = slot
                    && peer.is_active()
                    && !peer.reliable_overflowed
                {
                    let visible = self.game.filter_events_for_recipient(peer.slot, &events);
                    if visible.is_empty() {
                        continue;
                    }
                    let mut remaining = visible.into_iter();
                    loop {
                        let events = remaining
                            .by_ref()
                            .take(MAX_RELIABLE_EVENTS_PER_TICK)
                            .collect::<Vec<_>>();
                        if events.is_empty() {
                            break;
                        }
                        let messages = match split_events_for_reliable(tick, events) {
                            Ok(messages) => messages,
                            Err(_) => {
                                peer.reliable_overflowed = true;
                                break;
                            }
                        };
                        for message in messages {
                            queue_reliable_or_mark_overflow(peer, &message)?;
                            if peer.reliable_overflowed {
                                break;
                            }
                        }
                        if peer.reliable_overflowed {
                            break;
                        }
                    }
                }
            }
        }
        self.snapshot_accumulator += self.snapshot_hz;
        if self.snapshot_accumulator >= 125 {
            self.snapshot_accumulator -= 125;
            for slot in &mut self.slots {
                if let ServerSlot::Human(peer) = slot
                    && let Some(active) = peer.active_mut()
                {
                    active.snapshot_due = true;
                }
            }
        }
        Ok(())
    }
}

impl Drop for Impl {
    fn drop(&mut self) {
        let credentials = self
            .peers
            .values()
            .filter_map(|index| self.slot_peer(*index))
            .map(|peer| (peer.client_id.get(), peer.session_token.get()))
            .collect::<Vec<_>>();
        let mut sessions = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for credential in credentials {
            sessions.remove(&credential);
        }
    }
}

fn accept_usercmds(active: &mut ActivePeer, batch: UserCmdBatch) {
    for command in batch.cmds {
        if active
            .last_cmd_received
            .is_some_and(|last| !sequence_is_newer(command.cmd_seq, last))
        {
            continue;
        }
        active.last_cmd_received = Some(command.cmd_seq);
        while active.pending_cmds.len() >= MAX_PENDING_USERCMDS {
            let oldest = active
                .pending_cmds
                .pop_front()
                .expect("a full pending queue has an oldest command");
            let successor = active
                .pending_cmds
                .pop_front()
                .expect("a two-command queue has a successor");
            active
                .pending_cmds
                .push_back(fold_usercmds(oldest, successor));
        }
        active.pending_cmds.push_back(command);
    }
}

fn fold_usercmds(older: UserCmd, newer: UserCmd) -> UserCmd {
    let mut folded = newer;
    folded.weapon.select = folded.weapon.select.or(older.weapon.select);
    folded.weapon.cycle = older
        .weapon
        .cycle
        .saturating_add(folded.weapon.cycle)
        .clamp(-10, 10);
    folded.weapon.fire |= older.weapon.fire;
    folded
}

fn acknowledge_snapshots(
    active: &mut ActivePeer,
    latest: u32,
    bits: u32,
    frames: &VecDeque<Arc<PublishedFrame>>,
) {
    for candidate in &mut active.candidates {
        if candidate.invalidated {
            continue;
        }
        for sequence in &mut candidate.sequences {
            if sequence.emitted && ack_contains(sequence.sequence, latest, bits) {
                sequence.acknowledged = true;
            }
        }
    }
    let completed = active
        .candidates
        .iter()
        .filter(|candidate| candidate.complete() && !candidate.invalidated)
        .map(|candidate| candidate.tick)
        .collect::<Vec<_>>();
    for tick in completed {
        if !frames.iter().any(|frame| frame.server_tick == tick) {
            active.force_full_snapshot = true;
            active.confirmed_base_tick = None;
            continue;
        }
        let newer = active
            .confirmed_base_tick
            .is_none_or(|base| tick == base || sequence_is_newer(tick, base));
        if newer {
            active.confirmed_base_tick = Some(tick);
            active.force_full_snapshot = false;
            if active
                .pinned_base
                .as_ref()
                .is_some_and(|base| sequence_is_newer(tick, base.server_tick))
            {
                active.pinned_base = None;
            }
        }
    }
    active
        .candidates
        .retain(|candidate| !candidate.complete() || candidate.invalidated);
}

fn ack_contains(sequence: u32, latest: u32, bits: u32) -> bool {
    if sequence == latest {
        return true;
    }
    let distance = latest.wrapping_sub(sequence);
    (1..=32).contains(&distance) && bits & (1_u32 << (distance - 1)) != 0
}

fn cookie_bucket(now: MonoTime) -> u64 {
    (now.as_millis() / COOKIE_BUCKET.as_millis()) as u64
}

fn valid_user_info(values: &[(String, String)]) -> bool {
    if values.len() > 128 {
        return false;
    }
    let mut keys = HashSet::with_capacity(values.len());
    values.iter().all(|(key, value)| {
        !key.is_empty()
            && key.len() <= 64
            && value.len() <= 1024
            && !key.chars().any(char::is_control)
            && !value.chars().any(char::is_control)
            && keys.insert(key)
    })
}

fn valid_player_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.chars().any(char::is_control)
}

fn reliable_message_len(message: &S2CReliable) -> Result<usize, ProtocolError> {
    let mut event_scratch = [0_u8; MAX_RELIABLE_EVENT_BATCH_BYTES];
    match message.encode(&mut event_scratch) {
        Ok(length) => Ok(length),
        Err(ProtocolError::BufferFull) => {
            let mut scratch = vec![0_u8; qf_protocol::types::MAX_RELIABLE_MESSAGE];
            message.encode(&mut scratch)
        }
        Err(error) => Err(error),
    }
}

fn queue_reliable_or_mark_overflow(
    peer: &mut PeerSession,
    message: &S2CReliable,
) -> ServerResult<()> {
    if peer.reliable_overflowed {
        return Ok(());
    }
    let class = message.reliability_class();
    if peer.deferred_reliable.is_empty() {
        match peer
            .endpoint
            .queue_reliable_with_class(message, class)
            .map_err(protocol_error)?
        {
            ReliableAdmission::Queued => return Ok(()),
            ReliableAdmission::Backpressure if class == ReliableClass::Cosmetic => {
                // Cosmetic-only messages are intentionally dropped under transient pressure.
                return Ok(());
            }
            ReliableAdmission::Backpressure => {}
        }
    } else if class == ReliableClass::Cosmetic {
        // Keep cosmetic traffic from consuming the bounded FIFO reserved for critical progress.
        return Ok(());
    }
    let encoded_bytes = reliable_message_len(message).map_err(protocol_error)?;
    if peer.deferred_reliable.len() >= MAX_DEFERRED_RELIABLE_MESSAGES
        || encoded_bytes > MAX_DEFERRED_RELIABLE_BYTES.saturating_sub(peer.deferred_reliable_bytes)
    {
        // The wire enum has no overload-specific reason; only exhausting this hard critical
        // backlog bound follows the existing terminal peer-overflow path.
        peer.reliable_overflowed = true;
        return Ok(());
    }
    peer.deferred_reliable.push_back(DeferredReliable {
        message: message.clone(),
        class,
        encoded_bytes,
    });
    peer.deferred_reliable_bytes += encoded_bytes;
    Ok(())
}

fn protocol_error(error: impl std::fmt::Display) -> ServerError {
    ServerError::new(format!("network protocol error: {error}"))
}

#[cfg(test)]
mod legacy_v2_version_mismatch_tests {
    use super::{
        LEGACY_PROTOCOL_V3, LEGACY_PROTOCOL_V4, LEGACY_PROTOCOL_VERSION, MAX_DATAGRAM,
        legacy_hello_nonce, legacy_v2_hello_nonce, legacy_v2_version_mismatch_datagram,
        legacy_version_mismatch_datagram,
    };
    use qf_protocol::codec::{PacketHeader, PacketKind, decode_header};
    use qf_protocol::messages::handshake::{HandshakeMsg, RejectReason, decode_handshake};
    use qf_protocol::{ProtocolError, encode_handshake_datagram, types::HEADER_LEN};

    fn legacy_hello(name: &str) -> ([u8; MAX_DATAGRAM], usize) {
        let mut bytes = [0_u8; MAX_DATAGRAM];
        let length = encode_handshake_datagram(
            PacketHeader {
                kind: PacketKind::Handshake,
                payload_len: 0,
                sequence: 0,
                ack: 0,
                ack_bits: 0,
                session_token: 0,
                tick: 0,
            },
            &HandshakeMsg::Hello {
                client_nonce: 0x1020_3040_5060_7080,
                version: LEGACY_PROTOCOL_VERSION,
                name: name.into(),
            },
            &mut bytes,
        )
        .unwrap();
        bytes[4] = LEGACY_PROTOCOL_VERSION;
        (bytes, length)
    }

    #[test]
    fn legacy_hello_gets_readable_version_rejection_without_amplification() {
        let (request, request_len) = legacy_hello("legacy-client-name-long-enough");
        let nonce = legacy_v2_hello_nonce(&request[..request_len]).unwrap();
        let reply = legacy_v2_version_mismatch_datagram(nonce, request_len)
            .unwrap()
            .unwrap();
        let bytes = reply.as_slice();
        assert!(bytes.len() <= request_len);
        assert!(bytes.len() <= MAX_DATAGRAM);
        assert_eq!(
            usize::from(u16::from_be_bytes([bytes[6], bytes[7]])),
            bytes.len() - HEADER_LEN
        );
        let (short_request, short_request_len) = legacy_hello("player");
        let short_nonce = legacy_v2_hello_nonce(&short_request[..short_request_len]).unwrap();
        let short_reply = legacy_v2_version_mismatch_datagram(short_nonce, short_request_len)
            .unwrap()
            .unwrap();
        assert_eq!(short_reply.as_slice().len(), short_request_len);
        assert_eq!(
            decode_handshake(&short_reply.as_slice()[HEADER_LEN..]).unwrap(),
            HandshakeMsg::ConnectRejected {
                client_nonce: short_nonce,
                reason: RejectReason::VersionMismatch,
                message: "Use v5".into(),
            }
        );
        assert_eq!(bytes[4], LEGACY_PROTOCOL_VERSION);
        assert_eq!(
            decode_header(bytes),
            Err(ProtocolError::UnsupportedVersion(LEGACY_PROTOCOL_VERSION))
        );
        assert_eq!(
            decode_handshake(&bytes[HEADER_LEN..]).unwrap(),
            HandshakeMsg::ConnectRejected {
                client_nonce: nonce,
                reason: RejectReason::VersionMismatch,
                message: "Server requires QFNP v5".into(),
            }
        );

        let (mut malformed, malformed_len) = legacy_hello("bad-length");
        malformed[HEADER_LEN + 10..HEADER_LEN + 12].copy_from_slice(&0_u16.to_be_bytes());
        assert!(legacy_v2_hello_nonce(&malformed[..malformed_len]).is_none());
        let (mut invalid_token, invalid_token_len) = legacy_hello("valid-name");
        invalid_token[20..24].copy_from_slice(&1_u32.to_be_bytes());
        assert!(legacy_v2_hello_nonce(&invalid_token[..invalid_token_len]).is_none());
    }

    #[test]
    fn legacy_v3_and_v4_hellos_get_v5_version_rejection() {
        let (request, request_len) = legacy_hello("v3-client-name-long-enough");
        for version in [LEGACY_PROTOCOL_V3, LEGACY_PROTOCOL_V4] {
            let mut request = request;
            request[4] = version;
            request[HEADER_LEN + 9] = version;
            let nonce = legacy_hello_nonce(&request[..request_len]).unwrap();
            let reply = legacy_version_mismatch_datagram(version, nonce, request_len)
                .unwrap()
                .unwrap();
            assert!(reply.as_slice().len() <= request_len);
            assert_eq!(reply.as_slice()[4], version);
            assert_eq!(
                decode_handshake(&reply.as_slice()[HEADER_LEN..]).unwrap(),
                HandshakeMsg::ConnectRejected {
                    client_nonce: nonce,
                    reason: RejectReason::VersionMismatch,
                    message: "Server requires QFNP v5".into(),
                }
            );
        }
    }
}

#[cfg(test)]
mod content_url_tests {
    use super::{builtin_content_url_for_peer_with_route, content_http_url_for_peer};
    use std::net::{IpAddr, SocketAddr};

    fn addr(value: &str) -> SocketAddr {
        value.parse().unwrap()
    }

    #[test]
    fn wildcard_udp_does_not_expose_explicit_loopback_http_to_remote_peers() {
        let http_listener = addr("127.0.0.2:40123");
        assert_eq!(
            content_http_url_for_peer(None, Some(http_listener), addr("127.0.0.1:27960")),
            Some("http://127.0.0.2:40123".into())
        );
        assert_eq!(
            content_http_url_for_peer(None, Some(http_listener), addr("192.0.2.10:27960")),
            None
        );
        assert_eq!(
            content_http_url_for_peer(None, Some(http_listener), addr("[2001:db8::2]:27960")),
            None
        );
        assert_eq!(
            builtin_content_url_for_peer_with_route(
                addr("[::1]:40123"),
                addr("[::1]:27960"),
                |_| panic!("explicit loopback listeners do not use route discovery"),
            )
            .as_deref(),
            Some("http://[::1]:40123")
        );
    }

    #[test]
    fn wildcard_listener_uses_the_peer_specific_route() {
        let listener = addr("0.0.0.0:40123");
        let first_peer = addr("198.51.100.10:27960");
        let second_peer = addr("203.0.113.20:27960");
        let first_url = builtin_content_url_for_peer_with_route(listener, first_peer, |peer| {
            assert_eq!(peer, first_peer);
            Some("192.0.2.10".parse::<IpAddr>().unwrap())
        });
        let second_url = builtin_content_url_for_peer_with_route(listener, second_peer, |peer| {
            assert_eq!(peer, second_peer);
            Some("192.0.2.20".parse::<IpAddr>().unwrap())
        });
        assert_eq!(first_url.as_deref(), Some("http://192.0.2.10:40123"));
        assert_eq!(second_url.as_deref(), Some("http://192.0.2.20:40123"));
    }

    #[test]
    fn external_url_is_advertised_verbatim() {
        let url = "http://content.example.invalid/qf/paks/?channel=stable";
        assert_eq!(
            content_http_url_for_peer(Some(url), None, addr("203.0.113.20:27960")),
            Some(url.to_owned())
        );
    }

    #[test]
    fn builtin_listener_advertisement_supports_ipv4_and_ipv6() {
        assert_eq!(
            builtin_content_url_for_peer_with_route(
                addr("0.0.0.0:40123"),
                addr("198.51.100.10:27960"),
                |_| Some("192.0.2.10".parse().unwrap()),
            )
            .as_deref(),
            Some("http://192.0.2.10:40123")
        );
        assert_eq!(
            builtin_content_url_for_peer_with_route(
                addr("[::]:40123"),
                addr("[2001:db8::10]:27960"),
                |_| Some("2001:db8::20".parse().unwrap()),
            )
            .as_deref(),
            Some("http://[2001:db8::20]:40123")
        );
        assert_eq!(
            builtin_content_url_for_peer_with_route(
                addr("[::]:40123"),
                addr("[::1]:27960"),
                |_| None,
            )
            .as_deref(),
            Some("http://[::1]:40123")
        );
        assert_eq!(
            builtin_content_url_for_peer_with_route(
                addr("0.0.0.0:40123"),
                addr("127.0.0.1:27960"),
                |_| None,
            )
            .as_deref(),
            Some("http://127.0.0.1:40123")
        );
    }

    #[test]
    fn explicit_unicast_listener_requires_matching_peer_family() {
        assert_eq!(
            builtin_content_url_for_peer_with_route(
                addr("192.0.2.10:40123"),
                addr("198.51.100.20:27960"),
                |_| panic!("route lookup is unnecessary for a unicast listener"),
            )
            .as_deref(),
            Some("http://192.0.2.10:40123")
        );
        assert_eq!(
            builtin_content_url_for_peer_with_route(
                addr("192.0.2.10:40123"),
                addr("[2001:db8::20]:27960"),
                |_| panic!("a different address family cannot reach this listener"),
            ),
            None
        );
    }
}
