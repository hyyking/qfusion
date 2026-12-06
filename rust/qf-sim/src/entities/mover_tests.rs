use qf_math::Vec3;

use super::{MapEntities, MoverPose, components, movers};
use crate::test_support::{boxes::Boxes as Models, entity::ent};

#[test]
fn pose_maps_model_points_into_world_space() {
    let pose = MoverPose {
        entity: 1,
        model: 1,
        origin: Vec3::new(10.0, 0.0, 0.0),
        angles: Vec3::new(0.0, 90.0, 0.0),
    };
    let world = pose.local_to_world(Vec3::X);
    assert!((world[0] - 10.0).abs() < 1e-5 && (world[1] - 1.0).abs() < 1e-5);
}

#[test]
fn pose_refreshes_reuse_the_ordered_buffer_and_respect_changes() {
    #[derive(bevy_ecs::prelude::Component)]
    struct SeparateArchetype;

    let entities = [
        ent(&[("classname", "worldspawn")]),
        ent(&[
            ("classname", "func_wall"),
            ("model", "*1"),
            ("origin", "10 0 0"),
        ]),
        ent(&[
            ("classname", "func_wall"),
            ("model", "*2"),
            ("origin", "20 0 0"),
        ]),
        ent(&[
            ("classname", "func_wall"),
            ("model", "*3"),
            ("origin", "30 0 0"),
        ]),
    ];
    let models = Models(vec![(Vec3::ZERO, Vec3::splat(1.0)); 4]);
    let mut map = MapEntities::spawn(&entities, &models);
    let [first, second, third] = [1, 2, 3].map(|lump| {
        map.world.resource::<components::Registry>().by_lump[lump].expect("mover entity")
    });
    map.world.entity_mut(first).insert(SeparateArchetype);
    map.world
        .resource_mut::<movers::MoverIndex>()
        .mover_lumps
        .reverse();
    map.world.get_mut::<movers::Mover>(second).unwrap().active = false;
    {
        let mut mover = map.world.get_mut::<movers::Mover>(third).unwrap();
        mover.origin = Vec3::new(33.0, 4.0, 5.0);
        mover.angles = Vec3::new(10.0, 20.0, 30.0);
    }

    let buffer = map.mover_poses().as_ptr();
    map.world.resource_mut::<movers::MoverPoseCache>().refreshed = false;
    movers::refresh_mover_poses(&mut map.world);
    let first_pose = MoverPose {
        entity: 1,
        model: 1,
        origin: Vec3::new(10.0, 0.0, 0.0),
        angles: Vec3::ZERO,
    };
    let third_pose = MoverPose {
        entity: 3,
        model: 3,
        origin: Vec3::new(33.0, 4.0, 5.0),
        angles: Vec3::new(10.0, 20.0, 30.0),
    };
    assert_eq!(map.mover_poses(), &[first_pose, third_pose]);
    assert_eq!(map.mover_poses().as_ptr(), buffer);
    assert!(map.world.resource::<movers::MoverPoseCache>().refreshed);

    map.think(8);
    assert_eq!(map.mover_poses(), &[first_pose, third_pose]);
    assert_eq!(map.mover_poses().as_ptr(), buffer);
    map.world.resource_mut::<movers::MoverPoseCache>().refreshed = false;
    map.think(16);
    assert!(!map.world.resource::<movers::MoverPoseCache>().refreshed);

    map.world.get_mut::<movers::Mover>(second).unwrap().active = true;
    map.world.get_mut::<movers::Mover>(third).unwrap().active = false;
    map.think(24);
    assert_eq!(
        map.mover_poses(),
        &[
            first_pose,
            MoverPose {
                entity: 2,
                model: 2,
                origin: Vec3::new(20.0, 0.0, 0.0),
                angles: Vec3::ZERO,
            }
        ]
    );
    assert_eq!(map.mover_poses().as_ptr(), buffer);
    assert!(map.world.resource::<movers::MoverPoseCache>().refreshed);
}
