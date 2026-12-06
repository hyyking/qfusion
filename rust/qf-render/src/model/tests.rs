use super::*;
use crate::model::helpers::{prop_instance_uniform, prop_matrix, root_pitch_roll_matrix};

#[test]
fn static_props_do_not_move() {
    let p = Prop::for_classname("team_ctf_alphaflag", [1.0, 2.0, 3.0], 90.0).unwrap();
    assert!(!p.animated);
    assert_eq!(prop_matrix(&p, 0.0), prop_matrix(&p, 5.0));
    let item = Prop::for_classname("item_armor_ra", [0.0; 3], 0.0).unwrap();
    assert!(item.animated);
    assert_ne!(prop_matrix(&item, 0.0), prop_matrix(&item, 1.0));
}

#[test]
fn player_iqm_props_remain_fixed_and_authoritative_visibility_is_preserved() {
    let player = DynamicProp::player(
        4,
        qf_content::assets::paths::models::DEFAULT_PLAYER_MODEL.to_owned(),
        Some(qf_content::assets::paths::models::DEFAULT_PLAYER_SKIN.to_owned()),
        Vec3::new(100.0, 200.0, 24.0),
        135.0,
        true,
        GridLight::default(),
    );
    let prop = player.as_prop();
    assert_eq!(
        prop.skin.as_deref(),
        Some(qf_content::assets::paths::models::DEFAULT_PLAYER_SKIN)
    );
    assert!(prop.visible);
    assert_eq!(prop_matrix(&prop, 0.0), prop_matrix(&prop, 12.0));
    let mut hidden = player.clone();
    hidden.visible = false;
    assert!(!hidden.as_prop().visible);
}

#[test]
fn dynamic_player_props_sort_by_stable_id() {
    let mut props = vec![
        DynamicProp::player(
            9,
            "models/player.iqm".into(),
            None,
            Vec3::ZERO,
            0.0,
            true,
            GridLight::default(),
        ),
        DynamicProp::player(
            2,
            "models/player.iqm".into(),
            None,
            Vec3::ZERO,
            0.0,
            true,
            GridLight::default(),
        ),
    ];
    sort_dynamic_props(&mut props);
    assert_eq!(
        props.iter().map(|p| p.stable_id).collect::<Vec<_>>(),
        vec![2, 9]
    );
}

#[test]
fn animation_skeletal_root_pitch_uses_entity_angle_convention() {
    let forward = root_pitch_roll_matrix([90.0, 0.0]).transform_point(Vec3::X);
    assert!(forward.z < -0.999);
    assert!(forward.x.abs() < 1e-5);
}

