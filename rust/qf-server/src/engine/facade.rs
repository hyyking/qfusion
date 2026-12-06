mod lifecycle;
mod publication;
mod visibility;

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

use qf_content::bsp::{
    Bsp, Model, ModelPose,
    entities::{Entity, parse_entities},
};
use qf_math::{Angles, Vec3, ViewAngles, angle_to_short, short_to_angle};
use qf_protocol::{
    BombHudWire, GametypeHudWire, GametypeOptionDef, InventoryWire, LocalPlayerSnap, NetGameEvent,
    OptionKind, PlayerRosterEntry, PlayerRosterPose, S2CReliable, SlotId,
};
use qf_sim::{
    combat::{DamageCause, KnockbackScales, PlayerInput, Team, WeaponEvent, WeaponId},
    entities::{FiredSimTimer, MapSpawnFilter, ReplicationDelta},
    movement::{
        pmove::{CONTENTS_SOLID, PLAYER_CROUCH_MAXS, PmoveStats},
        walk::{WalkCommand, WalkPlayer},
    },
    rng::Rng,
    sim::{Sim, SimEvent},
    value::Value,
};

use super::context::{
    BotAdapter, BotSnapshot, DamageAttribution, GameAccess, set_player_movement_locked,
    validate_bot_command,
};
use super::{
    GameModels, GameWorld, MatchCommand, MatchInput, PublishedFrame, ServerConfig, ServerError,
    ServerResult, SlotKind,
};
use crate::{
    bot::{BotDecision, BotProgram},
    gametype::{
        EntityCatalog, GametypeContext, GametypeProgram, HudValues, ObjectiveMarker, ScriptValue,
    },
};

const METADATA_HISTORY: usize = 257;
const PLAYER_LOS_CELLS: usize =
    qf_protocol::types::MAX_SLOTS as usize * qf_protocol::types::MAX_SLOTS as usize;
const ROSTER_VISIBLE_HOLD_TICKS: u32 = 32;
const WIRE_LOOKAHEAD_SECONDS: f32 = 0.08;
const WIRE_LOOKAHEAD_MAX_DISTANCE: f32 = 64.0;
const BOT_RNG_PURPOSE: u32 = 0xB07;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VisibilityIdentity {
    revision: u64,
    team: Team,
    kind: SlotKind,
    alive: bool,
    noclip: bool,
    teleport_seq: u8,
}

#[derive(Clone, Copy, Debug)]
struct VisibilityRecord {
    last_visible_tick: u32,
    viewer: VisibilityIdentity,
    target: VisibilityIdentity,
}

struct SlotRecord {
    name: String,
    kind: SlotKind,
    bot: Option<Box<dyn BotProgram>>,
    bot_rng: Option<Rng>,
    last_cmd_seq: Option<u32>,
}

enum QueuedOperation {
    AddHuman {
        slot: u8,
        name: String,
        team: Team,
    },
    AddBot {
        slot: u8,
        name: String,
        bot: Box<dyn BotProgram>,
    },
    Remove {
        slot: u8,
    },
    Rename {
        slot: u8,
        name: String,
    },
    Command {
        command: MatchCommand,
        result_id: Option<u64>,
    },
    ToggleNoclip {
        slot: u8,
        result_id: u64,
    },
    StartMatch,
}

#[derive(Clone)]
struct PlayerProjection {
    player: qf_sim::combat::player::Player,
    walk: WalkPlayer,
    noclip: bool,
}

struct BotSnapshotProjection<'a> {
    slot: u8,
    owner: &'a PlayerProjection,
    players: &'a BTreeMap<u8, PlayerProjection>,
    hud: &'a HudValues,
    objectives: &'a [ObjectiveMarker],
    projectiles: &'a [qf_sim::combat::Projectile],
    movers: &'a [qf_sim::entities::MoverPose],
}

struct RosterProjectionContext<'a> {
    slots: &'a [u8],
    roster: &'a [PlayerRosterEntry],
    players: &'a BTreeMap<u8, PlayerProjection>,
    strict_player_los: &'a [bool; PLAYER_LOS_CELLS],
    wire_visibility: &'a [bool; PLAYER_LOS_CELLS],
    wire_lookahead: &'a [bool; PLAYER_LOS_CELLS],
    holds: &'a mut [Option<VisibilityRecord>],
    tick: u32,
}

#[derive(Clone)]
struct MetadataFrame {
    tick: u32,
    replication: Arc<ReplicationDelta>,
    locals: Vec<(SlotId, LocalPlayerSnap)>,
    roster: Vec<PlayerRosterEntry>,
    roster_views: Arc<Vec<(SlotId, Vec<PlayerRosterEntry>)>>,
    hud: Vec<(SlotId, GametypeHudWire)>,
    bots: BTreeMap<u8, BotSnapshot>,
    projectile_views: Arc<Vec<(SlotId, Vec<qf_sim::combat::Projectile>)>>,
}

fn bomb_round_identity(frame: &MetadataFrame) -> Option<(i32, &str)> {
    frame.hud.iter().find_map(|(_, hud)| match hud {
        GametypeHudWire::Bomb(bomb) => Some((bomb.round, bomb.round_state.as_str())),
        GametypeHudWire::Freeplay { .. } => None,
    })
}

fn bomb_round_reset(previous: &MetadataFrame, current: &MetadataFrame) -> bool {
    match (bomb_round_identity(previous), bomb_round_identity(current)) {
        (Some((previous_round, previous_state)), Some((round, state))) => {
            previous_round != round || (previous_state != "pre" && state == "pre")
        }
        _ => false,
    }
}
pub(crate) struct Impl {
    sim: Sim,
    movement_locked: bool,
    unlocked_stats: BTreeMap<u8, PmoveStats>,
    command_results: VecDeque<(u64, bool)>,
    initial_team_rejections: BTreeMap<u8, Team>,
    world: Arc<dyn GameWorld>,
    models: Arc<dyn GameModels>,
    catalog: EntityCatalog,
    filter: MapSpawnFilter,
    config: ServerConfig,
    gametype: Box<dyn GametypeProgram>,
    gametype_rng: Rng,
    cvars: BTreeMap<String, String>,
    slots: BTreeMap<u8, SlotRecord>,
    queued: VecDeque<QueuedOperation>,
    pending_sim_events: Vec<SimEvent>,
    pending_sim_event_revisions: Vec<Option<u64>>,
    pending_timers: Vec<FiredSimTimer>,
    pending_bot_events: Vec<NetGameEvent>,
    events: Vec<NetGameEvent>,
    kill_candidates: Vec<(u8, Option<u8>, WeaponId)>,
    history: VecDeque<MetadataFrame>,
    fatal_error: Option<String>,
    frozen_options_schema: Vec<GametypeOptionDef>,
    in_init: bool,
    objective_sites: Vec<(String, Vec3)>,
    // Presentation identity epochs; neither this nor the roster cache is authoritative state.
    slot_revisions: [u64; qf_protocol::types::MAX_SLOTS as usize],
    // Committed-frame-only geometric visibility, deliberately excluded from state_hash.
    visibility_holds: Vec<Option<VisibilityRecord>>,
    // Audio projection state is presentation-only and excluded from state_hash.
    active_world_loops: RefCell<BTreeMap<u32, qf_sim::sound::SoundEvent>>,
    authorized_active_loops: RefCell<BTreeMap<u8, BTreeMap<u32, qf_sim::sound::SoundEvent>>>,
}

impl Impl {
    pub(crate) fn from_bsp(
        config: ServerConfig,
        bsp: Arc<Bsp>,
        gametype: Box<dyn GametypeProgram>,
        knockback: KnockbackScales,
    ) -> ServerResult<Self> {
        let entities = parse_entities(&bsp.entities)
            .map_err(|error| ServerError::new(format!("BSP entity parse failed: {error:?}")))?;
        let world: Arc<dyn GameWorld> = Arc::new(super::context::BspWorldAdapter(bsp.clone()));
        let models: Arc<dyn GameModels> = bsp.clone();
        Self::build(
            config,
            world,
            models,
            &entities,
            &bsp.models,
            gametype,
            knockback,
        )
    }

    pub(crate) fn with_world(
        config: ServerConfig,
        world: Arc<dyn GameWorld>,
        models: Arc<dyn GameModels>,
        entities: &[Entity],
        catalog_models: &[Model],
        gametype: Box<dyn GametypeProgram>,
        knockback: KnockbackScales,
    ) -> ServerResult<Self> {
        Self::build(
            config,
            world,
            models,
            entities,
            catalog_models,
            gametype,
            knockback,
        )
    }

    fn build(
        config: ServerConfig,
        world: Arc<dyn GameWorld>,
        models: Arc<dyn GameModels>,
        entities: &[Entity],
        catalog_models: &[Model],
        mut gametype: Box<dyn GametypeProgram>,
        knockback: KnockbackScales,
    ) -> ServerResult<Self> {
        if config.max_clients == 0 || config.max_clients > qf_protocol::types::MAX_SLOTS {
            return Err(ServerError::new("max_clients must be in 1..=64"));
        }
        let mut filter = gametype.spawn_filter()?;
        if config.flags.instagib {
            filter.spawn_pickups = false;
        }
        if filter.max_players_in_team < 0 {
            return Err(ServerError::new("max_players_in_team cannot be negative"));
        }
        let mut sim = Sim::new_with_filter(entities, models.as_ref(), &filter, config.seed);
        sim.map_mut().set_knockback_scales(knockback);
        let active_world_loops = sim
            .initial_speaker_events()
            .into_iter()
            .filter_map(|event| match &event {
                qf_sim::sound::SoundEvent::LoopStart {
                    key,
                    position: qf_sim::sound::SoundPosition::World { .. },
                    ..
                } => Some((*key, event)),
                _ => None,
            })
            .collect();

        let mut this = Self {
            sim,
            movement_locked: false,
            unlocked_stats: BTreeMap::new(),
            command_results: VecDeque::new(),
            initial_team_rejections: BTreeMap::new(),
            world,
            models,
            catalog: EntityCatalog::new(entities, catalog_models),
            filter,
            gametype,
            gametype_rng: Rng::substream(config.seed, 0, 0x4754),
            cvars: default_cvars(config.flags.instagib, knockback),
            slots: BTreeMap::new(),
            queued: VecDeque::new(),
            pending_sim_events: Vec::new(),
            pending_sim_event_revisions: Vec::new(),
            pending_timers: Vec::new(),
            pending_bot_events: Vec::new(),
            events: Vec::new(),
            kill_candidates: Vec::new(),
            history: VecDeque::new(),
            fatal_error: None,
            frozen_options_schema: Vec::new(),
            in_init: false,
            objective_sites: Vec::new(),
            slot_revisions: [0; qf_protocol::types::MAX_SLOTS as usize],
            visibility_holds: vec![None; PLAYER_LOS_CELLS],
            active_world_loops: RefCell::new(active_world_loops),
            authorized_active_loops: RefCell::new(BTreeMap::new()),
            config,
        };
        this.in_init = true;
        let init_result =
            this.with_gametype_access(None, false, |program, context| program.init(context));
        this.in_init = false;
        init_result?;
        this.frozen_options_schema =
            this.with_gametype_access_for(None, None, true, true, |program, context| {
                program.options_schema(context)
            })?;
        let initial = this.freeze_metadata(None, None, None)?;
        this.history.push_back(initial);
        Ok(this)
    }

