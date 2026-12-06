use super::*;
use crate::bot::RhaiBotHost;
use crate::gametype::{GametypeContext, GametypeProgram};
use crate::test_world::EmptyWorld;
use qf_protocol::ServerFlags;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

struct FallibleObjectives {
    fail_at: Arc<AtomicI64>,
    fail_reset_at: Option<Arc<AtomicI64>>,
}

impl GametypeProgram for FallibleObjectives {
    fn spawn_filter(&mut self) -> ServerResult<MapSpawnFilter> {
        Ok(MapSpawnFilter::free_for_all())
    }

    fn init(&mut self, _: &mut GametypeContext<'_>) -> ServerResult<()> {
        Ok(())
    }

    fn tick(&mut self, _: &mut GametypeContext<'_>) -> ServerResult<()> {
        Ok(())
    }

    fn round_reset_epoch(
        &mut self,
        context: &mut GametypeContext<'_>,
    ) -> ServerResult<Option<u64>> {
        let Some(fail_at) = &self.fail_reset_at else {
            return Ok(None);
        };
        let ScriptValue::Int(now) = context.call("now", &[])? else {
            panic!("game time must be an integer");
        };
        if now >= fail_at.load(Ordering::Relaxed) {
            return Err(ServerError::new("round reset hook failed"));
        }
        Ok(Some(0))
    }

    fn public_objectives(
        &mut self,
        context: &mut GametypeContext<'_>,
        slot: u8,
    ) -> ServerResult<Vec<ObjectiveMarker>> {
        let ScriptValue::Int(now) = context.call("now", &[])? else {
            panic!("game time must be an integer");
        };
        if slot == 1 && now >= self.fail_at.load(Ordering::Relaxed) {
            return Err(ServerError::new("publication objective failed"));
        }
        Ok(Vec::new())
    }

    fn state_hash(&self) -> u64 {
        0
    }
}

fn game(fail_at: Arc<AtomicI64>) -> Impl {
    game_with_failures(fail_at, None)
}

