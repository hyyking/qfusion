//! Game-agnostic startup policy for map spawning and combat reactions.

/// Category used for the map's `notfree`, `notduel`, and `notteam` keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapCategory {
    FreeForAll,
    Duel,
    Team,
}

/// Startup policy. Absent overrides preserve the original team/cap combinations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapSpawnFilter {
    /// Mode tag matched case-insensitively against entity `gametype` / `not_gametype` keys.
    pub mode_tag: String,
    /// Whether the mode uses teams for roster and visibility decisions.
    pub team_based: bool,
    /// Maximum players per team (`0` means unlimited).
    pub max_players_in_team: i32,
    /// Whether map item pickups are instantiated.
    pub spawn_pickups: bool,
    /// Map category; `None` derives it from the legacy team flag and team cap.
    pub map_category: Option<MapCategory>,
    /// Whether a hit can stun a teammate; `None` uses the legacy team flag.
    pub teammate_stun: Option<bool>,
}

impl MapSpawnFilter {
    /// Creates a filter with no per-team capacity limit.
    pub fn new(mode_tag: impl Into<String>, team_based: bool, spawn_pickups: bool) -> Self {
        Self {
            mode_tag: mode_tag.into(),
            team_based,
            max_players_in_team: 0,
            spawn_pickups,
            map_category: None,
            teammate_stun: None,
        }
    }

    /// Resolves the map category independently of the team capacity.
    pub fn map_category(&self) -> MapCategory {
        self.map_category.unwrap_or_else(|| {
            if !self.team_based {
                MapCategory::FreeForAll
            } else if self.max_players_in_team == 1 {
                MapCategory::Duel
            } else {
                MapCategory::Team
            }
        })
    }

    /// Resolves whether hits on other players on the same playing team can stun.
    pub fn teammate_stun(&self) -> bool {
        self.teammate_stun.unwrap_or(!self.team_based)
    }

    /// The generic non-team deathmatch policy, including map pickups.
    pub fn free_for_all() -> Self {
        Self::new("dm", false, true)
    }
}

#[cfg(test)]
mod tests;