    pub(crate) fn add_human(&mut self, slot: SlotId, name: String, team: Team) -> ServerResult<()> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let id = self.validate_slot(slot)?;
        validate_name(&name)?;
        if self.effective_slot_kind(id) != SlotKind::Empty {
            return Err(ServerError::new("slot is already occupied"));
        }
        self.queued.push_back(QueuedOperation::AddHuman {
            slot: id,
            name,
            team,
        });
        Ok(())
    }

    pub(crate) fn add_bot(
        &mut self,
        slot: SlotId,
        name: String,
        bot: Box<dyn BotProgram>,
    ) -> ServerResult<()> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let id = self.validate_slot(slot)?;
        validate_name(&name)?;
        if self.effective_slot_kind(id) != SlotKind::Empty {
            return Err(ServerError::new("slot is already occupied"));
        }
        self.queued.push_back(QueuedOperation::AddBot {
            slot: id,
            name,
            bot,
        });
        Ok(())
    }

    pub(crate) fn remove(&mut self, slot: SlotId) -> ServerResult<()> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let id = self.validate_slot(slot)?;
        if self.effective_slot_kind(id) == SlotKind::Empty {
            return Err(ServerError::new("slot is empty"));
        }
        self.queued.push_back(QueuedOperation::Remove { slot: id });
        Ok(())
    }

    pub(crate) fn rename_player(&mut self, slot: SlotId, name: String) -> ServerResult<()> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let id = self.validate_slot(slot)?;
        validate_name(&name)?;
        if self.effective_slot_kind(id) == SlotKind::Empty {
            return Err(ServerError::new("slot is empty"));
        }
        self.queued
            .push_back(QueuedOperation::Rename { slot: id, name });
        Ok(())
    }

    pub(crate) fn command(&mut self, command: MatchCommand) -> ServerResult<bool> {
        self.queue_command(command, None)
    }

    pub(crate) fn command_with_result_id(
        &mut self,
        command: MatchCommand,
        result_id: u64,
    ) -> ServerResult<bool> {
        self.queue_command(command, Some(result_id))
    }

    fn queue_command(
        &mut self,
        command: MatchCommand,
        result_id: Option<u64>,
    ) -> ServerResult<bool> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let slot = self.validate_slot(command.slot)?;
        if self.effective_slot_kind(slot) == SlotKind::Empty {
            return Ok(false);
        }
        if command.name.is_empty()
            || command.name.len() > 64
            || command.args.len() > 256
            || command.name.chars().any(char::is_control)
            || command.args.chars().any(char::is_control)
        {
            return Err(ServerError::new("invalid game command"));
        }
        self.queued
            .push_back(QueuedOperation::Command { command, result_id });
        Ok(true)
    }

    pub(crate) fn drain_command_results(&mut self) -> Vec<(u64, bool)> {
        self.command_results.drain(..).collect()
    }

    pub(crate) fn toggle_noclip_with_result_id(
        &mut self,
        slot: SlotId,
        result_id: u64,
    ) -> ServerResult<bool> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let id = self.validate_slot(slot)?;
        if self.effective_slot_kind(id) == SlotKind::Empty {
            return Ok(false);
        }
        self.queued.push_back(QueuedOperation::ToggleNoclip {
            slot: id,
            result_id,
        });
        Ok(true)
    }

    pub(crate) fn start_match(&mut self) -> ServerResult<()> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        self.queued.push_back(QueuedOperation::StartMatch);
        Ok(())
    }

    pub(crate) fn tick(&mut self, inputs: &[MatchInput]) -> ServerResult<()> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }

        let first_event = self.events.len();
        let publication = match (|| {
            self.apply_queued_operations()?;
            self.apply_pending_damage()?;
            self.with_gametype_access(None, false, |program, context| program.tick(context))?;
            self.apply_movement_locks();
            let (fire_permissions, prestep_huds) = self.collect_fire_permissions()?;
            let verified_carrier_slot = self.run_bots(&fire_permissions, &prestep_huds)?;
            self.apply_inputs(inputs, &fire_permissions)?;
            self.sim
                .tick(self.world.as_ref(), self.models.as_ref())
                .map_err(|error| ServerError::new(format!("simulation tick failed: {error:?}")))?;
            self.freeze_metadata(
                Some(&prestep_huds),
                Some(&fire_permissions),
                verified_carrier_slot,
            )
        })() {
            Ok(publication) => publication,
            Err(error) => return Err(self.poison(error)),
        };

        if self
            .history
            .back()
            .is_some_and(|previous| bomb_round_reset(previous, &publication))
        {
            let reset_stops = self.clear_active_world_loops();
            self.events.splice(first_event..first_event, reset_stops);
        }
        let produced = self.sim.drain_events();
        self.publish_sim_events(&produced);
        for event in &self.events[first_event..] {
            self.update_active_world_loop(event);
        }
        self.pending_sim_event_revisions = produced
            .iter()
            .map(|event| match event {
                SimEvent::Damage(request)
                    if matches!(
                        request.cause,
                        DamageCause::WorldFall | DamageCause::WorldLava
                    ) =>
                {
                    self.slot_revisions.get(request.victim).copied()
                }
                _ => None,
            })
            .collect();
        self.pending_sim_events = produced;
        self.pending_timers.extend(self.sim.drain_due_timers());
        self.pending_timers
            .sort_by_key(|timer| (timer.id, timer.due_ms));
        self.pending_bot_events
            .extend(self.events[first_event..].iter().cloned());
        self.history.push_back(publication);
        while self.history.len() > METADATA_HISTORY {
            self.history.pop_front();
        }
        Ok(())
    }

    pub(crate) fn frame(&self, base_tick: Option<u32>) -> ServerResult<PublishedFrame> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let current = self
            .history
            .back()
            .ok_or_else(|| ServerError::new("no published frame"))?;
        let replication = base_tick
            .filter(|tick| self.has_metadata_base(*tick, current.tick))
            .and_then(|tick| {
                self.sim.collect_replication_delta(tick).map(|mut frame| {
                    frame.base_tick = Some(tick);
                    frame
                })
            })
            .unwrap_or_else(|| (*current.replication).clone());
        Ok(PublishedFrame {
            server_tick: current.tick,
            replication,
            locals: current.locals.clone(),
            roster: current.roster.clone(),
            roster_views: current.roster_views.clone(),
            hud: current.hud.clone(),
            projectile_views: current.projectile_views.clone(),
        })
    }

    pub(crate) fn options_schema(&mut self) -> ServerResult<Vec<GametypeOptionDef>> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        Ok(self.frozen_options_schema.clone())
    }

    pub(crate) fn option_values(&mut self, slot: SlotId) -> ServerResult<Vec<(String, String)>> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        let id = self.validate_slot(slot)?;
        let values =
            self.with_gametype_access_for(Some(id), None, true, false, move |program, context| {
                program.option_values(context, id)
            })?;
        Ok(values
            .into_iter()
            .filter(|(id, value)| {
                self.frozen_options_schema
                    .iter()
                    .find(|definition| definition.id == *id)
                    .is_some_and(|definition| option_value_is_valid(definition, value))
            })
            .collect())
    }

    pub(crate) fn drain_events(&mut self) -> Vec<NetGameEvent> {
        if self.fatal_error.is_some() {
            self.events.clear();
            return Vec::new();
        }
        let mut events = std::mem::take(&mut self.events);
        // Reconcile active loops when the core would otherwise discard damage-only events.
        if events
            .iter()
            .all(|event| matches!(event, NetGameEvent::Weapon(WeaponEvent::Damage { .. })))
        {
            events.extend(
                self.active_world_loops
                    .borrow()
                    .values()
                    .cloned()
                    .map(NetGameEvent::Sound),
            );
        }
        events
    }

    pub(crate) fn state_hash(&self) -> u64 {
        let mut hash = StateHasher::new();
        hash.u64(1);
        hash.u64(self.sim.state_hash());
        hash.u64(self.gametype.state_hash());
        hash.u64(self.gametype_rng.state());
        hash.u64(self.config.seed);
        hash.u8(self.config.max_clients);
        hash.bool(self.config.flags.pure);
        hash.bool(self.config.flags.cheats);
        hash.bool(self.config.flags.instagib);
        hash_filter(&mut hash, &self.filter);
        hash.bool(self.movement_locked);
        hash.u64(self.unlocked_stats.len() as u64);
        for (&slot, stats) in &self.unlocked_stats {
            hash.u8(slot);
            hash_pmove_stats(&mut hash, stats);
        }
        hash.u64(self.cvars.len() as u64);
        for (key, value) in &self.cvars {
            hash.str(key);
            hash.str(value);
        }
        hash.u64(self.slots.len() as u64);
        for (&slot, record) in &self.slots {
            hash.u8(slot);
            hash.str(&record.name);
            hash.u8(slot_kind_tag(record.kind));
            hash.bool(record.last_cmd_seq.is_some());
            if let Some(seq) = record.last_cmd_seq {
                hash.u32(seq);
            }
            hash.bool(record.bot.is_some());
            if let Some(bot) = &record.bot {
                hash.u64(bot.state_hash());
            }
            hash.bool(record.bot_rng.is_some());
            if let Some(rng) = &record.bot_rng {
                hash.u64(rng.state());
            }
        }
        hash.u64(self.queued.len() as u64);
        for operation in &self.queued {
            hash_operation(&mut hash, operation);
        }
        let damage_events = self
            .pending_sim_events
            .iter()
            .filter(|event| matches!(event, SimEvent::Damage(_)))
            .count();
        hash.u64(damage_events as u64);
        for (index, event) in self.pending_sim_events.iter().enumerate() {
            if let SimEvent::Damage(request) = event {
                hash.u64(request.victim as u64);
                hash.bool(request.attacker.is_some());
                if let Some(attacker) = request.attacker {
                    hash.u64(attacker as u64);
                }
                hash.f32(request.amount);
                hash.u8(match request.cause {
                    qf_sim::combat::DamageCause::Weapon => 0,
                    qf_sim::combat::DamageCause::Blast => 1,
                    qf_sim::combat::DamageCause::Trigger => 2,
                    qf_sim::combat::DamageCause::Crush => 3,
                    qf_sim::combat::DamageCause::Telefrag => 4,
                    qf_sim::combat::DamageCause::World => 5,
                    qf_sim::combat::DamageCause::WorldFall => 6,
                    qf_sim::combat::DamageCause::WorldLava => 7,
                });
                if matches!(
                    request.cause,
                    DamageCause::WorldFall | DamageCause::WorldLava
                ) {
                    let revision = self
                        .pending_sim_event_revisions
                        .get(index)
                        .copied()
                        .flatten();
                    let current = self.slot_revisions.get(request.victim).copied();
                    hash.u8(match (revision, current) {
                        (Some(revision), Some(current)) if revision == current => 1,
                        (Some(_), Some(_)) => 2,
                        _ => 0,
                    });
                }
            }
        }
        hash.u64(self.pending_timers.len() as u64);
        for timer in &self.pending_timers {
            hash.u32(timer.id.0);
            hash.str(&timer.tag);
            hash.i64(timer.payload);
            hash.i64(timer.due_ms);
        }
        hash.u64(self.pending_bot_events.len() as u64);
        for event in &self.pending_bot_events {
            hash_net_event(&mut hash, event);
        }
        hash.finish()
    }
    pub(crate) fn slot_kind(&self, slot: SlotId) -> SlotKind {
        self.slots
            .get(&slot.as_u8())
            .map_or(SlotKind::Empty, |record| record.kind)
    }

    pub(crate) fn published_tick(&self) -> u32 {
        self.history.back().map_or(0, |frame| frame.tick)
    }

    fn fatal_error(&self) -> Option<ServerError> {
        self.fatal_error
            .as_ref()
            .map(|message| ServerError::new(message.clone()))
    }

    fn poison(&mut self, error: ServerError) -> ServerError {
        let message = error.to_string();
        self.fatal_error = Some(message.clone());
        self.queued.clear();
        self.pending_sim_events.clear();
        self.pending_sim_event_revisions.clear();
        self.pending_timers.clear();
        self.pending_bot_events.clear();
        self.events.clear();
        self.kill_candidates.clear();
        ServerError::new(message)
    }

    fn bump_slot_revision(&mut self, slot: u8) {
        let revision = &mut self.slot_revisions[usize::from(slot)];
        *revision = revision.wrapping_add(1);
    }

    fn validate_slot(&self, slot: SlotId) -> ServerResult<u8> {
        let id = slot.as_u8();
        if id >= self.config.max_clients {
            Err(ServerError::new("slot exceeds max_clients"))
        } else {
            Ok(id)
        }
    }

    fn effective_slot_kind(&self, slot: u8) -> SlotKind {
        let mut kind = self
            .slots
            .get(&slot)
            .map_or(SlotKind::Empty, |record| record.kind);
        for operation in &self.queued {
            match operation {
                QueuedOperation::AddHuman {
                    slot: candidate, ..
                } if *candidate == slot => kind = SlotKind::Human,
                QueuedOperation::AddBot {
                    slot: candidate, ..
                } if *candidate == slot => kind = SlotKind::Bot,
                QueuedOperation::Remove { slot: candidate } if *candidate == slot => {
                    kind = SlotKind::Empty
                }
                _ => {}
            }
        }
        kind
    }

    fn has_metadata_base(&self, base: u32, current: u32) -> bool {
        current >= base
            && current - base <= 256
            && self.history.iter().any(|frame| frame.tick == base)
    }

    fn with_gametype_access<R>(
        &mut self,
        attribution: Option<DamageAttribution>,
        read_only: bool,
        call: impl for<'a> FnOnce(&mut dyn GametypeProgram, &mut GametypeContext<'a>) -> ServerResult<R>,
    ) -> ServerResult<R> {
        self.with_gametype_access_for(None, attribution, read_only, false, call)
    }

    fn with_gametype_access_for<R>(
        &mut self,
        viewer_slot: Option<u8>,
        attribution: Option<DamageAttribution>,
        read_only: bool,
        disallow_player_spatial: bool,
        call: impl for<'a> FnOnce(&mut dyn GametypeProgram, &mut GametypeContext<'a>) -> ServerResult<R>,
    ) -> ServerResult<R> {
        let result = {
            let Self {
                sim,
                world,
                models,
                catalog,
                gametype_rng,
                cvars,
                pending_timers,
                events,
                slot_revisions,
                kill_candidates,
                movement_locked,
                gametype,
                filter,
                in_init,
                objective_sites,
                ..
            } = self;
            let mut access = GameAccess {
                sim,
                world: world.as_ref(),
                models: models.as_ref(),
                catalog,
                rng: gametype_rng,
                cvars,
                due_timers: pending_timers,
                emitted: events,
                slot_revisions,
                kill_candidates,
                attribution,
                movement_locked,
                read_only,
                viewer_slot,
                disallow_player_spatial,
                team_based: filter.team_based,
                in_init: *in_init,
                objective_sites,
            };
            let mut context = access.context();
            call(gametype.as_mut(), &mut context)
        };
        self.flush_kill_candidates();
        result
    }
    fn flush_kill_candidates(&mut self) {
        for (victim, attacker, weapon) in std::mem::take(&mut self.kill_candidates) {
            let event = NetGameEvent::KillFeed {
                attacker: attacker.and_then(|slot| SlotId::new(slot).ok()),
                victim: SlotId::new(victim).expect("validated kill victim slot"),
                weapon,
            };
            self.events.push(event);
        }
    }

    fn apply_pending_damage(&mut self) -> ServerResult<()> {
        let events = std::mem::take(&mut self.pending_sim_events);
        let revisions = std::mem::take(&mut self.pending_sim_event_revisions);
        for (index, event) in events.iter().enumerate() {
            let SimEvent::Damage(request) = event else {
                continue;
            };
            let Ok(victim) = u8::try_from(request.victim) else {
                continue;
            };
            if victim >= 64 {
                continue;
            }
            let world_effect = matches!(
                request.cause,
                DamageCause::WorldFall | DamageCause::WorldLava
            );
            if world_effect {
                let Some(Some(snapshot_revision)) = revisions.get(index).copied() else {
                    return Err(ServerError::new(
                        "world damage is missing its victim revision",
                    ));
                };
                if snapshot_revision != self.slot_revisions[usize::from(victim)] {
                    continue;
                }
                let Some(player) = self.sim.map().get_player(usize::from(victim)) else {
                    continue;
                };
                if !player.alive || !player.team.is_playing() || self.sim.noclip(victim) {
                    continue;
                }
            }
            let attacker = request
                .attacker
                .and_then(|slot| u8::try_from(slot).ok())
                .filter(|slot| *slot < 64);
            let weapon = events
                .iter()
                .find_map(|event| match event {
                    SimEvent::Weapon(WeaponEvent::Damage {
                        victim: source_victim,
                        attacker: source_attacker,
                        amount,
                        weapon,
                        ..
                    }) if *source_victim == request.victim
                        && Some(*source_attacker) == request.attacker
                        && amount.to_bits() == request.amount.to_bits() =>
                    {
                        Some(*weapon)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| {
                    attacker
                        .and_then(|slot| {
                            self.sim
                                .map()
                                .inventory(slot)
                                .and_then(|inventory| inventory.selected())
                        })
                        .unwrap_or(WeaponId::Gunblade)
                });
            let attribution = DamageAttribution { attacker, weapon };
            self.with_gametype_access(Some(attribution), false, |program, context| {
                program.on_damage(context, victim, attacker, request.amount, request.cause)
            })?;
        }
        Ok(())
    }

    fn apply_movement_locks(&mut self) {
        let slots = self.slots.keys().copied().collect::<Vec<_>>();
        for slot in slots {
            let locked = self
                .sim
                .map()
                .get_player(usize::from(slot))
                .is_some_and(|player| {
                    !player.team.is_spectator() && (self.movement_locked || !player.alive)
                });
            set_player_movement_locked(&mut self.sim, &mut self.unlocked_stats, slot, locked);
        }
    }

    fn collect_fire_permissions(
        &mut self,
    ) -> ServerResult<(BTreeMap<u8, bool>, BTreeMap<u8, HudValues>)> {
        self.gametype.begin_read_batch();
        let result = self.collect_fire_permissions_in_batch();
        self.gametype.end_read_batch();
        result
    }

    fn collect_fire_permissions_in_batch(
        &mut self,
    ) -> ServerResult<(BTreeMap<u8, bool>, BTreeMap<u8, HudValues>)> {
        let slots = self.slots.keys().copied().collect::<Vec<_>>();
        let mut permissions = BTreeMap::new();
        let mut huds = BTreeMap::new();
        for slot in slots {
            let hud = self.with_gametype_access_for(
                Some(slot),
                None,
                true,
                false,
                |program, context| program.hud(context, slot),
            )?;
            let allowed = self
                .sim
                .map()
                .get_player(usize::from(slot))
                .is_some_and(|player| {
                    hud_bool(&hud, "can_shoot")
                        && authoritative_can_shoot(&player, self.sim.noclip(slot))
                });
            permissions.insert(slot, allowed);
            huds.insert(slot, hud);
        }
        Ok((permissions, huds))
    }

    fn run_bots(
        &mut self,
        fire_permissions: &BTreeMap<u8, bool>,
        huds: &BTreeMap<u8, HudValues>,
    ) -> ServerResult<Option<u8>> {
        let queued_events = std::mem::take(&mut self.pending_bot_events);
        let mut observations = self
            .history
            .back()
            .map(|frame| frame.bots.clone())
            .unwrap_or_default();
        let movers = self.sim.map().mover_poses().to_vec();
        let dynamic_models = self.sim.dynamic_models();
        let mut projections = BTreeMap::new();
        for &slot in self.slots.keys() {
            let Some(player) = self.sim.map().get_player(usize::from(slot)) else {
                continue;
            };
            let Some(walk) = self.sim.map().player(slot).cloned() else {
                continue;
            };
            projections.insert(
                slot,
                PlayerProjection {
                    player,
                    walk,
                    noclip: self.sim.noclip(slot),
                },
            );
        }
        let verified_carrier_slot = find_verified_carrier_slot(huds, &projections);
        let strict_player_los = self.strict_player_los_matrix(&projections, &movers);
        for (&slot, snapshot) in &mut observations {
            let Some(recipient) = projections.get(&slot) else {
                continue;
            };
            let can_shoot = fire_permissions.get(&slot).copied().unwrap_or(false);
            let mut values = huds.get(&slot).cloned().unwrap_or_default();
            let mut objectives = self.with_gametype_access_for(
                Some(slot),
                None,
                true,
                false,
                |program, context| program.public_objectives(context, slot),
            )?;
            self.sanitize_bomb_observations(
                slot,
                recipient,
                &projections,
                &movers,
                &dynamic_models,
                verified_carrier_slot,
                &strict_player_los,
                &mut values,
                &mut objectives,
            );
            values.insert("can_shoot".into(), Value::Bool(can_shoot));
            snapshot
                .values
                .insert("can_shoot".into(), ScriptValue::Bool(can_shoot));
            snapshot.values.insert(
                "is_ready".into(),
                ScriptValue::Bool(hud_bool(&values, "ready")),
            );
            snapshot.values.insert(
                "can_ready".into(),
                ScriptValue::Bool(
                    !recipient.player.team.is_spectator()
                        && matches!(hud_string(&values, "match_state"), "warmup" | "countdown"),
                ),
            );
            snapshot
                .values
                .insert("hud".into(), ScriptValue::Map(bot_hud_map(&values)));
            snapshot.values.insert(
                "objectives".into(),
                ScriptValue::Array(objectives.iter().map(objective_script).collect()),
            );
        }
        let bot_slots = self
            .slots
            .iter()
            .filter(|(_, record)| record.kind == SlotKind::Bot)
            .map(|(&slot, _)| slot)
            .collect::<Vec<_>>();
        for &slot in &bot_slots {
            let Ok(recipient) = SlotId::new(slot) else {
                continue;
            };
            if !observations.contains_key(&slot) {
                continue;
            }
            let visible = self.filter_events_for_recipient(recipient, &queued_events);
            for event in &visible {
                let Some(snapshot) = observations.get(&slot) else {
                    continue;
                };
                let Some(record) = self.slots.get_mut(&slot) else {
                    continue;
                };
                let mut adapter = BotAdapter::new(
                    snapshot,
                    self.world.as_ref(),
                    self.models.as_ref(),
                    record.bot_rng.as_mut().expect("bot RNG"),
                );
                let mut context = adapter.context();
                record
                    .bot
                    .as_mut()
                    .expect("bot program")
                    .on_bot_event(&mut context, event)?;
                context.access.discard_decision();
            }
        }
        for slot in bot_slots {
            let Some(snapshot) = observations.get(&slot) else {
                continue;
            };
            let decision = {
                let Some(record) = self.slots.get_mut(&slot) else {
                    continue;
                };
                let mut adapter = BotAdapter::new(
                    snapshot,
                    self.world.as_ref(),
                    self.models.as_ref(),
                    record.bot_rng.as_mut().expect("bot RNG"),
                );
                let mut context = adapter.context();
                record
                    .bot
                    .as_mut()
                    .expect("bot program")
                    .tick_bot(&mut context)?
            };
            let decision = sanitize_decision(decision);
            for (name, args) in &decision.commands {
                if validate_bot_command(name, args).is_ok() {
                    self.queued.push_back(QueuedOperation::Command {
                        command: MatchCommand {
                            slot: SlotId::new(slot).expect("valid bot slot"),
                            name: name.clone(),
                            args: args.clone(),
                        },
                        result_id: None,
                    });
                }
            }
            self.submit_sanitized(
                slot,
                decision.walk,
                decision.weapon,
                fire_permissions.get(&slot).copied().unwrap_or(false),
            );
        }
        Ok(verified_carrier_slot)
    }
    fn apply_inputs(
        &mut self,
        inputs: &[MatchInput],
        fire_permissions: &BTreeMap<u8, bool>,
    ) -> ServerResult<()> {
        let mut selected: BTreeMap<u8, (u32, WalkCommand, PlayerInput)> = BTreeMap::new();
        for input in inputs {
            let slot = input.slot.as_u8();
            let Some(record) = self.slots.get(&slot) else {
                continue;
            };
            if record.kind != SlotKind::Human {
                continue;
            }
            let accepted = record
                .last_cmd_seq
                .is_none_or(|last| sequence_newer(input.cmd_seq, last));
            if !accepted {
                continue;
            }
            let replace = selected
                .get(&slot)
                .is_none_or(|(last, _, _)| sequence_newer(input.cmd_seq, *last));
            if replace {
                selected.insert(slot, (input.cmd_seq, input.walk, input.weapon));
            }
        }
        let selected_slots = selected
            .keys()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        for (slot, (sequence, walk, weapon)) in selected {
            if let Some(record) = self.slots.get_mut(&slot) {
                record.last_cmd_seq = Some(sequence);
            }
            self.submit_sanitized(
                slot,
                walk,
                weapon,
                fire_permissions.get(&slot).copied().unwrap_or(false),
            );
        }
        for (&slot, record) in &self.slots {
            if record.kind == SlotKind::Human && !selected_slots.contains(&slot) {
                let command = {
                    let player = self.sim.map().player(slot);
                    missing_walk_command(player, self.sim.noclip(slot))
                };
                self.sim.push_input(slot, command);
                self.sim.push_weapon_input(slot, PlayerInput::default());
            }
        }
        Ok(())
    }

    fn submit_sanitized(
        &mut self,
        slot: u8,
        walk: WalkCommand,
        weapon: PlayerInput,
        can_shoot: bool,
    ) {
        if !self.slots.contains_key(&slot) {
            return;
        }
        let prior_angles = self
            .sim
            .map()
            .player(slot)
            .map_or(ViewAngles::ZERO, |player| player.view_angles);
        let movement_locked = self
            .sim
            .map()
            .get_player(usize::from(slot))
            .is_some_and(|player| {
                !player.team.is_spectator() && (self.movement_locked || !player.alive)
            });
        let sanitized_walk = sanitize_walk(walk, prior_angles, movement_locked);
        let mut sanitized_weapon = weapon;
        sanitized_weapon.cycle = sanitized_weapon.cycle.clamp(-10, 10);
        if let Some(selected) = sanitized_weapon.select {
            let owned = self
                .sim
                .map()
                .inventory(slot)
                .is_some_and(|inventory| inventory.owns(selected));
            if !owned {
                sanitized_weapon.select = None;
            }
        }
        let allowed_to_fire = can_shoot
            && self
                .sim
                .map()
                .get_player(usize::from(slot))
                .is_some_and(|player| authoritative_can_shoot(&player, self.sim.noclip(slot)));
        if !allowed_to_fire {
            sanitized_weapon.fire = false;
        }
        self.sim.push_input(slot, sanitized_walk);
        self.sim.push_weapon_input(slot, sanitized_weapon);
    }

    fn publish_sim_events(&mut self, produced: &[SimEvent]) {
        for event in produced {
            match event {
                SimEvent::Weapon(event) => self.events.push(NetGameEvent::Weapon(event.clone())),
                SimEvent::Trigger(event) => self.events.push(NetGameEvent::Trigger(event.clone())),
                SimEvent::Pmove { slot, event } => {
                    let Some(walk) = self.sim.map().player(*slot) else {
                        continue;
                    };
                    let Ok(actor) = SlotId::new(*slot) else {
                        continue;
                    };
                    self.events.push(NetGameEvent::attributed_pmove(
                        actor,
                        *event,
                        walk.state.origin,
                    ));
                }
                SimEvent::Pickup { event, origin } => self.events.push(NetGameEvent::Pickup {
                    event: *event,
                    origin: *origin,
                }),
                SimEvent::Sound(event) => self.events.push(NetGameEvent::Sound(event.clone())),
                SimEvent::Killed {
                    victim, attacker, ..
                } => {
                    let Ok(victim) = u8::try_from(*victim) else {
                        continue;
                    };
                    if victim >= 64 {
                        continue;
                    }
                    let attacker = attacker
                        .and_then(|slot| u8::try_from(slot).ok())
                        .filter(|slot| *slot < 64);
                    let weapon = attacker
                        .and_then(|slot| {
                            self.sim
                                .map()
                                .inventory(slot)
                                .and_then(|inventory| inventory.selected())
                        })
                        .unwrap_or(WeaponId::Gunblade);
                    self.events.push(NetGameEvent::KillFeed {
                        attacker: attacker.and_then(|slot| SlotId::new(slot).ok()),
                        victim: SlotId::new(victim).expect("slot range checked"),
                        weapon,
                    });
                }
                SimEvent::Damage(_) => {}
            }
        }
    }

    fn trace_los(&self, start: Vec3, end: Vec3, movers: &[qf_sim::entities::MoverPose]) -> bool {
        self.trace_fraction(start, end, movers) >= 1.0
    }
}

fn visibility_hold_is_recent(tick: u32, last_visible_tick: u32) -> bool {
    tick.wrapping_sub(last_visible_tick) <= ROSTER_VISIBLE_HOLD_TICKS
}

fn find_verified_carrier_slot(
    huds: &BTreeMap<u8, HudValues>,
    players: &BTreeMap<u8, PlayerProjection>,
) -> Option<u8> {
    let mut carrying = players.iter().filter_map(|(&slot, projection)| {
        (projection.player.alive && huds.get(&slot).is_some_and(|hud| hud_bool(hud, "carrying")))
            .then_some(slot)
    });
    let slot = carrying.next()?;
    if carrying.next().is_some() {
        return None;
    }
    let projection = players.get(&slot)?;
    let hud = huds.get(&slot)?;
    matches!(hud.get("bomb_origin"), Some(Value::Vec3(origin)) if *origin == projection.player.origin)
        .then_some(slot)
}

fn segment_distance_squared(start: Vec3, end: Vec3, point: Vec3) -> f32 {
    let segment = end - start;
    let length_squared = segment.length_squared();
    let scale = if length_squared > 0.0 {
        ((point - start).dot(segment) / length_squared).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (start + segment * scale - point).length_squared()
}
fn sanitize_hud_string(values: &mut HudValues, key: &str, is_allowed: impl FnOnce(&str) -> bool) {
    let Some(value) = values.get(key) else {
        return;
    };
    let allowed = matches!(value, Value::Str(value) if is_allowed(value));
    if !allowed {
        values.insert(key.to_owned(), Value::Str(String::new()));
    }
}
fn option_value_is_valid(definition: &GametypeOptionDef, value: &str) -> bool {
    match definition.kind {
        OptionKind::Toggle => {
            matches!(value, "on" | "off")
                || definition
                    .choices
                    .iter()
                    .any(|choice| choice.value == value)
        }
        OptionKind::SingleSelect => definition
            .choices
            .iter()
            .any(|choice| choice.value == value),
        OptionKind::MultiSelect { count } => {
            let tokens = value.split_ascii_whitespace().collect::<Vec<_>>();
            tokens.len() == usize::from(count)
                && tokens
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == tokens.len()
                && tokens.iter().all(|token| {
                    definition
                        .choices
                        .iter()
                        .any(|choice| choice.value == *token)
                })
        }
    }
}
fn authoritative_can_shoot(player: &qf_sim::combat::player::Player, noclip: bool) -> bool {
    player.alive && player.team.is_playing() && !noclip
}

fn wire_stat(value: f32) -> i16 {
    if value.is_finite() {
        value.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16
    } else {
        0
    }
}

fn wire_hud(values: &HudValues, can_shoot: bool) -> GametypeHudWire {
    if hud_string(values, "gametype") != "bomb" {
        return GametypeHudWire::Freeplay { can_shoot };
    }
    GametypeHudWire::Bomb(BombHudWire {
        match_state: hud_string(values, "match_state").to_owned(),
        round_state: hud_string(values, "round_state").to_owned(),
        round: hud_i32(values, "round"),
        clock_ms: hud_i32(values, "clock_ms"),
        score: [
            hud_i32(values, "score_alpha"),
            hud_i32(values, "score_beta"),
        ],
        attacker: hud_bool(values, "attacker"),
        carrying: hud_bool(values, "carrying"),
        bomb: hud_string(values, "bomb").to_owned(),
        bomb_origin: match values.get("bomb_origin") {
            Some(Value::Vec3(value)) => Some(*value),
            _ => None,
        },
        site: hud_string(values, "site").to_owned(),
        plant_site: hud_string(values, "plant_site").to_owned(),
        progress: hud_f32(values, "progress").clamp(0.0, 1.0),
        winner: hud_i32(values, "winner").clamp(i8::MIN as i32, i8::MAX as i32) as i8,
        can_shoot,
        ready: hud_bool(values, "ready"),
        carrier_pref: hud_bool(values, "carrier_pref"),
        spectating: hud_bool(values, "spectating"),
    })
}

fn bot_hud_map(values: &HudValues) -> BTreeMap<String, ScriptValue> {
    const SCALAR_KEYS: &[&str] = &[
        "gametype",
        "match_state",
        "round_state",
        "round",
        "clock_ms",
        "score_alpha",
        "score_beta",
        "team",
        "attacker",
        "alive",
        "health",
        "armor",
        "carrying",
        "bomb",
        "site",
        "bomb_site",
        "plant_site",
        "progress",
        "winner",
        "can_shoot",
        "ready",
        "can_ready",
        "carrier_pref",
        "spectating",
        "kills",
        "deaths",
    ];
    values
        .iter()
        .filter(|(key, value)| {
            (SCALAR_KEYS.contains(&key.as_str()) && !matches!(value, Value::Vec3(_)))
                || (*key == "bomb_origin" && matches!(value, Value::Vec3(_)))
        })
        .map(|(key, value)| (key.clone(), value_script(value)))
        .collect()
}
fn hud_string<'a>(values: &'a HudValues, key: &str) -> &'a str {
    match values.get(key) {
        Some(Value::Str(value)) => value,
        _ => "",
    }
}
fn hud_bool(values: &HudValues, key: &str) -> bool {
    matches!(values.get(key), Some(Value::Bool(true)))
}
fn hud_i32(values: &HudValues, key: &str) -> i32 {
    match values.get(key) {
        Some(Value::Int(value)) => (*value).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        Some(Value::Float(value)) if value.is_finite() => value
            .round()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
            as i32,
        _ => 0,
    }
}
fn hud_f32(values: &HudValues, key: &str) -> f32 {
    match values.get(key) {
        Some(Value::Float(value)) => *value as f32,
        Some(Value::Int(value)) => *value as f32,
        _ => 0.0,
    }
}
fn value_script(value: &Value) -> ScriptValue {
    match value {
        Value::Int(value) => ScriptValue::Int(*value),
        Value::Float(value) => ScriptValue::Float(*value),
        Value::Bool(value) => ScriptValue::Bool(*value),
        Value::Str(value) => ScriptValue::String(value.clone()),
        Value::Vec3(value) => vec3_script(*value),
    }
}
fn vec3_script(value: Vec3) -> ScriptValue {
    ScriptValue::Array(
        value
            .to_array()
            .into_iter()
            .map(|v| ScriptValue::Float(f64::from(v)))
            .collect(),
    )
}
fn objective_script(value: &ObjectiveMarker) -> ScriptValue {
    let mut fields = BTreeMap::new();
    fields.insert("kind".into(), ScriptValue::String(value.kind.clone()));
    fields.insert("label".into(), ScriptValue::String(value.label.clone()));
    fields.insert("origin".into(), vec3_script(value.origin));
    ScriptValue::Map(fields)
}

