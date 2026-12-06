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
    combat::{
        DamageCause, DamageRequest, Inventory, KnockbackScales, PlayerInput, Team, WeaponEvent,
        WeaponId,
    },
    entities::{FiredSimTimer, MapCategory, MapSpawnFilter, MovementRestriction, PlayerRead},
    movement::{
        pmove::{CONTENTS_SOLID, PLAYER_CROUCH_MAXS, PmoveState, PmoveStats},
        walk::{WalkCommand, WalkPlayer},
    },
    rng::Rng,
    sim::{Sim, SimEvent},
    value::Value,
};

use super::awards::WeaponComboTracker;
use super::context::{
    BotAdapter, BotSnapshot, DamageAttribution, GameAccess, team_available, team_full_message,
    validate_bot_command,
};
use super::{
    GameModels, GameWorld, MatchCommand, MatchInput, Publication, PublishedFrame, RosterDisclosure,
    RosterView, ServerConfig, ServerError, ServerResult, SlotKind,
};
use crate::{
    bot::{BotDecision, BotProgram},
    gametype::{
        ActionPermissions, EntityCatalog, GametypeContext, GametypeProgram, HudValues,
        ObjectiveMarker, ScriptValue, TeamSelection,
    },
    settings::{CvarValue, EffectiveSettings, MatchSettings},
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VisibilityRecord {
    last_visible_tick: u32,
    viewer: VisibilityIdentity,
    target: VisibilityIdentity,
}

pub(super) struct SlotRecord {
    name: String,
    pub(super) kind: SlotKind,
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

struct PlayerProjection {
    team: Team,
    alive: bool,
    health: f32,
    armor: f32,
    pmove: PmoveState,
    view_angles: ViewAngles,
    noclip: bool,
}

#[derive(Clone, Copy, Default)]
struct SampledActions {
    effective: ActionPermissions,
    // Legacy observations retain the HUD's original readiness fields.
    explicit: bool,
}

impl SampledActions {
    fn apply_hud(self, hud: &mut HudValues) {
        hud.insert("can_shoot".into(), Value::Bool(self.effective.can_shoot));
        if self.explicit {
            hud.insert("can_ready".into(), Value::Bool(self.effective.can_ready));
            hud.insert("ready".into(), Value::Bool(self.effective.ready));
        }
    }

    fn bot_readiness(self, team: Team, hud: &HudValues) -> (bool, bool) {
        if self.explicit {
            (self.effective.ready, self.effective.can_ready)
        } else {
            // Legacy bot observation eligibility predates the native command guard.
            (
                hud_bool(hud, "ready"),
                !team.is_spectator()
                    && matches!(hud_string(hud, "match_state"), "warmup" | "countdown"),
            )
        }
    }
}

impl PlayerProjection {
    fn eye_position(&self) -> Vec3 {
        let mut eye = self.pmove.origin;
        eye[2] += self.pmove.view_height;
        eye
    }
}

struct BotSnapshotProjection<'a> {
    slot: u8,
    owner: &'a PlayerProjection,
    actions: SampledActions,
    inventory: &'a Inventory,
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
    identities: &'a BTreeMap<u8, VisibilityIdentity>,
    team_based: bool,
    strict_player_los: &'a [bool; PLAYER_LOS_CELLS],
    wire_visibility: &'a [bool; PLAYER_LOS_CELLS],
    wire_lookahead: &'a [bool; PLAYER_LOS_CELLS],
    holds: &'a mut [Option<VisibilityRecord>],
    tick: u32,
}

struct FrozenMetadata {
    frame: Publication,
    bots: BTreeMap<u8, BotSnapshot>,
}

#[derive(Clone, Copy, Debug)]
struct PendingDamage {
    request: DamageRequest,
    life_revision: Option<u64>,
}

fn pending_damage_from_events(
    events: &[SimEvent],
    slot_revisions: &[u64; qf_protocol::types::MAX_SLOTS as usize],
) -> Vec<PendingDamage> {
    events
        .iter()
        .filter_map(|event| {
            let SimEvent::Damage(request) = event else {
                return None;
            };
            let life_revision = match request.cause {
                DamageCause::WorldFall | DamageCause::WorldLava => {
                    slot_revisions.get(request.victim).copied()
                }
                _ => None,
            };
            Some(PendingDamage {
                request: *request,
                life_revision,
            })
        })
        .collect()
}

fn bomb_round_identity(frame: &Publication) -> Option<(i32, &str)> {
    frame.hud.iter().find_map(|(_, hud)| match hud {
        GametypeHudWire::Bomb(bomb) => Some((bomb.round, bomb.round_state.as_str())),
        GametypeHudWire::Freeplay { .. } => None,
    })
}

fn bomb_round_reset(previous: &Publication, current: &Publication) -> bool {
    match (bomb_round_identity(previous), bomb_round_identity(current)) {
        (Some((previous_round, previous_state)), Some((round, state))) => {
            previous_round != round || (previous_state != "pre" && state == "pre")
        }
        _ => false,
    }
}
pub(crate) struct Impl {
    sim: Sim,
    movement_restriction: Option<MovementRestriction>,
    command_results: VecDeque<(u64, bool)>,
    initial_team_rejections: BTreeMap<u8, Team>,
    world: Arc<dyn GameWorld>,
    models: Arc<dyn GameModels>,
    catalog: EntityCatalog,
    filter: MapSpawnFilter,
    team_limit: usize,
    team_change_rejected: bool,
    roster_policy_owned: bool,
    round_reset_epoch: Option<u64>,
    config: ServerConfig,
    gametype: Box<dyn GametypeProgram>,
    gametype_rng: Rng,
    settings: EffectiveSettings,
    slots: BTreeMap<u8, SlotRecord>,
    queued: VecDeque<QueuedOperation>,
    pending_damage: Vec<PendingDamage>,
    pending_timers: Vec<FiredSimTimer>,
    pending_bot_events: Vec<NetGameEvent>,
    events: Vec<NetGameEvent>,
    kill_candidates: Vec<(u8, Option<u8>, WeaponId)>,
    weapon_combos: WeaponComboTracker,
    history: VecDeque<Arc<Publication>>,
    latest_bot_observations: BTreeMap<u8, BotSnapshot>,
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
        settings: MatchSettings,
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
            settings,
        )
    }

    pub(crate) fn with_world(
        config: ServerConfig,
        world: Arc<dyn GameWorld>,
        models: Arc<dyn GameModels>,
        entities: &[Entity],
        catalog_models: &[Model],
        gametype: Box<dyn GametypeProgram>,
        settings: MatchSettings,
    ) -> ServerResult<Self> {
        Self::build(
            config,
            world,
            models,
            entities,
            catalog_models,
            gametype,
            settings,
        )
    }

    fn build(
        mut config: ServerConfig,
        world: Arc<dyn GameWorld>,
        models: Arc<dyn GameModels>,
        entities: &[Entity],
        catalog_models: &[Model],
        mut gametype: Box<dyn GametypeProgram>,
        input_settings: MatchSettings,
    ) -> ServerResult<Self> {
        if config.max_clients == 0 || config.max_clients > qf_protocol::types::MAX_SLOTS {
            return Err(ServerError::new("max_clients must be in 1..=64"));
        }
        let settings = EffectiveSettings::resolve(
            gametype.settings_schema()?,
            config.flags.instagib,
            input_settings,
        )?;
        config.flags.instagib = match settings.get("g_instagib") {
            Some(CvarValue::Bool(value)) => value,
            _ => unreachable!("engine instagib declaration"),
        };
        let global = match settings.get("g_knockback_scale") {
            Some(CvarValue::Float(value)) => value as f32,
            _ => unreachable!("engine knockback declaration"),
        };
        let self_knockback = match settings.get("g_self_knockback") {
            Some(CvarValue::Float(value)) => value as f32,
            _ => unreachable!("engine self-knockback declaration"),
        };
        let knockback = KnockbackScales::new(global, self_knockback).map_err(ServerError::new)?;
        let mut filter = gametype.spawn_filter_with_settings(&settings)?;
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

        let team_limit = filter.max_players_in_team as usize;
        let mut this = Self {
            sim,
            movement_restriction: None,
            command_results: VecDeque::new(),
            initial_team_rejections: BTreeMap::new(),
            world,
            models,
            catalog: EntityCatalog::new(entities, catalog_models),
            filter,
            team_limit,
            team_change_rejected: false,
            roster_policy_owned: false,
            round_reset_epoch: None,
            gametype,
            gametype_rng: Rng::substream(config.seed, 0, 0x4754),
            settings,
            slots: BTreeMap::new(),
            queued: VecDeque::new(),
            pending_damage: Vec::new(),
            pending_timers: Vec::new(),
            pending_bot_events: Vec::new(),
            events: Vec::new(),
            kill_candidates: Vec::new(),
            weapon_combos: WeaponComboTracker::default(),
            history: VecDeque::new(),
            latest_bot_observations: BTreeMap::new(),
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
        this.round_reset_epoch = this.with_gametype_access(None, true, |program, context| {
            program.round_reset_epoch(context)
        })?;
        this.frozen_options_schema =
            this.with_gametype_access_for(None, None, true, true, |program, context| {
                program.options_schema(context)
            })?;
        let initial = this.freeze_metadata(None, None, None)?;
        this.commit_metadata(initial);
        Ok(this)
    }

    pub(crate) fn settings(&self) -> &EffectiveSettings {
        &self.settings
    }

    pub(crate) fn flags(&self) -> qf_protocol::ServerFlags {
        self.config.flags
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

    pub(crate) fn tick(&mut self, inputs: &[MatchInput]) -> ServerResult<Arc<Publication>> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }

        let first_event = self.events.len();
        let (publication, reset_epoch) = match (|| {
            self.apply_queued_operations()?;
            let previous_teams = self.roster_teams();
            self.apply_pending_damage()?;
            self.with_gametype_access(None, false, |program, context| program.tick(context))?;
            if previous_teams != self.roster_teams() {
                self.notify_roster_changed(true)?;
            }
            self.apply_movement_locks()?;
            let reset_epoch = self.with_gametype_access(None, true, |program, context| {
                program.round_reset_epoch(context)
            })?;
            let (actions, prestep_huds) = self.collect_action_permissions()?;
            let verified_carrier_slot = self.run_bots(&actions, &prestep_huds)?;
            self.apply_inputs(inputs, &actions)?;
            self.sim
                .tick(self.world.as_ref(), self.models.as_ref())
                .map_err(|error| ServerError::new(format!("simulation tick failed: {error:?}")))?;
            self.reset_landed_weapon_combos()?;
            let publication =
                self.freeze_metadata(Some(&prestep_huds), Some(&actions), verified_carrier_slot)?;
            Ok((publication, reset_epoch))
        })() {
            Ok(publication) => publication,
            Err(error) => return Err(self.poison(error)),
        };

        let explicit_reset = matches!(
            (self.round_reset_epoch, reset_epoch),
            (Some(previous), Some(current)) if previous != current
        );
        let legacy_reset = self.round_reset_epoch.is_none()
            && reset_epoch.is_none()
            && self
                .history
                .back()
                .is_some_and(|previous| bomb_round_reset(previous, &publication.frame));
        self.round_reset_epoch = reset_epoch;
        if explicit_reset || legacy_reset {
            let reset_stops = self.clear_active_world_loops();
            self.events.splice(first_event..first_event, reset_stops);
        }
        let produced = self.sim.drain_events();
        self.publish_sim_events(&produced);
        for event in &self.events[first_event..] {
            self.update_active_world_loop(event);
        }
        self.pending_damage = pending_damage_from_events(&produced, &self.slot_revisions);
        self.pending_timers.extend(self.sim.drain_due_timers());
        self.pending_timers
            .sort_by_key(|timer| (timer.id, timer.due_ms));
        self.pending_bot_events
            .extend(self.events[first_event..].iter().cloned());
        Ok(self.commit_metadata(publication))
    }

    fn commit_metadata(&mut self, publication: FrozenMetadata) -> Arc<Publication> {
        self.latest_bot_observations = publication.bots;
        let frame = Arc::new(publication.frame);
        self.history.push_back(Arc::clone(&frame));
        while self.history.len() > METADATA_HISTORY {
            self.history.pop_front();
        }
        frame
    }

    pub(crate) fn latest_publication(&self) -> ServerResult<Arc<Publication>> {
        if let Some(error) = self.fatal_error() {
            return Err(error);
        }
        self.history
            .back()
            .cloned()
            .ok_or_else(|| ServerError::new("no published frame"))
    }

    pub(crate) fn publication_at(&self, tick: u32) -> Option<Arc<Publication>> {
        self.history
            .iter()
            .find(|frame| frame.server_tick == tick)
            .cloned()
    }

    pub(crate) fn has_publication(&self, tick: u32) -> bool {
        self.history.iter().any(|frame| frame.server_tick == tick)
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
            .filter(|tick| self.has_metadata_base(*tick, current.server_tick))
            .and_then(|tick| {
                self.sim.collect_replication_delta(tick).map(|mut frame| {
                    frame.base_tick = Some(tick);
                    frame
                })
            })
            .unwrap_or_else(|| current.replication.clone());
        Ok(PublishedFrame {
            server_tick: current.server_tick,
            replication,
            locals: current.locals.clone(),
            roster: current.roster.clone(),
            roster_views: Arc::new(
                current
                    .roster_disclosures
                    .iter()
                    .map(|(slot, disclosure)| {
                        (
                            *slot,
                            RosterView::new(&current.roster, disclosure)
                                .iter()
                                .map(|entry| entry.to_owned())
                                .collect(),
                        )
                    })
                    .collect(),
            ),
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
        // Damage requests alone do not trigger delivery, but active loops still need reconciliation.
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
        hash.u64(self.sim.map().state_hash_without_movement_backups());
        hash.u64(self.gametype.state_hash());
        hash.u64(self.gametype_rng.state());
        hash.u64(self.config.seed);
        hash.u8(self.config.max_clients);
        hash.bool(self.config.flags.pure);
        hash.bool(self.config.flags.cheats);
        hash.bool(self.config.flags.instagib);
        hash_filter(&mut hash, &self.filter);
        if self.team_limit != self.filter.max_players_in_team as usize {
            hash.str("effective_team_limit");
            hash.u64(self.team_limit as u64);
        }
        if self.roster_policy_owned {
            hash.str("mode_owns_roster_readiness");
        }
        hash.bool(self.movement_restriction.is_some());
        hash.u64(self.sim.map().iter_player_movement_backups().count() as u64);
        for (slot, stats) in self.sim.map().iter_player_movement_backups() {
            hash.u8(slot);
            hash_pmove_stats(&mut hash, &stats);
        }
        hash.u64(self.settings.legacy().len() as u64);
        for (key, value) in self.settings.legacy() {
            hash.str(key);
            hash.str(value);
        }
        let count = self.settings.mode_values().count();
        if count != 0 {
            hash.str("typed-match-settings-v1");
            hash.u64(count as u64);
            for (key, value) in self.settings.mode_values() {
                hash.str(key);
                match value {
                    CvarValue::Bool(value) => {
                        hash.u8(0);
                        hash.bool(value);
                    }
                    CvarValue::Integer(value) => {
                        hash.u8(1);
                        hash.i64(value);
                    }
                    CvarValue::Float(value) => {
                        hash.u8(2);
                        hash.u64(value.to_bits());
                    }
                }
            }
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
        hash.u64(self.pending_damage.len() as u64);
        for pending in &self.pending_damage {
            let request = &pending.request;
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
                let current = self.slot_revisions.get(request.victim).copied();
                hash.u8(match (pending.life_revision, current) {
                    (Some(revision), Some(current)) if revision == current => 1,
                    (Some(_), Some(_)) => 2,
                    _ => 0,
                });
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
        let attributed = self
            .pending_damage
            .iter()
            .filter(|pending| pending.request.weapon.is_some())
            .count();
        if attributed != 0 {
            // Preserve the prior byte stream when no pending weapon is known.
            hash.u64(0x5146_444d_475f_0001);
            hash.u64(attributed as u64);
            for (index, pending) in self.pending_damage.iter().enumerate() {
                if let Some(weapon) = pending.request.weapon {
                    hash.u64(index as u64);
                    hash.u64(weapon.index() as u64);
                }
            }
        }
        if !self.weapon_combos.is_empty() {
            hash.bytes(b"weapon-combo-state-v1");
            let target_weapons: Vec<_> = self.weapon_combos.target_weapons().collect();
            hash.u64(target_weapons.len() as u64);
            for (attacker, victim, weapon) in target_weapons {
                hash.u8(attacker);
                hash.u8(victim);
                hash.u8(weapon.index() as u8);
            }
            let last_hits: Vec<_> = self.weapon_combos.last_hits().collect();
            hash.u64(last_hits.len() as u64);
            for (attacker, victim, time_ms) in last_hits {
                hash.u8(attacker);
                hash.u8(victim);
                hash.i64(time_ms);
            }
        }
        if let Some(restriction) = self
            .movement_restriction
            .filter(|restriction| *restriction != MovementRestriction::LEGACY)
        {
            hash.bytes(b"movement-restriction");
            hash.i64(i64::from(restriction.max_speed()));
        }
        hash.finish()
    }
    pub(crate) fn slot_kind(&self, slot: SlotId) -> SlotKind {
        self.slots
            .get(&slot.as_u8())
            .map_or(SlotKind::Empty, |record| record.kind)
    }

    pub(crate) fn published_tick(&self) -> u32 {
        self.history.back().map_or(0, |frame| frame.server_tick)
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
        self.pending_damage.clear();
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
        current >= base && current - base <= 256 && self.has_publication(base)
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
                settings,
                pending_timers,
                events,
                slot_revisions,
                kill_candidates,
                weapon_combos,
                movement_restriction,
                gametype,
                filter,
                team_limit,
                team_change_rejected,
                slots,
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
                settings,
                due_timers: pending_timers,
                emitted: events,
                slot_revisions,
                kill_candidates,
                weapon_combos,
                attribution,
                movement_restriction,
                read_only,
                viewer_slot,
                disallow_player_spatial,
                team_based: filter.team_based,
                team_limit,
                declared_team_limit: filter.max_players_in_team as usize,
                team_change_rejected,
                slots,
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

    fn reset_landed_weapon_combos(&mut self) -> ServerResult<()> {
        let slots = self.sim.map().iter_player_slots().collect::<Vec<_>>();
        for slot in slots {
            if self
                .sim
                .map()
                .try_player_read(slot)?
                .is_some_and(|player| player.movement.ground_entity.is_some())
            {
                self.weapon_combos.reset_landed_target(slot);
            }
        }
        Ok(())
    }

    fn apply_pending_damage(&mut self) -> ServerResult<()> {
        let pending_damage = std::mem::take(&mut self.pending_damage);
        for PendingDamage {
            request,
            life_revision,
        } in pending_damage
        {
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
                let Some(snapshot_revision) = life_revision else {
                    return Err(ServerError::new(
                        "world damage is missing its victim revision",
                    ));
                };
                if snapshot_revision != self.slot_revisions[usize::from(victim)] {
                    continue;
                }
                let Some(player) = self.sim.map().try_player_read(victim)? else {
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
            let weapon = request.weapon.unwrap_or_else(|| {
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

    fn apply_movement_locks(&mut self) -> ServerResult<()> {
        for &slot in self.slots.keys() {
            let restriction = self.sim.map().try_player_read(slot)?.and_then(|player| {
                (!player.team.is_spectator())
                    .then_some(
                        self.movement_restriction
                            .or_else(|| (!player.alive).then_some(MovementRestriction::LEGACY)),
                    )
                    .flatten()
            });
            self.sim
                .map_mut()
                .set_player_movement_restriction(slot, restriction);
        }
        Ok(())
    }

    fn collect_action_permissions(
        &mut self,
    ) -> ServerResult<(BTreeMap<u8, SampledActions>, BTreeMap<u8, HudValues>)> {
        self.gametype.begin_read_batch();
        let result = self.collect_action_permissions_in_batch();
        self.gametype.end_read_batch();
        result
    }

    fn collect_action_permissions_in_batch(
        &mut self,
    ) -> ServerResult<(BTreeMap<u8, SampledActions>, BTreeMap<u8, HudValues>)> {
        let slots = self.slots.keys().copied().collect::<Vec<_>>();
        let mut permissions = BTreeMap::new();
        let mut huds = BTreeMap::new();
        for slot in slots {
            let (actions, hud) = self.sample_player_actions(slot)?;
            permissions.insert(slot, actions);
            huds.insert(slot, hud);
        }
        Ok((permissions, huds))
    }

    fn sample_player_actions(&mut self, slot: u8) -> ServerResult<(SampledActions, HudValues)> {
        let (requested, mut hud) =
            self.with_gametype_access_for(Some(slot), None, true, false, |program, context| {
                Ok((
                    program.action_permissions(context, slot)?,
                    program.hud(context, slot)?,
                ))
            })?;
        let explicit = requested.is_some();
        let requested = requested.unwrap_or_else(|| ActionPermissions {
            can_shoot: hud_bool(&hud, "can_shoot"),
            can_ready: matches!(hud_string(&hud, "match_state"), "warmup" | "countdown")
                && (self
                    .slots
                    .get(&slot)
                    .is_none_or(|record| record.kind != SlotKind::Bot)
                    || self.roster_policy_owned
                    || self.has_active_human()),
            ready: hud_bool(&hud, "ready"),
        });
        let player = self.sim.map().try_player_read(slot)?;
        let effective = ActionPermissions {
            can_shoot: requested.can_shoot
                && player.is_some_and(|player| {
                    authoritative_can_shoot(player.team, player.alive, self.sim.noclip(slot))
                }),
            can_ready: requested.can_ready
                && player.is_some_and(|player| !player.team.is_spectator()),
            ready: requested.ready,
        };
        let actions = SampledActions {
            effective,
            explicit,
        };
        actions.apply_hud(&mut hud);
        Ok((actions, hud))
    }

    fn has_active_human(&self) -> bool {
        self.slots.iter().any(|(&slot, record)| {
            record.kind == SlotKind::Human
                && self
                    .sim
                    .map()
                    .get_player(usize::from(slot))
                    .is_some_and(|player| player.team.is_playing())
        })
    }

    fn live_roster_player(&self, slot: u8) -> Option<PlayerRead<'_>> {
        let map = self.sim.map();
        match map.try_roster_player_read(slot) {
            Ok(player) => player,
            Err(_) => {
                // Preserve the owned roster API's diagnostics for malformed entries.
                let _ = map.get_player(usize::from(slot));
                None
            }
        }
    }

    fn live_player_projections(&self) -> BTreeMap<u8, PlayerProjection> {
        self.slots
            .keys()
            .filter_map(|&slot| {
                let player = self.live_roster_player(slot)?;
                Some((
                    slot,
                    PlayerProjection {
                        team: player.team,
                        alive: player.alive,
                        health: player.health,
                        armor: player.armor,
                        pmove: player.movement.state,
                        view_angles: player.movement.view_angles,
                        noclip: self.sim.noclip(slot),
                    },
                ))
            })
            .collect()
    }

    fn run_bots(
        &mut self,
        actions: &BTreeMap<u8, SampledActions>,
        huds: &BTreeMap<u8, HudValues>,
    ) -> ServerResult<Option<u8>> {
        profiling::scope!("qf-server::match::pre_step_bots");
        let queued_events = std::mem::take(&mut self.pending_bot_events);
        let has_observation = self
            .latest_bot_observations
            .keys()
            .any(|slot| self.slots.contains_key(slot));
        if !has_observation {
            return Ok(find_verified_carrier_slot(
                huds,
                self.slots.keys().filter_map(|&slot| {
                    let player = self.live_roster_player(slot)?;
                    Some((slot, player.alive, player.movement.state.origin))
                }),
            ));
        }

        let mut observations = self
            .latest_bot_observations
            .iter()
            .filter(|(slot, _)| self.slots.contains_key(*slot))
            .map(|(&slot, snapshot)| (slot, snapshot.clone()))
            .collect::<BTreeMap<_, _>>();
        let projections = self.live_player_projections();
        let verified_carrier_slot = find_verified_carrier_slot(
            huds,
            projections
                .iter()
                .map(|(&slot, player)| (slot, player.alive, player.pmove.origin)),
        );
        if observations
            .keys()
            .any(|slot| projections.contains_key(slot))
        {
            let movers = self.sim.map().mover_poses().to_vec();
            let dynamic_models = self.sim.dynamic_models();
            let strict_player_los = self.strict_player_los_matrix(&projections, &movers);
            for (&slot, snapshot) in &mut observations {
                let Some(recipient) = projections.get(&slot) else {
                    continue;
                };
                let sampled = actions.get(&slot).copied().unwrap_or_default();
                let effective = sampled.effective;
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
                sampled.apply_hud(&mut values);
                let (ready, can_ready) = sampled.bot_readiness(recipient.team, &values);
                snapshot
                    .values
                    .insert("can_shoot".into(), ScriptValue::Bool(effective.can_shoot));
                snapshot
                    .values
                    .insert("is_ready".into(), ScriptValue::Bool(ready));
                snapshot
                    .values
                    .insert("can_ready".into(), ScriptValue::Bool(can_ready));
                snapshot
                    .values
                    .insert("hud".into(), ScriptValue::Map(bot_hud_map(&values)));
                snapshot.values.insert(
                    "objectives".into(),
                    ScriptValue::Array(objectives.iter().map(objective_script).collect()),
                );
            }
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
                actions
                    .get(&slot)
                    .is_some_and(|action| action.effective.can_shoot),
            )?;
        }
        Ok(verified_carrier_slot)
    }

    fn apply_inputs(
        &mut self,
        inputs: &[MatchInput],
        actions: &BTreeMap<u8, SampledActions>,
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
                actions
                    .get(&slot)
                    .is_some_and(|action| action.effective.can_shoot),
            )?;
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
    ) -> ServerResult<()> {
        if !self.slots.contains_key(&slot) {
            return Ok(());
        }
        let player = self.sim.map().try_player_read(slot)?;
        let prior_angles = player.map_or(ViewAngles::ZERO, |p| p.movement.view_angles);
        let movement_locked = player.is_some_and(|player| {
            !player.team.is_spectator() && (self.movement_restriction.is_some() || !player.alive)
        });
        let sanitized_walk = sanitize_walk(walk, prior_angles, movement_locked);
        let mut sanitized_weapon = weapon;
        sanitized_weapon.cycle = sanitized_weapon.cycle.clamp(-10, 10);
        if let Some(selected) = sanitized_weapon.select {
            let owned = player.is_some_and(|p| p.inventory.owns(selected));
            if !owned {
                sanitized_weapon.select = None;
            }
        }
        let allowed_to_fire = can_shoot
            && player
                .is_some_and(|p| authoritative_can_shoot(p.team, p.alive, self.sim.noclip(slot)));
        if !allowed_to_fire {
            sanitized_weapon.fire = false;
        }
        self.sim.push_input(slot, sanitized_walk);
        self.sim.push_weapon_input(slot, sanitized_weapon);
        Ok(())
    }

    fn publish_sim_events(&mut self, produced: &[SimEvent]) {
        let mut lasergun_shots = std::collections::BTreeSet::new();
        let mut lasergun_hits = std::collections::BTreeSet::new();
        for event in produced {
            match event {
                SimEvent::Weapon(WeaponEvent::Fired {
                    player,
                    weapon: WeaponId::Lasergun,
                    ..
                }) => {
                    lasergun_shots.insert(*player);
                }
                SimEvent::Weapon(WeaponEvent::Damage {
                    attacker,
                    weapon: WeaponId::Lasergun,
                    ..
                }) => {
                    lasergun_hits.insert(*attacker);
                }
                _ => {}
            }
        }
        for attacker in lasergun_shots.difference(&lasergun_hits) {
            if let Ok(attacker) = u8::try_from(*attacker) {
                self.weapon_combos.reset_lasergun_for(attacker);
            }
        }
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
}

fn visibility_hold_is_recent(tick: u32, last_visible_tick: u32) -> bool {
    tick.wrapping_sub(last_visible_tick) <= ROSTER_VISIBLE_HOLD_TICKS
}

fn find_verified_carrier_slot(
    huds: &BTreeMap<u8, HudValues>,
    players: impl IntoIterator<Item = (u8, bool, Vec3)>,
) -> Option<u8> {
    let mut carrying = None;
    let mut ambiguous = false;
    for (slot, alive, origin) in players {
        if alive && huds.get(&slot).is_some_and(|hud| hud_bool(hud, "carrying")) {
            ambiguous |= carrying.replace((slot, origin)).is_some();
        }
    }
    if ambiguous {
        return None;
    }
    let (slot, origin) = carrying?;
    let hud = huds.get(&slot)?;
    matches!(hud.get("bomb_origin"), Some(Value::Vec3(value)) if *value == origin).then_some(slot)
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
fn authoritative_can_shoot(team: Team, alive: bool, noclip: bool) -> bool {
    alive && team.is_playing() && !noclip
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
    let legacy_category = if !filter.team_based {
        MapCategory::FreeForAll
    } else if filter.max_players_in_team == 1 {
        MapCategory::Duel
    } else {
        MapCategory::Team
    };
    if filter.map_category() != legacy_category || filter.teammate_stun() == filter.team_based {
        hash.str("mode-policy-v1");
        hash.u8(match filter.map_category() {
            MapCategory::FreeForAll => 0,
            MapCategory::Duel => 1,
            MapCategory::Team => 2,
        });
        hash.bool(filter.teammate_stun());
    }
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
    if let NetGameEvent::Weapon(WeaponEvent::Damage {
        victim,
        attacker,
        weapon,
        amount,
    }) = event
    {
        // Internal-only damage cannot be encoded on the wire; zero is not a wire-message length.
        hash.u64(0);
        hash.u64(*victim as u64);
        hash.u64(*attacker as u64);
        hash.u64(weapon.index() as u64);
        hash.f32(*amount);
        return;
    }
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
mod tests;
