use super::*;
use qf_math::Vec3;
use qf_sim::combat::WeaponId;
use qf_sim::movement::pmove::{
    PMF_DASHING, PMF_NO_PREDICTION, PMF_ON_GROUND, PmTrace, PmType, PmoveState, PmoveWorld,
};
use qf_sim::movement::walk::WalkCommand;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};

#[test]
fn shutdown_flushes_a_recording_once() {
    use qf_sim::recording::{MapIdentity, Recording};

    struct RecordingFile(std::path::PathBuf);
    impl Drop for RecordingFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    static NEXT_RECORDING_ID: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "round3-shutdown-recording-{}-{}.qfrec",
        std::process::id(),
        NEXT_RECORDING_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _file = RecordingFile(path.clone());
    let generation = SpawnCount(NonZeroU32::new(1).unwrap());
    let mut recorder = MovementRecorder::default();
    assert_eq!(
        recorder.start_for_generation(
            MapIdentity::default(),
            Some(PmoveState::new(Vec3::new(1.0, 2.0, 3.0))),
            Some(path.clone()),
            generation,
        ),
        crate::session::RecorderEvent::Started
    );

    let mut session = NetworkSession {
        phase: ClientPhase::Disconnected,
        socket: UdpSocket::bind("127.0.0.1:0").unwrap(),
        resources: ClientResources::new(AssetManager::new(), None),
        worker: None,
        worker_request_id: None,
        recorder,
        local_server: None,
        clock_origin: Instant::now(),
        shutdown: false,
    };
    session.shutdown();
    assert!(session.shutdown);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(Recording::from_text(&text).unwrap().ticks.len(), 0);
    session.shutdown();
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
}
#[test]
fn preloaded_unicode_loose_map_matches_server_name_and_entry() {
    struct FixtureFile {
        path: std::path::PathBuf,
        directory: std::path::PathBuf,
    }

    impl Drop for FixtureFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_dir(&self.directory);
        }
    }

    let directory = std::env::temp_dir().join(format!("round5-unicode-map-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let file = FixtureFile {
        path: directory.join("Ärena.bsp"),
        directory,
    };
    let entities = b"{\n\"classname\" \"worldspawn\"\n}\n{\n\"classname\" \"info_player_start\"\n\"origin\" \"0 0 0\"\n}\n\0";
    let mut model = Vec::new();
    for value in [0.0_f32, 0.0, 0.0, 1.0, 1.0, 1.0] {
        model.extend_from_slice(&value.to_le_bytes());
    }
    for _ in 0..4 {
        model.extend_from_slice(&0_i32.to_le_bytes());
    }
    let mut lumps = vec![Vec::<u8>::new(); 18];
    lumps[0] = entities.to_vec();
    lumps[7] = model;
    let header_len = 8 + 18 * 8;
    let mut bytes = b"IBSP".to_vec();
    bytes.extend_from_slice(&46_i32.to_le_bytes());
    let mut body = Vec::new();
    for lump in lumps {
        let offset = header_len + body.len();
        bytes.extend_from_slice(&(offset as i32).to_le_bytes());
        bytes.extend_from_slice(&(lump.len() as i32).to_le_bytes());
        body.extend_from_slice(&lump);
    }
    bytes.extend_from_slice(&body);
    std::fs::write(&file.path, bytes).unwrap();

    let map = LoadedMap::load(&file.path, None).unwrap();
    assert_eq!(map.identity.name, "Ärena");

    let token = SessionToken(NonZeroU32::new(19).unwrap());
    let client_id = ClientId(NonZeroU32::new(4).unwrap());
    let spec = ServerContentSpec {
        spawn_count: SpawnCount(NonZeroU32::new(1).unwrap()),
        gametype: GametypeWire::Freeplay,
        flags: qf_protocol::ServerFlags {
            pure: false,
            cheats: false,
            instagib: false,
        },
        map_name: "ärena".into(),
        map_entry: "maps/ärena.bsp".into(),
        map_sha256: map.identity.sha256,
        content_manifest: Vec::new(),
        content_http_url: None,
        server_info: Vec::new(),
        max_clients: 8,
        local_slot: SlotId::new(2).unwrap(),
        options_schema: Vec::new(),
    };

    let result = verify_server_content(&spec, client_id, token, AssetManager::new(), Some(map));
    assert!(result.is_ok(), "verification failed: {:?}", result.err());
}

#[test]
fn preloaded_greek_final_sigma_loose_map_matches_server_name_and_entry() {
    struct FixtureFile {
        path: std::path::PathBuf,
        directory: std::path::PathBuf,
    }

    impl Drop for FixtureFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_dir(&self.directory);
        }
    }

    let directory = std::env::temp_dir().join(format!(
        "round5-greek-final-sigma-map-{}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    let file = FixtureFile {
        path: directory.join("ΟΣ.bsp"),
        directory,
    };
    let entities = b"{\n\"classname\" \"worldspawn\"\n}\n{\n\"classname\" \"info_player_start\"\n\"origin\" \"0 0 0\"\n}\n\0";
    let mut model = Vec::new();
    for value in [0.0_f32, 0.0, 0.0, 1.0, 1.0, 1.0] {
        model.extend_from_slice(&value.to_le_bytes());
    }
    for _ in 0..4 {
        model.extend_from_slice(&0_i32.to_le_bytes());
    }
    let mut lumps = vec![Vec::<u8>::new(); 18];
    lumps[0] = entities.to_vec();
    lumps[7] = model;
    let header_len = 8 + 18 * 8;
    let mut bytes = b"IBSP".to_vec();
    bytes.extend_from_slice(&46_i32.to_le_bytes());
    let mut body = Vec::new();
    for lump in lumps {
        let offset = header_len + body.len();
        bytes.extend_from_slice(&(offset as i32).to_le_bytes());
        bytes.extend_from_slice(&(lump.len() as i32).to_le_bytes());
        body.extend_from_slice(&lump);
    }
    bytes.extend_from_slice(&body);
    std::fs::write(&file.path, bytes).unwrap();

    let map = LoadedMap::load(&file.path, None).unwrap();
    assert_eq!(map.identity.name, "ΟΣ");
    assert_eq!(map.identity.entry, "maps/ΟΣ.bsp");

    let token = SessionToken(NonZeroU32::new(19).unwrap());
    let client_id = ClientId(NonZeroU32::new(4).unwrap());
    let spec = ServerContentSpec {
        spawn_count: SpawnCount(NonZeroU32::new(1).unwrap()),
        gametype: GametypeWire::Freeplay,
        flags: qf_protocol::ServerFlags {
            pure: false,
            cheats: false,
            instagib: false,
        },
        map_name: "οσ".into(),
        map_entry: "maps/οσ.bsp".into(),
        map_sha256: map.identity.sha256,
        content_manifest: Vec::new(),
        server_info: Vec::new(),
        content_http_url: None,
        max_clients: 8,
        local_slot: SlotId::new(2).unwrap(),
        options_schema: Vec::new(),
    };

    let mut mismatched_name = LoadedMap::load(&file.path, None).unwrap();
    mismatched_name.identity.name = "οσ".to_owned();
    assert!(!map_matches_server_spec(&mismatched_name, &spec));
    let mismatch_result = verify_server_content(
        &spec,
        client_id,
        token,
        AssetManager::new(),
        Some(mismatched_name),
    );
    assert!(matches!(
        mismatch_result,
        Err(ContentError::MapHashMismatch)
    ));

    let result = verify_server_content(&spec, client_id, token, AssetManager::new(), Some(map));
    assert!(result.is_ok(), "verification failed: {:?}", result.err());
}

#[test]
fn altered_map_identity_name_is_rejected() {
    let mut active = snapshot_fixture();
    Arc::get_mut(&mut active.state.content.map)
        .expect("fixture map is uniquely owned")
        .identity
        .name
        .push_str("-altered");
    let map = &active.state.content.map;
    let spec = &active.state.spec;
    assert!(!map_matches_server_spec(map, spec));
}

#[test]
fn loaded_map_must_match_the_server_entry_and_bsp_digest() {
    let active = snapshot_fixture();
    let loaded = &active.state.content.map;
    let spec = &active.state.spec;
    assert!(map_matches_server_spec(loaded, spec));

    let mut wrong_digest = spec.clone();
    wrong_digest.map_sha256[0] ^= 1;
    assert!(!map_matches_server_spec(loaded, &wrong_digest));

    let mut wrong_entry = spec.clone();
    wrong_entry.map_entry.push_str("-other");
    assert!(!map_matches_server_spec(loaded, &wrong_entry));

    let mut case_variant = spec.clone();
    case_variant.map_name = case_variant.map_name.to_ascii_uppercase();
    case_variant.map_entry = format!(
        "\\{}\\{}.BSP",
        case_variant
            .map_entry
            .split('/')
            .next()
            .unwrap()
            .to_ascii_uppercase(),
        case_variant
            .map_entry
            .rsplit('/')
            .next()
            .unwrap()
            .trim_end_matches(".bsp")
    );
    assert!(map_matches_server_spec(loaded, &case_variant));
}
#[test]
fn visible_mover_poses_require_membership_and_visible_authority() {
    let mut world = snapshot_fixture().state.world;
    let mover = MoverPose {
        entity: 7,
        model: 1,
        origin: Vec3::new(1.0, 2.0, 3.0),
        angles: Vec3::ZERO,
    };
    world.movers.insert(7, mover);

    assert_eq!(visible_mover_poses(&world), vec![mover]);

    world.visibility.insert(7, false);
    assert!(visible_mover_poses(&world).is_empty());

    world.visibility.insert(7, true);
    world.movers.clear();
    assert!(visible_mover_poses(&world).is_empty());
}

#[derive(Clone, Copy)]
struct OpenWorld;

