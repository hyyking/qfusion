use super::MapSpawnFilter;

#[test]
fn free_for_all_uses_generic_dm_policy_and_spawns_pickups() {
    assert_eq!(
        MapSpawnFilter::free_for_all(),
        MapSpawnFilter {
            mode_tag: "dm".into(),
            team_based: false,
            max_players_in_team: 0,
            spawn_pickups: true,
            map_category: None,
            teammate_stun: None,
        }
    );
}

#[test]
fn new_filter_defaults_team_capacity_to_unlimited() {
    assert_eq!(
        MapSpawnFilter::new("custom", true, false),
        MapSpawnFilter {
            mode_tag: "custom".into(),
            team_based: true,
            max_players_in_team: 0,
            spawn_pickups: false,
            map_category: None,
            teammate_stun: None,
        }
    );
}
