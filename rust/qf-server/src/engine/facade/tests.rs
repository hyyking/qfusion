use super::{
    BotSnapshotProjection, PlayerProjection, SampledActions, missing_walk_command,
    sanitize_decision, sanitize_walk,
};
use crate::bot::{BotContext, BotDecision, BotProgram, RhaiBotHost};
use crate::gametype::{GametypeContext, GametypeProgram, HudValues, RhaiGametypeHost, ScriptValue};
use crate::test_world::EmptyWorld;
use crate::{MatchCommand, ServerConfig, ServerMatch, ServerResult};
use qf_content::bsp::entities::Entity;
use qf_math::{Angles, Vec3, ViewAngles};
use qf_protocol::{NetGameEvent, ServerFlags, SlotId};
use qf_sim::combat::{PlayerInput, Projectile, Team, WeaponEvent, WeaponId};
use qf_sim::entities::BrushModels;
use qf_sim::movement::pmove::{PmTrace, PmoveWorld};
use qf_sim::movement::walk::{WalkCommand, WalkPlayer};
use qf_sim::value::Value;
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

fn pending_damage(request: qf_sim::combat::DamageRequest) -> super::PendingDamage {
    super::PendingDamage {
        request,
        life_revision: None,
    }
}

fn damage_contract_match(source: &str, players: u8) -> ServerMatch {
    let world = Arc::new(EmptyWorld);
    let mut game = ServerMatch::with_world(
        ServerConfig {
            seed: 11,
            max_clients: players,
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
        Box::new(RhaiGametypeHost::compile(source).unwrap()),
    )
    .unwrap();
    for slot in 0..players {
        game.add_human(SlotId::new(slot).unwrap(), format!("p{slot}"), Team::Alpha)
            .unwrap();
    }
    game.tick(&[]).unwrap();
    game.drain_events();
    game
}

#[derive(Default)]
struct VisibilityWorld {
    blocked: Arc<std::sync::atomic::AtomicBool>,
    traces: AtomicUsize,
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
        self.traces.fetch_add(1, Ordering::Relaxed);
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

    fn box_touches_model(&self, _index: usize, _origin: Vec3, _mins: Vec3, _maxs: Vec3) -> bool {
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

#[test]
fn committed_recipient_policy_survives_live_changes_and_hold_expiry() {
    #[derive(Default)]
    struct CompleteWall(std::sync::atomic::AtomicBool);
    impl PmoveWorld for CompleteWall {
        fn trace(&self, start: Vec3, mins: Vec3, maxs: Vec3, end: Vec3, _: u32) -> PmTrace {
            let mut trace = PmTrace::miss(end);
            if self.0.load(Ordering::Relaxed)
                && mins == Vec3::ZERO
                && maxs == Vec3::ZERO
                && ((start.x < 400.0 && end.x > 400.0) || (end.x < 400.0 && start.x > 400.0))
            {
                trace.fraction = (400.0 - start.x) / (end.x - start.x);
                trace.end_position = start.lerp(end, trace.fraction);
                trace.contents = qf_sim::movement::pmove::CONTENTS_SOLID;
            }
            trace
        }
        fn point_contents(&self, _: Vec3) -> u32 {
            0
        }
    }
    impl BrushModels for CompleteWall {
        fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
            None
        }
        fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
            false
        }
    }

    let script = r#"
        fn spawn_filter() { #{ mode_tag: "frozen-visibility", team_based: true, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            if id == 0 { g.spawn_at(id, [0.0, 0.0, 80.0], 0.0); }
            else { g.spawn_at(id, [800.0, 0.0, 80.0], 180.0); }
        }
    "#;
    let world = Arc::new(CompleteWall::default());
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
        world.clone(),
        &[],
        &[],
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
    )
    .unwrap();
    let viewer = SlotId::new(0).unwrap();
    let target = SlotId::new(1).unwrap();
    game.add_human(viewer, "viewer".into(), Team::Alpha)
        .unwrap();
    game.add_human(target, "target".into(), Team::Beta).unwrap();
    let base = game.step(&[]).unwrap();
    assert!(Arc::ptr_eq(&base, &game.latest_publication().unwrap()));
    let original = base
        .snapshot_for_recipient(None, viewer)
        .unwrap()
        .roster
        .find(target)
        .unwrap()
        .to_owned();
    assert!(original.pose.is_some());

    world.0.store(true, Ordering::Relaxed);
    assert!(Arc::ptr_eq(&base, &game.latest_publication().unwrap()));
    let projections = game.inner.live_player_projections();
    let (wire, lookahead) = game
        .inner
        .wire_visibility_matrix(&projections, game.inner.sim.map().mover_poses());
    assert!(
        !wire[1] && !lookahead[1],
        "viewer={:?} target={:?} wire={} lookahead={}",
        projections[&0].pmove.origin,
        projections[&1].pmove.origin,
        wire[1],
        lookahead[1]
    );
    let mut held = game.step(&[]).unwrap();
    for _ in 0..31 {
        held = game.step(&[]).unwrap();
    }
    assert!(
        held.snapshot_for_recipient(None, viewer)
            .unwrap()
            .roster
            .find(target)
            .unwrap()
            .to_owned()
            .pose
            .is_some()
    );
    let current = game.step(&[]).unwrap();
    assert!(Arc::ptr_eq(&current, &game.latest_publication().unwrap()));
    let recipient = current.snapshot_for_recipient(Some(&base), viewer).unwrap();
    assert!(
        recipient
            .roster
            .find(target)
            .unwrap()
            .to_owned()
            .pose
            .is_none()
    );
    assert_eq!(
        recipient
            .base
            .unwrap()
            .roster
            .find(target)
            .unwrap()
            .to_owned(),
        original
    );
}

