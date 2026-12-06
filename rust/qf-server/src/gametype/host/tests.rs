use super::*;

impl<'a> GametypeContext<'a> {
    fn new(access: &'a mut dyn GametypeAccess) -> Self {
        Self::with_viewer(access, None, false)
    }
}

struct NoopAccess;

impl GametypeAccess for NoopAccess {
    fn call(&mut self, name: &str, args: &[ScriptValue]) -> ServerResult<ScriptValue> {
        Ok(match name {
            "now" => ScriptValue::Int(123),
            "rand" => ScriptValue::Int(0),
            "set_movement_locked" => ScriptValue::Unit,
            "alive" => ScriptValue::Bool(true),
            _ => {
                let _ = args;
                ScriptValue::Unit
            }
        })
    }
}

fn host(source: &str) -> RhaiGametypeHost {
    RhaiGametypeHost::compile(source).unwrap()
}

#[test]
fn api_dispatch_validates_arguments_and_results() {
    struct InvalidResultAccess {
        calls: usize,
    }

    impl GametypeAccess for InvalidResultAccess {
        fn call(&mut self, _name: &str, _args: &[ScriptValue]) -> ServerResult<ScriptValue> {
            self.calls += 1;
            Ok(ScriptValue::Int(1))
        }
    }

    let mut access = InvalidResultAccess { calls: 0 };
    {
        let mut holder = AccessHolder {
            access: &mut access,
        };
        let mut api = GApi {
            access: (&mut holder as *mut AccessHolder<'_>).cast(),
            read_only: false,
        };

        assert!(api.invoke("alive", [Dynamic::from(64_i64)]).is_err());
        assert!(
            api.invoke(
                "set_health",
                [Dynamic::from(1_i64), Dynamic::from_float(f64::INFINITY)],
            )
            .is_err()
        );
        assert!(api.invoke("alive", [Dynamic::from(1_i64)]).is_err());
    }
    assert_eq!(access.calls, 1);
    assert!(
        validate_api_result(
            "players_in_los_radius",
            &[],
            &ScriptValue::Array(vec![ScriptValue::Int(64)]),
        )
        .is_err()
    );
}

#[test]
fn required_hooks_run_and_optional_runtime_errors_propagate() {
    let source = r#"
            fn spawn_filter() { #{mode_tag: "dm", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { this.now = g.now(); }
            fn tick(g) { this.now = g.now(); }
            fn on_command(g, id, name, args) { throw "command failure"; }
        "#;
    let mut host = host(source);
    let mut access = NoopAccess;
    let mut context = GametypeContext::new(&mut access);
    host.init(&mut context).unwrap();
    assert!(host.on_command(&mut context, 2, "x", "").is_err());
}

#[test]
fn query_hooks_use_copy_of_state_and_reject_randomness_and_mutations() {
    let source = r#"
            fn spawn_filter() { #{mode_tag: "dm", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { this.count = 1; }
            fn tick(g) {}
            fn hud(g, id) { this.count += 1; g.set_movement_locked(true); #{count: this.count} }
            fn public_objectives(g, id) { g.rand(2); [] }
        "#;
    let mut host = host(source);
    let mut access = NoopAccess;
    let mut context = GametypeContext::new(&mut access);
    host.init(&mut context).unwrap();
    let before = host.state_hash();
    assert!(host.hud(&mut context, 1).is_err());
    assert!(host.public_objectives(&mut context, 1).is_err());
    assert_eq!(before, host.state_hash());
}
#[test]
fn readonly_query_hooks_mutate_only_their_per_call_state_copy() {
    let source = r#"
            fn spawn_filter() { #{mode_tag: "dm", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { this.count = 0; }
            fn tick(g) {}
            fn hud(g, id) { this.count += 1; #{count: this.count} }
            fn public_objectives(g, id) {
                this.count += 1;
                let label = if this.count == 1 { "first" } else { "leaked" };
                [#{kind: "test", label: label, origin: [0.0, 0.0, 0.0]}]
            }
        "#;
    let mut host = host(source);
    let mut access = NoopAccess;
    let mut context = GametypeContext::new(&mut access);
    host.init(&mut context).unwrap();
    let before = host.state_hash();

    for slot in [1, 2] {
        let hud = host.hud(&mut context, slot).unwrap();
        assert_eq!(hud.get("count"), Some(&qf_sim::value::Value::Int(1)));
        let objectives = host.public_objectives(&mut context, slot).unwrap();
        assert_eq!(objectives[0].label, "first");
    }

    assert_eq!(before, host.state_hash());
}

#[test]
fn individual_hud_calls_use_the_read_only_state_shadow() {
    let source = r#"
            fn spawn_filter() { #{mode_tag: "individual", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { this.calls = 0; }
            fn tick(g) {}
            fn hud(g, id) { this.calls += 1; #{slot: id, calls: this.calls} }
        "#;
    let mut host = host(source);
    let mut access = NoopAccess;
    {
        let mut context = GametypeContext::new(&mut access);
        host.init(&mut context).unwrap();
    }
    let before = host.state_hash();
    for slot in [1, 2] {
        let mut context = GametypeContext::with_viewer(&mut access, Some(slot), false);
        let values = host.hud(&mut context, slot).unwrap();
        assert_eq!(values.get("calls"), Some(&qf_sim::value::Value::Int(1)));
        assert_eq!(
            values.get("slot"),
            Some(&qf_sim::value::Value::Int(i64::from(slot)))
        );
    }
    assert_eq!(host.state_hash(), before, "query calls are read-only");
}
#[test]
fn option_values_observe_current_state_after_mutating_hooks_and_reload() {
    let source = r#"
            fn spawn_filter() { #{mode_tag: "dm", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { this.value = "initial"; }
            fn tick(g) { this.value = "tick"; }
            fn option_values(g, id) { #{value: this.value} }
            fn on_command(g, id, name, args) { this.value = args; true }
            fn on_player_joined(g, id) { this.value = "joined"; }
        "#;
    let replacement = r#"
            fn spawn_filter() { #{mode_tag: "dm", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { }
            fn tick(g) { }
            fn option_values(g, id) { #{value: this.value} }
            fn on_reload(g, old_version) { this.value = "reloaded"; }
        "#;
    let mut host = host(source);
    let mut access = NoopAccess;
    let mut context = GametypeContext::new(&mut access);
    host.init(&mut context).unwrap();

    assert_eq!(host.option_values(&mut context, 1).unwrap()[0].1, "initial");
    host.tick(&mut context).unwrap();
    assert_eq!(host.option_values(&mut context, 1).unwrap()[0].1, "tick");
    assert_eq!(host.option_values(&mut context, 2).unwrap()[0].1, "tick");

    assert!(host.on_command(&mut context, 1, "set", "command").unwrap());
    assert_eq!(host.option_values(&mut context, 1).unwrap()[0].1, "command");
    assert_eq!(host.option_values(&mut context, 2).unwrap()[0].1, "command");

    host.on_player_joined(&mut context, 3).unwrap();
    assert_eq!(host.option_values(&mut context, 1).unwrap()[0].1, "joined");

    host.reload(&mut context, replacement).unwrap();
    assert_eq!(
        host.option_values(&mut context, 1).unwrap()[0].1,
        "reloaded"
    );
}

#[test]
fn failed_reload_keeps_the_active_script_and_is_bounded() {
    let source = r#"
            fn spawn_filter() { #{mode_tag: "dm", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { this.generation = 1; }
            fn tick(g) {}
        "#;
    let failing_reload = r#"
            fn spawn_filter() { #{mode_tag: "dm", team_based: false, spawn_pickups: true, max_players_in_team: 0} }
            fn init(g) { this.generation = 2; }
            fn tick(g) {}
            fn on_reload(g, old_version) { throw "reject reload"; }
        "#;
    let mut host = host(source);
    let original_hash = host.script_hash();
    let mut access = NoopAccess;
    let mut context = GametypeContext::new(&mut access);
    host.init(&mut context).unwrap();
    assert!(host.reload(&mut context, failing_reload).is_err());
    assert_eq!(host.script_hash(), original_hash);
    assert!(
        host.reload(&mut context, &"x".repeat(MAX_SOURCE_BYTES + 1))
            .is_err()
    );
    assert_eq!(host.script_hash(), original_hash);
}

#[test]
fn reload_preserves_frozen_settings_and_spawn_policy() {
    let source = r#"
        fn cvar_schema() {
            [#{key:"mode_duel",type:"bool",unit:"flag","default":false}]
        }
        fn spawn_filter(s) {
            #{mode_tag:"reload",team_based:true,spawn_pickups:false,max_players_in_team:2,
              map_category:if s.mode_duel { "duel" } else { "team" }}
        }
        fn init(g) { this.version = 1; }
        fn tick(g) {}
    "#;
    let mut host = host(source);
    let effective = EffectiveSettings::resolve(
        host.settings_schema().unwrap(),
        false,
        crate::settings::MatchSettings::new(),
    )
    .unwrap();
    host.spawn_filter_with_settings(&effective).unwrap();
    let mut access = NoopAccess;
    let mut context = GametypeContext::new(&mut access);
    host.init(&mut context).unwrap();
    let original = host.script_hash();

    let changed_schema = source.replace("\"default\":false", "\"default\":true");
    let error = host.reload(&mut context, &changed_schema).unwrap_err();
    assert!(error.to_string().contains("frozen startup settings"));
    let changed_policy = source.replace("max_players_in_team:2", "max_players_in_team:1");
    let error = host.reload(&mut context, &changed_policy).unwrap_err();
    assert!(error.to_string().contains("frozen spawn policy"));
    assert_eq!(host.script_hash(), original);

    let compatible = source.replace("this.version = 1", "this.version = 2");
    host.reload(&mut context, &compatible).unwrap();
    assert_ne!(host.script_hash(), original);
}