fn game_with_failures(fail_at: Arc<AtomicI64>, fail_reset_at: Option<Arc<AtomicI64>>) -> Impl {
    Impl::with_world(
        ServerConfig {
            seed: 1,
            max_clients: 2,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        Arc::new(EmptyWorld),
        Arc::new(EmptyWorld),
        &[],
        &[],
        Box::new(FallibleObjectives {
            fail_at,
            fail_reset_at,
        }),
        MatchSettings::new(),
    )
    .unwrap()
}

fn add_idle_bot(game: &mut Impl, slot: u8) {
    game.add_bot(
        SlotId::new(slot).unwrap(),
        format!("bot-{slot}"),
        Box::new(RhaiBotHost::compile("fn init_bot(b) {} fn tick_bot(b) {}").unwrap()),
    )
    .unwrap();
}

struct ObservationRules {
    requested: Option<ActionPermissions>,
    hud: HudValues,
    reads: Arc<(AtomicUsize, AtomicUsize)>,
}

impl GametypeProgram for ObservationRules {
    fn spawn_filter(&mut self) -> ServerResult<MapSpawnFilter> {
        Ok(MapSpawnFilter::free_for_all())
    }

    fn init(&mut self, _: &mut GametypeContext<'_>) -> ServerResult<()> {
        Ok(())
    }

    fn tick(&mut self, _: &mut GametypeContext<'_>) -> ServerResult<()> {
        Ok(())
    }

    fn hud(&mut self, _: &mut GametypeContext<'_>, _: u8) -> ServerResult<HudValues> {
        self.reads.1.fetch_add(1, Ordering::Relaxed);
        Ok(self.hud.clone())
    }

    fn action_permissions(
        &mut self,
        _: &mut GametypeContext<'_>,
        _: u8,
    ) -> ServerResult<Option<ActionPermissions>> {
        self.reads.0.fetch_add(1, Ordering::Relaxed);
        Ok(self.requested)
    }

    fn state_hash(&self) -> u64 {
        0
    }
}

fn observation_game(
    requested: Option<ActionPermissions>,
    extra_hud: HudValues,
) -> (Impl, Arc<(AtomicUsize, AtomicUsize)>) {
    let reads = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
    let mut hud = BTreeMap::from([
        ("gametype".into(), Value::Str("freeplay".into())),
        ("match_state".into(), Value::Str("warmup".into())),
        ("can_shoot".into(), Value::Bool(true)),
    ]);
    hud.extend(extra_hud);
    let game = Impl::with_world(
        ServerConfig {
            seed: 1,
            max_clients: 2,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        Arc::new(EmptyWorld),
        Arc::new(EmptyWorld),
        &[],
        &[],
        Box::new(ObservationRules {
            requested,
            hud,
            reads: reads.clone(),
        }),
        MatchSettings::new(),
    )
    .unwrap();
    (game, reads)
}

#[test]
fn committed_bot_observations_preserve_legacy_hud_and_typed_authority() {
    let custom_hud = BTreeMap::from([
        ("ready".into(), Value::Str("custom".into())),
        ("can_ready".into(), Value::Int(17)),
    ]);
    let typed = ActionPermissions {
        can_shoot: false,
        can_ready: true,
        ready: true,
    };
    for (requested, extra, expected_ready, expected_can_ready, ready, can_shoot) in [
        (None, HudValues::new(), None, None, false, true),
        (
            None,
            custom_hud.clone(),
            Some(ScriptValue::String("custom".into())),
            Some(ScriptValue::Int(17)),
            false,
            true,
        ),
        (
            Some(typed),
            custom_hud,
            Some(ScriptValue::Bool(true)),
            Some(ScriptValue::Bool(true)),
            true,
            false,
        ),
    ] {
        let (mut game, reads) = observation_game(requested, extra);
        add_idle_bot(&mut game, 0);
        game.tick(&[]).unwrap();
        assert_eq!(reads.0.load(Ordering::Relaxed), 2);
        assert_eq!(reads.1.load(Ordering::Relaxed), 2);
        let queried = game.freeze_metadata(None, None, None).unwrap();
        for snapshot in [&game.latest_bot_observations[&0], &queried.bots[&0]] {
            let ScriptValue::Map(hud) = &snapshot.values["hud"] else {
                panic!("expected bot HUD");
            };
            assert_eq!(hud.get("ready"), expected_ready.as_ref());
            assert_eq!(hud.get("can_ready"), expected_can_ready.as_ref());
            assert_eq!(hud["can_shoot"], ScriptValue::Bool(can_shoot));
            assert_eq!(snapshot.values["can_shoot"], ScriptValue::Bool(can_shoot));
            assert_eq!(snapshot.values["is_ready"], ScriptValue::Bool(ready));
            assert_eq!(snapshot.values["can_ready"], ScriptValue::Bool(true));
        }
        assert_eq!(reads.0.load(Ordering::Relaxed), 3);
        assert_eq!(reads.1.load(Ordering::Relaxed), 3);
        game.tick(&[]).unwrap();
        assert_eq!(reads.0.load(Ordering::Relaxed), 4);
        assert_eq!(reads.1.load(Ordering::Relaxed), 4);
    }
}

#[test]
fn legacy_committed_bot_can_shoot_rechecks_post_step_owner_state() {
    let (mut game, _) = observation_game(None, HudValues::new());
    add_idle_bot(&mut game, 0);
    game.tick(&[]).unwrap();
    let hud = BTreeMap::from([("can_shoot".into(), Value::Bool(true))]);
    for blocked_by in ["dead", "noclip", "spectator"] {
        let mut players = game.live_player_projections();
        let owner = players.get_mut(&0).unwrap();
        match blocked_by {
            "dead" => owner.alive = false,
            "noclip" => owner.noclip = true,
            "spectator" => owner.team = Team::Spectator,
            _ => unreachable!(),
        }
        let snapshot = game.make_bot_snapshot(BotSnapshotProjection {
            slot: 0,
            owner: &players[&0],
            actions: SampledActions::default(),
            inventory: game.sim.inventory(0).unwrap(),
            players: &players,
            hud: &hud,
            objectives: &[],
            projectiles: &[],
            movers: &[],
        });
        assert_eq!(
            snapshot.values["can_shoot"],
            ScriptValue::Bool(false),
            "{blocked_by}"
        );
        let ScriptValue::Map(hud) = &snapshot.values["hud"] else {
            panic!("expected bot HUD");
        };
        assert_eq!(hud["can_shoot"], ScriptValue::Bool(true));
    }
}

#[test]
fn committed_observations_are_latest_only_and_step_returns_the_shared_frame() {
    let mut game = game(Arc::new(AtomicI64::new(i64::MAX)));
    let initial = game.latest_publication().unwrap();
    assert_eq!(initial.server_tick(), 0);
    assert!(game.latest_bot_observations.is_empty());

    add_idle_bot(&mut game, 0);
    let first = game.tick(&[]).unwrap();
    assert!(Arc::ptr_eq(&first, game.history.back().unwrap()));
    assert_eq!(
        game.latest_bot_observations[&0].values["now"],
        ScriptValue::Int(8)
    );
    for _ in 0..260 {
        game.tick(&[]).unwrap();
    }
    assert_eq!(game.history.len(), METADATA_HISTORY);
    assert_eq!(game.latest_bot_observations.len(), 1);
    assert_eq!(
        game.latest_bot_observations[&0].values["now"],
        ScriptValue::Int(i64::from(game.published_tick()) * 8)
    );
    assert_eq!(first.server_tick(), 1);
    assert!(!game.has_publication(first.server_tick()));
}

#[test]
fn failed_freeze_keeps_the_last_frame_bot_observations_and_holds() {
    let fail_at = Arc::new(AtomicI64::new(i64::MAX));
    let mut game = game(Arc::clone(&fail_at));
    add_idle_bot(&mut game, 0);
    add_idle_bot(&mut game, 1);
    let previous = game.tick(&[]).unwrap();
    let observations = game
        .latest_bot_observations
        .iter()
        .map(|(&slot, snapshot)| (slot, snapshot.values.clone()))
        .collect::<BTreeMap<_, _>>();
    let holds = game.visibility_holds.clone();
    assert_eq!(observations.len(), 2);

    fail_at.store(16, Ordering::Relaxed);
    let error = game.tick(&[]).err().expect("publication must fail");
    assert!(error.to_string().contains("publication objective failed"));
    assert!(Arc::ptr_eq(&previous, game.history.back().unwrap()));
    assert_eq!(game.published_tick(), previous.server_tick());
    assert_eq!(game.visibility_holds, holds);
    assert_eq!(
        game.latest_bot_observations
            .iter()
            .map(|(&slot, snapshot)| (slot, snapshot.values.clone()))
            .collect::<BTreeMap<_, _>>(),
        observations
    );
    assert!(game.latest_publication().is_err());
    assert!(game.tick(&[]).is_err());
}

#[test]
fn failed_round_reset_hook_cannot_commit_holds_history_or_bot_observations() {
    let fail_reset_at = Arc::new(AtomicI64::new(i64::MAX));
    let mut game = game_with_failures(
        Arc::new(AtomicI64::new(i64::MAX)),
        Some(Arc::clone(&fail_reset_at)),
    );
    add_idle_bot(&mut game, 0);
    add_idle_bot(&mut game, 1);
    let previous = game.tick(&[]).unwrap();
    let holds = game.visibility_holds.clone();
    assert!(holds.iter().any(Option::is_some));
    let history_len = game.history.len();
    let observations = game
        .latest_bot_observations
        .iter()
        .map(|(&slot, snapshot)| (slot, snapshot.values.clone()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(observations.len(), 2);
    let loop_event = NetGameEvent::Sound(qf_sim::sound::SoundEvent::LoopStart {
        key: 77,
        sound: qf_sim::sound::SoundName::Path("sounds/world/loop".into()),
        position: qf_sim::sound::SoundPosition::World {
            origin: Vec3::ZERO,
            attenuation: 1.0,
        },
        volume: 1.0,
    });
    game.update_active_world_loop(&loop_event);

    fail_reset_at.store(8, Ordering::Relaxed);
    let error = game.tick(&[]).err().expect("round reset hook must fail");
    assert!(error.to_string().contains("round reset hook failed"));
    assert!(Arc::ptr_eq(&previous, game.history.back().unwrap()));
    assert_eq!(game.history.len(), history_len);
    assert_eq!(game.published_tick(), previous.server_tick());
    assert_eq!(game.visibility_holds, holds);
    assert_eq!(
        game.latest_bot_observations
            .iter()
            .map(|(&slot, snapshot)| (slot, snapshot.values.clone()))
            .collect::<BTreeMap<_, _>>(),
        observations
    );
    assert!(game.active_world_loops.borrow().contains_key(&77));
    assert!(game.latest_publication().is_err());
}

#[test]
fn compatibility_frame_keeps_full_and_delta_replication_behavior() {
    let mut game = game(Arc::new(AtomicI64::new(i64::MAX)));
    add_idle_bot(&mut game, 0);
    let base = game.tick(&[]).unwrap();
    let current = game.tick(&[]).unwrap();
    let full = game.frame(None).unwrap();
    let delta = game.frame(Some(base.server_tick())).unwrap();
    let expected_delta = game
        .sim
        .collect_replication_delta(base.server_tick())
        .unwrap();
    assert_eq!(full.server_tick, current.server_tick());
    assert_eq!(full.replication, current.replication);
    assert_eq!(delta.replication, expected_delta);
    assert_eq!(delta.roster, full.roster);
    assert_eq!(delta.roster_views, full.roster_views);
    assert_eq!(
        game.frame(Some(u32::MAX)).unwrap().replication,
        full.replication
    );
}