fn spatial_test_players(game: &ServerMatch) -> BTreeMap<u8, PlayerProjection> {
    game.inner.live_player_projections()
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
    loop_test_match_with_script(world, entities, LOOP_TEST_SCRIPT)
}

fn loop_test_match_with_script(
    world: Arc<VisibilityWorld>,
    entities: &[Entity],
    script: &str,
) -> ServerMatch {
    let game_type = RhaiGametypeHost::compile(script).unwrap();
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

struct LegacyHudProbe {
    hud_calls: Arc<AtomicUsize>,
    batches: Arc<(AtomicUsize, AtomicUsize)>,
}

impl GametypeProgram for LegacyHudProbe {
    fn spawn_filter(&mut self) -> ServerResult<qf_sim::entities::MapSpawnFilter> {
        Ok(qf_sim::entities::MapSpawnFilter {
            mode_tag: "legacy-hud-probe".into(),
            team_based: false,
            spawn_pickups: false,
            max_players_in_team: 0,
            map_category: None,
            teammate_stun: None,
        })
    }

    fn init(&mut self, _g: &mut GametypeContext<'_>) -> ServerResult<()> {
        Ok(())
    }
    fn tick(&mut self, _g: &mut GametypeContext<'_>) -> ServerResult<()> {
        Ok(())
    }

    fn hud(&mut self, _g: &mut GametypeContext<'_>, _slot: u8) -> ServerResult<HudValues> {
        self.hud_calls.fetch_add(1, Ordering::Relaxed);
        Ok(BTreeMap::from([("can_shoot".into(), Value::Bool(true))]))
    }

    fn begin_read_batch(&mut self) {
        self.batches.0.fetch_add(1, Ordering::Relaxed);
    }
    fn end_read_batch(&mut self) {
        self.batches.1.fetch_add(1, Ordering::Relaxed);
    }
    fn state_hash(&self) -> u64 {
        0
    }
}

#[test]
fn legacy_hud_is_sampled_once_and_read_batch_extension_hooks_remain_active() {
    let hud_calls = Arc::new(AtomicUsize::new(0));
    let batches = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    let world = Arc::new(VisibilityWorld::default());
    let mut game = ServerMatch::with_world(
        ServerConfig {
            seed: 1,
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
        Box::new(LegacyHudProbe {
            hud_calls: hud_calls.clone(),
            batches: batches.clone(),
        }),
    )
    .unwrap();
    let before = batches.0.load(Ordering::Relaxed);
    game.add_human(SlotId::new(0).unwrap(), "legacy".into(), Team::Alpha)
        .unwrap();
    game.tick(&[]).unwrap();
    assert_eq!(hud_calls.load(Ordering::Relaxed), 1);
    assert_eq!(batches.0.load(Ordering::Relaxed), before + 1);
    assert_eq!(batches.1.load(Ordering::Relaxed), before + 1);
    game.tick(&[]).unwrap();
    assert_eq!(hud_calls.load(Ordering::Relaxed), 2);
}

#[test]
fn explicit_round_reset_ignores_hud_and_preserves_loop_order_and_visibility() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "reset-test", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { this.epoch = 0; this.round = 0; }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            if id == 1 { g.spawn_at(id, [800.0, 0.0, 24.0], 0.0); }
            else { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
        }
        fn action_permissions(g, id) { #{ can_shoot: false, can_ready: false, ready: false } }
        fn round_reset_epoch(g) { this.epoch }
        fn on_command(g, id, name, args) {
            if name == "fake_hud" { this.round += 1; g.emit("announcement", #{text: "hud"}); return true; }
            if name == "reset" { this.epoch += 1; g.emit("announcement", #{text: "reset"}); return true; }
            false
        }
        fn hud(g, id) { #{ gametype: "bomb", match_state: "playing", round_state: "pre", round: this.round, bomb: "idle" } }
    "#;
    let world = Arc::new(VisibilityWorld::default());
    let mut game = loop_test_match_with_script(world.clone(), &[], script);
    game.add_human(SlotId::new(0).unwrap(), "hidden".into(), Team::Alpha)
        .unwrap();
    game.add_human(SlotId::new(1).unwrap(), "visible".into(), Team::Beta)
        .unwrap();
    game.add_bot(
        SlotId::new(2).unwrap(),
        "hidden-bot".into(),
        Box::new(RhaiBotHost::compile("fn init_bot(b) {} fn tick_bot(b) {}").unwrap()),
    )
    .unwrap();
    game.add_human(SlotId::new(3).unwrap(), "spectator".into(), Team::Spectator)
        .unwrap();
    game.tick(&[]).unwrap();
    game.drain_events();
    world.blocked.store(true, Ordering::Relaxed);

    let start = world_loop_start(Vec3::new(800.0, 0.0, 24.0));
    for (slot, visible) in [(0, false), (1, true), (2, false), (3, true)] {
        let output = game
            .inner
            .filter_events_for_recipient(SlotId::new(slot).unwrap(), std::slice::from_ref(&start));
        assert_eq!(loop_start_count(&output, 77), usize::from(visible));
    }

    let command = |name: &str| MatchCommand {
        slot: SlotId::new(0).unwrap(),
        name: name.into(),
        args: String::new(),
    };
    game.command(command("fake_hud")).unwrap();
    game.tick(&[]).unwrap();
    let fake_events = game.drain_events();
    assert_eq!(loop_stop_count(&fake_events, 77), 0);
    assert!(game.inner.active_world_loops.borrow().contains_key(&77));

    game.command(command("reset")).unwrap();
    game.tick(&[]).unwrap();
    let mut reset_events = game.drain_events();
    assert!(matches!(
        reset_events.first(),
        Some(NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStop {
            key: 77
        }))
    ));
    assert!(reset_events.iter().any(|event| matches!(
        event,
        NetGameEvent::Announcement { text } if text == "reset"
    )));
    assert!(game.inner.active_world_loops.borrow().is_empty());
    assert!(game.inner.authorized_active_loops.borrow().is_empty());

    reset_events.push(start);
    for (slot, visible) in [(0, false), (1, true), (2, false), (3, true)] {
        let output = game
            .inner
            .filter_events_for_recipient(SlotId::new(slot).unwrap(), &reset_events);
        assert_eq!(loop_stop_count(&output, 77), 1);
        assert_eq!(loop_start_count(&output, 77), usize::from(visible));
        if visible {
            let stop = output
                .iter()
                .position(|event| loop_stop_count(std::slice::from_ref(event), 77) == 1)
                .unwrap();
            let start = output
                .iter()
                .position(|event| loop_start_count(std::slice::from_ref(event), 77) == 1)
                .unwrap();
            assert!(stop < start);
        }
    }
}

#[test]
fn explicit_round_reset_works_without_recipients_and_legacy_bomb_hud_still_resets() {
    let explicit = r#"
        fn spawn_filter() { #{ mode_tag: "empty-reset", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { this.epoch = 0; }
        fn tick(g) { if g.now() == 8 { this.epoch += 1; } }
        fn round_reset_epoch(g) { this.epoch }
    "#;
    let world = Arc::new(VisibilityWorld::default());
    let mut game = loop_test_match_with_script(world.clone(), &[], explicit);
    game.inner
        .update_active_world_loop(&world_loop_start(Vec3::ZERO));
    game.tick(&[]).unwrap();
    assert!(game.inner.active_world_loops.borrow().contains_key(&77));
    game.tick(&[]).unwrap();
    assert!(game.inner.active_world_loops.borrow().is_empty());
    assert_eq!(loop_stop_count(&game.drain_events(), 77), 1);

    let legacy = r#"
        fn spawn_filter() { #{ mode_tag: "legacy-reset", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { this.round = 0; }
        fn tick(g) { }
        fn on_command(g, id, name, args) { this.round += 1; true }
        fn hud(g, id) { #{ gametype: "bomb", match_state: "playing", round_state: "pre", round: this.round, bomb: "idle" } }
    "#;
    for script in [
        legacy.to_owned(),
        format!(
            "{legacy}\nfn action_permissions(g, id) {{ #{{ can_shoot: false, can_ready: false, ready: false }} }}"
        ),
    ] {
        let mut game = loop_test_match_with_script(world.clone(), &[], &script);
        game.add_human(SlotId::new(0).unwrap(), "legacy".into(), Team::Alpha)
            .unwrap();
        game.tick(&[]).unwrap();
        game.drain_events();
        game.inner
            .update_active_world_loop(&world_loop_start(Vec3::ZERO));
        game.command(MatchCommand {
            slot: SlotId::new(0).unwrap(),
            name: "advance".into(),
            args: String::new(),
        })
        .unwrap();
        game.tick(&[]).unwrap();
        assert_eq!(loop_stop_count(&game.drain_events(), 77), 1);
    }
}

#[test]
fn rejected_team_attempt_does_not_hide_a_successful_mode_fallback() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "fallback", team_based: true, spawn_pickups: false, max_players_in_team: 1 } }
        fn init(g) { }
        fn tick(g) { }
        fn on_command(g, id, name, args) {
            if name == "fallback" { g.try_set_team(id, 0); return g.try_set_team(id, 1); }
            if name == "force" { g.set_team(id, 0); return true; }
            false
        }
    "#;
    let mut game = loop_test_match_with_script(Arc::new(VisibilityWorld::default()), &[], script);
    for (slot, team) in [(0, Team::Alpha), (1, Team::Spectator), (2, Team::Spectator)] {
        game.add_human(SlotId::new(slot).unwrap(), format!("human-{slot}"), team)
            .unwrap();
    }
    game.tick(&[]).unwrap();
    game.drain_events();
    let command = |slot, name: &str| MatchCommand {
        slot: SlotId::new(slot).unwrap(),
        name: name.into(),
        args: String::new(),
    };
    assert!(game.inner.apply_command(command(1, "fallback")).unwrap());
    assert_eq!(game.inner.live_roster_player(1).unwrap().team, Team::Beta);
    assert!(!game.inner.apply_command(command(2, "force")).unwrap());
    assert_eq!(
        game.inner.live_roster_player(2).unwrap().team,
        Team::Spectator
    );
    assert_eq!(
        game.drain_events()
            .iter()
            .filter(|event| matches!(event, NetGameEvent::Announcement { text } if text == "Team Alpha is FULL"))
            .count(),
        2
    );
}

#[test]
fn typed_ready_permission_guards_commands_but_allows_unready() {
    let script = r#"
        fn spawn_filter() { #{ mode_tag: "ready-permission", team_based: true, spawn_pickups: false, max_players_in_team: 0 } }
        fn init(g) { this.allow = false; this.ready = false; }
        fn tick(g) { }
        fn action_permissions(g, id) { #{ can_shoot: false, can_ready: this.allow, ready: this.ready } }
        fn hud(g, id) { #{ match_state: "warmup", ready: false } }
        fn on_command(g, id, name, args) {
            if name == "enable" { this.allow = true; return true; }
            if name == "disable" { this.allow = false; return true; }
            if name == "ready" { this.ready = true; return true; }
            if name == "toggleready" { this.ready = !this.ready; return true; }
            false
        }
    "#;
    let mut game = loop_test_match_with_script(Arc::new(VisibilityWorld::default()), &[], script);
    game.add_human(SlotId::new(0).unwrap(), "human".into(), Team::Alpha)
        .unwrap();
    game.add_human(SlotId::new(1).unwrap(), "spectator".into(), Team::Spectator)
        .unwrap();
    game.add_bot(
        SlotId::new(2).unwrap(),
        "bot".into(),
        Box::new(RhaiBotHost::compile("fn init_bot(b) {} fn tick_bot(b) {}").unwrap()),
    )
    .unwrap();
    game.tick(&[]).unwrap();
    let command = |slot, name: &str| MatchCommand {
        slot: SlotId::new(slot).unwrap(),
        name: name.into(),
        args: String::new(),
    };
    assert!(!game.inner.apply_command(command(0, "ready")).unwrap());
    assert!(!game.inner.apply_command(command(2, "ready")).unwrap());
    assert!(game.inner.apply_command(command(0, "enable")).unwrap());
    assert!(!game.inner.apply_command(command(1, "ready")).unwrap());
    assert!(game.inner.apply_command(command(0, "ready")).unwrap());
    assert!(game.inner.apply_command(command(0, "disable")).unwrap());
    assert!(game.inner.apply_command(command(0, "toggleready")).unwrap());
    game.tick(&[]).unwrap();
    let local = game
        .frame(None)
        .unwrap()
        .locals
        .into_iter()
        .find(|(slot, _)| slot.as_u8() == 0)
        .unwrap()
        .1;
    assert!(!local.is_ready);
    assert!(!local.can_ready);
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
fn human_only_carrier_validation_skips_unused_bot_traces() {
    let world = Arc::new(VisibilityWorld::default());
    let mut game = loop_test_match(world.clone(), &[]);
    for (slot, team) in [(0, Team::Alpha), (1, Team::Beta)] {
        game.add_human(SlotId::new(slot).unwrap(), format!("human-{slot}"), team)
            .unwrap();
    }
    game.tick(&[]).unwrap();
    let origin = |slot| game.inner.sim.map().player(slot).unwrap().state.origin;
    let origins = [origin(0), origin(1)];
    let mut huds = BTreeMap::from([(
        0,
        BTreeMap::from([
            ("carrying".into(), Value::Bool(true)),
            ("bomb_origin".into(), Value::Vec3(origins[0])),
        ]),
    )]);
    game.inner
        .pending_bot_events
        .push(NetGameEvent::Announcement {
            text: "discarded without observers".into(),
        });
    world.traces.store(0, Ordering::Relaxed);

    assert_eq!(
        game.inner.run_bots(&BTreeMap::new(), &huds).unwrap(),
        Some(0)
    );
    assert!(game.inner.pending_bot_events.is_empty());
    assert_eq!(world.traces.load(Ordering::Relaxed), 0);

    huds.get_mut(&0)
        .unwrap()
        .insert("bomb_origin".into(), Value::Vec3(origins[0] + Vec3::X));
    assert_eq!(game.inner.run_bots(&BTreeMap::new(), &huds).unwrap(), None);
    huds.get_mut(&0)
        .unwrap()
        .insert("bomb_origin".into(), Value::Vec3(origins[0]));
    huds.insert(
        1,
        BTreeMap::from([
            ("carrying".into(), Value::Bool(true)),
            ("bomb_origin".into(), Value::Vec3(origins[1])),
        ]),
    );
    assert_eq!(game.inner.run_bots(&BTreeMap::new(), &huds).unwrap(), None);
    game.inner.sim.set_alive(1, false);
    assert_eq!(
        game.inner.run_bots(&BTreeMap::new(), &huds).unwrap(),
        Some(0)
    );
}

struct BotHookRecorder(Arc<Mutex<Vec<&'static str>>>);

impl BotProgram for BotHookRecorder {
    fn init_bot(&mut self, _bot: &mut BotContext<'_>) -> ServerResult<()> {
        self.0.lock().unwrap().push("init");
        Ok(())
    }

    fn tick_bot(&mut self, _bot: &mut BotContext<'_>) -> ServerResult<BotDecision> {
        self.0.lock().unwrap().push("tick");
        Ok(BotDecision::neutral())
    }

    fn on_bot_event(
        &mut self,
        _bot: &mut BotContext<'_>,
        event: &NetGameEvent,
    ) -> ServerResult<()> {
        if matches!(event, NetGameEvent::Announcement { text } if text == "probe") {
            self.0.lock().unwrap().push("event");
        }
        Ok(())
    }

    fn state_hash(&self) -> u64 {
        0
    }
}

#[test]
fn bot_observations_preserve_join_reuse_and_event_order() {
    let world = Arc::new(VisibilityWorld::default());
    let mut game = loop_test_match(world, &[]);
    let slot = SlotId::new(0).unwrap();
    let first = Arc::new(Mutex::new(Vec::new()));
    game.add_bot(
        slot,
        "first".into(),
        Box::new(BotHookRecorder(first.clone())),
    )
    .unwrap();
    game.tick(&[]).unwrap();
    assert_eq!(*first.lock().unwrap(), ["init"]);

    game.inner
        .pending_bot_events
        .push(NetGameEvent::Announcement {
            text: "probe".into(),
        });
    game.tick(&[]).unwrap();
    assert_eq!(*first.lock().unwrap(), ["init", "event", "tick"]);

    let replacement = Arc::new(Mutex::new(Vec::new()));
    game.remove(slot).unwrap();
    game.add_bot(
        slot,
        "replacement".into(),
        Box::new(BotHookRecorder(replacement.clone())),
    )
    .unwrap();
    game.inner
        .pending_bot_events
        .push(NetGameEvent::Announcement {
            text: "probe".into(),
        });
    game.tick(&[]).unwrap();
    assert_eq!(*replacement.lock().unwrap(), ["init", "event", "tick"]);

    game.remove(slot).unwrap();
    game.tick(&[]).unwrap();
    let after_gap = Arc::new(Mutex::new(Vec::new()));
    game.add_bot(
        slot,
        "after-gap".into(),
        Box::new(BotHookRecorder(after_gap.clone())),
    )
    .unwrap();
    game.tick(&[]).unwrap();
    assert_eq!(*after_gap.lock().unwrap(), ["init"]);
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
fn network_drain_keeps_damage_requests_local_without_losing_loop_updates() {
    let mut game = spatial_privacy_match(Arc::new(VisibilityWorld::default()));
    game.drain_events();
    let damage = NetGameEvent::Weapon(WeaponEvent::Damage {
        victim: 1,
        attacker: 0,
        weapon: WeaponId::Gunblade,
        amount: 10.0,
    });
    game.inner.events.push(damage.clone());
    assert!(game.drain_network_events().is_none());
    let start = world_loop_start(Vec3::new(800.0, 0.0, 24.0));
    game.inner.update_active_world_loop(&start);
    game.inner.events.push(damage.clone());
    assert!(game.drain_events().contains(&damage));
    game.inner.events.push(damage);
    let delivery = game
        .drain_network_events()
        .unwrap()
        .for_recipient(SlotId::new(0).unwrap());
    assert_eq!(loop_start_count(&delivery, 77), 1);
    assert!(
        !delivery
            .iter()
            .any(|e| matches!(e, NetGameEvent::Weapon(WeaponEvent::Damage { .. })))
    );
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
    let mut previous = game.inner.history.back().unwrap().as_ref().clone();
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
fn projectile_publication_uses_live_state_after_same_tick_rerun() {
    let world = Arc::new(VisibilityWorld::default());
    let mut game = loop_test_match(world.clone(), &[]);
    let slot = SlotId::new(0).unwrap();
    game.add_human(slot, "owner".into(), Team::Alpha).unwrap();
    game.tick(&[]).unwrap();
    game.inner
        .sim
        .inventory_mut(0)
        .unwrap()
        .give_weapon(WeaponId::RocketLauncher, 20);
    for _ in 0..30 {
        game.inner.sim.tick(world.as_ref(), world.as_ref()).unwrap();
    }
    game.inner.sim.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..PlayerInput::default()
        },
    );
    game.inner.sim.tick(world.as_ref(), world.as_ref()).unwrap();
    let committed = game.inner.sim.collect_replication_baseline().projectiles;
    assert_eq!(committed.len(), 1);
    let time_ms = i64::try_from(game.inner.sim.map().tick()).unwrap() * 8;
    game.inner
        .sim
        .map_mut()
        .tick_players(world.as_ref(), world.as_ref(), time_ms)
        .unwrap();
    let live = game.inner.sim.map().projectiles();
    assert_eq!(live.len(), 1);
    assert_ne!(live[0].origin, committed[0].origin);

    let frame = game.inner.freeze_metadata(None, None, None).unwrap().frame;
    assert_eq!(frame.replication.projectiles, committed);
    assert_eq!(frame.projectile_views[0].1, live);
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
            actions: SampledActions::default(),
            inventory: game.inner.sim.inventory(2).expect("bot inventory"),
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
    let mover_hidden = game
        .inner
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
        .pending_damage
        .push(pending_damage(qf_sim::combat::DamageRequest {
            victim: 0,
            attacker: None,
            amount: 30.0,
            cause: qf_sim::combat::DamageCause::Weapon,
            weapon: None,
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
    game.inner.pending_damage.extend([
        pending_damage(qf_sim::combat::DamageRequest {
            victim: 1,
            attacker: Some(0),
            amount: 20.0,
            cause: qf_sim::combat::DamageCause::Weapon,
            weapon: None,
        }),
        pending_damage(qf_sim::combat::DamageRequest {
            victim: 0,
            attacker: Some(2),
            amount: 12.0,
            cause: qf_sim::combat::DamageCause::Blast,
            weapon: None,
        }),
        pending_damage(qf_sim::combat::DamageRequest {
            victim: 1,
            attacker: None,
            amount: 6.0,
            cause: qf_sim::combat::DamageCause::World,
            weapon: None,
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
        .pending_damage
        .push(pending_damage(qf_sim::combat::DamageRequest {
            victim: 1,
            attacker: Some(0),
            amount: 99.0,
            cause: qf_sim::combat::DamageCause::Weapon,
            weapon: None,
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
fn split_damage_batch_keeps_first_weapon_for_ambiguous_equal_hits() {
    use qf_sim::sim::SimEvent;

    let source = r#"
        fn spawn_filter() { #{mode_tag: "duplicate-hits", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            g.spawn_at(id, [id * 100.0, 0.0, 24.0], 0.0);
            g.set_health(id, 100.0);
            g.set_armor(id, 0.0);
        }
        fn on_damage(g, victim, attacker, amount, cause) { g.apply_damage(victim, amount); }
        fn hud(g, id) { #{can_shoot: false} }
    "#;
    let mut game = damage_contract_match(source, 2);
    let request = qf_sim::combat::DamageRequest {
        victim: 1,
        attacker: Some(0),
        amount: 60.0,
        cause: qf_sim::combat::DamageCause::Weapon,
        weapon: Some(WeaponId::Electrobolt),
    };
    let weapon = |weapon| {
        SimEvent::Weapon(WeaponEvent::Damage {
            victim: 1,
            attacker: 0,
            weapon,
            amount: 60.0,
        })
    };
    let produced = vec![
        weapon(WeaponId::Electrobolt),
        SimEvent::Damage(request),
        weapon(WeaponId::RocketLauncher),
        SimEvent::Damage(request),
    ];
    game.inner.pending_damage =
        super::pending_damage_from_events(&produced, &game.inner.slot_revisions);
    drop(produced);
    assert_eq!(game.inner.pending_damage.len(), 2);
    game.tick(&[]).unwrap();
    let events = game.drain_events();
    let feedback: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            NetGameEvent::VictimDamage { applied_damage, .. } => Some(*applied_damage),
            _ => None,
        })
        .collect();
    assert_eq!(feedback, vec![60.0, 40.0]);
    assert!(events.iter().any(|event| matches!(
        event,
        NetGameEvent::KillFeed { victim, weapon: WeaponId::Electrobolt, .. }
            if victim.as_u8() == 1
    )));
}

#[test]
fn pending_damage_uses_fact_weapon_and_application_time_fallback_in_order() {
    let source = r#"
        fn spawn_filter() { #{mode_tag: "damage-contract", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            g.spawn_at(id, [id * 100.0, 0.0, 24.0], 0.0);
            g.set_health(id, 100.0);
            g.set_armor(id, 0.0);
            if id == 0 { g.give_weapon(id, "eb", 10); }
        }
        fn on_command(g, id, name, args) {
            if name == "swap" {
                g.clear_weapons(id);
                g.give_weapon(id, "rl", 10);
                return true;
            }
            false
        }
        fn on_damage(g, victim, attacker, amount, cause) {
            g.apply_damage(victim, amount);
            if victim == 2 {
                g.clear_weapons(attacker);
                g.give_weapon(attacker, "mg", 100);
            }
        }
        fn hud(g, id) { #{can_shoot: false} }
    "#;
    let mut game = damage_contract_match(source, 5);
    let request = |victim, attacker, weapon| {
        pending_damage(qf_sim::combat::DamageRequest {
            victim,
            attacker,
            amount: 150.0,
            cause: qf_sim::combat::DamageCause::Weapon,
            weapon,
        })
    };
    game.inner.pending_damage.extend([
        request(1, Some(0), Some(WeaponId::Electrobolt)),
        request(2, Some(0), None),
        request(3, Some(0), None),
        request(4, None, None),
    ]);

    game.command(super::super::MatchCommand {
        slot: SlotId::new(0).unwrap(),
        name: "swap".into(),
        args: String::new(),
    })
    .unwrap();
    game.tick(&[]).unwrap();
    let events = game.drain_events();
    let kills: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            NetGameEvent::KillFeed {
                victim,
                attacker,
                weapon,
            } => Some((victim.as_u8(), attacker.map(|slot| slot.as_u8()), *weapon)),
            _ => None,
        })
        .collect();
    assert_eq!(
        kills,
        vec![
            (1, Some(0), WeaponId::Electrobolt),
            (2, Some(0), WeaponId::RocketLauncher),
            (3, Some(0), WeaponId::Machinegun),
            (4, None, WeaponId::Gunblade),
        ]
    );
    let feedback: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            NetGameEvent::VictimDamage {
                victim,
                applied_damage,
            } => Some((victim.as_u8(), *applied_damage)),
            _ => None,
        })
        .collect();
    assert_eq!(
        feedback,
        vec![(1, 100.0), (2, 100.0), (3, 100.0), (4, 100.0)]
    );
}

#[test]
fn weapon_combo_award_is_emitted_for_an_rl_to_eb_kill_and_only_to_the_attacker() {
    let source = r#"
        fn spawn_filter() { #{mode_tag: "combo-award", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            g.spawn_at(id, [id * 100.0, 0.0, 24.0], 0.0);
            g.set_health(id, 100.0);
            g.set_armor(id, 0.0);
        }
        fn on_damage(g, victim, attacker, amount, cause) { g.apply_damage(victim, amount); }
        fn hud(g, id) { #{can_shoot: false} }
    "#;
    let mut game = damage_contract_match(source, 2);
    let request = |weapon, amount| {
        pending_damage(qf_sim::combat::DamageRequest {
            victim: 1,
            attacker: Some(0),
            amount,
            cause: qf_sim::combat::DamageCause::Weapon,
            weapon: Some(weapon),
        })
    };
    game.inner.pending_damage.extend([
        request(WeaponId::RocketLauncher, 20.0),
        request(WeaponId::Electrobolt, 100.0),
    ]);

    game.tick(&[]).unwrap();
    let events = game.drain_events();
    assert!(events.iter().any(|event| matches!(
        event,
        NetGameEvent::Award {
            player,
            classification: qf_protocol::WeaponComboAward::RocketToElectrobolt,
        } if player.as_u8() == 0
    )));

    let attacker_events = game
        .inner
        .filter_events_for_recipient(SlotId::new(0).unwrap(), &events);
    assert!(attacker_events.iter().any(|event| matches!(
        event,
        NetGameEvent::Award {
            classification: qf_protocol::WeaponComboAward::RocketToElectrobolt,
            ..
        }
    )));
    let victim_events = game
        .inner
        .filter_events_for_recipient(SlotId::new(1).unwrap(), &events);
    assert!(
        !victim_events
            .iter()
            .any(|event| matches!(event, NetGameEvent::Award { .. }))
    );
}

#[test]
fn deferred_world_damage_rejects_stale_lives_and_requires_revision() {
    let source = r#"
        fn spawn_filter() { #{mode_tag: "life-contract", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            g.spawn_at(id, [0.0, 0.0, 24.0], 0.0);
            g.set_health(id, 100.0);
            g.set_armor(id, 0.0);
        }
        fn on_damage(g, victim, attacker, amount, cause) { g.apply_damage(victim, amount); }
        fn hud(g, id) { #{can_shoot: false} }
    "#;
    let mut game = damage_contract_match(source, 1);
    for cause in [
        qf_sim::combat::DamageCause::WorldFall,
        qf_sim::combat::DamageCause::WorldLava,
    ] {
        game.inner.pending_damage.push(super::PendingDamage {
            request: qf_sim::combat::DamageRequest {
                victim: 0,
                attacker: None,
                amount: 10.0,
                cause,
                weapon: None,
            },
            life_revision: Some(game.inner.slot_revisions[0]),
        });
        game.inner.bump_slot_revision(0);
        game.inner.apply_pending_damage().unwrap();
        assert_eq!(game.inner.sim.player_health_armor(0), Some((100.0, 0.0)));
        assert!(game.inner.events.is_empty());
    }

    for (cause, amount) in [
        (qf_sim::combat::DamageCause::WorldFall, 10.0),
        (qf_sim::combat::DamageCause::WorldLava, 20.0),
    ] {
        game.inner.pending_damage.push(super::PendingDamage {
            request: qf_sim::combat::DamageRequest {
                victim: 0,
                attacker: None,
                amount,
                cause,
                weapon: None,
            },
            life_revision: Some(game.inner.slot_revisions[0]),
        });
    }
    game.inner.apply_pending_damage().unwrap();
    assert_eq!(game.inner.sim.player_health_armor(0), Some((70.0, 0.0)));
    let feedback: Vec<_> = game
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            NetGameEvent::VictimDamage { applied_damage, .. } => Some(applied_damage),
            _ => None,
        })
        .collect();
    assert_eq!(feedback, vec![10.0, 20.0]);

    game.inner
        .pending_damage
        .push(pending_damage(qf_sim::combat::DamageRequest {
            victim: 0,
            attacker: None,
            amount: 1.0,
            cause: qf_sim::combat::DamageCause::WorldLava,
            weapon: None,
        }));
    assert!(
        game.inner
            .apply_pending_damage()
            .unwrap_err()
            .to_string()
            .contains("world damage is missing its victim revision")
    );
}

#[test]
fn deferred_damage_keeps_nested_callback_order() {
    let source = r#"
        fn spawn_filter() { #{mode_tag: "nested-damage", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            g.spawn_at(id, [id * 100.0, 0.0, 24.0], 0.0);
            g.set_health(id, 100.0);
            g.set_armor(id, 0.0);
        }
        fn on_damage(g, victim, attacker, amount, cause) {
            g.apply_damage(victim, amount);
            g.emit("announcement", #{text: "damage:" + victim.to_string()});
            if victim == 1 { this.on_damage(g, 0, attacker, amount, cause); }
        }
        fn hud(g, id) { #{can_shoot: false} }
    "#;
    let mut game = damage_contract_match(source, 2);
    game.inner
        .pending_damage
        .push(pending_damage(qf_sim::combat::DamageRequest {
            victim: 1,
            attacker: Some(0),
            amount: 10.0,
            cause: qf_sim::combat::DamageCause::Weapon,
            weapon: Some(WeaponId::Lasergun),
        }));
    game.tick(&[]).unwrap();
    assert_eq!(game.inner.sim.player_health_armor(1), Some((90.0, 0.0)));
    assert_eq!(game.inner.sim.player_health_armor(0), Some((90.0, 0.0)));
    let announcements: Vec<_> = game
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            NetGameEvent::Announcement { text } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(announcements, ["damage:1", "damage:0"]);
}

#[test]
fn pending_weapon_and_internal_bot_damage_are_independently_hashed_not_wire_encoded() {
    let source = r#"
        fn spawn_filter() { #{mode_tag: "hash-contract", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
    "#;
    let mut game = damage_contract_match(source, 1);
    game.inner.pending_bot_events.clear();
    game.inner
        .pending_damage
        .push(pending_damage(qf_sim::combat::DamageRequest {
            victim: 0,
            attacker: Some(1),
            amount: 10.0,
            cause: qf_sim::combat::DamageCause::Weapon,
            weapon: None,
        }));
    let fallback_hash = game.state_hash();
    game.inner.pending_damage[0].request.weapon = Some(WeaponId::Electrobolt);
    let attributed_hash = game.state_hash();
    assert_ne!(fallback_hash, attributed_hash);
    game.inner.pending_damage[0].request.weapon = Some(WeaponId::RocketLauncher);
    assert_ne!(attributed_hash, game.state_hash());

    let internal = NetGameEvent::Weapon(WeaponEvent::Damage {
        victim: 0,
        attacker: 1,
        weapon: WeaponId::Lasergun,
        amount: 10.0,
    });
    let without_bot_event = game.state_hash();
    game.inner.pending_bot_events.push(internal.clone());
    let with_bot_event = game.state_hash();
    assert_ne!(without_bot_event, with_bot_event);
    assert_eq!(with_bot_event, game.state_hash());
    if let NetGameEvent::Weapon(WeaponEvent::Damage { amount, .. }) =
        &mut game.inner.pending_bot_events[0]
    {
        *amount = 11.0;
    }
    assert_ne!(with_bot_event, game.state_hash());
    assert_eq!(game.inner.pending_damage.len(), 1);

    let message = qf_protocol::S2CReliable::Events {
        server_tick: 1,
        events: vec![internal.clone()],
    };
    assert!(qf_protocol::messages::reliable::encode_s2c(&message, &mut [0; 1024]).is_err());
    game.inner.events.push(internal);
    assert!(game.drain_network_events().is_none());
    assert_eq!(game.inner.pending_bot_events.len(), 1);
}

#[test]
fn weapon_combo_history_is_part_of_the_match_state_hash() {
    let source = r#"
        fn spawn_filter() { #{mode_tag: "combo-hash", team_based: false, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
    "#;
    let mut game = damage_contract_match(source, 2);
    let initial_hash = game.state_hash();
    game.inner
        .weapon_combos
        .record_hit(0, 1, WeaponId::RocketLauncher, 8, false);
    assert_ne!(initial_hash, game.state_hash());
    game.inner.weapon_combos.forget_player(0);
    assert_eq!(initial_hash, game.state_hash());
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
    game.inner.pending_damage = vec![super::PendingDamage {
        request: qf_sim::combat::DamageRequest {
            victim: 0,
            attacker: None,
            amount: 1.0,
            cause: qf_sim::combat::DamageCause::WorldLava,
            weapon: None,
        },
        life_revision: Some(game.inner.slot_revisions[0]),
    }];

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