fn sequence_newer(candidate: u32, previous: u32) -> bool {
    candidate != previous && candidate.wrapping_sub(previous) < (1_u32 << 31)
}

fn neutral_missing_walk_view_angles(player: &WalkPlayer) -> ViewAngles {
    let replay_entity = std::array::from_fn(|index| {
        let authority_short = angle_to_short(player.state.view_angles[index]) as i16;
        let replay_short = authority_short.wrapping_sub(player.state.delta_angles[index]);
        short_to_angle(replay_short)
    });
    Angles::from_array(replay_entity).to_view()
}

fn missing_walk_command(player: Option<&WalkPlayer>, noclip: bool) -> WalkCommand {
    let view_angles = if noclip {
        player.map_or(ViewAngles::ZERO, |player| player.view_angles)
    } else {
        player.map_or(ViewAngles::ZERO, neutral_missing_walk_view_angles)
    };
    WalkCommand {
        forward: 0.0,
        right: 0.0,
        up: 0.0,
        special: false,
        zoom: false,
        view_angles,
    }
}

fn sanitize_walk(mut command: WalkCommand, fallback: ViewAngles, locked: bool) -> WalkCommand {
    if ![
        command.forward,
        command.right,
        command.up,
        command.view_angles.pitch,
        command.view_angles.yaw,
        command.view_angles.roll,
    ]
    .into_iter()
    .all(f32::is_finite)
    {
        command = WalkCommand {
            view_angles: fallback,
            ..WalkCommand::default()
        };
    }
    command.forward = command.forward.clamp(-1.0, 1.0);
    command.right = command.right.clamp(-1.0, 1.0);
    command.up = command.up.clamp(-1.0, 1.0);
    command.view_angles.pitch = command.view_angles.pitch.clamp(-90.0, 90.0);
    command.view_angles.yaw = command.view_angles.yaw.clamp(-36_000.0, 36_000.0);
    command.view_angles.roll = command.view_angles.roll.clamp(-360.0, 360.0);
    if locked {
        command.up = command.up.min(0.0);
        command.special = false;
    }
    command
}

