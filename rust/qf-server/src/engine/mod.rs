mod awards;
mod context;
mod facade;
mod roster;

#[cfg(test)]
mod publication_test_access;

use std::sync::Arc;

use qf_content::bsp::{Bsp, Model, entities::Entity};
use qf_protocol::{
    GametypeHudWire, GametypeOptionDef, LocalPlayerSnap, NetGameEvent, PlayerRosterEntry,
    ServerFlags, SlotId,
};
use qf_sim::{
    combat::{KnockbackScales, PlayerInput, Projectile, Team},
    entities::{DynamicModelView, MoverPose, ReplicationDelta},
    movement::walk::WalkCommand,
};

use crate::{
    bot::BotProgram,
    gametype::GametypeProgram,
    settings::{EffectiveSettings, MatchSettings},
};

pub(crate) use roster::{RosterDisclosure, RosterView};

#[derive(Debug)]
pub struct ServerError(String);

impl ServerError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ServerError {}

impl From<qf_sim::entities::PlayerReadError> for ServerError {
    fn from(error: qf_sim::entities::PlayerReadError) -> Self {
        Self::new(error.to_string())
    }
}

pub type ServerResult<T> = Result<T, ServerError>;

pub struct ServerConfig {
    pub seed: u64,
    pub max_clients: u8,
    pub flags: ServerFlags,
}

pub struct MatchInput {
    pub slot: SlotId,
    pub walk: WalkCommand,
    pub weapon: PlayerInput,
    pub cmd_seq: u32,
}

pub struct MatchCommand {
    pub slot: SlotId,
    pub name: String,
    pub args: String,
}

/// Owned compatibility frame materialized on request, not the transport history.
pub struct PublishedFrame {
    pub server_tick: u32,
    pub replication: ReplicationDelta,
    pub locals: Vec<(SlotId, LocalPlayerSnap)>,
    pub roster: Vec<PlayerRosterEntry>,
    pub roster_views: Arc<Vec<(SlotId, Vec<PlayerRosterEntry>)>>,
    pub hud: Vec<(SlotId, GametypeHudWire)>,
    pub projectile_views: Arc<Vec<(SlotId, Vec<qf_sim::combat::Projectile>)>>,
}

/// An immutable committed match publication. Recipient authorization is frozen at commit.
#[cfg_attr(test, derive(Clone))]
pub struct Publication {
    pub(crate) server_tick: u32,
    replication: ReplicationDelta,
    locals: Vec<(SlotId, LocalPlayerSnap)>,
    roster: Vec<PlayerRosterEntry>,
    roster_disclosures: Vec<(SlotId, Vec<RosterDisclosure>)>,
    hud: Vec<(SlotId, GametypeHudWire)>,
    projectile_views: Arc<Vec<(SlotId, Vec<Projectile>)>>,
}

/// The world-wide publication fields that can be shared between recipients.
#[derive(Clone, Copy)]
pub(crate) struct SnapshotWorld<'a> {
    pub(crate) movers: &'a [MoverPose],
    pub(crate) lump_visibility: &'a [(u16, bool)],
    pub(crate) dynamic_models: &'a [DynamicModelView],
}

/// A borrowed, already-authorized current view and independently selected base.
#[derive(Clone, Copy)]
pub(crate) struct RecipientSnapshot<'a> {
    pub(crate) server_tick: u32,
    pub(crate) local_player: &'a LocalPlayerSnap,
    pub(crate) hud: Option<&'a GametypeHudWire>,
    pub(crate) roster: RosterView<'a>,
    pub(crate) projectiles: &'a [Projectile],
    pub(crate) base: Option<RecipientSnapshotBase<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) struct RecipientSnapshotBase<'a> {
    pub(crate) server_tick: u32,
    pub(crate) local_player: Option<&'a LocalPlayerSnap>,
    pub(crate) hud: Option<&'a GametypeHudWire>,
    pub(crate) roster: RosterView<'a>,
    pub(crate) projectiles: &'a [Projectile],
}

impl RecipientSnapshot<'_> {
    pub(crate) fn without_base(self) -> Self {
        Self { base: None, ..self }
    }
}

impl Publication {
    pub fn server_tick(&self) -> u32 {
        self.server_tick
    }

    pub(crate) fn replication_tick(&self) -> u32 {
        self.replication.server_tick
    }

