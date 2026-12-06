//! State hashes must not depend on Bevy entity IDs or archetype layout.

use bevy_ecs::prelude::{Component, World};
use qf_content::bsp::entities::Entity;

use super::{MapEntities, MapSpawnFilter, spawn};
use crate::test_support::determinism::{Models, lump, run};

/// Same lump, but the ECS world already holds unrelated entities (and freed ids) so
/// entity ids and archetype layout differ.
fn churned(lump: &[Entity]) -> MapEntities {
    #[derive(Component)]
    struct Junk(#[allow(dead_code)] u32);
    #[derive(Component)]
    struct MoreJunk(#[allow(dead_code)] u8);

    let mut world = World::new();
    let ids: Vec<_> = (0..9)
        .map(|i| {
            if i % 2 == 0 {
                world.spawn(Junk(i)).id()
            } else {
                world.spawn((Junk(i), MoreJunk(1))).id()
            }
        })
        .collect();
    for id in ids.into_iter().step_by(2) {
        world.despawn(id);
    }
    let spawned = spawn::spawn_all_into(world, lump, &Models, &MapSpawnFilter::free_for_all());
    MapEntities {
        world: spawned.world,
        warnings: spawned.warnings,
        unsupported: spawned.unsupported,
        speaker_warnings: spawned.speaker_warnings,
    }
}

#[test]
fn hash_ignores_spawn_layout_and_ecs_entity_ids() {
    let lump = lump();
    let mut plain = MapEntities::spawn(&lump, &Models);
    let mut other = churned(&lump);
    assert_eq!(plain.state_hash(), other.state_hash());
    run(&mut plain, 120);
    run(&mut other, 120);
    assert_eq!(plain.state_hash(), other.state_hash());
}
