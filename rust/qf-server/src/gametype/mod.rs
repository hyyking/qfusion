mod api;
mod catalog;
mod hash;
mod host;

pub(crate) use api::movement_restriction;

use std::collections::BTreeMap;

use qf_math::Vec3;
use qf_protocol::GametypeOptionDef;
use qf_sim::{combat::Team, combat::player::DamageCause, entities::MapSpawnFilter};

use crate::{
    ServerError, ServerResult,
    settings::{CvarDeclaration, EffectiveSettings},
};

pub const BOMB_SCRIPT: &str = include_str!("../../scripts/gametypes/bomb.rhai");
pub const FREEPLAY_SCRIPT: &str = include_str!("../../scripts/gametypes/freeplay.rhai");
pub type HudValues = std::collections::BTreeMap<String, qf_sim::value::Value>;

/// Rule decisions sampled together for one player before the simulation step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActionPermissions {
    pub can_shoot: bool,
    /// Eligibility to ready or toggle readiness on; toggling off is still allowed.
    pub can_ready: bool,
    pub ready: bool,
}

/// A mode's choice for an automatic team request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TeamSelection {
    Team(Team),
    Unavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjectiveMarker {
    pub kind: String,
    pub label: String,
    pub origin: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScriptHash(pub [u8; 32]);

pub struct EntityCatalog {
    inner: catalog::Impl,
}

/// Required Rhai hooks are `spawn_filter()` or `spawn_filter(settings)`,
/// `init(g)`, and `tick(g)`. The optional `cvar_schema()` returns declarations
/// `{key,type,unit,default,min,max}` (`bool`, `int`, or `float`; booleans have
/// no min/max). Settings are resolved before `spawn_filter`, whose typed map
/// argument contains only declared engine and gametype settings. Its result has
/// `mode_tag`, `team_based`, `spawn_pickups`, `max_players_in_team`, and optional
/// `map_category` (`free|duel|team`) and `teammate_stun` (bool). Omitted policy
/// fields retain legacy behavior. Other optional hooks are `start_match(g)`,
/// `on_player_joined(g,id)`, `on_player_left(g,id)`, `on_team_change(g,id,team)`,
/// `on_command(g,id,name,args)->bool`,
/// `on_damage(g,victim,attacker,amount,cause)`, `options_schema(g)->array`,
/// `option_values(g,id)->map`, `action_permissions(g,id)->map`,
/// `select_team(g,id)->int`, `on_roster_changed(g)`, `round_reset_epoch(g)->int`,
/// `hud(g,id)->map`,
/// `public_objectives(g,id)->array`, and `on_reload(g,old_version)`. Each HUD and
/// recipient-specific query runs with that recipient's visibility context. `spawn_filter`
/// runs before world creation.
/// Schema entries are `{id,label,command,kind,count,choices}`, with kind
/// `toggle|single|multi` and choices `[{value,label}]`; HUD values follow
/// `BombHudWire`/Freeplay fields, and objective entries are
/// `{kind,label,origin}`. Required `g` methods and shapes: `now()->int`,
/// `rand(n:int)->int` (`n>0`), `cvar(key)->string` (legacy read-only),
/// `setting(key)->bool|int|float` (declared settings only),
/// `entities_by_classname(name)->array`, `entities_by_targetname(name)->array`,
/// `explosives(target)->array` (`origin,radius,damage,delay,mover`),
/// `trace(start,end,mins,maxs)->map` and `trace_standing(start,end)->map`
/// (`fraction,end,normal,start_solid`), `standing_bounds(origin)->map` (`mins,maxs`),
/// `los(start,end)->bool`, `in_world(point)->bool`,
/// `box_overlaps(a_mins,a_maxs,b_mins,b_maxs)->bool`,
/// `players_in_los_radius(origin,radius,team)->array` (team `-1` means any),
/// `players()->array` (`{id}`), `team(id)->int`, `alive(id)->bool`,
/// `is_spectator(id)->bool`, `is_bot(id)->bool`, `can_join_team(id,team)->bool`,
/// `origin(id)->vec`, `velocity(id)->vec`,
/// `forward(id)->vec`, `health(id)->float`, `armor(id)->float`,
/// `stat(id,key)->int`, `set_team(id,team)`, `try_set_team(id,team)->bool`,
/// `set_team_limit(limit)` (init only), `spawn_at(id,origin,yaw)`,
/// `ghost(id)`, `set_noclip(id,bool)`, `set_health(id,float)`,
/// `set_armor(id,float)`, `apply_damage(id,amount)->bool`,
/// `radius_damage(origin,radius,damage,falloff)->array` (`{victim,amount}`),
/// `give_weapon(id,name,ammo)`, `clear_weapons(id)`,
/// `select_weapon(id,name)`, `set_infinite_ammo(id,bool)`,
/// `set_movement_restriction(#{max_speed: int, dash_speed: 0, jump: false,
/// dash: false, walljump: false})` assigns a speed in `0..=2000` and disables
/// those actions together; `set_movement_locked(false)` removes it.
/// `set_movement_locked(true)` retains the legacy 100-speed restriction.
/// `set_stat(id,key,int)`,
/// `set_world_model(id,model,origin,yaw)`, `clear_world_model(id)`,
/// `schedule_timer(delay_ms,repeat_ms,tag,payload)->int`, `cancel_timer(id)->bool`,
/// `clear_timers()`, `take_due_timers()->array` (`{id,tag,payload,due_ms}`),
/// `destroy_mover(lump)->bool`, `reset_movers()`, `use_entity(lump)`,
/// `register_objective_site(label,origin)` (init hook only; origin must match a
/// static catalog entity within 1 unit, or its static ground-projection range),
/// and `emit(kind,map)`. Vectors are `[x,y,z]`; script IDs are `i64`, hook slots are
/// validated `u8<64`, absent attacker is `-1`, and teams are Alpha=0, Beta=1,
/// Spectator=2. Numbers are finite and bounded; query hooks are read-only and use
/// cached publication-boundary results. Optional-hook lookup uses actual arity and
/// propagates runtime errors; the legacy four-argument damage hook is adapted.
/// `spawn_at` updates pose and increments teleport sequence once; radius damage is a
/// query whose dispatch policy goes through `on_damage`. Timers are relative to
/// current sim time and use integer payloads as keys into script-owned records.
/// Keep helpers `vadd`, `vsub`, `vscale`, and `to_num`; no wall clock, filesystem,
/// network, eval, or imports are exposed.
pub struct GametypeContext<'a> {
    pub(crate) access: &'a mut dyn GametypeAccess,
    pub(crate) viewer_slot: Option<u8>,
    pub(crate) in_init: bool,
}