fn sanitize_decision(decision: BotDecision) -> BotDecision {
    let walk = &decision.walk;
    let valid = [
        walk.forward,
        walk.right,
        walk.up,
        walk.view_angles.pitch,
        walk.view_angles.yaw,
        walk.view_angles.roll,
    ]
    .into_iter()
    .all(f32::is_finite)
        && (-1.0..=1.0).contains(&walk.forward)
        && (-1.0..=1.0).contains(&walk.right)
        && (-1.0..=1.0).contains(&walk.up)
        && (-90.0..=90.0).contains(&walk.view_angles.pitch)
        && f64::from(walk.view_angles.yaw).abs() <= 36_000.0
        && walk.view_angles.roll.abs() <= 360.0
        && decision.weapon.cycle.unsigned_abs() <= 10
        && decision.commands.len() <= 8;
    if !valid {
        return BotDecision::neutral();
    }
    decision
}

fn validate_name(name: &str) -> ServerResult<()> {
    if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
        Err(ServerError::new(
            "player name must contain 1..=64 non-control bytes",
        ))
    } else {
        Ok(())
    }
}

fn default_cvars(instagib: bool, knockback: KnockbackScales) -> BTreeMap<String, String> {
    let mut cvars: BTreeMap<_, _> = [
        ("g_bomb_roundtime", "60"),
        ("g_bomb_bombtimer", "30"),
        ("g_bomb_armtime", "4"),
        ("g_bomb_defusetime", "7"),
        ("g_bomb_carriers", "1"),
        ("g_bomb_spawnprotection", "3"),
        ("g_scorelimit", "16"),
        ("g_timelimit", "0"),
        ("g_allow_falldamage", "1"),
        ("g_instagib", if instagib { "1" } else { "0" }),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect();
    cvars.insert(
        "g_knockback_scale".to_owned(),
        format!("{:?}", knockback.global()),
    );
    cvars.insert(
        "g_self_knockback".to_owned(),
        format!("{:?}", knockback.self_knockback()),
    );
    cvars
}

fn slot_kind_tag(kind: SlotKind) -> u8 {
    match kind {
        SlotKind::Empty => 0,
        SlotKind::Human => 1,
        SlotKind::Bot => 2,
    }
}

fn hash_operation(hash: &mut StateHasher, operation: &QueuedOperation) {
    match operation {
        QueuedOperation::AddHuman { slot, name, team } => {
            hash.u8(1);
            hash.u8(*slot);
            hash.str(name);
            hash.u8(team.index() as u8);
        }
        QueuedOperation::AddBot { slot, name, bot } => {
            hash.u8(2);
            hash.u8(*slot);
            hash.str(name);
            hash.u64(bot.state_hash());
        }
        QueuedOperation::Remove { slot } => {
            hash.u8(3);
            hash.u8(*slot);
        }
        QueuedOperation::Rename { slot, name } => {
            hash.u8(6);
            hash.u8(*slot);
            hash.str(name);
        }
        QueuedOperation::Command { command, .. } => {
            hash.u8(4);
            hash.u8(command.slot.as_u8());
            hash.str(&command.name);
            hash.str(&command.args);
        }
        QueuedOperation::ToggleNoclip { slot, .. } => {
            hash.u8(7);
            hash.u8(*slot);
        }
        QueuedOperation::StartMatch => hash.u8(5),
    }
}

fn hash_filter(hash: &mut StateHasher, filter: &MapSpawnFilter) {
    hash.str(&filter.mode_tag);
    hash.bool(filter.team_based);
    hash.bool(filter.spawn_pickups);
    hash.i64(i64::from(filter.max_players_in_team));
}

fn hash_pmove_stats(hash: &mut StateHasher, stats: &PmoveStats) {
    hash.u32(stats.features);
    hash.i64(i64::from(stats.no_user_control));
    hash.i64(i64::from(stats.knockback));
    hash.i64(i64::from(stats.crouch_time));
    hash.i64(i64::from(stats.zoom_time));
    hash.i64(i64::from(stats.dash_time));
    hash.i64(i64::from(stats.wall_jump_time));
    hash.i64(i64::from(stats.no_auto_attack));
    hash.i64(i64::from(stats.stun));
    hash.i64(i64::from(stats.max_speed));
    hash.i64(i64::from(stats.jump_speed));
    hash.i64(i64::from(stats.dash_speed));
    hash.i64(i64::from(stats.forward_time));
    hash.i64(i64::from(stats.crouch_slide_time));
}

fn hash_net_event(hash: &mut StateHasher, event: &NetGameEvent) {
    let message = S2CReliable::Events {
        server_tick: 0,
        events: vec![event.clone()],
    };
    let mut encoded = [0_u8; qf_protocol::types::MAX_RELIABLE_MESSAGE];
    let length = <S2CReliable as qf_protocol::driver::ReliableWire>::encode(&message, &mut encoded)
        .expect("one authoritative event must fit the reliable wire format");
    hash.u64(length as u64);
    hash.bytes(&encoded[..length]);
}
struct StateHasher(u64);
impl StateHasher {
    fn new() -> Self {
        Self(0xCBF2_9CE4_8422_2325)
    }
    fn bytes(&mut self, values: &[u8]) {
        for byte in values {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
    fn u8(&mut self, value: u8) {
        self.bytes(&[value]);
    }
    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }
    fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }
    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }
    fn i64(&mut self, value: i64) {
        self.bytes(&value.to_le_bytes());
    }
    fn f32(&mut self, value: f32) {
        self.u32(value.to_bits());
    }
    fn str(&mut self, value: &str) {
        self.u64(value.len() as u64);
        self.bytes(value.as_bytes());
    }
    fn finish(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BotSnapshotProjection, PlayerProjection, SimEvent, missing_walk_command, sanitize_decision,
        sanitize_walk,
    };
    use crate::bot::{BotContext, BotDecision, BotProgram, RhaiBotHost};
    use crate::gametype::{HudValues, RhaiGametypeHost, ScriptValue};
    use crate::{ServerConfig, ServerMatch, ServerResult};
    use qf_content::bsp::entities::Entity;
    use qf_math::{Angles, Vec3, ViewAngles};
    use qf_protocol::{NetGameEvent, ServerFlags, SlotId};
    use qf_sim::combat::{Projectile, Team, WeaponId};
    use qf_sim::entities::BrushModels;
    use qf_sim::movement::pmove::{PmTrace, PmoveWorld};
    use qf_sim::movement::walk::{WalkCommand, WalkPlayer};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct VisibilityWorld {
        blocked: Arc<std::sync::atomic::AtomicBool>,
    }

    impl PmoveWorld for VisibilityWorld {
        fn trace(
            &self,
            start: Vec3,
            mins: Vec3,
            maxs: Vec3,
            end: Vec3,
            _contents_mask: u32,
        ) -> PmTrace {
            if !self.blocked.load(std::sync::atomic::Ordering::Relaxed)
                || mins != Vec3::ZERO
                || maxs != Vec3::ZERO
            {
                return PmTrace::miss(end);
            }
            let in_wall = |point: Vec3| {
                (400.0..=450.0).contains(&point[0])
                    && (-128.0..=128.0).contains(&point[1])
                    && (0.0..=180.0).contains(&point[2])
            };
            if in_wall(start) {
                let mut trace = PmTrace::miss(start);
                trace.fraction = 0.0;
                trace.start_solid = true;
                trace.contents = qf_sim::movement::pmove::CONTENTS_SOLID;
                return trace;
            }
            let dx = end[0] - start[0];
            if dx == 0.0 {
                return PmTrace::miss(end);
            }
            let fraction = (400.0 - start[0]) / dx;
            if !(0.0..=1.0).contains(&fraction) {
                return PmTrace::miss(end);
            }
            let point = start.lerp(end, fraction);
            if !in_wall(point) {
                return PmTrace::miss(end);
            }
            let mut trace = PmTrace::miss(point);
            trace.fraction = fraction;
            trace.contents = qf_sim::movement::pmove::CONTENTS_SOLID;
            trace
        }

        fn point_contents(&self, _point: Vec3) -> u32 {
            0
        }
    }

    impl BrushModels for VisibilityWorld {
        fn model_bounds(&self, index: usize) -> Option<(Vec3, Vec3)> {
            (index == 9).then_some((Vec3::new(0.0, -24.0, 0.0), Vec3::new(50.0, 24.0, 128.0)))
        }

        fn box_touches_model(
            &self,
            _index: usize,
            _origin: Vec3,
            _mins: Vec3,
            _maxs: Vec3,
        ) -> bool {
            false
        }
    }
    #[derive(Default)]
    struct EmptyWorld;

    impl PmoveWorld for EmptyWorld {
        fn trace(
            &self,
            _start: Vec3,
            _mins: Vec3,
            _maxs: Vec3,
            end: Vec3,
            _contents_mask: u32,
        ) -> PmTrace {
            PmTrace::miss(end)
        }
        fn point_contents(&self, _point: Vec3) -> u32 {
            0
        }
    }

    impl BrushModels for EmptyWorld {
        fn model_bounds(&self, _index: usize) -> Option<(Vec3, Vec3)> {
            None
        }
        fn box_touches_model(
            &self,
            _index: usize,
            _origin: Vec3,
            _mins: Vec3,
            _maxs: Vec3,
        ) -> bool {
            false
        }
    }

    const SPATIAL_PRIVACY_SCRIPT: &str = r#"
        fn spawn_filter() { #{ mode_tag: "spatial-privacy", team_based: true, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            if id == 1 { g.spawn_at(id, [800.0, 0.0, 24.0], 180.0); }
            else { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
            g.set_health(id, 100.0);
        }
        fn hud(g, id) { #{ can_shoot: false } }
    "#;

    fn spatial_privacy_match(world: Arc<VisibilityWorld>) -> ServerMatch {
        let game_type = RhaiGametypeHost::compile(SPATIAL_PRIVACY_SCRIPT).unwrap();
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 0xD_01,
                max_clients: 4,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        game.add_bot(
            SlotId::new(2).unwrap(),
            "bot-viewer".into(),
            Box::new(RhaiBotHost::compile("fn init_bot(b) { } fn tick_bot(b) { }").unwrap()),
        )
        .unwrap();
        game.add_human(SlotId::new(0).unwrap(), "human-viewer".into(), Team::Alpha)
            .unwrap();
        game.add_human(SlotId::new(1).unwrap(), "source".into(), Team::Alpha)
            .unwrap();
        game.add_human(SlotId::new(3).unwrap(), "spectator".into(), Team::Spectator)
            .unwrap();
        game.tick(&[]).unwrap();
        game
    }

    fn spatial_test_players(game: &ServerMatch) -> BTreeMap<u8, PlayerProjection> {
        (0_u8..4)
            .map(|slot| {
                (
                    slot,
                    PlayerProjection {
                        player: game
                            .inner
                            .sim
                            .map()
                            .get_player(usize::from(slot))
                            .expect("test player"),
                        walk: game
                            .inner
                            .sim
                            .map()
                            .player(slot)
                            .expect("test walk player")
                            .clone(),
                        noclip: game.inner.sim.noclip(slot),
                    },
                )
            })
            .collect()
    }

    fn spatial_event(origin: Vec3) -> Vec<NetGameEvent> {
        vec![
            NetGameEvent::Explosion { origin },
            NetGameEvent::Sound(qf_sim::sound::SoundEvent::Play {
                sound: qf_sim::sound::SoundName::Path("sounds/world/test".into()),
                position: qf_sim::sound::SoundPosition::World {
                    origin,
                    attenuation: 1.0,
                },
                volume: 1.0,
                channel: qf_sim::sound::SoundChannel::Auto,
            }),
            NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
                key: 77,
                sound: qf_sim::sound::SoundName::Path("sounds/world/loop".into()),
                position: qf_sim::sound::SoundPosition::World {
                    origin,
                    attenuation: 1.0,
                },
                volume: 1.0,
            }),
            NetGameEvent::Pickup {
                event: qf_sim::combat::pickups::PickupEvent::PickedUp {
                    pickup: 11,
                    item: qf_sim::combat::items::ItemId(0),
                    player: 1,
                },
                origin,
            },
            NetGameEvent::Pickup {
                event: qf_sim::combat::pickups::PickupEvent::Respawned {
                    pickup: 11,
                    item: qf_sim::combat::items::ItemId(0),
                },
                origin,
            },
            NetGameEvent::Announcement {
                text: "public state".into(),
            },
            NetGameEvent::Sound(qf_sim::sound::SoundEvent::Play {
                sound: qf_sim::sound::SoundName::Path("sounds/world/local".into()),
                position: qf_sim::sound::SoundPosition::Local,
                volume: 1.0,
                channel: qf_sim::sound::SoundChannel::Auto,
            }),
            NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
                key: 88,
                sound: qf_sim::sound::SoundName::Path("sounds/world/local-loop".into()),
                position: qf_sim::sound::SoundPosition::Local,
                volume: 1.0,
            }),
            NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop { key: 77 }),
        ]
    }

    fn world_loop_start(origin: Vec3) -> NetGameEvent {
        NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
            key: 77,
            sound: qf_sim::sound::SoundName::Path("sounds/world/loop".into()),
            position: qf_sim::sound::SoundPosition::World {
                origin,
                attenuation: 1.0,
            },
            volume: 1.0,
        })
    }

    fn loop_start_count(events: &[NetGameEvent], key: u32) -> usize {
        events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
                        key: found,
                        position: qf_sim::sound::SoundPosition::World { .. },
                        ..
                    }) if *found == key
                )
            })
            .count()
    }

    fn loop_stop_count(events: &[NetGameEvent], key: u32) -> usize {
        events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop { key: found })
                        if *found == key
                )
            })
            .count()
    }

    const LOOP_TEST_SCRIPT: &str = r#"
        fn spawn_filter() { #{ mode_tag: "loop-test", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
        fn hud(g, id) { #{ can_shoot: false } }
    "#;

    fn loop_test_entity(properties: &[(&str, &str)]) -> Entity {
        Entity {
            properties: properties
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
        }
    }

    fn loop_test_match(world: Arc<VisibilityWorld>, entities: &[Entity]) -> ServerMatch {
        let game_type = RhaiGametypeHost::compile(LOOP_TEST_SCRIPT).unwrap();
        ServerMatch::with_world(
            ServerConfig {
                seed: 0xD_77,
                max_clients: 4,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            entities,
            &[],
            Box::new(game_type),
        )
        .unwrap()
    }

    #[derive(Clone)]
    struct LoopEventRecorder(Arc<Mutex<Vec<NetGameEvent>>>);

    impl BotProgram for LoopEventRecorder {
        fn init_bot(&mut self, _bot: &mut BotContext<'_>) -> ServerResult<()> {
            Ok(())
        }

        fn tick_bot(&mut self, _bot: &mut BotContext<'_>) -> ServerResult<BotDecision> {
            Ok(BotDecision::neutral())
        }

        fn on_bot_event(
            &mut self,
            _bot: &mut BotContext<'_>,
            event: &NetGameEvent,
        ) -> ServerResult<()> {
            if matches!(
                event,
                NetGameEvent::Sound(
                    qf_sim::sound::SoundEvent::LoopStart { .. }
                        | qf_sim::sound::SoundEvent::LoopStop { .. }
                )
            ) {
                self.0.lock().unwrap().push(event.clone());
            }
            Ok(())
        }

        fn state_hash(&self) -> u64 {
            0
        }
    }
    fn spatial_event_count(events: &[NetGameEvent]) -> usize {
        events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    NetGameEvent::Explosion { .. }
                        | NetGameEvent::Pickup { .. }
                        | NetGameEvent::Sound(
                            qf_sim::sound::SoundEvent::Play {
                                position: qf_sim::sound::SoundPosition::World { .. },
                                ..
                            } | qf_sim::sound::SoundEvent::LoopStart {
                                position: qf_sim::sound::SoundPosition::World { .. },
                                ..
                            }
                        )
                )
            })
            .count()
    }

    fn bot_projectile_count(snapshot: &super::BotSnapshot) -> usize {
        match snapshot.values.get("visible_projectiles") {
            Some(ScriptValue::Array(projectiles)) => projectiles.len(),
            _ => panic!("bot snapshot contains visible_projectiles"),
        }
    }

    #[test]
    fn spatial_events_require_recipient_visibility_but_keep_public_state_and_loop_stops() {
        let world = Arc::new(VisibilityWorld::default());
        let game = spatial_privacy_match(world.clone());
        let hidden_origin = Vec3::new(800.0, 0.0, 24.0);
        let events = spatial_event(hidden_origin);
        world
            .blocked
            .store(true, std::sync::atomic::Ordering::Relaxed);

        for (slot, kind) in [(0, "human"), (2, "bot")] {
            let recipient = SlotId::new(slot).unwrap();
            let filtered = game.inner.filter_events_for_recipient(recipient, &events);
            assert!(
                spatial_event_count(&filtered) == 0,
                "hidden world coordinates and pickup identity are withheld from {kind} recipients"
            );
            assert!(filtered.iter().any(|event| matches!(
                event,
                NetGameEvent::Announcement { text } if text == "public state"
            )));
            assert!(filtered.iter().any(|event| matches!(
                event,
                NetGameEvent::Sound(qf_sim::sound::SoundEvent::Play {
                    position: qf_sim::sound::SoundPosition::Local,
                    ..
                })
            )));
            assert!(filtered.iter().any(|event| matches!(
                event,
                NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop { key: 77 })
            )));
            assert!(filtered.iter().any(|event| matches!(
                event,
                NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
                    key: 88,
                    position: qf_sim::sound::SoundPosition::Local,
                    ..
                })
            )));
        }

        let actor_events = game
            .inner
            .filter_events_for_recipient(SlotId::new(1).unwrap(), &events);
        assert!(
            spatial_event_count(&actor_events) == 5,
            "the source retains local events"
        );
        let spectator_events = game
            .inner
            .filter_events_for_recipient(SlotId::new(3).unwrap(), &events);
        assert!(
            spatial_event_count(&spectator_events) == 5,
            "spectators retain world events"
        );

        let identity_only = NetGameEvent::Pickup {
            event: qf_sim::combat::pickups::PickupEvent::PickedUp {
                pickup: 12,
                item: qf_sim::combat::items::ItemId(0),
                player: 1,
            },
            origin: Vec3::new(100.0, 0.0, 24.0),
        };
        for slot in [0, 2] {
            assert!(
                game.inner
                    .filter_events_for_recipient(
                        SlotId::new(slot).unwrap(),
                        std::slice::from_ref(&identity_only)
                    )
                    .is_empty(),
                "a visible pickup origin does not authorize a hidden picker identity"
            );
        }

        world
            .blocked
            .store(false, std::sync::atomic::Ordering::Relaxed);
        for slot in [0, 2] {
            let filtered = game
                .inner
                .filter_events_for_recipient(SlotId::new(slot).unwrap(), &events);
            assert!(
                spatial_event_count(&filtered) == 5,
                "clear LOS exposes spatial events"
            );
        }
    }

    #[test]
    fn active_world_loops_resynchronize_across_visibility_for_humans_and_bots() {
        let world = Arc::new(VisibilityWorld::default());
        let mut game = spatial_privacy_match(world.clone());
        let _ = game.inner.drain_events();
        let start = world_loop_start(Vec3::new(800.0, 0.0, 24.0));
        let recipients = [SlotId::new(0).unwrap(), SlotId::new(2).unwrap()];
        let initial_hash = game.inner.state_hash();
        world
            .blocked
            .store(true, std::sync::atomic::Ordering::Relaxed);

        for recipient in recipients {
            let hidden = game
                .inner
                .filter_events_for_recipient(recipient, std::slice::from_ref(&start));
            assert_eq!(loop_start_count(&hidden, 77), 0);
        }
        assert_eq!(game.inner.state_hash(), initial_hash);

        let authoritative_snapshot = game.inner.drain_events();
        assert_eq!(loop_start_count(&authoritative_snapshot, 77), 1);
        world
            .blocked
            .store(false, std::sync::atomic::Ordering::Relaxed);
        for recipient in recipients {
            let visible = game
                .inner
                .filter_events_for_recipient(recipient, &authoritative_snapshot);
            assert_eq!(loop_start_count(&visible, 77), 1);
            let duplicate = game
                .inner
                .filter_events_for_recipient(recipient, &authoritative_snapshot);
            assert_eq!(loop_start_count(&duplicate, 77), 0);
            assert_eq!(loop_stop_count(&duplicate, 77), 0);
        }
        assert_eq!(game.inner.state_hash(), initial_hash);

        world
            .blocked
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let still_active = game.inner.drain_events();
        for recipient in recipients {
            let hidden_again = game
                .inner
                .filter_events_for_recipient(recipient, &still_active);
            assert_eq!(loop_start_count(&hidden_again, 77), 0);
            assert_eq!(loop_stop_count(&hidden_again, 77), 1);
        }

        let stop = NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop { key: 77 });
        for recipient in recipients {
            let stopped = game
                .inner
                .filter_events_for_recipient(recipient, std::slice::from_ref(&stop));
            assert_eq!(loop_stop_count(&stopped, 77), 1);
        }
        assert_eq!(game.inner.state_hash(), initial_hash);
    }

    #[test]
    fn late_join_receives_an_already_active_visible_world_loop() {
        let world = Arc::new(VisibilityWorld::default());
        let mut game = spatial_privacy_match(world.clone());
        let start = world_loop_start(Vec3::new(800.0, 0.0, 24.0));
        let viewer = SlotId::new(0).unwrap();
        let first = game
            .inner
            .filter_events_for_recipient(viewer, std::slice::from_ref(&start));
        assert_eq!(loop_start_count(&first, 77), 1);

        game.remove(viewer).unwrap();
        game.tick(&[]).unwrap();
        game.add_human(viewer, "late-viewer".into(), Team::Alpha)
            .unwrap();
        game.tick(&[]).unwrap();
        let joined = game.inner.filter_events_for_recipient(viewer, &[]);
        assert_eq!(loop_start_count(&joined, 77), 1);
    }

    #[test]
    fn active_world_loop_tracks_mover_door_open_and_close_for_human_and_bot() {
        let world = Arc::new(VisibilityWorld::default());
        let entities = [
            loop_test_entity(&[("classname", "worldspawn")]),
            loop_test_entity(&[
                ("classname", "func_door"),
                ("model", "*9"),
                ("targetname", "loop-door"),
                ("origin", "400 0 0"),
                ("angle", "90"),
                ("speed", "1000"),
                ("wait", "0.08"),
                ("lip", "-100"),
            ]),
        ];
        let mut game = loop_test_match(world.clone(), &entities);
        game.add_human(SlotId::new(0).unwrap(), "human-viewer".into(), Team::Alpha)
            .unwrap();
        game.add_bot(
            SlotId::new(2).unwrap(),
            "bot-viewer".into(),
            Box::new(RhaiBotHost::compile("fn init_bot(b) { } fn tick_bot(b) { }").unwrap()),
        )
        .unwrap();
        game.tick(&[]).unwrap();

        let start = world_loop_start(Vec3::new(800.0, 0.0, 24.0));
        let recipients = [SlotId::new(0).unwrap(), SlotId::new(2).unwrap()];
        for recipient in recipients {
            let hidden = game
                .inner
                .filter_events_for_recipient(recipient, std::slice::from_ref(&start));
            assert_eq!(loop_start_count(&hidden, 77), 0);
        }

        let mut time_ms = i64::try_from(game.inner.sim.map().tick())
            .expect("test tick fits i64")
            .saturating_mul(8);
        assert!(game.inner.sim.map_mut().activate(1, time_ms));
        let mut starts = [0; 2];
        let mut stops = [0; 2];
        for _ in 1..=80 {
            time_ms += 8;
            game.inner
                .sim
                .map_mut()
                .step_movers(world.as_ref(), world.as_ref(), time_ms, None);
            for (index, recipient) in recipients.into_iter().enumerate() {
                let projected = game.inner.filter_events_for_recipient(recipient, &[]);
                starts[index] += loop_start_count(&projected, 77);
                stops[index] += loop_stop_count(&projected, 77);
            }
            if starts == [1, 1] && stops == [1, 1] {
                break;
            }
        }
        assert_eq!(
            starts,
            [1, 1],
            "opening the mover authorizes both recipients"
        );
        assert_eq!(stops, [1, 1], "closing the mover revokes both recipients");
    }

    #[test]
    fn bot_receives_visibility_resync_without_a_new_loop_event() {
        let world = Arc::new(VisibilityWorld::default());
        let mut game = loop_test_match(world.clone(), &[]);
        let received = Arc::new(Mutex::new(Vec::new()));
        game.add_human(SlotId::new(0).unwrap(), "human".into(), Team::Alpha)
            .unwrap();
        game.add_bot(
            SlotId::new(2).unwrap(),
            "recorder".into(),
            Box::new(LoopEventRecorder(received.clone())),
        )
        .unwrap();
        game.tick(&[]).unwrap();
        world
            .blocked
            .store(true, std::sync::atomic::Ordering::Relaxed);
        game.inner
            .pending_bot_events
            .push(world_loop_start(Vec3::new(800.0, 0.0, 24.0)));
        game.tick(&[]).unwrap();
        assert!(received.lock().unwrap().is_empty());

        world
            .blocked
            .store(false, std::sync::atomic::Ordering::Relaxed);
        game.tick(&[]).unwrap();
        assert_eq!(loop_start_count(&received.lock().unwrap(), 77), 1);
        game.tick(&[]).unwrap();
        assert_eq!(loop_start_count(&received.lock().unwrap(), 77), 1);
    }

    #[test]
    fn bomb_round_reset_clears_active_and_recipient_loop_state() {
        let world = Arc::new(VisibilityWorld::default());
        let game = spatial_privacy_match(world);
        let mut previous = game.inner.history.back().unwrap().clone();
        let mut current = previous.clone();
        previous.hud = vec![(
            SlotId::new(0).unwrap(),
            qf_protocol::GametypeHudWire::Bomb(qf_protocol::BombHudWire {
                match_state: "playing".into(),
                round_state: "round".into(),
                round: 4,
                clock_ms: 0,
                score: [0, 0],
                attacker: false,
                carrying: false,
                bomb: "idle".into(),
                bomb_origin: None,
                site: String::new(),
                plant_site: String::new(),
                progress: 0.0,
                winner: -1,
                can_shoot: false,
                ready: false,
                carrier_pref: false,
                spectating: false,
            }),
        )];
        current.hud = vec![(
            SlotId::new(0).unwrap(),
            qf_protocol::GametypeHudWire::Bomb(qf_protocol::BombHudWire {
                match_state: "playing".into(),
                round_state: "pre".into(),
                round: 5,
                clock_ms: 0,
                score: [0, 0],
                attacker: false,
                carrying: false,
                bomb: "idle".into(),
                bomb_origin: None,
                site: String::new(),
                plant_site: String::new(),
                progress: 0.0,
                winner: -1,
                can_shoot: false,
                ready: false,
                carrier_pref: false,
                spectating: false,
            }),
        )];
        assert!(super::bomb_round_reset(&previous, &current));
        current.hud = vec![(
            SlotId::new(0).unwrap(),
            qf_protocol::GametypeHudWire::Freeplay { can_shoot: false },
        )];
        assert!(!super::bomb_round_reset(&previous, &current));

        let NetGameEvent::Sound(loop_event) = world_loop_start(Vec3::new(800.0, 0.0, 24.0)) else {
            unreachable!()
        };
        game.inner
            .active_world_loops
            .borrow_mut()
            .insert(77, loop_event.clone());
        game.inner
            .authorized_active_loops
            .borrow_mut()
            .insert(0, BTreeMap::from([(77, loop_event)]));
        let stops = game.inner.clear_active_world_loops();
        assert_eq!(loop_stop_count(&stops, 77), 1);
        assert!(game.inner.active_world_loops.borrow().is_empty());
        assert!(game.inner.authorized_active_loops.borrow().is_empty());
    }

    #[test]
    fn projectile_snapshots_require_strict_los_for_humans_and_bots() {
        let world = Arc::new(VisibilityWorld::default());
        let game = spatial_privacy_match(world.clone());
        let players = spatial_test_players(&game);
        let projectile = Projectile {
            id: 901,
            owner: 1,
            weapon: WeaponId::RocketLauncher,
            origin: Vec3::new(800.0, 0.0, 24.0),
            velocity: Vec3::new(100.0, 0.0, 0.0),
            age_ms: 0,
        };
        let projectiles = [projectile.clone()];
        let slots = [0, 1, 2, 3];
        let hud = HudValues::default();
        let bot_count = |movers: &[qf_sim::entities::MoverPose]| {
            let snapshot = game.inner.make_bot_snapshot(BotSnapshotProjection {
                slot: 2,
                owner: &players[&2],
                players: &players,
                hud: &hud,
                objectives: &[],
                projectiles: &projectiles,
                movers,
            });
            bot_projectile_count(&snapshot)
        };
        let recipient_has_projectile = |views: &[(SlotId, Vec<Projectile>)], slot: u8| {
            views.iter().any(|(recipient, visible)| {
                recipient.as_u8() == slot && visible.iter().any(|value| value.id == projectile.id)
            })
        };

        world
            .blocked
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let hidden = game
            .inner
            .project_projectile_views(&slots, &players, &projectiles, &[]);
        assert!(
            !recipient_has_projectile(&hidden, 0),
            "wall hides it from a human teammate"
        );
        assert!(
            !recipient_has_projectile(&hidden, 2),
            "wall hides it from a bot teammate"
        );
        assert!(
            recipient_has_projectile(&hidden, 1),
            "the owner retains its projectile"
        );
        assert!(
            recipient_has_projectile(&hidden, 3),
            "spectators retain projectile views"
        );
        assert_eq!(
            bot_count(&[]),
            0,
            "bot snapshots use the same strict wall LOS"
        );

        world
            .blocked
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let exposed = game
            .inner
            .project_projectile_views(&slots, &players, &projectiles, &[]);
        assert!(recipient_has_projectile(&exposed, 0));
        assert!(recipient_has_projectile(&exposed, 2));
        assert_eq!(bot_count(&[]), 1);

        let mover = [qf_sim::entities::MoverPose {
            entity: 1,
            model: 9,
            origin: Vec3::new(400.0, 0.0, 0.0),
            angles: Vec3::ZERO,
        }];
        let mover_hidden =
            game.inner
                .project_projectile_views(&slots, &players, &projectiles, &mover);
        assert!(
            !recipient_has_projectile(&mover_hidden, 0),
            "mover occludes human view"
        );
        assert!(
            !recipient_has_projectile(&mover_hidden, 2),
            "mover occludes bot view"
        );
        assert_eq!(bot_count(&mover), 0, "bot snapshots honor mover occlusion");
    }

    #[test]
    fn current_mover_pose_blocks_center_and_wire_trace() {
        let world = Arc::new(VisibilityWorld::default());
        let game_type = RhaiGametypeHost::compile(
            "fn spawn_filter() { #{mode_tag: \"mover-los\", team_based: false, spawn_pickups: false, max_players_in_team: 0} } fn init(g) { } fn tick(g) { }",
        )
        .unwrap();
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 8,
                max_clients: 1,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        let start = Vec3::new(0.0, 0.0, 64.0);
        let end = Vec3::new(800.0, 0.0, 64.0);
        let closed = [qf_sim::entities::MoverPose {
            entity: 1,
            model: 9,
            origin: Vec3::new(400.0, 0.0, 0.0),
            angles: Vec3::ZERO,
        }];
        let open = [qf_sim::entities::MoverPose {
            origin: Vec3::new(400.0, 0.0, 200.0),
            ..closed[0]
        }];
        assert!(!game.inner.trace_los(start, end, &closed));
        assert!(game.inner.trace_los(start, end, &open));
        game.tick(&[]).unwrap();
    }
    #[test]
    fn held_roster_pose_never_authorizes_hidden_pain_animation_events() {
        let source = r#"
            fn spawn_filter() { #{mode_tag: "event-privacy", team_based: true, spawn_pickups: false, max_players_in_team: 0} }
            fn init(g) { }
            fn tick(g) { }
            fn on_player_joined(g, id) {
                if id == 0 { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
                else { g.spawn_at(id, [800.0, 0.0, 24.0], 0.0); }
                g.set_health(id, 100.0);
                g.set_armor(id, 0.0);
            }
            fn hud(g, id) { #{ can_shoot: false } }
        "#;
        let world = Arc::new(VisibilityWorld::default());
        let game_type = RhaiGametypeHost::compile(source).unwrap();
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 9,
                max_clients: 2,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world.clone(),
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        game.add_human(SlotId::new(0).unwrap(), "viewer".into(), Team::Alpha)
            .unwrap();
        game.add_human(SlotId::new(1).unwrap(), "actor".into(), Team::Beta)
            .unwrap();
        game.tick(&[]).unwrap();
        assert!(
            game.frame(None).unwrap().roster_views[0].1[1]
                .pose
                .is_some()
        );

        world
            .blocked
            .store(true, std::sync::atomic::Ordering::Relaxed);
        game.tick(&[]).unwrap();
        assert!(
            game.frame(None).unwrap().roster_views[0].1[1]
                .pose
                .is_some()
        );

        let actor = SlotId::new(1).unwrap();
        let viewer = SlotId::new(0).unwrap();
        let events = vec![
            qf_protocol::NetGameEvent::attributed_pmove(
                actor,
                qf_sim::movement::pmove::PredictedEvent {
                    event: qf_sim::movement::pmove::PmEvent::Jump,
                    parameter: 0,
                },
                Vec3::new(800.0, 0.0, 24.0),
            ),
            qf_protocol::NetGameEvent::attributed_pain(actor, Vec3::new(800.0, 0.0, 24.0)),
            qf_protocol::NetGameEvent::Trigger(qf_sim::entities::TriggerEvent::JumpPad {
                entity: 0,
                actor: Some(1),
                origin: Vec3::new(800.0, 0.0, 24.0),
                velocity: Vec3::new(0.0, 0.0, 400.0),
            }),
            qf_protocol::NetGameEvent::Trigger(qf_sim::entities::TriggerEvent::Hurt {
                entity: 2,
                victim: Some(1),
                damage: 10,
                kill: false,
                no_protection: false,
            }),
            qf_protocol::NetGameEvent::Trigger(qf_sim::entities::TriggerEvent::Teleport {
                entity: 1,
                actor: Some(1),
                origin: Vec3::new(300.0, 0.0, 24.0),
                destination: qf_sim::entities::Destination {
                    origin: Vec3::new(800.0, 0.0, 24.0),
                    angles: Vec3::ZERO,
                },
                velocity: Vec3::ZERO,
            }),
        ];
        assert!(
            game.inner
                .filter_events_for_recipient(viewer, &events)
                .is_empty()
        );
        let self_events = game.inner.filter_events_for_recipient(actor, &events);
        assert_eq!(self_events.len(), events.len());
    }

    #[test]
    fn armor_damage_animation_emits_positive_pain_marker() {
        let source = r#"
            fn spawn_filter() { #{mode_tag: "armor-pain", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
            fn init(g) { }
            fn tick(g) { }
            fn on_player_joined(g, id) {
                g.spawn_at(id, [100.0, 0.0, 24.0], 0.0);
                g.set_health(id, 100.0);
                g.set_armor(id, 100.0);
            }
            fn on_damage(g, victim, attacker, amount, cause) {
                g.apply_damage(victim, amount);
            }
            fn hud(g, id) { #{ can_shoot: false } }
        "#;
        let game_type = RhaiGametypeHost::compile(source).unwrap();
        let world = Arc::new(EmptyWorld);
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 11,
                max_clients: 1,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        game.add_human(SlotId::new(0).unwrap(), "p0".into(), Team::Alpha)
            .unwrap();
        game.tick(&[]).unwrap();
        let expected_origin = game.inner.sim.map().get_player(0).unwrap().origin;
        game.inner
            .pending_sim_events
            .push(SimEvent::Damage(qf_sim::combat::DamageRequest {
                victim: 0,
                attacker: None,
                amount: 30.0,
                cause: qf_sim::combat::DamageCause::Weapon,
            }));
        game.tick(&[]).unwrap();
        let events = game.drain_events();
        assert!(
            events.iter().any(|event| matches!(
                event,
                qf_protocol::NetGameEvent::Pain { actor, origin }
                    if actor.as_u8() == 0 && *origin == expected_origin
            )),
            "expected pain at {expected_origin:?}, got {events:?}"
        );
        assert!(events.iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::VictimDamage { victim, applied_damage }
                if victim.as_u8() == 0 && *applied_damage > 0.0
        )));
    }

    #[test]
    fn damage_feedback_uses_applied_outcome_and_is_recipient_targeted() {
        let source = r#"
            fn spawn_filter() { #{mode_tag: "feedback", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
            fn init(g) { this.deny = false; }
            fn tick(g) { }
            fn on_player_joined(g, id) {
                g.spawn_at(id, [id * 100.0, 0.0, 24.0], 0.0);
                g.set_health(id, 100.0);
                g.set_armor(id, 0.0);
            }
            fn on_command(g, id, name, args) {
                if name == "deny" { this.deny = true; return true; }
                false
            }
            fn on_damage(g, victim, attacker, amount, cause) {
                if this.deny { return; }
                g.apply_damage(victim, amount / 2.0);
            }
            fn hud(g, id) { #{ can_shoot: false } }
        "#;
        let game_type = RhaiGametypeHost::compile(source).unwrap();
        let world = Arc::new(EmptyWorld);
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 10,
                max_clients: 3,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        for (slot, team) in [(0, Team::Alpha), (1, Team::Beta), (2, Team::Alpha)] {
            game.add_human(SlotId::new(slot).unwrap(), format!("p{slot}"), team)
                .unwrap();
        }
        game.tick(&[]).unwrap();
        let origin_zero = game.inner.sim.map().get_player(0).unwrap().origin;
        let origin_one = game.inner.sim.map().get_player(1).unwrap().origin;
        game.inner.pending_sim_events.extend([
            SimEvent::Damage(qf_sim::combat::DamageRequest {
                victim: 1,
                attacker: Some(0),
                amount: 20.0,
                cause: qf_sim::combat::DamageCause::Weapon,
            }),
            SimEvent::Damage(qf_sim::combat::DamageRequest {
                victim: 0,
                attacker: Some(2),
                amount: 12.0,
                cause: qf_sim::combat::DamageCause::Blast,
            }),
            SimEvent::Damage(qf_sim::combat::DamageRequest {
                victim: 1,
                attacker: None,
                amount: 6.0,
                cause: qf_sim::combat::DamageCause::World,
            }),
        ]);
        game.tick(&[]).unwrap();
        let events = game.drain_events();
        let pain_events: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                qf_protocol::NetGameEvent::Pain { actor, origin } => Some((actor.as_u8(), *origin)),
                _ => None,
            })
            .collect();
        assert_eq!(pain_events.len(), 3);
        assert!(
            pain_events
                .iter()
                .any(|(actor, origin)| *actor == 1 && *origin == origin_one)
        );
        assert!(
            pain_events
                .iter()
                .any(|(actor, origin)| *actor == 0 && *origin == origin_zero)
        );
        let victim_one_damage: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                qf_protocol::NetGameEvent::VictimDamage {
                    victim,
                    applied_damage,
                } if victim.as_u8() == 1 => Some(*applied_damage),
                _ => None,
            })
            .collect();
        assert_eq!(victim_one_damage, vec![10.0, 3.0]);
        assert!(events.iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::HitConfirm { attacker, victim, applied_damage }
                if attacker.as_u8() == 0 && victim.as_u8() == 1 && *applied_damage == 10.0
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::HitConfirm { attacker, victim, applied_damage }
                if attacker.as_u8() == 2 && victim.as_u8() == 0 && *applied_damage == 6.0
        )));
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, qf_protocol::NetGameEvent::HitConfirm { .. }))
                .count(),
            2,
        );

        let for_zero = game
            .inner
            .filter_events_for_recipient(SlotId::new(0).unwrap(), &events);
        assert!(for_zero.iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::HitConfirm { attacker, victim, applied_damage }
                if attacker.as_u8() == 0 && victim.as_u8() == 1 && *applied_damage == 10.0
        )));
        assert!(for_zero.iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::VictimDamage { victim, applied_damage }
                if victim.as_u8() == 0 && *applied_damage == 6.0
        )));
        assert!(!for_zero.iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::VictimDamage { victim, .. } if victim.as_u8() == 1
        )));
        let for_two = game
            .inner
            .filter_events_for_recipient(SlotId::new(2).unwrap(), &events);
        assert!(for_two.iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::HitConfirm { attacker, .. } if attacker.as_u8() == 2
        )));
        assert!(
            !for_two
                .iter()
                .any(|event| matches!(event, qf_protocol::NetGameEvent::VictimDamage { .. }))
        );

        game.command(super::super::MatchCommand {
            slot: SlotId::new(0).unwrap(),
            name: "deny".into(),
            args: String::new(),
        })
        .unwrap();
        game.inner
            .pending_sim_events
            .push(SimEvent::Damage(qf_sim::combat::DamageRequest {
                victim: 1,
                attacker: Some(0),
                amount: 99.0,
                cause: qf_sim::combat::DamageCause::Weapon,
            }));
        game.tick(&[]).unwrap();
        assert!(!game.drain_events().iter().any(|event| matches!(
            event,
            qf_protocol::NetGameEvent::VictimDamage { .. }
                | qf_protocol::NetGameEvent::HitConfirm { .. }
                | qf_protocol::NetGameEvent::Pain { .. }
        )));
    }
    #[test]
    fn roster_hold_tick_age_handles_wrapping_and_the_32_tick_boundary() {
        assert!(super::visibility_hold_is_recent(0, u32::MAX));
        assert!(super::visibility_hold_is_recent(31, u32::MAX));
        assert!(!super::visibility_hold_is_recent(32, u32::MAX));
        assert!(super::visibility_hold_is_recent(132, 100));
        assert!(!super::visibility_hold_is_recent(133, 100));
    }

    #[test]
    fn published_human_metadata_skips_bot_objective_hook() {
        let source = r#"
            fn spawn_filter() { #{mode_tag: "test", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { }
            fn tick(g) { }
            fn public_objectives(g, id) {
                if id == 0 { throw "human objective query"; }
                []
            }
        "#;
        let game_type = RhaiGametypeHost::compile(source).unwrap();
        let world = Arc::new(EmptyWorld);
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 1,
                max_clients: 2,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        game.add_human(SlotId::new(0).unwrap(), "human".into(), Team::Alpha)
            .unwrap();
        game.add_bot(
            SlotId::new(1).unwrap(),
            "bot".into(),
            Box::new(RhaiBotHost::compile("fn init_bot(b) { } fn tick_bot(b) { }").unwrap()),
        )
        .unwrap();
        game.tick(&[]).unwrap();
    }

    #[test]
    fn draining_outgoing_events_does_not_change_state_hash() {
        let source = r#"
            fn spawn_filter() { #{mode_tag: "hash-test", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
            fn init(g) { }
            fn tick(g) { g.emit("announcement", #{ text: "outbound" }); }
        "#;
        let game_type = RhaiGametypeHost::compile(source).unwrap();
        let world = Arc::new(EmptyWorld);
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 1,
                max_clients: 1,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        game.tick(&[]).unwrap();
        let before = game.state_hash();
        assert!(!game.drain_events().is_empty());
        assert_eq!(game.state_hash(), before);
    }

    #[test]
    fn state_hash_distinguishes_stale_world_damage() {
        let source = r#"
            fn spawn_filter() { #{mode_tag: "hash-test", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
            fn init(g) { }
            fn tick(g) { }
        "#;
        let game_type = RhaiGametypeHost::compile(source).unwrap();
        let world = Arc::new(EmptyWorld);
        let mut game = ServerMatch::with_world(
            ServerConfig {
                seed: 1,
                max_clients: 1,
                flags: ServerFlags {
                    pure: false,
                    cheats: false,
                    instagib: false,
                },
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(game_type),
        )
        .unwrap();
        game.add_human(SlotId::new(0).unwrap(), "player".into(), Team::Alpha)
            .unwrap();
        game.tick(&[]).unwrap();
        game.inner.pending_sim_events = vec![SimEvent::Damage(qf_sim::combat::DamageRequest {
            victim: 0,
            attacker: None,
            amount: 1.0,
            cause: qf_sim::combat::DamageCause::WorldLava,
        })];
        game.inner.pending_sim_event_revisions = vec![Some(game.inner.slot_revisions[0])];

        let current = game.state_hash();
        game.inner.bump_slot_revision(0);
        assert_ne!(game.state_hash(), current);
    }

    #[test]
    fn missing_walking_commands_preserve_neutral_view_across_multiple_ticks() {
        let raw_entity = [-15.0, 30.0, -5.0];
        let authority_entity = [10.0, 120.0, 5.0];
        let mut walker = WalkPlayer::from_noclip(&qf_sim::movement::player::NoclipPlayer {
            position: Vec3::ZERO,
            view_angles: ViewAngles::ZERO,
        });
        walker.state.view_angles = Vec3::from_array(authority_entity);
        walker.view_angles = Angles::from_array(authority_entity).to_view();
        walker.state.delta_angles = std::array::from_fn(|index| {
            let authority_short = qf_math::angle_to_short(authority_entity[index]) as i16;
            let raw_short = qf_math::angle_to_short(raw_entity[index]) as i16;
            authority_short.wrapping_sub(raw_short)
        });

        let expected = Angles::from_array(raw_entity).to_view();
        let mut first_view_angles = None;
        for _ in 0..3 {
            let command = missing_walk_command(Some(&walker), false);
            assert_eq!(
                (command.forward, command.right, command.up),
                (0.0, 0.0, 0.0)
            );
            assert!(!command.special);
            assert!(!command.zoom);
            let actual_angles = command.view_angles.to_array();
            if let Some(first) = first_view_angles {
                assert_eq!(actual_angles, first);
            } else {
                first_view_angles = Some(actual_angles);
            }
            for (actual, wanted) in actual_angles.into_iter().zip(expected.to_array()) {
                assert!((actual - wanted).abs() < 0.01, "{actual} != {wanted}");
            }
        }
    }

    #[test]
    fn missing_noclip_commands_keep_walk_view_angles_across_multiple_ticks() {
        let view_angles = ViewAngles::new(12.0, 315.0, 7.0);
        let mut walker = WalkPlayer::from_noclip(&qf_sim::movement::player::NoclipPlayer {
            position: Vec3::ZERO,
            view_angles,
        });
        walker.state.delta_angles = [1234, -2345, 3456];

        for _ in 0..3 {
            let command = missing_walk_command(Some(&walker), true);
            assert_eq!(
                (command.forward, command.right, command.up),
                (0.0, 0.0, 0.0)
            );
            assert_eq!(command.view_angles, view_angles);
        }
    }

    #[test]
    fn movement_sanitizers_preserve_special_button_state() {
        let walk = WalkCommand {
            forward: 0.5,
            right: -0.25,
            up: 0.75,
            special: true,
            ..WalkCommand::default()
        };
        assert!(sanitize_walk(walk, ViewAngles::ZERO, false).special);

        let locked = sanitize_walk(walk, ViewAngles::ZERO, true);
        assert!(!locked.special);
        assert_eq!((locked.forward, locked.right, locked.up), (0.5, -0.25, 0.0));

        let mut decision = BotDecision::neutral();
        decision.walk.special = true;
        assert!(sanitize_decision(decision).walk.special);
    }
}