    pub(crate) fn snapshot_world(&self) -> SnapshotWorld<'_> {
        SnapshotWorld {
            movers: &self.replication.movers,
            lump_visibility: &self.replication.lump_visibility,
            dynamic_models: &self.replication.dynamic_models,
        }
    }

    pub(crate) fn snapshot_for_recipient<'a>(
        &'a self,
        base: Option<&'a Publication>,
        slot: SlotId,
    ) -> ServerResult<RecipientSnapshot<'a>> {
        let local_player = recipient_value(&self.locals, slot)
            .ok_or_else(|| ServerError::new("published frame has no local player for peer"))?;
        let hud = recipient_value(&self.hud, slot);
        let roster = recipient_value(&self.roster_disclosures, slot)
            .map(|disclosure| RosterView::new(&self.roster, disclosure))
            .ok_or_else(|| ServerError::new("published frame has no recipient roster view"))?;
        let projectiles = recipient_value(self.projectile_views.as_slice(), slot)
            .map(Vec::as_slice)
            .ok_or_else(|| ServerError::new("published frame has no recipient projectile view"))?;
        // A base can predate the recipient or lack individual fields independently.
        let base = base.map(|frame| RecipientSnapshotBase {
            server_tick: frame.server_tick,
            local_player: recipient_value(&frame.locals, slot),
            hud: recipient_base_hud(&frame.hud, slot, hud),
            roster: recipient_value(&frame.roster_disclosures, slot)
                .map(|disclosure| RosterView::new(&frame.roster, disclosure))
                .unwrap_or_else(RosterView::empty),
            projectiles: recipient_value(frame.projectile_views.as_slice(), slot)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        });
        Ok(RecipientSnapshot {
            server_tick: self.server_tick,
            local_player,
            hud,
            roster,
            projectiles,
            base,
        })
    }
}

fn recipient_value<T>(values: &[(SlotId, T)], slot: SlotId) -> Option<&T> {
    values
        .iter()
        .find(|(owner, _)| *owner == slot)
        .map(|(_, value)| value)
}

fn recipient_base_hud<'a>(
    values: &'a [(SlotId, GametypeHudWire)],
    slot: SlotId,
    current: Option<&GametypeHudWire>,
) -> Option<&'a GametypeHudWire> {
    let mut first = None;
    for (owner, old) in values {
        if *owner == slot {
            // The old comparison accepted any matching HUD for a duplicated slot.
            if current.is_some_and(|current| current == old) {
                return Some(old);
            }
            if first.is_none() {
                first = Some(old);
            }
        }
    }
    first
}

pub struct ServerMatch {
    inner: facade::Impl,
}

/// A pending delivery borrows this match boundary: transport can obtain only a recipient's view.
pub(crate) struct NetworkEvents<'a> {
    game: &'a facade::Impl,
    events: Vec<NetGameEvent>,
}

impl NetworkEvents<'_> {
    pub(crate) fn for_recipient(&self, slot: SlotId) -> Vec<NetGameEvent> {
        self.game.filter_events_for_recipient(slot, &self.events)
    }
}

impl ServerMatch {
    pub fn from_bsp(
        config: ServerConfig,
        bsp: Arc<Bsp>,
        gametype: Box<dyn GametypeProgram>,
    ) -> ServerResult<Self> {
        Self::from_bsp_with_knockback(config, bsp, gametype, KnockbackScales::default())
    }

    /// Constructs a match with explicit startup knockback cvar values.
    pub fn from_bsp_with_knockback(
        config: ServerConfig,
        bsp: Arc<Bsp>,
        gametype: Box<dyn GametypeProgram>,
        knockback: KnockbackScales,
    ) -> ServerResult<Self> {
        Self::from_bsp_with_settings(
            config,
            bsp,
            gametype,
            MatchSettings::with_knockback(knockback),
        )
    }

    /// Resolves operator settings before spawning the map.
    pub fn from_bsp_with_settings(
        config: ServerConfig,
        bsp: Arc<Bsp>,
        gametype: Box<dyn GametypeProgram>,
        settings: MatchSettings,
    ) -> ServerResult<Self> {
        facade::Impl::from_bsp(config, bsp, gametype, settings).map(|inner| Self { inner })
    }

    pub fn with_world(
        config: ServerConfig,
        world: Arc<dyn GameWorld>,
        models: Arc<dyn GameModels>,
        entities: &[Entity],
        catalog_models: &[Model],
        gametype: Box<dyn GametypeProgram>,
    ) -> ServerResult<Self> {
        Self::with_world_and_knockback(
            config,
            world,
            models,
            entities,
            catalog_models,
            gametype,
            KnockbackScales::default(),
        )
    }

    /// Constructs a match with explicit startup knockback cvar values and world adapters.
    pub fn with_world_and_knockback(
        config: ServerConfig,
        world: Arc<dyn GameWorld>,
        models: Arc<dyn GameModels>,
        entities: &[Entity],
        catalog_models: &[Model],
        gametype: Box<dyn GametypeProgram>,
        knockback: KnockbackScales,
    ) -> ServerResult<Self> {
        Self::with_world_and_settings(
            config,
            world,
            models,
            entities,
            catalog_models,
            gametype,
            MatchSettings::with_knockback(knockback),
        )
    }