pub trait GametypeProgram {
    fn settings_schema(&mut self) -> ServerResult<Vec<CvarDeclaration>> {
        Ok(Vec::new())
    }

    fn spawn_filter(&mut self) -> ServerResult<MapSpawnFilter>;

    fn spawn_filter_with_settings(
        &mut self,
        _settings: &EffectiveSettings,
    ) -> ServerResult<MapSpawnFilter> {
        self.spawn_filter()
    }

    fn init(&mut self, g: &mut GametypeContext<'_>) -> ServerResult<()>;
    fn tick(&mut self, g: &mut GametypeContext<'_>) -> ServerResult<()>;

    fn start_match(&mut self, _g: &mut GametypeContext<'_>) -> ServerResult<()> {
        Ok(())
    }

    fn on_player_joined(&mut self, _g: &mut GametypeContext<'_>, _slot: u8) -> ServerResult<()> {
        Ok(())
    }

    fn on_player_left(&mut self, _g: &mut GametypeContext<'_>, _slot: u8) -> ServerResult<()> {
        Ok(())
    }

    fn on_team_change(
        &mut self,
        _g: &mut GametypeContext<'_>,
        _slot: u8,
        _team: Team,
    ) -> ServerResult<()> {
        Ok(())
    }

    fn on_command(
        &mut self,
        _g: &mut GametypeContext<'_>,
        _slot: u8,
        _name: &str,
        _args: &str,
    ) -> ServerResult<bool> {
        Ok(false)
    }

    fn on_damage(
        &mut self,
        _g: &mut GametypeContext<'_>,
        _victim: u8,
        _attacker: Option<u8>,
        _amount: f32,
        _cause: DamageCause,
    ) -> ServerResult<()> {
        Ok(())
    }

    fn options_schema(
        &mut self,
        _g: &mut GametypeContext<'_>,
    ) -> ServerResult<Vec<GametypeOptionDef>> {
        Ok(Vec::new())
    }

    fn option_values(
        &mut self,
        _g: &mut GametypeContext<'_>,
        _slot: u8,
    ) -> ServerResult<Vec<(String, String)>> {
        Ok(Vec::new())
    }

    fn hud(&mut self, _g: &mut GametypeContext<'_>, _slot: u8) -> ServerResult<HudValues> {
        Ok(BTreeMap::new())
    }

    /// `None` selects the legacy HUD adapter. Readiness commands are also sampled
    /// at their serialized command boundary, before the pre-step sample.
    fn action_permissions(
        &mut self,
        _g: &mut GametypeContext<'_>,
        _slot: u8,
    ) -> ServerResult<Option<ActionPermissions>> {
        Ok(None)
    }

    /// `None` selects the legacy automatic-team policy.
    fn select_team(
        &mut self,
        _g: &mut GametypeContext<'_>,
        _slot: u8,
    ) -> ServerResult<Option<TeamSelection>> {
        Ok(None)
    }

    /// Return true if the mode owns roster-dependent readiness.
    fn on_roster_changed(&mut self, _g: &mut GametypeContext<'_>) -> ServerResult<bool> {
        Ok(false)
    }

    /// A changed epoch explicitly signals a round reset; `None` is the legacy adapter.
    fn round_reset_epoch(&mut self, _g: &mut GametypeContext<'_>) -> ServerResult<Option<u64>> {
        Ok(None)
    }

    fn public_objectives(
        &mut self,
        _g: &mut GametypeContext<'_>,
        _slot: u8,
    ) -> ServerResult<Vec<ObjectiveMarker>> {
        Ok(Vec::new())
    }

    fn reload(&mut self, _g: &mut GametypeContext<'_>, _source: &str) -> ServerResult<()> {
        Err(ServerError::new("gametype reload is unsupported"))
    }

    fn begin_read_batch(&mut self) {}

    fn end_read_batch(&mut self) {}

    fn state_hash(&self) -> u64;
}

pub struct RhaiGametypeHost {
    inner: host::Impl,
    startup: Option<(EffectiveSettings, MapSpawnFilter)>,
}

impl RhaiGametypeHost {
    pub fn compile(source: &str) -> ServerResult<Self> {
        host::Impl::compile(source).map(|inner| Self {
            inner,
            startup: None,
        })
    }

    pub fn script_hash(&self) -> ScriptHash {
        self.inner.script_hash()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ScriptValue {
    Unit,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<ScriptValue>),
    Map(BTreeMap<String, ScriptValue>),
}

pub(crate) trait GametypeAccess {
    fn call(&mut self, name: &str, args: &[ScriptValue]) -> ServerResult<ScriptValue>;
    fn set_in_init(&mut self, _in_init: bool) {}
}

impl<'a> GametypeContext<'a> {
    pub(crate) fn with_viewer(
        access: &'a mut dyn GametypeAccess,
        viewer_slot: Option<u8>,
        in_init: bool,
    ) -> Self {
        Self {
            access,
            viewer_slot,
            in_init,
        }
    }

    pub fn call(&mut self, name: &str, args: &[ScriptValue]) -> ServerResult<ScriptValue> {
        debug_assert!(self.viewer_slot.is_none_or(|slot| slot < 64));
        self.access.call(name, args)
    }
}
