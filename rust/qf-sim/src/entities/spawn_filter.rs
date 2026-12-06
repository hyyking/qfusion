//! Game-agnostic policy for map spawning and team-based combat.

/// Map-spawn policy whose team-based flag is retained for combat reactions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapSpawnFilter {
    /// Mode tag matched case-insensitively against entity `gametype` / `not_gametype` keys.
    pub mode_tag: String,
    /// Whether team-only entity filtering and friendly-hit rules apply.
    pub team_based: bool,
    /// Maximum players per team (`0` means unlimited).
    pub max_players_in_team: i32,
    /// Whether map item pickups are instantiated.
    pub spawn_pickups: bool,
}

impl MapSpawnFilter {
    /// Creates a filter with no per-team capacity limit.
    pub fn new(mode_tag: impl Into<String>, team_based: bool, spawn_pickups: bool) -> Self {
        Self {
            mode_tag: mode_tag.into(),
            team_based,
            max_players_in_team: 0,
            spawn_pickups,
        }
    }

    /// The generic non-team deathmatch policy, including map pickups.
    pub fn free_for_all() -> Self {
        Self::new("dm", false, true)
    }
}

#[cfg(test)]
mod tests;