    /// Resolves operator settings before spawning with supplied world adapters.
    pub fn with_world_and_settings(
        config: ServerConfig,
        world: Arc<dyn GameWorld>,
        models: Arc<dyn GameModels>,
        entities: &[Entity],
        catalog_models: &[Model],
        gametype: Box<dyn GametypeProgram>,
        settings: MatchSettings,
    ) -> ServerResult<Self> {
        facade::Impl::with_world(
            config,
            world,
            models,
            entities,
            catalog_models,
            gametype,
            settings,
        )
        .map(|inner| Self { inner })
    }

    /// Frozen effective settings for this match.
    pub fn settings(&self) -> &EffectiveSettings {
        self.inner.settings()
    }

    /// Effective flags, including a startup instagib override.
    pub fn flags(&self) -> ServerFlags {
        self.inner.flags()
    }

    pub fn add_human(&mut self, slot: SlotId, name: String, team: Team) -> ServerResult<()> {
        self.inner.add_human(slot, name, team)
    }

    pub(crate) fn take_join_feedback(&mut self, slot: SlotId) -> Option<&'static str> {
        self.inner.take_join_feedback(slot.as_u8())
    }

    pub fn add_bot(
        &mut self,
        slot: SlotId,
        name: String,
        bot: Box<dyn BotProgram>,
    ) -> ServerResult<()> {
        self.inner.add_bot(slot, name, bot)
    }

    pub fn remove(&mut self, slot: SlotId) -> ServerResult<()> {
        self.inner.remove(slot)
    }

    pub(crate) fn rename_player(&mut self, slot: SlotId, name: String) -> ServerResult<()> {
        self.inner.rename_player(slot, name)
    }

    pub fn command(&mut self, command: MatchCommand) -> ServerResult<bool> {
        self.inner.command(command)
    }

    pub(crate) fn command_with_result_id(
        &mut self,
        command: MatchCommand,
        result_id: u64,
    ) -> ServerResult<bool> {
        self.inner.command_with_result_id(command, result_id)
    }

    pub(crate) fn drain_command_results(&mut self) -> Vec<(u64, bool)> {
        self.inner.drain_command_results()
    }

    pub(crate) fn toggle_noclip_with_result_id(
        &mut self,
        slot: SlotId,
        result_id: u64,
    ) -> ServerResult<bool> {
        self.inner.toggle_noclip_with_result_id(slot, result_id)
    }

    pub fn start_match(&mut self) -> ServerResult<()> {
        self.inner.start_match()
    }

    pub fn tick(&mut self, inputs: &[MatchInput]) -> ServerResult<()> {
        self.step(inputs).map(drop)
    }

    /// Advances the match and returns the immutable publication committed by that step.
    pub fn step(&mut self, inputs: &[MatchInput]) -> ServerResult<Arc<Publication>> {
        self.inner.tick(inputs)
    }

    /// Returns the latest committed publication, including the initial tick.
    pub fn latest_publication(&self) -> ServerResult<Arc<Publication>> {
        self.inner.latest_publication()
    }

    pub(crate) fn publication_at(&self, tick: u32) -> Option<Arc<Publication>> {
        self.inner.publication_at(tick)
    }

    pub(crate) fn has_publication(&self, tick: u32) -> bool {
        self.inner.has_publication(tick)
    }

    /// Materializes the latest compatibility frame, optionally with a simulation delta.
    pub fn frame(&self, base_tick: Option<u32>) -> ServerResult<PublishedFrame> {
        self.inner.frame(base_tick)
    }

    pub fn options_schema(&mut self) -> ServerResult<Vec<GametypeOptionDef>> {
        self.inner.options_schema()
    }

    pub fn option_values(&mut self, slot: SlotId) -> ServerResult<Vec<(String, String)>> {
        self.inner.option_values(slot)
    }

    pub fn drain_events(&mut self) -> Vec<NetGameEvent> {
        self.inner.drain_events()
    }

    pub(crate) fn drain_network_events(&mut self) -> Option<NetworkEvents<'_>> {
        let mut events = self.drain_events();
        events.retain(|event| {
            !matches!(
                event,
                NetGameEvent::Weapon(qf_sim::combat::WeaponEvent::Damage { .. })
            )
        });
        (!events.is_empty()).then_some(NetworkEvents {
            game: &self.inner,
            events,
        })
    }

    pub fn state_hash(&self) -> u64 {
        self.inner.state_hash()
    }

    pub fn slot_kind(&self, slot: SlotId) -> SlotKind {
        self.inner.slot_kind(slot)
    }

    pub fn published_tick(&self) -> u32 {
        self.inner.published_tick()
    }
}

pub trait GameWorld: qf_sim::movement::pmove::PmoveWorld + Send + Sync {}
impl<T> GameWorld for T where T: qf_sim::movement::pmove::PmoveWorld + Send + Sync {}

pub trait GameModels: qf_sim::entities::BrushModels + Send + Sync {}
impl<T> GameModels for T where T: qf_sim::entities::BrushModels + Send + Sync {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Empty,
    Human,
    Bot,
}