#[test]
fn animation_instances_share_model_but_keep_independent_buffers() {
    let directory = std::env::var_os("QF_BASEWSW")
        .or_else(|| std::env::var_os("WARSOW_BASEWSW"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Program Files (x86)\Warsow 2.1\basewsw"));
    let archive = directory.join("data0_21pure.pk3");
    if !archive.is_file() {
        eprintln!("skipped: {} not found", archive.display());
        return;
    }
    let context = match crate::context::GpuContext::new_headless() {
        Ok(context) => context,
        Err(error) => {
            eprintln!("skipped: no wgpu adapter available: {error}");
            return;
        }
    };
    let mut assets = qf_content::assets::AssetManager::new();
    assets.mount_pk3(&archive).unwrap();
    let mut renderer = ModelRenderer::new(
        &context.device,
        &context.queue,
        wgpu::TextureFormat::Rgba8Unorm,
        &assets,
        Vec::new(),
    );
    let player = |slot, frame| {
        let mut prop = DynamicProp::player(
            slot,
            qf_content::assets::paths::models::DEFAULT_PLAYER_MODEL.to_owned(),
            Some(qf_content::assets::paths::models::DEFAULT_PLAYER_SKIN.to_owned()),
            Vec3::ZERO,
            0.0,
            true,
            GridLight::default(),
        );
        let sample = IqmFrameSample {
            old_frame: frame,
            frame,
            fraction: 1.0,
        };
        prop.skeletal_pose = Some(SkeletalPose {
            lower: sample,
            upper: sample,
            upper_root: None,
            rotations: Vec::new(),
            root_pitch_roll: [0.0; 2],
        });
        prop
    };
    let players = [player(1, 0), player(2, 20)];
    renderer.set_dynamic_props(&context.device, &context.queue, &assets, &players);
    assert_eq!(renderer.skeletal_rigs.len(), 1);
    assert_eq!(renderer.skeletal_buffers.len(), 2);
    assert_eq!(
        renderer.skeletal_buffers[&1].model,
        renderer.skeletal_buffers[&2].model
    );
    assert!(!renderer.skeletal_buffers[&1].vertices.is_empty());
    assert_ne!(
        renderer.skeletal_buffers[&1].vertices[0],
        renderer.skeletal_buffers[&2].vertices[0]
    );
    let first_buffer = renderer.skeletal_buffers[&1].vertices[0].clone();
    renderer.set_dynamic_props(&context.device, &context.queue, &assets, &players[..1]);
    assert!(renderer.skeletal_buffers.contains_key(&1));
    assert_eq!(renderer.skeletal_buffers[&1].vertices[0], first_buffer);
    assert!(!renderer.skeletal_buffers.contains_key(&2));
    context
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
}

#[test]
fn dynamic_prop_matrix_and_attachment_placement() {
    let dynamic = DynamicProp {
        stable_id: 7,
        model: "models/dynamic.md3".into(),
        skin: None,
        attach_to_tag: Some(("models/parent.md3".into(), "tag_item")),
        origin: Vec3::new(10.0, 20.0, 30.0),
        yaw_degrees: 90.0,
        animated: false,
        skeletal_pose: None,
        visible: true,
        light: GridLight::default(),
    };
    let prop = dynamic.as_prop();
    let local = Mat4::from_translation(Vec3::new(2.0, 3.0, 4.0));
    let placed = PlacedProp {
        model: None,
        prop,
        local,
        skeletal_id: None,
    };
    assert_eq!(placed.prop.attach_to_tag, dynamic.attach_to_tag);
    assert_eq!(placed.prop.origin, dynamic.origin);
    assert_eq!(
        prop_instance_uniform(&placed, 5.0).model,
        prop_matrix(&placed.prop, 0.0) * local
    );
}

#[test]
fn entity_visibility_changes_update_all_matching_props() {
    let prop = |entity| PlacedProp {
        model: None,
        prop: Prop {
            model: "models/test.md3".into(),
            skin: None,
            attach_to_tag: None,
            entity,
            origin: Vec3::ZERO,
            yaw_degrees: 0.0,
            animated: false,
            visible: true,
            light: GridLight::default(),
        },
        local: Mat4::IDENTITY,
        skeletal_id: None,
    };
    let props = [prop(2), prop(7), prop(2)];
    let mut visible = vec![true; props.len()];
    update_entity_visibility(&props, &mut visible, &[(2, false), (7, false)]);
    assert_eq!(visible, vec![false, false, false]);
    update_entity_visibility(&props, &mut visible, &[(2, true)]);
    assert_eq!(visible, vec![true, false, true]);
}

#[test]
fn props_apply_minlight_and_expand_multipart_entities() {
    let requirements = [qf_sim::entities::EntityAssetRequirements {
        lump_index: 0,
        origin: Some(Vec3::new(10.0, 20.0, 30.0)),
        angles: Vec3::new(0.0, 45.0, 0.0),
        models: models_for_classname("item_quad"),
        visible: false,
    }];
    let dark_grid = LightGrid::parse(&[0u8; 8], [0.0; 3], [64.0; 3], None);
    let props = props_from_asset_requirements(&requirements, &dark_grid);
    assert_eq!(props.len(), 2);
    assert_eq!(props[0].entity, 0);
    assert_eq!(props[1].entity, 0);
    assert!(props.iter().all(|prop| !prop.visible));
    assert!(props[0].light.ambient.x >= MIN_ITEM_AMBIENT);
}
