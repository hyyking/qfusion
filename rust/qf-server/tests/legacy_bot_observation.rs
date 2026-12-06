mod common;

use common::{Harness, simple_map, test_match, world_models};
use qf_protocol::NetGameEvent;
use qf_server::{
    ServerResult,
    bot::{BotContext, BotDecision, BotProgram, RhaiBotHost},
    gametype::ScriptValue,
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

const BOT: &str = r#"
    fn init_bot(b) { }
    fn tick_bot(b) {
        if b.hud().contains("ready") {
            b.set_move(1.0, 0.0, 0.0, false, false);
        }
        if b.can_ready() { b.command("ready", ""); }
    }
"#;

const LEGACY_MODE: &str = r#"
    fn spawn_filter() { #{ mode_tag: "legacy", team_based: true, spawn_pickups: false, max_players_in_team: 0 } }
    fn init(g) { }
    fn tick(g) { }
    fn on_player_joined(g, id) {
        g.spawn_at(id, [0.0, 0.0, 24.0], 0.0);
        JOIN_ACTION
        g.emit("announcement", #{ text: "joined" });
    }
    fn on_command(g, id, name, args) {
        if name == "ready" { g.emit("announcement", #{ text: "ready executed" }); return true; }
        false
    }
    fn hud(g, id) {
        #{ gametype: "freeplay", match_state: "MATCH_STATE", can_shoot: CAN_SHOOT,
           health: 37, kills: 11, ignored_custom_key: "not exposed" READY_FIELDS }
    }
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Init,
    Event,
    Tick,
}

#[derive(Debug)]
struct Observation {
    stage: Stage,
    hud: BTreeMap<String, ScriptValue>,
    can_shoot: bool,
    can_ready: bool,
    ready: bool,
    decision: Option<BotDecision>,
}

fn observe(b: &mut BotContext<'_>, stage: Stage) -> ServerResult<Observation> {
    let ScriptValue::Map(hud) = b.call("hud", &[])? else {
        panic!("bot HUD must be a map");
    };
    let mut boolean = |name| match b.call(name, &[]) {
        Ok(ScriptValue::Bool(value)) => Ok(value),
        Ok(other) => panic!("{name} must be a boolean, got {other:?}"),
        Err(error) => Err(error),
    };
    Ok(Observation {
        stage,
        hud,
        can_shoot: boolean("can_shoot")?,
        can_ready: boolean("can_ready")?,
        ready: boolean("is_ready")?,
        decision: None,
    })
}

struct ObservingBot {
    inner: RhaiBotHost,
    observations: Arc<Mutex<Vec<Observation>>>,
}

impl BotProgram for ObservingBot {
    fn init_bot(&mut self, b: &mut BotContext<'_>) -> ServerResult<()> {
        let observation = observe(b, Stage::Init)?;
        self.inner.init_bot(b)?;
        self.observations.lock().unwrap().push(observation);
        Ok(())
    }

    fn on_bot_event(&mut self, b: &mut BotContext<'_>, event: &NetGameEvent) -> ServerResult<()> {
        let observation = observe(b, Stage::Event)?;
        self.inner.on_bot_event(b, event)?;
        self.observations.lock().unwrap().push(observation);
        Ok(())
    }

    fn tick_bot(&mut self, b: &mut BotContext<'_>) -> ServerResult<BotDecision> {
        let mut observation = observe(b, Stage::Tick)?;
        let decision = self.inner.tick_bot(b)?;
        observation.decision = Some(decision.clone());
        self.observations.lock().unwrap().push(observation);
        Ok(decision)
    }

    fn state_hash(&self) -> u64 {
        self.inner.state_hash()
    }
}

fn run_legacy(
    join_action: &str,
    can_shoot: bool,
    readiness: &str,
    match_state: &str,
) -> (Harness, Vec<Observation>) {
    let script = LEGACY_MODE
        .replace("JOIN_ACTION", join_action)
        .replace("CAN_SHOOT", if can_shoot { "true" } else { "false" })
        .replace("READY_FIELDS", readiness)
        .replace("MATCH_STATE", match_state);
    let mut h = Harness::new(test_match(
        &script,
        &simple_map(),
        &world_models(false),
        common::SyntheticWorld::default(),
        0xB071,
    ));
    let observations = Arc::new(Mutex::new(Vec::new()));
    h.add_bot(
        0,
        "observer",
        Box::new(ObservingBot {
            inner: RhaiBotHost::compile(BOT).unwrap(),
            observations: observations.clone(),
        }),
    );
    h.ticks(4);
    let captured = std::mem::take(&mut *observations.lock().unwrap());
    (h, captured)
}

#[test]
fn legacy_missing_ready_keys_preserve_initial_event_and_branch_observations() {
    let (h, observations) = run_legacy("", true, "", "warmup");
    let initial = observations.first().expect("initial bot observation");
    assert_eq!(initial.stage, Stage::Init);
    assert_eq!(
        initial.hud,
        BTreeMap::from([("can_shoot".into(), ScriptValue::Bool(true))])
    );
    assert!(initial.can_shoot);
    assert!(!initial.can_ready);
    assert!(!initial.ready);

    assert!(observations.iter().any(|o| o.stage == Stage::Event));
    assert!(observations.iter().any(|o| o.stage == Stage::Tick));
    for observation in &observations[1..] {
        assert!(!observation.hud.contains_key("ready"));
        assert!(!observation.hud.contains_key("can_ready"));
        assert!(!observation.hud.contains_key("ignored_custom_key"));
        assert_eq!(observation.hud["health"], ScriptValue::Int(37));
        assert_eq!(observation.hud["kills"], ScriptValue::Int(11));
        assert_eq!(observation.hud["can_shoot"], ScriptValue::Bool(true));
        assert!(observation.can_shoot);
        assert!(observation.can_ready, "legacy warmup observation");
        assert!(!observation.ready);
        if let Some(decision) = &observation.decision {
            assert_eq!(decision.walk.forward, 0.0);
            assert_eq!(decision.commands, vec![("ready".into(), "".into())]);
        }
    }
    assert!(!h.local(0).can_ready, "native bot-only guard still applies");
    assert!(
        h.events
            .iter()
            .all(|event| common::announcement_text(event) != Some("ready executed")),
        "the bot's observed eligibility must not bypass the command guard"
    );
}

#[test]
fn legacy_present_ready_fields_retain_values_and_types() {
    for (phase, fields, ready_value, can_ready_value, ready, can_ready) in [
        (
            "countdown",
            ", ready: true, can_ready: false",
            ScriptValue::Bool(true),
            ScriptValue::Bool(false),
            true,
            true,
        ),
        (
            "playing",
            ", ready: \"custom\", can_ready: 17",
            ScriptValue::String("custom".into()),
            ScriptValue::Int(17),
            false,
            false,
        ),
    ] {
        let (_, observations) = run_legacy("", true, fields, phase);
        let initial = observations.first().unwrap();
        assert_eq!(
            initial.hud,
            BTreeMap::from([("can_shoot".into(), ScriptValue::Bool(true))])
        );
        assert!(!initial.ready);
        assert!(!initial.can_ready);

        assert!(observations.iter().any(|o| o.stage == Stage::Tick));
        for observation in &observations[1..] {
            assert_eq!(observation.hud["ready"], ready_value);
            assert_eq!(observation.hud["can_ready"], can_ready_value);
            assert_eq!(observation.hud["kills"], ScriptValue::Int(11));
            assert_eq!(observation.ready, ready);
            assert_eq!(observation.can_ready, can_ready, "legacy phase: {phase}");
            if let Some(decision) = &observation.decision {
                assert_eq!(decision.walk.forward, 1.0);
            }
        }
    }
}

#[test]
fn legacy_bot_can_shoot_keeps_native_authority_in_initial_and_later_views() {
    for (join_action, requested, expected, can_ready) in [
        ("", true, true, true),
        ("g.set_noclip(id, true);", true, false, true),
        ("g.set_team(id, 2);", true, false, false),
        ("g.ghost(id);", true, false, true),
        ("", false, false, true),
    ] {
        let (_, observations) = run_legacy(join_action, requested, "", "warmup");
        assert!(observations.iter().any(|o| o.stage == Stage::Tick));
        for observation in observations {
            assert_eq!(observation.can_shoot, expected, "{join_action}");
            if observation.stage != Stage::Init {
                assert_eq!(observation.can_ready, can_ready, "{join_action}");
            }
            assert_eq!(
                observation.hud["can_shoot"],
                ScriptValue::Bool(expected),
                "{join_action}"
            );
        }
    }
}