impl PmoveWorld for OpenWorld {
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

fn snapshot_fixture() -> ClientConn<Active> {
    snapshot_fixture_for_gametype(GametypeWire::Freeplay)
}

fn snapshot_fixture_for_gametype(gametype: GametypeWire) -> ClientConn<Active> {
    static NEXT_FIXTURE_ID: AtomicU64 = AtomicU64::new(0);

    struct FixtureFile(std::path::PathBuf);

    impl Drop for FixtureFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    let fixture_id = NEXT_FIXTURE_ID.fetch_add(1, Ordering::Relaxed);
    let file = FixtureFile(std::env::temp_dir().join(format!(
        "round5-snapshot-{}-{fixture_id}.bsp",
        std::process::id(),
    )));
    let entities = b"{\n\"classname\" \"worldspawn\"\n}\n{\n\"classname\" \"info_player_start\"\n\"origin\" \"0 0 0\"\n}\n\0";
    let mut models = Vec::new();
    for value in [0.0_f32, 0.0, 0.0, 1.0, 1.0, 1.0] {
        models.extend_from_slice(&value.to_le_bytes());
    }
    models.extend_from_slice(&[0_u8; 16]);
    for value in [-64.0_f32, -64.0, 0.0, 64.0, 64.0, 8.0] {
        models.extend_from_slice(&value.to_le_bytes());
    }
    for value in [0_i32, 0, 0, 1] {
        models.extend_from_slice(&value.to_le_bytes());
    }
    let mut planes = Vec::new();
    for (normal, distance) in [
        ([1.0_f32, 0.0, 0.0], 64.0_f32),
        ([-1.0, 0.0, 0.0], 64.0),
        ([0.0, 1.0, 0.0], 64.0),
        ([0.0, -1.0, 0.0], 64.0),
        ([0.0, 0.0, 1.0], 8.0),
        ([0.0, 0.0, -1.0], 0.0),
    ] {
        for component in normal {
            planes.extend_from_slice(&component.to_le_bytes());
        }
        planes.extend_from_slice(&distance.to_le_bytes());
    }
    let mut node = vec![0_u8; 36];
    for (offset, value) in [(0, 0_i32), (4, -1), (8, -2)] {
        node[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let leafs = vec![0_u8; 96];
    let mut brush_sides = Vec::new();
    for plane in 0_i32..6 {
        brush_sides.extend_from_slice(&plane.to_le_bytes());
        brush_sides.extend_from_slice(&0_i32.to_le_bytes());
    }
    let mut brush = Vec::new();
    for value in [0_i32, 6, 0] {
        brush.extend_from_slice(&value.to_le_bytes());
    }
    let mut lumps = vec![Vec::<u8>::new(); 18];
    lumps[0] = entities.to_vec();
    let mut shader = vec![0_u8; 72];
    shader[68..72].copy_from_slice(&1_i32.to_le_bytes());
    lumps[1] = shader;
    lumps[2] = planes;
    lumps[3] = node;
    lumps[4] = leafs;
    lumps[7] = models;
    lumps[8] = brush;
    lumps[9] = brush_sides;
    let header_len = 8 + 18 * 8;
    let mut bytes = b"IBSP".to_vec();
    bytes.extend_from_slice(&46_i32.to_le_bytes());
    let mut body = Vec::new();
    for lump in lumps {
        let offset = header_len + body.len();
        bytes.extend_from_slice(&(offset as i32).to_le_bytes());
        bytes.extend_from_slice(&(lump.len() as i32).to_le_bytes());
        body.extend_from_slice(&lump);
    }
    bytes.extend_from_slice(&body);
    std::fs::write(&file.0, bytes).unwrap();
    let map = LoadedMap::load(&file.0, None).unwrap();
    let token = SessionToken(NonZeroU32::new(19).unwrap());
    let client_id = ClientId(NonZeroU32::new(4).unwrap());
    let spec = ServerContentSpec {
        spawn_count: SpawnCount(NonZeroU32::new(1).unwrap()),
        gametype,
        flags: qf_protocol::ServerFlags {
            pure: false,
            cheats: false,
            instagib: false,
        },
        map_name: map.identity.name.clone(),
        map_entry: map.identity.entry.clone(),
        map_sha256: map.identity.sha256,
        content_manifest: Vec::new(),
        content_http_url: None,
        server_info: Vec::new(),
        max_clients: 8,
        local_slot: SlotId::new(2).unwrap(),
        options_schema: Vec::new(),
    };
    let content =
        verify_server_content(&spec, client_id, token, AssetManager::new(), Some(map)).unwrap();
    let local_player = qf_protocol::LocalPlayerSnap {
        pmove: PmoveState::new(Vec3::ZERO),
        noclip: false,
        alive: true,
        team: Team::Alpha,
        health: 100,
        armor: 0,
        can_shoot: true,
        movement_locked: false,
        is_ready: false,
        can_ready: false,
        teleport_seq: 0,
        inventory: qf_protocol::InventoryWire::Absent,
    };
    let world = AuthoritativeWorldState {
        spawn_count: spec.spawn_count,
        server_tick: 0,
        acked_cmd_seq: 0,
        local_player: local_player.clone(),
        players: BTreeMap::new(),
        movers: BTreeMap::new(),
        projectiles: BTreeMap::new(),
        visibility: BTreeMap::new(),
        dynamic_models: BTreeMap::new(),
        gametype_hud: None,
    };
    let presented_visibility =
        initial_presented_visibility(&world, &content.candidate_lump_indices);
    ClientConn {
        state: Active {
            core: established_core(token, MonoTime::ZERO),
            spec,
            content,
            world,
            history: world::WorldHistory::new(SpawnCount(NonZeroU32::new(1).unwrap())),
            interp: SnapshotInterpolator::new(20),
            presentation: None,
            prediction: ClientPrediction::new(
                &local_player,
                RoleState::Playing {
                    alive: true,
                    can_shoot: true,
                },
            ),
            metrics: ClientNetMetrics::default(),
            options_values: BTreeMap::new(),
            server_info: BTreeMap::new(),
            prints: VecDeque::new(),
            effects: SessionStepOutput::default(),
            accumulator: Duration::ZERO,
            next_cmd_seq: 0,
            local_tick: 0,
            recording_discontinuity_pending: false,
            camera: SpectatorMode::FreeFly,
            initial_visibility_pending: false,
            presented_visibility,
            local_presentation_from: None,
            local_presentation_to: None,
            shot_echo_credits: VecDeque::with_capacity(MAX_SHOT_ECHO_CREDITS),
            pending_shot_preview: None,
            action_edge_intents: VecDeque::with_capacity(MAX_ACTION_EDGE_INTENTS),
            input_reset_pending: false,
        },
    }
}
fn queue_full_snapshot(
    active: &mut ClientConn<Active>,
    server_tick: u32,
    acked_cmd_seq: u32,
    local_player: qf_protocol::LocalPlayerSnap,
) {
    active.state.core.snapshots.push_back(ReceivedSnapshot {
        packet: SnapshotPacket {
            spawn_count: active.state.spec.spawn_count,
            server_tick,
            base_tick: None,
            acked_cmd_seq,
            local_player,
            roster_upserts: Vec::new(),
            roster_removed: Vec::new(),
            movers: Vec::new(),
            movers_removed: Vec::new(),
            projectiles_upserted: Vec::new(),
            projectiles_removed: Vec::new(),
            entity_visibility: qf_protocol::messages::EntityVisibilityWire::FullBitset {
                lump_count: 0,
                bits: Vec::new(),
            },
            dynamic_models_upserted: Vec::new(),
            dynamic_models_removed: Vec::new(),
            gametype_hud: None,
        },
        transfer_id: None,
    });
}
#[test]
fn active_exposes_the_complete_predicted_walking_pmove_state() {
    let mut active = snapshot_fixture();
    let mut expected = PmoveState::new(Vec3::new(1.25, -2.5, 64.75));
    expected.velocity = Vec3::new(321.5, -98.25, 17.75);
    expected.flags = PMF_ON_GROUND | PMF_DASHING;
    expected.pm_time = 17;
    expected.gravity = 925;
    expected.delta_angles = [128, -256, 512];
    expected.view_angles = Vec3::new(-8.5, 147.25, 2.0);
    expected.stats.features = 0x1234;
    expected.stats.zoom_time = 5;
    expected.stats.dash_time = 6;

    let mut local_player = active.state.world.local_player.clone();
    local_player.pmove = expected;
    active.state.prediction = ClientPrediction::new(
        &local_player,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );

    assert_eq!(active.local_walk_pmove_state(), Some(expected));
}

#[test]
fn recording_discontinuity_detector_covers_reconcile_and_role_changes() {
    let state = PmoveState::new(Vec3::new(1.0, 2.0, 3.0));
    let zero = crate::session::predict::ReconcileResult::default();
    let continuous = reconcile_breaks_recording(Some(state), Some(state), 4, 4, zero, true, true);
    assert!(!continuous);

    assert!(reconcile_breaks_recording(
        Some(state),
        Some(state),
        4,
        4,
        crate::session::predict::ReconcileResult {
            error_dist: 1.0e-4,
            ..zero
        },
        true,
        true,
    ));
    assert!(reconcile_breaks_recording(
        Some(state),
        Some(state),
        4,
        4,
        crate::session::predict::ReconcileResult {
            error_dist: 1.01e-4,
            ..zero
        },
        true,
        true,
    ));
    assert!(reconcile_breaks_recording(
        Some(state),
        Some(state),
        4,
        4,
        crate::session::predict::ReconcileResult {
            view_rewritten: true,
            ..zero
        },
        true,
        true,
    ));
    assert!(reconcile_breaks_recording(
        Some(state),
        Some(state),
        4,
        5,
        zero,
        true,
        true,
    ));

    for change in 0..15 {
        let mut current = state;
        match change {
            0 => current.origin.x += 0.000_01,
            1 => current.velocity.x += 1.0,
            2 => current.flags ^= PMF_DASHING,
            3 => current.pm_time += 1,
            4 => current.gravity = 400,
            5 => current.delta_angles[0] += 1,
            6 => current.stats.features ^= 1,
            7 => current.stats.max_speed -= 1,
            8 => current.stats.dash_speed -= 1,
            9 => current.stats.zoom_time += 1,
            10 => current.stats.dash_time += 1,
            11 => current.view_height -= 1.0,
            12 => current.mins.x -= 1.0,
            13 => current.maxs.z += 1.0,
            _ => current.pm_type = PmType::Freeze,
        }
        assert!(reconcile_breaks_recording(
            Some(state),
            Some(current),
            4,
            4,
            zero,
            true,
            true,
        ));
    }

    assert!(reconcile_breaks_recording(
        Some(state),
        None,
        4,
        4,
        zero,
        true,
        false,
    ));
    assert!(reconcile_breaks_recording(
        None,
        Some(state),
        4,
        4,
        zero,
        false,
        true,
    ));
}
#[test]
fn launch_and_f9_recording_segments_replay_nonzero_state_without_duplicate_ticks() {
    use qf_sim::recording::{Recording, replay};

    struct RecordingFile(std::path::PathBuf);
    impl Drop for RecordingFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    static NEXT_RECORDING_ID: AtomicU64 = AtomicU64::new(0);
    let mut active = snapshot_fixture();
    let mut initial = PmoveState::new(Vec3::new(32.0, -16.0, 64.0));
    initial.flags = PMF_ON_GROUND;
    initial.velocity = Vec3::new(6.0, -3.0, 0.0);
    initial.pm_time = 9;
    initial.gravity = 925;
    initial.delta_angles = [128, -256, 512];
    initial.view_angles = Vec3::new(4.0, 37.0, 0.0);
    initial.stats.features = 0x1234;
    initial.stats.no_user_control = 2;
    initial.stats.max_speed = 320;
    initial.stats.jump_speed = 270;
    initial.stats.dash_speed = 500;
    active.state.world.local_player.pmove = initial;
    active.state.prediction = ClientPrediction::new(
        &active.state.world.local_player,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );

    let id = NEXT_RECORDING_ID.fetch_add(1, Ordering::Relaxed);
    let launch_path = std::env::temp_dir().join(format!(
        "round3-launch-recording-{}-{id}.qfrec",
        std::process::id()
    ));
    let f9_path = std::env::temp_dir().join(format!(
        "round3-f9-recording-{}-{id}.qfrec",
        std::process::id()
    ));
    let _launch_file = RecordingFile(launch_path.clone());
    let _f9_file = RecordingFile(f9_path.clone());
    let generation = active.spawn_count();
    let identity = active.loaded_map().identity.clone();
    let mut recorder = MovementRecorder::default();
    assert_eq!(
        recorder.start_for_generation(
            identity.clone(),
            Some(initial),
            Some(launch_path.clone()),
            generation,
        ),
        crate::session::RecorderEvent::Started
    );

    for tick in 0..3 {
        let now = MonoTime(Duration::from_millis(tick * 8));
        let output = active
            .step(
                now,
                Duration::from_millis(8),
                WalkCommand {
                    forward: 0.5,
                    right: -0.25,
                    view_angles: qf_math::ViewAngles::new(1.0, 45.0, 0.0),
                    ..WalkCommand::default()
                },
                &mut PlayerInput::default,
                &mut recorder,
            )
            .unwrap();
        assert_eq!(output.recorder_event, None);
    }
    assert_eq!(recorder.tick_count(), 3);
    assert_eq!(
        recorder.stop_recording(),
        crate::session::RecorderEvent::Saved
    );
    assert_eq!(
        recorder.stop_recording(),
        crate::session::RecorderEvent::SaveFailed
    );

    let f9_initial = active.local_walk_pmove_state().unwrap();
    assert_eq!(
        recorder.start_for_generation(
            identity,
            Some(f9_initial),
            Some(f9_path.clone()),
            generation,
        ),
        crate::session::RecorderEvent::Started
    );
    for tick in 3..6 {
        active
            .step(
                MonoTime(Duration::from_millis(tick * 8)),
                Duration::from_millis(8),
                WalkCommand {
                    forward: -0.25,
                    right: 0.5,
                    view_angles: qf_math::ViewAngles::new(-3.0, 117.0, 0.0),
                    ..WalkCommand::default()
                },
                &mut PlayerInput::default,
                &mut recorder,
            )
            .unwrap();
    }
    assert_eq!(recorder.tick_count(), 3);
    assert_eq!(
        recorder.stop_recording(),
        crate::session::RecorderEvent::Saved
    );

    let replay_world = BspWorld::new(&active.state.content.map.bsp);
    for (path, expected_initial) in [(launch_path, initial), (f9_path, f9_initial)] {
        let text = std::fs::read_to_string(path).unwrap();
        let recording = Recording::from_text(&text).unwrap();
        assert_eq!(recording.initial.state, expected_initial);
        assert_eq!(recording.ticks.len(), 3);
        let replayed = replay(
            &replay_world,
            &qf_sim::movement::pmove::PmoveRules::default(),
            &recording,
        );
        assert_eq!(replayed.len(), recording.ticks.len());
        for (replayed, recorded) in replayed.iter().zip(&recording.ticks) {
            assert_eq!(replayed, &recorded.result);
        }
    }
}

#[test]
fn recording_discontinuities_flush_before_bad_ticks_and_leave_replay_clean() {
    use qf_sim::recording::{Recording, replay};

    struct RecordingFiles(Vec<std::path::PathBuf>);
    impl Drop for RecordingFiles {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    static NEXT_RECORDING_ID: AtomicU64 = AtomicU64::new(0);
    for kind in [
        "correction",
        "subthreshold",
        "gravity",
        "movement-lock",
        "teleport",
        "death",
        "spectator",
        "noclip",
        "nonpredicted",
    ] {
        let mut active = snapshot_fixture();
        let id = NEXT_RECORDING_ID.fetch_add(1, Ordering::Relaxed);
        let prefix = format!("round3-discontinuity-{kind}-{}-{id}", std::process::id());
        let first_path = std::env::temp_dir().join(format!("{prefix}-before.qfrec"));
        let second_path = std::env::temp_dir().join(format!("{prefix}-after.qfrec"));
        let _files = RecordingFiles(vec![first_path.clone(), second_path.clone()]);
        let identity = active.loaded_map().identity.clone();
        let initial = active.local_walk_pmove_state().unwrap();
        let mut recorder = MovementRecorder::default();
        assert_eq!(
            recorder.start_for_generation(
                identity.clone(),
                Some(initial),
                Some(first_path.clone()),
                active.spawn_count(),
            ),
            crate::session::RecorderEvent::Started
        );

        for tick in 0..2 {
            let output = active
                .step(
                    MonoTime(Duration::from_millis(tick * 8)),
                    Duration::from_millis(8),
                    WalkCommand {
                        forward: 0.5,
                        right: -0.25,
                        ..WalkCommand::default()
                    },
                    &mut PlayerInput::default,
                    &mut recorder,
                )
                .unwrap();
            assert_eq!(output.recorder_event, None);
        }
        assert_eq!(recorder.tick_count(), 2);

        let mut authoritative = active.state.world.local_player.clone();
        authoritative.pmove = active.local_walk_pmove_state().unwrap();
        match kind {
            "correction" => authoritative.pmove.origin.x += 8.0,
            "subthreshold" => authoritative.pmove.origin.x += 0.000_01,
            "gravity" => authoritative.pmove.gravity = 400,
            "movement-lock" => {
                authoritative.movement_locked = true;
                authoritative.pmove.stats.features &= !qf_sim::movement::pmove::PMFEAT_WALLJUMP;
                authoritative.pmove.stats.max_speed = 0;
                authoritative.pmove.stats.dash_speed = 0;
            }
            "teleport" => authoritative.teleport_seq = authoritative.teleport_seq.wrapping_add(1),
            "death" => {
                authoritative.alive = false;
                authoritative.health = 0;
                authoritative.pmove.pm_type = PmType::Freeze;
            }
            "spectator" => {
                authoritative.team = Team::Spectator;
                authoritative.pmove.pm_type = PmType::Spectator;
            }
            "noclip" => authoritative.noclip = true,
            "nonpredicted" => authoritative.pmove.flags |= PMF_NO_PREDICTION,
            _ => unreachable!(),
        }
        queue_full_snapshot(&mut active, 1, 1, authoritative);

        let output = active
            .step(
                MonoTime(Duration::from_millis(16)),
                Duration::from_millis(8),
                WalkCommand {
                    forward: -0.75,
                    ..WalkCommand::default()
                },
                &mut PlayerInput::default,
                &mut recorder,
            )
            .unwrap();
        assert_eq!(
            output.recorder_event,
            Some(crate::session::RecorderEvent::Saved),
            "{kind}"
        );
        assert!(!recorder.is_recording(), "{kind}");

        let replay_bsp = std::sync::Arc::clone(&active.state.content.map.bsp);
        let replay_world = BspWorld::new(&replay_bsp);
        let replay_segment = |path: &std::path::Path, expected_ticks| {
            let text = std::fs::read_to_string(path).unwrap();
            let recording = Recording::from_text(&text).unwrap();
            assert_eq!(recording.ticks.len(), expected_ticks, "{kind}");
            let replayed = replay(
                &replay_world,
                &qf_sim::movement::pmove::PmoveRules::default(),
                &recording,
            );
            assert_eq!(replayed.len(), recording.ticks.len(), "{kind}");
            for (replayed, recorded) in replayed.iter().zip(&recording.ticks) {
                assert_eq!(replayed, &recorded.result, "{kind}");
            }
        };
        replay_segment(&first_path, 2);
        if matches!(kind, "death" | "spectator" | "noclip" | "nonpredicted") {
            let mut respawn = active.state.world.local_player.clone();
            respawn.alive = true;
            respawn.health = 100;
            respawn.team = Team::Alpha;
            respawn.pmove = active
                .state
                .prediction
                .pmove_state()
                .copied()
                .unwrap_or(respawn.pmove);
            respawn.pmove.pm_type = PmType::Normal;
            respawn.pmove.flags &= !PMF_NO_PREDICTION;
            respawn.noclip = false;
            queue_full_snapshot(&mut active, 2, 2, respawn);
            let output = active
                .step(
                    MonoTime(Duration::from_millis(24)),
                    Duration::ZERO,
                    WalkCommand::default(),
                    &mut PlayerInput::default,
                    &mut recorder,
                )
                .unwrap();
            assert_eq!(output.recorder_event, None);
            assert!(active.local_walk_pmove_state().is_some());
            active.clear_pending_recording_discontinuity();
        }

        let next_initial = active.local_walk_pmove_state().unwrap();
        assert_eq!(
            recorder.start_for_generation(
                identity,
                Some(next_initial),
                Some(second_path.clone()),
                active.spawn_count(),
            ),
            crate::session::RecorderEvent::Started,
            "{kind}"
        );
        let next_start_ms = if matches!(kind, "death" | "spectator" | "noclip" | "nonpredicted") {
            32
        } else {
            24
        };
        for tick in 0..2 {
            active
                .step(
                    MonoTime(Duration::from_millis(next_start_ms + tick * 8)),
                    Duration::from_millis(8),
                    WalkCommand {
                        forward: -0.25,
                        right: 0.5,
                        ..WalkCommand::default()
                    },
                    &mut PlayerInput::default,
                    &mut recorder,
                )
                .unwrap();
        }
        assert_eq!(recorder.tick_count(), 2, "{kind}");
        assert_eq!(
            recorder.stop_recording(),
            crate::session::RecorderEvent::Saved,
            "{kind}"
        );
        replay_segment(&second_path, 2);
    }
}
#[test]
fn authenticated_new_generation_datagrams_flush_and_terminate() {
    use qf_sim::recording::{Recording, replay};

    struct RecordingFile(std::path::PathBuf);
    impl Drop for RecordingFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    static NEXT_RECORDING_ID: AtomicU64 = AtomicU64::new(0);
    for kind in ["reliable", "snapshot"] {
        let active = snapshot_fixture();
        let token = active.state.core.token;
        let expected = active.spawn_count();
        let received = SpawnCount(NonZeroU32::new(2).unwrap());
        let identity = active.loaded_map().identity.clone();
        let initial = active.local_walk_pmove_state().unwrap();
        let bsp = std::sync::Arc::clone(&active.state.content.map.bsp);
        let datagram = match kind {
            "reliable" => encoded_server_reliable(
                token,
                MonoTime::ZERO,
                S2CReliable::ServerData {
                    spawn_count: received,
                    gametype: active.state.spec.gametype.clone(),
                    flags: active.state.spec.flags,
                    map_name: active.state.spec.map_name.clone(),
                    map_entry: active.state.spec.map_entry.clone(),
                    map_sha256: active.state.spec.map_sha256,
                    content_manifest: active.state.spec.content_manifest.clone(),
                    content_http_url: active.state.spec.content_http_url.clone(),
                    server_info: active.state.spec.server_info.clone(),
                    max_clients: active.state.spec.max_clients,
                    local_slot: active.state.spec.local_slot,
                    options_schema: active.state.spec.options_schema.clone(),
                },
            ),
            "snapshot" => encoded_server_snapshot(
                token,
                MonoTime::ZERO,
                SnapshotPacket {
                    spawn_count: received,
                    server_tick: 1,
                    base_tick: None,
                    acked_cmd_seq: 0,
                    local_player: active.state.world.local_player.clone(),
                    roster_upserts: Vec::new(),
                    roster_removed: Vec::new(),
                    movers: Vec::new(),
                    movers_removed: Vec::new(),
                    projectiles_upserted: Vec::new(),
                    projectiles_removed: Vec::new(),
                    entity_visibility: qf_protocol::messages::EntityVisibilityWire::FullBitset {
                        lump_count: 0,
                        bits: Vec::new(),
                    },
                    dynamic_models_upserted: Vec::new(),
                    dynamic_models_removed: Vec::new(),
                    gametype_hud: None,
                },
            ),
            _ => unreachable!(),
        };
        let path = std::env::temp_dir().join(format!(
            "round4-generation-{kind}-{}-{}.qfrec",
            std::process::id(),
            NEXT_RECORDING_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _file = RecordingFile(path.clone());
        let mut recorder = MovementRecorder::default();
        assert_eq!(
            recorder.start_for_generation(identity, Some(initial), Some(path.clone()), expected),
            crate::session::RecorderEvent::Started
        );
        let client_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        client_socket.set_nonblocking(true).unwrap();
        let client_addr = client_socket.local_addr().unwrap();
        let server_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut session = NetworkSession {
            phase: ClientPhase::Active(active),
            socket: client_socket,
            resources: ClientResources::new(AssetManager::new(), None),
            worker: None,
            worker_request_id: None,
            recorder,
            local_server: None,
            clock_origin: Instant::now(),
            shutdown: false,
        };
        server_socket.send_to(&datagram, client_addr).unwrap();

        let error = session.pump(MonoTime::ZERO).unwrap_err();
        assert!(matches!(
            error,
            ConnectionError::GenerationChanged { expected: old, received: new }
                if old == expected && new == received
        ));
        assert!(!session.recorder.is_recording());
        assert!(session.active().is_none());
        assert!(matches!(session.status(), ConnectionUiStatus::Error(_)));
        let recording = Recording::from_text(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert!(recording.ticks.is_empty());
        let replayed = replay(&BspWorld::new(&bsp), &PmoveRules::default(), &recording);
        assert!(replayed.is_empty());
    }
}
#[test]
fn mover_contact_stops_before_the_first_unreplayable_static_tick() {
    use qf_sim::recording::{Recording, replay};

    struct RecordingFile(std::path::PathBuf);
    impl Drop for RecordingFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    static NEXT_RECORDING_ID: AtomicU64 = AtomicU64::new(0);
    let mut active = snapshot_fixture();
    let initial = PmoveState::new(Vec3::new(0.0, 0.0, 32.0));
    active.state.world.local_player.pmove = initial;
    active.state.prediction = ClientPrediction::new(
        &active.state.world.local_player,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    active.state.world.movers.insert(
        7,
        MoverPose {
            entity: 7,
            model: 1,
            origin: Vec3::ZERO,
            angles: Vec3::ZERO,
        },
    );
    let path = std::env::temp_dir().join(format!(
        "round4-mover-contact-{}-{}.qfrec",
        std::process::id(),
        NEXT_RECORDING_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _file = RecordingFile(path.clone());
    let mut recorder = MovementRecorder::default();
    assert_eq!(
        recorder.start_for_generation(
            active.loaded_map().identity.clone(),
            Some(initial),
            Some(path.clone()),
            active.spawn_count(),
        ),
        crate::session::RecorderEvent::Started
    );

    let output = active
        .step(
            MonoTime(Duration::ZERO),
            Duration::from_millis(8),
            WalkCommand::default(),
            &mut PlayerInput::default,
            &mut recorder,
        )
        .unwrap();
    assert_eq!(
        output.recorder_event,
        Some(crate::session::RecorderEvent::Saved)
    );
    assert!(!recorder.is_recording());
    let recording = Recording::from_text(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(recording.initial.state, initial);
    assert!(recording.ticks.is_empty());
    let replayed = replay(
        &BspWorld::new(&active.state.content.map.bsp),
        &PmoveRules::default(),
        &recording,
    );
    assert!(replayed.is_empty());
}
#[test]
fn custom_gametype_content_verifies_without_inventing_its_filter() {
    let active = snapshot_fixture_for_gametype(GametypeWire::Custom("arena_script".into()));

    assert_eq!(
        active.state.content.gametype,
        GametypeKind::Custom("arena_script".into())
    );
    assert_eq!(
        active.state.content.spec.gametype,
        GametypeWire::Custom("arena_script".into())
    );
    assert!(active.state.content.audio.initial_speaker_events.is_empty());
    assert!(active.state.content.audio.mover_specs.is_empty());
}
#[test]
fn custom_candidate_visibility_defaults_hidden_beyond_authoritative_bitset() {
    let mut active = snapshot_fixture();
    active.state.content.candidate_lump_indices = vec![5, usize::from(u16::MAX) + 1];
    active.state.presented_visibility.insert(5, (true, 0, true));
    active.state.initial_visibility_pending = true;

    let mut recorder = MovementRecorder::default();
    let output = active
        .step(
            MonoTime::ZERO,
            Duration::ZERO,
            WalkCommand::default(),
            &mut || PlayerInput::default(),
            &mut recorder,
        )
        .unwrap();

    assert_eq!(
        active.visibility(),
        vec![(5, true), (usize::from(u16::MAX) + 1, false)]
    );
    assert!(output.events.visibility.contains(&(5, false)));
    assert!(output.events.visibility.contains(&(5, true)));
    assert!(
        output
            .events
            .visibility
            .contains(&(usize::from(u16::MAX) + 1, false))
    );
}

#[test]
fn redacted_remote_player_has_no_snapshot_or_network_pose_fallback() {
    let mut active = snapshot_fixture();
    let slot = SlotId::new(3).unwrap();
    active.state.world.players.insert(
        slot.as_u8(),
        qf_protocol::PlayerRosterEntry {
            slot,
            name: Some("hidden".into()),
            is_bot: false,
            team: Team::Beta,
            alive: true,
            ready: false,
            is_carrier: true,
            teleport_seq: 0,
            pose: None,
        },
    );

    let snapshot = active.snapshot();
    assert!(!snapshot.players.iter().any(|player| player.slot == 3));
    assert!(
        !active
            .network_players()
            .iter()
            .any(|player| player.slot == 3)
    );
}
fn prediction_with_commands(count: usize, first_seq: u32) -> ClientPrediction {
    let snapshot = qf_protocol::LocalPlayerSnap {
        pmove: PmoveState::new(Vec3::ZERO),
        noclip: false,
        alive: true,
        team: Team::Alpha,
        health: 100,
        armor: 0,
        can_shoot: true,
        movement_locked: false,
        is_ready: false,
        can_ready: false,
        teleport_seq: 0,
        inventory: qf_protocol::InventoryWire::Absent,
    };
    let mut prediction = ClientPrediction::new(
        &snapshot,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    for index in 0..count {
        let command = qf_protocol::UserCmd {
            cmd_seq: first_seq.wrapping_add(index as u32),
            client_tick: index as u32,
            walk: WalkCommand::default(),
            weapon: PlayerInput::default(),
        };
        prediction.predict(&OpenWorld, command).unwrap();
    }
    prediction
}

fn established_core(token: SessionToken, now: MonoTime) -> EstablishedCore {
    EstablishedCore {
        endpoint: SessionEndpoint::<C2SReliable, S2CReliable>::new(token, now),
        client_id: ClientId(NonZeroU32::new(4).unwrap()),
        token,
        slot: SlotId::new(2).unwrap(),
        sim_hz: 125,
        snapshot_hz: 20,
        config: config(),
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
    }
}

fn receive_usercmd_batch(
    core: &mut EstablishedCore,
    receiver: &mut SessionEndpoint<S2CReliable, C2SReliable>,
    now: MonoTime,
) -> Option<qf_protocol::UserCmdBatch> {
    let mut scratch = [0_u8; MAX_DATAGRAM];
    let length = core.poll_transmit(now, &mut scratch).unwrap()?;
    let events = receiver.handle_datagram(now, &scratch[..length]).unwrap();
    core.confirm_transmit(true);
    match events.unreliable {
        Some(UnreliableBody::UserCmdBatch(batch)) => Some(batch),
        _ => None,
    }
}

fn wire_batches_for_catch_up(count: usize, first_seq: u32) -> Vec<Vec<u32>> {
    let now = MonoTime::ZERO;
    let token = SessionToken(NonZeroU32::new(8).unwrap());
    let mut sender = established_core(token, now);
    sender
        .enqueue_prediction_commands(&prediction_with_commands(count, first_seq))
        .unwrap();
    let mut receiver = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, now);
    let mut wire_batches = Vec::new();
    let mut now = now;
    while !sender.outbound.is_empty() || sender.redundant_tail > 0 {
        let batch = receive_usercmd_batch(&mut sender, &mut receiver, now).unwrap();
        assert!((1..=4).contains(&batch.cmds.len()));
        wire_batches.push(batch.cmds.iter().map(|command| command.cmd_seq).collect());
        now = MonoTime(now.0 + Duration::from_millis(1));
    }
    wire_batches
}

fn first_seen_sequences(wire_batches: &[Vec<u32>]) -> Vec<u32> {
    let mut seen = BTreeSet::new();
    let mut first_seen = Vec::new();
    for batch in wire_batches {
        assert!((1..=4).contains(&batch.len()));
        for sequence in batch {
            if seen.insert(*sequence) {
                first_seen.push(*sequence);
            }
        }
    }
    first_seen
}

fn prediction_with_weapons(
    count: usize,
    first_seq: u32,
    first_weapon: PlayerInput,
) -> ClientPrediction {
    let snapshot = qf_protocol::LocalPlayerSnap {
        pmove: PmoveState::new(Vec3::ZERO),
        noclip: false,
        alive: true,
        team: Team::Alpha,
        health: 100,
        armor: 0,
        can_shoot: true,
        movement_locked: false,
        is_ready: false,
        can_ready: false,
        teleport_seq: 0,
        inventory: qf_protocol::InventoryWire::Absent,
    };
    let mut prediction = ClientPrediction::new(
        &snapshot,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    for index in 0..count {
        prediction
            .predict(
                &OpenWorld,
                qf_protocol::UserCmd {
                    cmd_seq: first_seq.wrapping_add(index as u32),
                    client_tick: index as u32,
                    walk: WalkCommand::default(),
                    weapon: if index == 0 {
                        first_weapon
                    } else {
                        catchup_weapon(&first_weapon, index, first_weapon.fire)
                    },
                },
            )
            .unwrap();
    }
    prediction
}

fn assert_last_fresh_batch_loss_recovery(count: usize, first_seq: u32, first_weapon: PlayerInput) {
    assert!(count >= 4);
    let token = SessionToken(NonZeroU32::new(9).unwrap());
    let mut sender = established_core(token, MonoTime::ZERO);
    sender
        .enqueue_prediction_commands(&prediction_with_weapons(count, first_seq, first_weapon))
        .unwrap();
    let mut receiver = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, MonoTime::ZERO);
    let mut scratch = [0_u8; MAX_DATAGRAM];
    let mut received = Vec::new();
    let mut selected = None;
    let mut datagram = 0;
    let mut now = MonoTime::ZERO;
    let fresh_datagrams = count.div_ceil(4);
    let baseline_datagrams = fresh_datagrams + 3;
    let dropped = fresh_datagrams - 1;

    while !sender.outbound.is_empty() || sender.redundant_tail > 0 {
        let length = sender.poll_transmit(now, &mut scratch).unwrap().unwrap();
        sender.confirm_transmit(true);
        if datagram != dropped {
            let events = receiver.handle_datagram(now, &scratch[..length]).unwrap();
            if let Some(UnreliableBody::UserCmdBatch(batch)) = events.unreliable {
                for command in batch.cmds {
                    if received
                        .last()
                        .is_none_or(|sequence| (command.cmd_seq.wrapping_sub(*sequence) as i32) > 0)
                    {
                        assert_eq!(
                            command.cmd_seq,
                            received
                                .last()
                                .map_or(first_seq, |sequence| sequence.wrapping_add(1))
                        );
                        if command.cmd_seq == first_seq {
                            selected = Some(command.weapon);
                        }
                        received.push(command.cmd_seq);
                    }
                }
            }
        }
        datagram += 1;
        now = MonoTime(now.0 + Duration::from_millis(1));
    }

    assert_eq!(datagram, baseline_datagrams);
    assert_eq!(
        received,
        (0..count)
            .map(|offset| first_seq.wrapping_add(offset as u32))
            .collect::<Vec<_>>()
    );
    assert_eq!(selected, Some(first_weapon));
}
fn encoded_server_reliable(token: SessionToken, now: MonoTime, message: S2CReliable) -> Vec<u8> {
    let mut endpoint = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, now);
    endpoint.queue_reliable(&message).unwrap();
    let mut bytes = [0_u8; MAX_DATAGRAM];
    let length = endpoint
        .poll_transmit(now, 0, None, &mut bytes)
        .unwrap()
        .unwrap();
    bytes[..length].to_vec()
}

fn encoded_server_snapshot(token: SessionToken, now: MonoTime, packet: SnapshotPacket) -> Vec<u8> {
    let mut endpoint = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, now);
    let mut bytes = [0_u8; MAX_DATAGRAM];
    let tick = packet.server_tick;
    let length = endpoint
        .poll_transmit(
            now,
            tick,
            Some(&UnreliableBody::Snapshot(packet)),
            &mut bytes,
        )
        .unwrap()
        .unwrap();
    bytes[..length].to_vec()
}
fn config() -> ConnectConfig {
    ConnectConfig {
        addr: "127.0.0.1:27910".parse().unwrap(),
        nonce: 91,
        name: "net-test".into(),
        user_info: vec![("name".into(), "net-test".into())],
        password: None,
        initial_team: Some(Team::Alpha),
        no_downloads: true,
        downloads_dir: None,
    }
}

fn handshake_datagram(message: &HandshakeMsg) -> Vec<u8> {
    let session_token = match message {
        HandshakeMsg::Welcome { session_token, .. }
        | HandshakeMsg::Disconnect { session_token, .. } => session_token.get(),
        _ => 0,
    };
    let header = PacketHeader {
        kind: PacketKind::Handshake,
        payload_len: 0,
        sequence: 0,
        ack: 0,
        ack_bits: 0,
        session_token,
        tick: 0,
    };
    let mut bytes = [0_u8; MAX_DATAGRAM];
    let length = qf_protocol::encode_handshake_datagram(header, message, &mut bytes).unwrap();
    bytes[..length].to_vec()
}

#[test]
fn reliable_snapshots_ack_only_after_first_and_active_application() {
    fn deliver(
        sender: &mut SessionEndpoint<S2CReliable, C2SReliable>,
        core: &mut EstablishedCore,
        packet: &SnapshotPacket,
        transfer_id: u32,
    ) {
        let mut bytes = vec![0; qf_protocol::MAX_SNAPSHOT_BYTES];
        let length = qf_protocol::encode_snapshot(packet, &mut bytes).unwrap();
        assert!(length > 4 * qf_protocol::MAX_FRAGMENT_DATA);
        for (index, data) in bytes[..length]
            .chunks(qf_protocol::MAX_SNAPSHOT_PART_BYTES)
            .enumerate()
        {
            sender
                .queue_reliable(&S2CReliable::SnapshotPart(
                    qf_protocol::ReliableSnapshotPart {
                        transfer_id,
                        spawn_count: packet.spawn_count,
                        server_tick: packet.server_tick,
                        total_len: u32::try_from(length).unwrap(),
                        offset: u32::try_from(index * qf_protocol::MAX_SNAPSHOT_PART_BYTES)
                            .unwrap(),
                        data: data.to_vec(),
                    },
                ))
                .unwrap();
        }
        let mut datagram = [0; MAX_DATAGRAM];
        while let Some(length) = sender
            .poll_transmit(MonoTime::ZERO, packet.server_tick, None, &mut datagram)
            .unwrap()
        {
            core.receive_datagram(MonoTime::ZERO, &datagram[..length])
                .unwrap();
        }
    }

    fn receive_client_messages(
        core: &mut EstablishedCore,
        server: &mut SessionEndpoint<S2CReliable, C2SReliable>,
    ) -> Vec<C2SReliable> {
        let mut datagram = [0; MAX_DATAGRAM];
        let length = core
            .poll_transmit(MonoTime::ZERO, &mut datagram)
            .unwrap()
            .unwrap();
        core.confirm_transmit(true);
        server
            .handle_datagram(MonoTime::ZERO, &datagram[..length])
            .unwrap()
            .reliable
    }

    let mut fixture = snapshot_fixture();
    let local = fixture.state.world.local_player.clone();
    queue_full_snapshot(&mut fixture, 500, 0, local);
    let mut packet = fixture.state.core.snapshots.pop_front().unwrap().packet;
    packet.dynamic_models_upserted = (0..2)
        .map(|id| qf_protocol::DynamicModelSnap {
            id,
            origin: Vec3::ZERO,
            yaw_degrees: 0.0,
            model_path: "x".repeat(2500),
            skin: None,
        })
        .collect();
    let Active {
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
        ..
    } = fixture.state;
    let mut ready = ClientConn {
        state: ReadyForFirstSnap {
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
        },
    };
    let mut server =
        SessionEndpoint::<S2CReliable, C2SReliable>::new(ready.state.core.token, MonoTime::ZERO);
    deliver(&mut server, &mut ready.state.core, &packet, 7);
    assert!(
        receive_client_messages(&mut ready.state.core, &mut server)
            .iter()
            .all(|message| !matches!(message, C2SReliable::SnapshotApplied { .. }))
    );
    let ClientPhase::Active(mut active) = advance_first_snapshot(ready, MonoTime::ZERO).unwrap()
    else {
        panic!("a complete transferred baseline must activate the client");
    };
    assert_eq!(active.state.world.server_tick, 500);
    assert_eq!(active.state.world.dynamic_models.len(), 2);
    assert!(
        receive_client_messages(&mut active.state.core, &mut server)
            .iter()
            .any(|message| matches!(
                message,
                C2SReliable::SnapshotApplied {
                    transfer_id: 7,
                    server_tick: 500,
                    ..
                }
            ))
    );

    packet.server_tick = 501;
    deliver(&mut server, &mut active.state.core, &packet, 8);
    process_active_snapshots(&mut active.state, MonoTime::ZERO).unwrap();
    assert_eq!(active.state.world.server_tick, 501);
    assert!(
        receive_client_messages(&mut active.state.core, &mut server)
            .iter()
            .any(|message| matches!(
                message,
                C2SReliable::SnapshotApplied {
                    transfer_id: 8,
                    server_tick: 501,
                    ..
                }
            ))
    );

    packet.server_tick = 502;
    packet.base_tick = Some(999);
    packet.entity_visibility = qf_protocol::EntityVisibilityWire::Delta(Vec::new());
    deliver(&mut server, &mut active.state.core, &packet, 9);
    process_active_snapshots(&mut active.state, MonoTime::ZERO).unwrap();
    assert_eq!(active.state.world.server_tick, 501);
    let messages = receive_client_messages(&mut active.state.core, &mut server);
    assert!(messages.contains(&C2SReliable::RequestFullSnapshot));
    assert!(
        messages
            .iter()
            .all(|message| !matches!(message, C2SReliable::SnapshotApplied { .. }))
    );
}

#[test]
fn snapshot_projects_exact_local_origin_for_each_movement_mode() {
    let origin = Vec3::new(17.25, -8.5, 91.75);
    let mut frozen = PmoveState::new(origin);
    frozen.pm_type = PmType::Freeze;
    frozen.view_height = 0.0;
    frozen.stats.zoom_time = 11;

    let mut non_predicted = PmoveState::new(origin);
    non_predicted.flags |= PMF_NO_PREDICTION;
    non_predicted.view_height = 19.25;
    non_predicted.stats.zoom_time = 13;

    let mut walking = PmoveState::new(origin);
    walking.stats.zoom_time = 17;

    let noclip = PmoveState::new(origin);
    let cases = [
        ("frozen", frozen, false, false, false, 0, true),
        ("non-predicted", non_predicted, false, false, false, 0, true),
        ("walking", walking, false, true, false, 17, true),
        ("noclip", noclip, true, false, true, 0, false),
    ];
    let mut conn = snapshot_fixture();

    for (name, pmove, authoritative_noclip, is_walking, is_noclip, zoom_time, has_pmove) in cases {
        let local_player = qf_protocol::LocalPlayerSnap {
            pmove,
            noclip: authoritative_noclip,
            alive: true,
            team: Team::Alpha,
            health: 100,
            armor: 0,
            can_shoot: true,
            movement_locked: false,
            is_ready: false,
            can_ready: false,
            teleport_seq: 0,
            inventory: qf_protocol::InventoryWire::Absent,
        };
        conn.state.world.local_player = local_player.clone();
        conn.state.prediction = ClientPrediction::new(
            &local_player,
            RoleState::Playing {
                alive: true,
                can_shoot: true,
            },
        );

        let snapshot = conn.snapshot();
        let local = snapshot
            .players
            .iter()
            .find(|player| player.is_local)
            .expect("local player must be in snapshot");

        assert_eq!(
            conn.state.prediction.origin(),
            origin,
            "{name} predicted origin"
        );
        assert_eq!(local.origin, origin, "{name} snapshot origin");
        assert_eq!(
            conn.state.prediction.is_walking(),
            is_walking,
            "{name} walking mode"
        );
        assert_eq!(
            conn.state.prediction.noclip(),
            is_noclip,
            "{name} noclip mode"
        );
        assert_eq!(
            conn.state.prediction.zoom_time(),
            zoom_time,
            "{name} zoom timer"
        );
        assert_eq!(
            conn.state
                .prediction
                .pmove_state()
                .map(|state| state.origin),
            has_pmove.then_some(origin),
            "{name} pmove state"
        );
    }
}
#[test]
fn five_tick_catch_up_is_encoded_and_received_without_losing_fresh_commands() {
    let wire = wire_batches_for_catch_up(5, 10);
    assert_eq!(
        &wire[..5],
        [
            vec![10, 11, 12, 13],
            vec![11, 12, 13, 14],
            vec![12, 13, 14],
            vec![13, 14],
            vec![14],
        ]
    );
    assert_eq!(wire.len(), 5);
    assert_eq!(first_seen_sequences(&wire), vec![10, 11, 12, 13, 14]);
}

#[test]
fn sixty_four_tick_catch_up_is_encoded_and_received_in_chronological_batches() {
    let wire = wire_batches_for_catch_up(64, 100);
    assert_eq!(wire.len(), 19);
    assert_eq!(wire[0], vec![100, 101, 102, 103]);
    assert!(wire[..16].iter().all(|batch| batch.len() == 4));
    assert_eq!(wire[16], vec![161, 162, 163]);
    assert_eq!(wire[17], vec![162, 163]);
    assert_eq!(wire[18], vec![163]);
    assert_eq!(first_seen_sequences(&wire), (100..164).collect::<Vec<_>>());
    for sequence in 100..164 {
        let positions: Vec<_> = wire
            .iter()
            .enumerate()
            .filter_map(|(index, batch)| batch.contains(&sequence).then_some(index))
            .collect();
        assert!((1..=4).contains(&positions.len()), "sequence {sequence}");
        assert!(positions.windows(2).all(|pair| pair[1] == pair[0] + 1));
    }
}

#[test]
fn full_outbound_queue_coalesces_and_marks_prediction_gap() {
    let mut prediction = prediction_with_commands(MAX_PENDING_USERCMD_BATCHES, 1);
    let mut core = established_core(SessionToken(NonZeroU32::new(8).unwrap()), MonoTime::ZERO);
    assert_eq!(core.enqueue_prediction_commands(&prediction).unwrap(), None);
    prediction
        .predict(
            &OpenWorld,
            qf_protocol::UserCmd {
                cmd_seq: 129,
                client_tick: 129,
                walk: WalkCommand::default(),
                weapon: PlayerInput::default(),
            },
        )
        .unwrap();
    let gap = core.enqueue_prediction_commands(&prediction).unwrap();
    assert_eq!(gap, Some(1));
    prediction.mark_replay_gap(gap.unwrap());
    assert_eq!(core.outbound.len(), MAX_PENDING_USERCMD_BATCHES);
    assert_eq!(core.outbound.front().unwrap().cmds[0].cmd_seq, 2);
    assert_eq!(prediction.replay_gap(), Some(1));
}

#[test]
fn outbound_coalescing_keeps_latest_walk_and_defined_weapon_aggregate() {
    let older = qf_protocol::UserCmd {
        cmd_seq: 40,
        client_tick: 40,
        walk: WalkCommand {
            forward: 0.25,
            up: 1.0,
            ..WalkCommand::default()
        },
        weapon: PlayerInput {
            fire: true,
            select: Some(WeaponId::RocketLauncher),
            cycle: 2,
        },
    };
    let newer = qf_protocol::UserCmd {
        cmd_seq: 41,
        client_tick: 41,
        walk: WalkCommand {
            forward: 0.75,
            ..WalkCommand::default()
        },
        weapon: PlayerInput {
            fire: false,
            select: None,
            cycle: 1,
        },
    };
    let merged = merge_usercmds(older, newer);
    assert_eq!((merged.cmd_seq, merged.client_tick), (41, 41));
    assert_eq!(merged.walk.forward, 0.75);
    assert_eq!(merged.walk.up, 1.0);
    assert_eq!(merged.weapon.select, Some(WeaponId::RocketLauncher));
    assert_eq!(merged.weapon.cycle, 3);
    assert!(merged.weapon.fire);
}

#[test]
fn catch_up_command_sequences_wrap_without_reordering_or_loss() {
    let first = u32::MAX - 2;
    let wire = wire_batches_for_catch_up(5, first);
    let expected: Vec<_> = (0..5).map(|offset| first.wrapping_add(offset)).collect();
    assert_eq!(first_seen_sequences(&wire), expected);
    assert_eq!(wire.last().unwrap().last(), Some(&1));
}

#[test]
fn redundant_tail_recovers_the_last_command_after_one_dropped_batch() {
    let first_weapon = PlayerInput {
        fire: true,
        select: Some(WeaponId::RocketLauncher),
        cycle: -1,
    };
    assert_last_fresh_batch_loss_recovery(5, 10, first_weapon);
}

#[test]
fn single_datagram_loss_recovery_preserves_wrapped_sequences_and_one_shot_weapon() {
    assert_last_fresh_batch_loss_recovery(
        5,
        u32::MAX - 2,
        PlayerInput {
            fire: true,
            select: Some(WeaponId::Riotgun),
            cycle: 1,
        },
    );
}

#[test]
fn would_block_retries_the_same_sliding_window_without_advancing() {
    let now = MonoTime::ZERO;
    let token = SessionToken(NonZeroU32::new(8).unwrap());
    let mut sender = established_core(token, now);
    sender
        .enqueue_prediction_commands(&prediction_with_commands(5, 70))
        .unwrap();
    let mut scratch = [0_u8; MAX_DATAGRAM];

    let _ = sender.poll_transmit(now, &mut scratch).unwrap().unwrap();
    sender.confirm_transmit(false);
    assert_eq!(sender.outbound.front().unwrap().cmds[0].cmd_seq, 70);

    let retry_now = MonoTime(Duration::from_millis(1));
    let batch = receive_usercmd_batch(
        &mut sender,
        &mut SessionEndpoint::new(token, now),
        retry_now,
    )
    .unwrap();
    assert_eq!(
        batch
            .cmds
            .iter()
            .map(|command| command.cmd_seq)
            .collect::<Vec<_>>(),
        vec![70, 71, 72, 73]
    );
    assert_eq!(sender.outbound.front().unwrap().cmds[0].cmd_seq, 74);
}

#[test]
fn buffer_full_reliable_packet_preserves_the_fresh_cursor() {
    let now = MonoTime::ZERO;
    let token = SessionToken(NonZeroU32::new(8).unwrap());
    let mut sender = established_core(token, now);
    sender.force_usercmd_buffer_full = true;
    sender
        .enqueue_prediction_commands(&prediction_with_commands(5, 80))
        .unwrap();
    let mut scratch = [0_u8; MAX_DATAGRAM];

    assert_eq!(sender.poll_transmit(now, &mut scratch).unwrap(), None);
    assert!(!sender.pending_usercmd_handoff);
    assert_eq!(sender.outbound.front().unwrap().cmds[0].cmd_seq, 80);
    sender.confirm_transmit(true);
    assert_eq!(sender.outbound.front().unwrap().cmds[0].cmd_seq, 80);
}
#[test]
fn failed_handoff_retains_the_same_four_fresh_commands() {
    let start = MonoTime::ZERO;
    let token = SessionToken(NonZeroU32::new(8).unwrap());
    let mut sender = established_core(token, start);
    sender
        .enqueue_prediction_commands(&prediction_with_commands(24, 0))
        .unwrap();
    let mut receiver = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, start);
    let mut scratch = [0_u8; MAX_DATAGRAM];

    let _ = sender.poll_transmit(start, &mut scratch).unwrap().unwrap();
    assert!(sender.pending_usercmd_handoff);
    sender.confirm_transmit(false);
    assert_eq!(sender.outbound.front().unwrap().cmds[0].cmd_seq, 0);

    let retry = receive_usercmd_batch(
        &mut sender,
        &mut receiver,
        MonoTime(Duration::from_millis(1)),
    )
    .unwrap();
    assert_eq!(
        retry.cmds.iter().map(|cmd| cmd.cmd_seq).collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    assert_eq!(sender.outbound.front().unwrap().cmds[0].cmd_seq, 4);
}

#[test]
fn repeated_hitches_are_capped_and_keep_only_sub_tick_remainder() {
    for remainder_ms in [0_u64, 3, 7] {
        let accumulator = bounded_accumulator(
            Duration::from_millis(remainder_ms),
            Duration::from_millis(2_000),
        );
        assert!(accumulator.as_nanos() / FIXED_TICK.as_nanos() <= 8);
        assert_eq!(
            accumulator.as_nanos() % FIXED_TICK.as_nanos(),
            u128::from(remainder_ms) * 1_000_000
        );
    }
    let normal = bounded_accumulator(Duration::from_millis(3), Duration::from_millis(5));
    assert_eq!(normal, Duration::from_millis(8));
}

#[test]
fn pump_with_output_drains_effects_without_consuming_a_pending_preview() {
    let mut active = snapshot_fixture();
    let mut inventory = qf_sim::combat::Inventory::default();
    inventory.give_weapon(WeaponId::Machinegun, 10);
    inventory.tick(WeaponId::Machinegun.def().switch_up_ms);
    let mut local = active.state.world.local_player.clone();
    local.pmove = PmoveState::new(Vec3::new(0.0, 0.0, 100.0));
    local.inventory = qf_protocol::InventoryWire::Present(inventory.clone());
    active.state.world.local_player = local.clone();
    active.state.prediction = ClientPrediction::new(
        &local,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    let input = PlayerInput {
        fire: true,
        ..PlayerInput::default()
    };
    let mut preview_events = Vec::new();
    preview_local_shot(
        &mut active.state,
        input,
        ViewAngles::ZERO,
        MonoTime::ZERO,
        &mut preview_events,
    );
    assert!(active.state.pending_shot_preview.is_some());
    let server_tick = active.state.world.server_tick.wrapping_add(1);
    let acked_cmd_seq = active.state.world.acked_cmd_seq;
    let local = active.state.world.local_player.clone();
    queue_full_snapshot(&mut active, server_tick, acked_cmd_seq, local);
    active
        .state
        .effects
        .announcements
        .push("queued event".into());

    let client_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    client_socket.set_nonblocking(true).unwrap();
    let server_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    client_socket
        .connect(server_socket.local_addr().unwrap())
        .unwrap();
    let mut session = NetworkSession {
        phase: ClientPhase::Active(active),
        socket: client_socket,
        resources: ClientResources::new(AssetManager::new(), None),
        worker: None,
        worker_request_id: None,
        recorder: MovementRecorder::default(),
        local_server: None,
        clock_origin: Instant::now(),
        shutdown: false,
    };

    let output = session.pump_with_output(MonoTime::ZERO).unwrap();
    assert_eq!(output.announcements, vec!["queued event"]);
    let active = session.active().unwrap();
    assert!(active.state.pending_shot_preview.is_some());
    assert_eq!(active.state.accumulator, Duration::ZERO);
    assert!(active.state.prediction.usercmd_batch().is_none());

    let output = session
        .step_with_input(
            MonoTime(Duration::from_millis(8)),
            Duration::from_millis(8),
            SessionInput {
                walk: WalkCommand::default(),
                held_walk: WalkCommand::default(),
                action_edges: (false, false),
                fire_held: Some(false),
                preview_weapon: input,
            },
            &mut || input,
        )
        .unwrap();
    assert!(output.events.weapons.is_empty());
    let active = session.active().unwrap();
    assert!(active.state.pending_shot_preview.is_none());
    assert_eq!(
        active
            .state
            .prediction
            .inventory()
            .unwrap()
            .ammo(WeaponId::Machinegun),
        9
    );
}
#[test]
fn zero_tick_preview_is_reversible_and_matches_the_next_fresh_tick_once() {
    let mut conn = snapshot_fixture();
    let mut inventory = qf_sim::combat::Inventory::default();
    inventory.give_weapon(WeaponId::Machinegun, 10);
    inventory.tick(WeaponId::Machinegun.def().switch_up_ms);
    let mut local = conn.state.world.local_player.clone();
    local.pmove = PmoveState::new(Vec3::new(0.0, 0.0, 100.0));
    local.inventory = qf_protocol::InventoryWire::Present(inventory.clone());
    conn.state.world.local_player = local.clone();
    conn.state.prediction = ClientPrediction::new(
        &local,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    let input = PlayerInput {
        fire: true,
        ..PlayerInput::default()
    };
    let mut preview_events = Vec::new();
    preview_local_shot(
        &mut conn.state,
        input,
        ViewAngles::ZERO,
        MonoTime::ZERO,
        &mut preview_events,
    );
    assert_eq!(preview_events.len(), 2);
    assert!(matches!(
        preview_events[0],
        WeaponEvent::Fired {
            weapon: WeaponId::Machinegun,
            ..
        }
    ));
    assert!(matches!(
        preview_events[1],
        WeaponEvent::Tracer {
            weapon: WeaponId::Machinegun,
            ..
        }
    ));
    assert_eq!(conn.state.prediction.inventory(), Some(&inventory));
    assert!(conn.state.prediction.usercmd_batch().is_none());

    let mut repeated_preview = Vec::new();
    preview_local_shot(
        &mut conn.state,
        input,
        ViewAngles::ZERO,
        MonoTime::ZERO,
        &mut repeated_preview,
    );
    assert!(repeated_preview.is_empty());

    let mut recorder = MovementRecorder::default();
    let output = conn
        .step_with_input(
            MonoTime(Duration::from_millis(8)),
            Duration::from_millis(8),
            SessionInput {
                walk: WalkCommand::default(),
                held_walk: WalkCommand::default(),
                action_edges: (false, false),
                fire_held: Some(false),
                preview_weapon: input,
            },
            &mut || input,
            &mut recorder,
        )
        .unwrap();
    assert!(output.events.weapons.is_empty());
    assert!(conn.state.pending_shot_preview.is_none());
    assert_eq!(
        conn.state
            .prediction
            .inventory()
            .unwrap()
            .ammo(WeaponId::Machinegun),
        9
    );
}

#[test]
fn zero_tick_preview_uses_current_angles_and_survives_snapshot_echo_ordering() {
    let mut conn = snapshot_fixture();
    let mut inventory = qf_sim::combat::Inventory::default();
    inventory.give_weapon(WeaponId::Machinegun, 10);
    inventory.tick(WeaponId::Machinegun.def().switch_up_ms);
    let mut local = conn.state.world.local_player.clone();
    local.pmove = PmoveState::new(Vec3::new(0.0, 0.0, 100.0));
    local.inventory = qf_protocol::InventoryWire::Present(inventory.clone());
    conn.state.world.local_player = local.clone();
    conn.state.prediction = ClientPrediction::new(
        &local,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    let weapon_input = PlayerInput {
        fire: true,
        ..PlayerInput::default()
    };
    let view_angles = ViewAngles::new(12.0, 91.0, 0.0);
    let frame_input = SessionInput {
        walk: WalkCommand {
            view_angles,
            ..WalkCommand::default()
        },
        held_walk: WalkCommand {
            view_angles,
            ..WalkCommand::default()
        },
        action_edges: (false, false),
        fire_held: Some(false),
        preview_weapon: weapon_input,
    };
    let mut recorder = MovementRecorder::default();
    let preview = conn
        .step_with_input(
            MonoTime::ZERO,
            Duration::ZERO,
            frame_input,
            &mut || weapon_input,
            &mut recorder,
        )
        .unwrap();
    let (fired_origin, fired_direction) = preview
        .events
        .weapons
        .iter()
        .find_map(|event| match event {
            WeaponEvent::Fired {
                origin, direction, ..
            } => Some((*origin, *direction)),
            _ => None,
        })
        .expect("zero-tick shot preview");
    assert!(fired_direction.distance(view_angles.forward()) < 0.0001);
    assert!(conn.state.pending_shot_preview.is_some());

    let server_tick = conn.state.world.server_tick.wrapping_add(1);
    let acked_cmd_seq = conn.state.world.acked_cmd_seq;
    let authority = conn.state.world.local_player.clone();
    queue_full_snapshot(&mut conn, server_tick, acked_cmd_seq, authority);
    process_active_snapshots(&mut conn.state, MonoTime::ZERO).unwrap();
    let pending = conn
        .state
        .pending_shot_preview
        .expect("ordinary snapshot preserves preview token");

    let repeated = conn
        .step_with_input(
            MonoTime::ZERO,
            Duration::ZERO,
            frame_input,
            &mut || weapon_input,
            &mut recorder,
        )
        .unwrap();
    assert!(repeated.events.weapons.is_empty());
    assert_eq!(
        conn.state.pending_shot_preview.unwrap().command_seq,
        pending.command_seq
    );

    let local_slot = usize::from(conn.state.spec.local_slot.as_u8());
    apply_net_event_with_echo(
        &mut conn.state.effects,
        NetGameEvent::Weapon(WeaponEvent::Fired {
            player: local_slot,
            weapon: WeaponId::Machinegun,
            origin: fired_origin,
            direction: fired_direction,
        }),
        NetEventContext {
            local_slot,
            server_tick: conn.state.world.server_tick,
            now: MonoTime::ZERO,
            shot_echo_credits: &mut conn.state.shot_echo_credits,
            presented_visibility: &mut conn.state.presented_visibility,
            emit_visibility_changes: false,
        },
    );
    assert!(conn.state.effects.events.weapons.is_empty());

    let fresh = conn
        .step_with_input(
            MonoTime(Duration::from_millis(8)),
            Duration::from_millis(8),
            frame_input,
            &mut || weapon_input,
            &mut recorder,
        )
        .unwrap();
    assert!(fresh.events.weapons.is_empty());
    assert!(conn.state.pending_shot_preview.is_none());
    assert_eq!(
        conn.state
            .prediction
            .inventory()
            .unwrap()
            .ammo(WeaponId::Machinegun),
        9
    );
}

#[test]
fn teleport_refreshes_pending_local_shot_preview_origin() {
    let mut conn = snapshot_fixture();
    let mut inventory = qf_sim::combat::Inventory::default();
    inventory.give_weapon(WeaponId::Machinegun, 10);
    inventory.tick(WeaponId::Machinegun.def().switch_up_ms);
    let mut local = conn.state.world.local_player.clone();
    local.pmove = PmoveState::new(Vec3::new(0.0, 0.0, 100.0));
    local.inventory = qf_protocol::InventoryWire::Present(inventory);
    conn.state.world.local_player = local.clone();
    conn.state.prediction = ClientPrediction::new(
        &local,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    let input = PlayerInput {
        fire: true,
        ..PlayerInput::default()
    };
    let mut preview_events = Vec::new();
    preview_local_shot(
        &mut conn.state,
        input,
        ViewAngles::ZERO,
        MonoTime::ZERO,
        &mut preview_events,
    );
    let initial_origin = preview_events.iter().find_map(|event| match event {
        WeaponEvent::Fired { origin, .. } => Some(*origin),
        _ => None,
    });
    assert_eq!(
        initial_origin,
        Some(qf_sim::combat::firing::muzzle(
            local.pmove.origin,
            local.pmove.view_height
        ))
    );
    assert!(conn.state.pending_shot_preview.is_some());

    let destination = Vec3::new(1000.0, 2000.0, 3000.0);
    let server_tick = conn.state.world.server_tick.wrapping_add(1);
    let acked_cmd_seq = conn.state.world.acked_cmd_seq;
    let mut authority = conn.state.world.local_player.clone();
    authority.pmove.origin = destination;
    authority.teleport_seq = authority.teleport_seq.wrapping_add(1);
    let view_height = authority.pmove.view_height;
    queue_full_snapshot(&mut conn, server_tick, acked_cmd_seq, authority);
    process_active_snapshots(&mut conn.state, MonoTime::ZERO).unwrap();

    let mut teleported_preview = Vec::new();
    preview_local_shot(
        &mut conn.state,
        input,
        ViewAngles::ZERO,
        MonoTime::ZERO,
        &mut teleported_preview,
    );
    let fired_origin = teleported_preview.iter().find_map(|event| match event {
        WeaponEvent::Fired { origin, .. } => Some(*origin),
        _ => None,
    });
    assert_eq!(
        fired_origin,
        Some(qf_sim::combat::firing::muzzle(destination, view_height))
    );
    let tracer_origin = teleported_preview.iter().find_map(|event| match event {
        WeaponEvent::Tracer { from, .. } => Some(*from),
        _ => None,
    });
    assert_eq!(
        tracer_origin,
        Some(qf_sim::combat::firing::muzzle(destination, view_height))
    );
}

#[test]
fn reconciled_inventory_loss_invalidates_a_pending_preview() {
    let mut conn = snapshot_fixture();
    let mut inventory = qf_sim::combat::Inventory::default();
    inventory.give_weapon(WeaponId::Machinegun, 10);
    inventory.tick(WeaponId::Machinegun.def().switch_up_ms);
    let mut local = conn.state.world.local_player.clone();
    local.pmove = PmoveState::new(Vec3::new(0.0, 0.0, 100.0));
    local.inventory = qf_protocol::InventoryWire::Present(inventory);
    conn.state.world.local_player = local.clone();
    conn.state.prediction = ClientPrediction::new(
        &local,
        RoleState::Playing {
            alive: true,
            can_shoot: true,
        },
    );
    let input = PlayerInput {
        fire: true,
        ..PlayerInput::default()
    };
    let mut preview_events = Vec::new();
    preview_local_shot(
        &mut conn.state,
        input,
        ViewAngles::ZERO,
        MonoTime::ZERO,
        &mut preview_events,
    );
    assert!(conn.state.pending_shot_preview.is_some());

    let server_tick = conn.state.world.server_tick.wrapping_add(1);
    let acked_cmd_seq = conn.state.world.acked_cmd_seq;
    let mut authority = conn.state.world.local_player.clone();
    authority.inventory = qf_protocol::InventoryWire::Absent;
    queue_full_snapshot(&mut conn, server_tick, acked_cmd_seq, authority);
    process_active_snapshots(&mut conn.state, MonoTime::ZERO).unwrap();

    assert!(conn.state.pending_shot_preview.is_none());
    assert!(conn.state.shot_echo_credits.is_empty());
}

#[test]
fn zero_tick_input_is_not_consumed() {
    let mut conn = snapshot_fixture();
    let mut recorder = MovementRecorder::default();
    let mut calls = 0;
    let output = conn
        .step_with_input(
            MonoTime::ZERO,
            Duration::ZERO,
            SessionInput::from_walk(WalkCommand::default()),
            &mut || {
                calls += 1;
                PlayerInput::default()
            },
            &mut recorder,
        )
        .unwrap();
    assert_eq!(calls, 0);
    assert_eq!(output.events.ticks, 0);
}

#[test]
fn nonspatial_roster_includes_pose_redacted_players() {
    let mut active = snapshot_fixture();
    active.state.world.players.insert(
        1,
        qf_protocol::PlayerRosterEntry {
            slot: SlotId::new(1).unwrap(),
            name: Some("hidden-but-listed".into()),
            is_bot: false,
            team: Team::Beta,
            alive: true,
            ready: false,
            is_carrier: false,
            teleport_seq: 0,
            pose: None,
        },
    );
    let roster = project_roster(&active.state);
    let entry = roster.iter().find(|entry| entry.slot == 1).unwrap();
    assert_eq!(entry.name, "hidden-but-listed");
    assert_eq!(entry.team, Team::Beta);
    assert!(entry.alive);
}

#[test]
fn actual_feedback_and_pain_marker_are_exported_without_damage_spatial_payload() {
    let mut output = SessionStepOutput::default();
    apply_net_event(
        &mut output,
        NetGameEvent::VictimDamage {
            victim: SlotId::new(2).unwrap(),
            applied_damage: 25.0,
        },
        2,
        8,
        &mut BTreeMap::new(),
        true,
    );
    assert_eq!(
        output.combat_feedback,
        vec![CombatFeedback::VictimDamage {
            victim: 2,
            applied_damage: 25.0
        }]
    );
    assert!(output.events.attributed_movement.is_empty());
    assert!(output.events.animation_events.iter().any(|event| {
        event.actor == 2
            && event.server_tick == 8
            && event.kind == crate::player_animation_inputs::PlayerAnimationEventKind::Pain
    }));

    let mut remote = SessionStepOutput::default();
    apply_net_event(
        &mut remote,
        NetGameEvent::Pain {
            actor: SlotId::new(3).unwrap(),
            origin: Vec3::new(10.0, 20.0, 30.0),
        },
        2,
        9,
        &mut BTreeMap::new(),
        true,
    );
    assert!(remote.events.animation_events.iter().any(|event| {
        event.actor == 3
            && event.server_tick == 9
            && event.kind == crate::player_animation_inputs::PlayerAnimationEventKind::Pain
    }));
}

#[test]
fn combo_award_is_presented_only_for_its_local_recipient() {
    let mut output = SessionStepOutput::default();
    let mut shot_echo_credits = VecDeque::new();
    let mut presented_visibility = BTreeMap::new();
    apply_net_event_with_echo(
        &mut output,
        NetGameEvent::Award {
            player: qf_protocol::SlotId::new(3).unwrap(),
            classification: qf_protocol::WeaponComboAward::RocketToElectrobolt,
        },
        NetEventContext {
            local_slot: 3,
            server_tick: 10,
            now: MonoTime::ZERO,
            shot_echo_credits: &mut shot_echo_credits,
            presented_visibility: &mut presented_visibility,
            emit_visibility_changes: false,
        },
    );
    assert_eq!(output.announcements, ["RL to EB!"]);

    apply_net_event_with_echo(
        &mut output,
        NetGameEvent::Award {
            player: qf_protocol::SlotId::new(4).unwrap(),
            classification: qf_protocol::WeaponComboAward::RocketToElectrobolt,
        },
        NetEventContext {
            local_slot: 3,
            server_tick: 11,
            now: MonoTime::ZERO,
            shot_echo_credits: &mut shot_echo_credits,
            presented_visibility: &mut presented_visibility,
            emit_visibility_changes: false,
        },
    );
    assert_eq!(output.announcements, ["RL to EB!"]);
}

#[test]
fn stale_shot_echo_does_not_hide_authoritative_electrobolt_tracer() {
    let mut credits = VecDeque::from([ShotEchoCredit {
        weapon: WeaponId::Electrobolt,
        kind: ShotEchoKind::Tracer,
        origin: Vec3::new(0.0, 0.0, 30.0),
        server_tick: 10,
        emitted_at: MonoTime::ZERO,
        speculative: false,
    }]);
    let mut output = SessionStepOutput::default();
    let mut presented_visibility = BTreeMap::new();
    let authoritative_from = Vec3::new(1000.0, 2000.0, 3030.0);
    apply_net_event_with_echo(
        &mut output,
        NetGameEvent::Weapon(WeaponEvent::Tracer {
            player: 2,
            weapon: WeaponId::Electrobolt,
            from: authoritative_from,
            to: authoritative_from + Vec3::X * 500.0,
        }),
        NetEventContext {
            local_slot: 2,
            server_tick: 11,
            now: MonoTime(Duration::from_millis(1)),
            shot_echo_credits: &mut credits,
            presented_visibility: &mut presented_visibility,
            emit_visibility_changes: false,
        },
    );

    assert!(matches!(
        output.events.weapons.as_slice(),
        [WeaponEvent::Tracer { from, .. }] if *from == authoritative_from
    ));
    assert!(credits.is_empty());
}

#[test]
fn echo_credits_are_type_weapon_slot_and_time_bounded() {
    let mut credits = VecDeque::from([ShotEchoCredit {
        weapon: WeaponId::Instagun,
        kind: ShotEchoKind::Fired,
        origin: Vec3::ZERO,
        server_tick: 10,
        emitted_at: MonoTime(Duration::from_millis(100)),
        speculative: false,
    }]);
    let event = WeaponEvent::Fired {
        player: 2,
        weapon: WeaponId::Instagun,
        origin: Vec3::ZERO,
        direction: Vec3::Z,
    };
    let mut remote = event.clone();
    if let WeaponEvent::Fired { player, .. } = &mut remote {
        *player = 3;
    }
    assert!(!consume_local_shot_echo(
        &mut credits,
        &remote,
        2,
        11,
        MonoTime(Duration::from_millis(100)),
    ));
    assert!(!consume_local_shot_echo(
        &mut credits,
        &event,
        2,
        300,
        MonoTime(Duration::from_millis(100)),
    ));
    assert_eq!(credits.len(), 1);
    assert!(consume_local_shot_echo(
        &mut credits,
        &event,
        2,
        11,
        MonoTime(Duration::from_millis(101)),
    ));
    assert!(credits.is_empty());
    assert!(!consume_local_shot_echo(
        &mut credits,
        &event,
        2,
        11,
        MonoTime(Duration::from_secs(2)),
    ));
}

#[test]
fn catch_up_weapon_select_and_cycle_are_once_only_and_taps_do_not_repeat() {
    let first = PlayerInput {
        fire: true,
        select: Some(WeaponId::RocketLauncher),
        cycle: -1,
    };
    assert_eq!(catchup_weapon(&first, 0, true), first);
    for tick in 1..64 {
        assert_eq!(
            catchup_weapon(&first, tick, true),
            PlayerInput {
                fire: true,
                select: None,
                cycle: 0,
            }
        );
        assert!(!catchup_weapon(&first, tick, false).fire);
    }
}

fn pickup_event(pickup: u16, visible: bool) -> NetGameEvent {
    let event = if visible {
        qf_sim::combat::pickups::PickupEvent::Respawned {
            pickup: usize::from(pickup),
            item: qf_sim::combat::ItemId(0),
        }
    } else {
        qf_sim::combat::pickups::PickupEvent::PickedUp {
            pickup: usize::from(pickup),
            item: qf_sim::combat::ItemId(0),
            player: 0,
        }
    };
    NetGameEvent::Pickup {
        event,
        origin: Vec3::ZERO,
    }
}

#[test]
fn pickup_visibility_reconciles_queued_snapshots_by_tick() {
    let mut presented = BTreeMap::from([(5, (true, 10, true))]);
    let mut output = SessionStepOutput::default();
    apply_net_event(
        &mut output,
        pickup_event(5, false),
        0,
        11,
        &mut presented,
        true,
    );
    reconcile_presented_visibility(
        &mut output.events.visibility,
        &mut presented,
        &BTreeMap::from([(5, true)]),
        12,
        true,
    );

    assert_eq!(output.events.visibility, vec![(5, false), (5, true)]);
    assert_eq!(presented.get(&5), Some(&(true, 12, true)));

    apply_net_event(
        &mut output,
        pickup_event(5, true),
        0,
        12,
        &mut presented,
        true,
    );
    assert_eq!(output.events.visibility, vec![(5, false), (5, true)]);
    assert_eq!(output.events.pickup_events.len(), 2);
    assert_eq!(output.events.pickup_sounds.len(), 2);

    let mut initial_visibility = Vec::new();
    append_presented_visibility(&mut initial_visibility, &presented);
    assert_eq!(initial_visibility, vec![(5, true)]);
}

#[test]
fn pickup_visibility_accepts_equal_snapshot_ticks_and_suppresses_redundant_events() {
    let mut presented = BTreeMap::from([(5, (false, 10, true))]);
    let mut visibility = Vec::new();
    reconcile_presented_visibility(
        &mut visibility,
        &mut presented,
        &BTreeMap::from([(5, true)]),
        10,
        true,
    );
    assert_eq!(visibility, vec![(5, true)]);
    assert_eq!(presented.get(&5), Some(&(true, 10, true)));

    let mut output = SessionStepOutput::default();
    apply_net_event(
        &mut output,
        pickup_event(5, true),
        0,
        11,
        &mut presented,
        true,
    );
    assert_eq!(output.events.visibility, Vec::new());
    assert_eq!(presented.get(&5), Some(&(true, 11, false)));
    assert_eq!(output.events.pickup_events.len(), 1);
    assert_eq!(output.events.pickup_sounds.len(), 1);
}

#[test]
fn pickup_event_before_first_snapshot_tracks_initial_visibility() {
    let mut presented = BTreeMap::new();
    let mut output = SessionStepOutput::default();
    apply_net_event(
        &mut output,
        pickup_event(5, false),
        0,
        11,
        &mut presented,
        false,
    );
    assert_eq!(output.events.visibility, Vec::new());
    assert_eq!(presented.get(&5), Some(&(false, 11, false)));

    apply_net_event(
        &mut output,
        pickup_event(5, true),
        0,
        12,
        &mut presented,
        false,
    );
    assert_eq!(output.events.visibility, Vec::new());
    assert_eq!(presented.get(&5), Some(&(true, 12, false)));
    assert_eq!(output.events.pickup_events.len(), 2);
    assert_eq!(output.events.pickup_sounds.len(), 2);
    let mut initial_visibility = Vec::new();
    append_presented_visibility(&mut initial_visibility, &presented);
    assert_eq!(initial_visibility, vec![(5, true)]);
}

#[test]
fn early_pickup_visibility_survives_older_snapshot_then_is_corrected() {
    let mut presented = BTreeMap::from([(5, (true, 10, true))]);
    let mut output = SessionStepOutput::default();
    apply_net_event(
        &mut output,
        pickup_event(5, false),
        0,
        12,
        &mut presented,
        true,
    );
    reconcile_presented_visibility(
        &mut output.events.visibility,
        &mut presented,
        &BTreeMap::from([(5, true)]),
        11,
        true,
    );
    assert_eq!(presented.get(&5), Some(&(false, 12, false)));
    assert_eq!(output.events.visibility, vec![(5, false)]);

    reconcile_presented_visibility(
        &mut output.events.visibility,
        &mut presented,
        &BTreeMap::from([(5, true)]),
        13,
        true,
    );
    assert_eq!(presented.get(&5), Some(&(true, 13, true)));
    assert_eq!(output.events.visibility, vec![(5, false), (5, true)]);
}

#[test]
fn same_tick_pickups_cannot_overwrite_snapshot_before_them() {
    let mut presented = BTreeMap::from([(5, (false, 10, true))]);
    let mut output = SessionStepOutput::default();

    apply_net_event(
        &mut output,
        pickup_event(5, true),
        0,
        10,
        &mut presented,
        true,
    );
    apply_net_event(
        &mut output,
        pickup_event(5, false),
        0,
        10,
        &mut presented,
        true,
    );

    assert_eq!(presented.get(&5), Some(&(false, 10, true)));
    assert_eq!(output.events.visibility, Vec::new());
}

#[test]
fn ordered_same_tick_pickups_continue_then_snapshot_after_them_is_authoritative() {
    let mut presented = BTreeMap::new();
    let mut output = SessionStepOutput::default();

    apply_net_event(
        &mut output,
        pickup_event(5, true),
        0,
        10,
        &mut presented,
        true,
    );
    apply_net_event(
        &mut output,
        pickup_event(5, false),
        0,
        10,
        &mut presented,
        true,
    );

    assert_eq!(presented.get(&5), Some(&(false, 10, false)));
    reconcile_presented_visibility(
        &mut output.events.visibility,
        &mut presented,
        &BTreeMap::from([(5, true)]),
        10,
        true,
    );

    assert_eq!(presented.get(&5), Some(&(true, 10, true)));
    assert_eq!(
        output.events.visibility,
        vec![(5, true), (5, false), (5, true)]
    );
}

#[test]
fn pickup_visibility_uses_strict_wrapping_tick_order() {
    let mut presented = BTreeMap::from([(5, (true, u32::MAX - 1, true))]);
    let mut output = SessionStepOutput::default();
    apply_net_event(
        &mut output,
        pickup_event(5, false),
        0,
        u32::MAX,
        &mut presented,
        true,
    );
    apply_net_event(
        &mut output,
        pickup_event(5, true),
        0,
        0,
        &mut presented,
        true,
    );
    apply_net_event(
        &mut output,
        pickup_event(5, false),
        0,
        u32::MAX,
        &mut presented,
        true,
    );

    assert_eq!(presented.get(&5), Some(&(true, 0, false)));
    assert_eq!(output.events.visibility, vec![(5, false), (5, true)]);
    assert_eq!(output.events.pickup_events.len(), 3);
    assert_eq!(output.events.pickup_sounds.len(), 3);
}

#[test]
fn projected_loadout_preserves_order_of_primary_weapons() {
    let schema = [qf_protocol::GametypeOptionDef {
        id: "primary".into(),
        label: "Primary".into(),
        command: "primary".into(),
        kind: qf_protocol::OptionKind::MultiSelect { count: 2 },
        choices: Vec::new(),
    }];
    for pair in [
        ["rl", "lg"],
        ["lg", "rl"],
        ["rl", "eb"],
        ["eb", "rl"],
        ["lg", "eb"],
        ["eb", "lg"],
    ] {
        let values = BTreeMap::from([("primary".into(), format!("{} {}", pair[0], pair[1]))]);
        assert_eq!(project_loadout(&schema, &values).primary, pair);
    }
}

#[test]
fn broadcast_teleport_trigger_does_not_claim_a_local_camera_rewrite() {
    let mut output = SessionStepOutput::default();
    let mut presented_visibility = BTreeMap::new();
    apply_net_event(
        &mut output,
        NetGameEvent::Trigger(qf_sim::entities::TriggerEvent::Teleport {
            entity: 7,
            actor: Some(0),
            origin: Vec3::new(1.0, 2.0, 3.0),
            destination: qf_sim::entities::Destination {
                origin: Vec3::new(10.0, 20.0, 30.0),
                angles: Vec3::ZERO,
            },
            velocity: Vec3::ZERO,
        }),
        0,
        0,
        &mut presented_visibility,
        true,
    );
    assert!(!output.view_rewritten);
    assert_eq!(output.events.triggers.len(), 1);
}

#[test]
fn sans_io_handshake_uses_explicit_time_and_validates_rate_and_slot() {
    let now = MonoTime::ZERO;
    let mut phase = ClientPhase::connect(config(), now).unwrap();
    let mut scratch = [0_u8; MAX_DATAGRAM];
    let hello_len = phase.poll_transmit(now, &mut scratch).unwrap().unwrap();
    assert!(matches!(
        qf_protocol::decode_handshake_datagram(&scratch[..hello_len], None)
            .unwrap()
            .1,
        HandshakeMsg::Hello {
            client_nonce: 91,
            ..
        }
    ));

    let challenge = handshake_datagram(&HandshakeMsg::Challenge {
        client_nonce: 91,
        server_challenge: 17,
    });
    let challenge_time = MonoTime(Duration::from_millis(10));
    phase.handle_datagram(challenge_time, &challenge).unwrap();
    let connect_len = phase
        .poll_transmit(challenge_time, &mut scratch)
        .unwrap()
        .unwrap();
    assert!(matches!(
        qf_protocol::decode_handshake_datagram(&scratch[..connect_len], None)
            .unwrap()
            .1,
        HandshakeMsg::Connect {
            server_challenge: 17,
            ..
        }
    ));

    let welcome = HandshakeMsg::Welcome {
        client_id: ClientId(NonZeroU32::new(4).unwrap()),
        slot: SlotId::new(2).unwrap(),
        session_token: SessionToken(NonZeroU32::new(8).unwrap()),
        sim_hz: 125,
        snapshot_hz: 20,
    };
    let welcome_time = MonoTime(Duration::from_millis(20));
    phase
        .handle_datagram(welcome_time, &handshake_datagram(&welcome))
        .unwrap();
    assert!(matches!(phase, ClientPhase::AwaitingServerData(_)));
    assert!(matches!(
        phase.status(),
        ConnectionUiStatus::Connecting { .. }
    ));

    let mut invalid = ClientPhase::connect(config(), now).unwrap();
    let _ = invalid.poll_transmit(now, &mut scratch).unwrap();
    invalid.handle_datagram(challenge_time, &challenge).unwrap();
    let _ = invalid.poll_transmit(challenge_time, &mut scratch).unwrap();
    let bad_rate = HandshakeMsg::Welcome {
        client_id: ClientId(NonZeroU32::new(4).unwrap()),
        slot: SlotId::new(2).unwrap(),
        session_token: SessionToken(NonZeroU32::new(8).unwrap()),
        sim_hz: 60,
        snapshot_hz: 20,
    };
    invalid
        .handle_datagram(welcome_time, &handshake_datagram(&bad_rate))
        .unwrap();
    assert!(
        matches!(invalid.status(), ConnectionUiStatus::Error(message) if message.contains("unsupported network rates"))
    );
}

#[test]
fn runtime_udp_pump_sends_handshake_without_blocking() {
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    server
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut runtime = NetworkSession::new(
        client,
        ClientPhase::connect(
            ConnectConfig {
                addr: server.local_addr().unwrap(),
                ..config()
            },
            MonoTime::ZERO,
        )
        .unwrap(),
        ClientResources::new(AssetManager::new(), None),
        None,
    )
    .unwrap();
    runtime.pump(MonoTime::ZERO).unwrap();
    let mut bytes = [0_u8; MAX_DATAGRAM];
    let length = server.recv(&mut bytes).unwrap();
    assert!(matches!(
        qf_protocol::decode_handshake_datagram(&bytes[..length], None)
            .unwrap()
            .1,
        HandshakeMsg::Hello {
            client_nonce: 91,
            ..
        }
    ));
    runtime.shutdown();
    runtime.shutdown();
}

#[test]
fn oversized_input_is_ignored_but_time_regression_is_a_caller_error() {
    let mut phase = ClientPhase::connect(config(), MonoTime::ZERO).unwrap();
    phase
        .handle_datagram(
            MonoTime(Duration::from_millis(5)),
            &vec![0; MAX_DATAGRAM + 1],
        )
        .unwrap();
    assert!(matches!(
        phase.handle_datagram(MonoTime::ZERO, &[]),
        Err(ConnectionError::ClockRegression)
    ));
    assert!(matches!(phase.status(), ConnectionUiStatus::Error(_)));
}

fn completed_handshake(no_downloads: bool) -> (ClientPhase, SessionToken, MonoTime) {
    let mut config = config();
    config.no_downloads = no_downloads;
    let mut phase = ClientPhase::connect(config, MonoTime::ZERO).unwrap();
    let mut scratch = [0_u8; MAX_DATAGRAM];
    let _ = phase.poll_transmit(MonoTime::ZERO, &mut scratch).unwrap();
    let challenge_time = MonoTime(Duration::from_millis(1));
    let challenge = handshake_datagram(&HandshakeMsg::Challenge {
        client_nonce: 91,
        server_challenge: 17,
    });
    phase.handle_datagram(challenge_time, &challenge).unwrap();
    let _ = phase.poll_transmit(challenge_time, &mut scratch).unwrap();
    let token = SessionToken(NonZeroU32::new(8).unwrap());
    let welcome = HandshakeMsg::Welcome {
        client_id: ClientId(NonZeroU32::new(4).unwrap()),
        slot: SlotId::new(2).unwrap(),
        session_token: token,
        sim_hz: 125,
        snapshot_hz: 20,
    };
    let established_time = MonoTime(Duration::from_millis(2));
    phase
        .handle_datagram(established_time, &handshake_datagram(&welcome))
        .unwrap();
    (phase, token, established_time)
}

fn server_data(manifest: Vec<qf_protocol::PakDescriptor>, url: Option<String>) -> S2CReliable {
    S2CReliable::ServerData {
        spawn_count: SpawnCount(NonZeroU32::new(1).unwrap()),
        gametype: GametypeWire::Freeplay,
        flags: qf_protocol::ServerFlags {
            pure: false,
            cheats: false,
            instagib: false,
        },
        map_name: "fixture".into(),
        map_entry: "maps/fixture.bsp".into(),
        map_sha256: [0; 32],
        content_manifest: manifest,
        content_http_url: url,
        server_info: vec![],
        max_clients: 8,
        local_slot: SlotId::new(2).unwrap(),
        options_schema: vec![],
    }
}

#[test]
fn server_data_accepts_custom_gametype_without_inventing_a_filter() {
    let mut message = server_data(Vec::new(), None);
    let S2CReliable::ServerData { gametype, .. } = &mut message else {
        unreachable!();
    };
    *gametype = GametypeWire::Custom("arena_script".into());

    let spec = server_content_spec(message, SlotId::new(2).unwrap()).unwrap();
    assert_eq!(spec.gametype, GametypeWire::Custom("arena_script".into()));
}
#[test]
fn server_data_loading_failure_never_queues_begin() {
    let (mut phase, token, start) = completed_handshake(true);
    let mut server = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, start);
    server.queue_reliable(&server_data(vec![], None)).unwrap();
    let mut bytes = [0_u8; MAX_DATAGRAM];
    let length = server
        .poll_transmit(start, 0, None, &mut bytes)
        .unwrap()
        .unwrap();
    let received = MonoTime(Duration::from_millis(3));
    phase.handle_datagram(received, &bytes[..length]).unwrap();
    let mut resources = ClientResources::new(AssetManager::new(), None);
    phase.advance(received, &mut resources).unwrap();
    assert!(matches!(phase, ClientPhase::Loading(_)));
    let failure_time = MonoTime(Duration::from_millis(4));
    assert!(matches!(
        phase.advance(failure_time, &mut resources),
        Err(ConnectionError::Content(ContentError::MapLoad(_)))
    ));
    assert!(
        matches!(phase.status(), ConnectionUiStatus::Error(message) if message.contains("map loading failed"))
    );
    assert_eq!(phase.poll_transmit(failure_time, &mut bytes).unwrap(), None);
}

#[test]
fn download_requests_are_bound_and_keepalive_runs_past_ten_seconds() {
    let (mut phase, token, start) = completed_handshake(false);
    let descriptor = qf_protocol::PakDescriptor {
        pak_name: "qf-test.pk3".into(),
        size_bytes: 1,
        sha256: [7; 32],
        required: true,
    };
    let mut server = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, start);
    server
        .queue_reliable(&server_data(
            vec![descriptor],
            Some("http://127.0.0.1:8080".into()),
        ))
        .unwrap();
    let mut bytes = [0_u8; MAX_DATAGRAM];
    let length = server
        .poll_transmit(start, 0, None, &mut bytes)
        .unwrap()
        .unwrap();
    let mut resources = ClientResources::new(AssetManager::new(), None);
    let receive_at = MonoTime(Duration::from_millis(3));
    phase.handle_datagram(receive_at, &bytes[..length]).unwrap();
    phase.advance(receive_at, &mut resources).unwrap();
    assert!(matches!(phase, ClientPhase::DownloadingContent(_)));
    phase.advance(receive_at, &mut resources).unwrap();
    let request = resources.take_download_request().unwrap();
    assert_eq!(request.request_id, 1);
    assert_eq!(request.pak.pak_name, "qf-test.pk3");
    assert!(
        resources
            .report_download_progress(
                2,
                DownloadProgress {
                    bytes_done: 0,
                    bytes_total: 1
                }
            )
            .is_err()
    );

    for second in 1..=15 {
        let now = MonoTime(Duration::from_secs(second));
        if let Some(length) = server.poll_transmit(now, 0, None, &mut bytes).unwrap() {
            phase.handle_datagram(now, &bytes[..length]).unwrap();
        }
        if let Some(length) = phase.poll_transmit(now, &mut bytes).unwrap() {
            server.handle_datagram(now, &bytes[..length]).unwrap();
        }
        phase.advance(now, &mut resources).unwrap();
    }
    assert!(matches!(
        phase.status(),
        ConnectionUiStatus::Downloading { .. }
    ));
    resources
        .complete_download(request.request_id, Err(DownloadError::HttpStatus(404)))
        .unwrap();
    let finish = MonoTime(Duration::from_secs(16));
    assert!(matches!(
        phase.advance(finish, &mut resources),
        Err(ConnectionError::Download(DownloadError::HttpStatus(404)))
    ));
}

#[test]
fn established_disconnect_is_token_bound_and_terminal() {
    let (mut phase, token, _) = completed_handshake(true);
    let message = HandshakeMsg::Disconnected {
        client_id: ClientId(NonZeroU32::new(4).unwrap()),
        reason: qf_protocol::DisconnectReason::ServerShutdown,
        message: "maintenance".into(),
    };
    let header = PacketHeader {
        kind: PacketKind::Handshake,
        payload_len: 0,
        sequence: 0,
        ack: 0,
        ack_bits: 0,
        session_token: token.get(),
        tick: 0,
    };
    let mut bytes = [0_u8; MAX_DATAGRAM];
    let length = qf_protocol::encode_handshake_datagram(header, &message, &mut bytes).unwrap();
    let now = MonoTime(Duration::from_millis(3));
    phase.handle_datagram(now, &bytes[..length]).unwrap();
    let mut resources = ClientResources::new(AssetManager::new(), None);
    assert!(
        matches!(phase.advance(now, &mut resources), Err(ConnectionError::Disconnected(message)) if message.contains("maintenance"))
    );
    assert!(
        matches!(phase.status(), ConnectionUiStatus::Error(message) if message.contains("maintenance"))
    );
}
