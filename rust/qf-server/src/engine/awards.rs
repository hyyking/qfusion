use std::collections::BTreeMap;

use qf_protocol::WeaponComboAward;
use qf_sim::combat::WeaponId;

#[derive(Clone, Copy)]
struct LastHit {
    victim: u8,
    time_ms: i64,
}

#[derive(Default)]
pub(crate) struct WeaponComboTracker {
    target_weapons: BTreeMap<(u8, u8), WeaponId>,
    last_hits: BTreeMap<u8, LastHit>,
}

impl WeaponComboTracker {
    pub(crate) fn record_hit(
        &mut self,
        attacker: u8,
        victim: u8,
        weapon: WeaponId,
        time_ms: i64,
        killed: bool,
    ) -> Option<WeaponComboAward> {
        let previous_weapon = self.target_weapons.get(&(attacker, victim)).copied();
        let previous_hit = self.last_hits.get(&attacker).copied();
        let award = if killed {
            classify_combo(previous_weapon, weapon, previous_hit, victim, time_ms)
        } else {
            None
        };

        self.last_hits.insert(attacker, LastHit { victim, time_ms });
        if killed {
            self.clear_target(victim);
        } else {
            self.target_weapons.insert((attacker, victim), weapon);
        }
        award
    }

    pub(crate) fn clear_target(&mut self, victim: u8) {
        self.target_weapons
            .retain(|(_, target), _| *target != victim);
    }

    pub(crate) fn reset_landed_target(&mut self, victim: u8) {
        self.target_weapons
            .retain(|(_, target), weapon| *target != victim || *weapon == WeaponId::Lasergun);
    }

    pub(crate) fn reset_lasergun_for(&mut self, attacker: u8) {
        self.target_weapons
            .retain(|(source, _), weapon| *source != attacker || *weapon != WeaponId::Lasergun);
    }

    pub(crate) fn forget_player(&mut self, slot: u8) {
        self.target_weapons
            .retain(|(attacker, victim), _| *attacker != slot && *victim != slot);
        self.last_hits
            .retain(|attacker, hit| *attacker != slot && hit.victim != slot);
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.target_weapons.is_empty() && self.last_hits.is_empty()
    }

    pub(crate) fn target_weapons(&self) -> impl Iterator<Item = (u8, u8, WeaponId)> + '_ {
        self.target_weapons
            .iter()
            .map(|(&(attacker, victim), weapon)| (attacker, victim, *weapon))
    }

    pub(crate) fn last_hits(&self) -> impl Iterator<Item = (u8, u8, i64)> + '_ {
        self.last_hits
            .iter()
            .map(|(&attacker, hit)| (attacker, hit.victim, hit.time_ms))
    }
}

fn classify_combo(
    previous_weapon: Option<WeaponId>,
    weapon: WeaponId,
    previous_hit: Option<LastHit>,
    victim: u8,
    time_ms: i64,
) -> Option<WeaponComboAward> {
    match (previous_weapon?, weapon) {
        (WeaponId::RocketLauncher, WeaponId::Electrobolt) => {
            Some(WeaponComboAward::RocketToElectrobolt)
        }
        (WeaponId::RocketLauncher, WeaponId::Lasergun) => Some(WeaponComboAward::RocketToLasergun),
        (WeaponId::RocketLauncher, WeaponId::Riotgun) => Some(WeaponComboAward::RocketToRiotgun),
        (WeaponId::RocketLauncher, WeaponId::GrenadeLauncher) => {
            Some(WeaponComboAward::RocketToGrenadeLauncher)
        }
        (WeaponId::GrenadeLauncher, WeaponId::Electrobolt) => {
            Some(WeaponComboAward::GrenadeToElectrobolt)
        }
        (WeaponId::GrenadeLauncher, WeaponId::Lasergun) => {
            Some(WeaponComboAward::GrenadeToLasergun)
        }
        (WeaponId::GrenadeLauncher, WeaponId::Riotgun) => Some(WeaponComboAward::GrenadeToRiotgun),
        (WeaponId::GrenadeLauncher, WeaponId::RocketLauncher) => {
            Some(WeaponComboAward::GrenadeToRocket)
        }
        (WeaponId::Lasergun, WeaponId::Electrobolt)
            if same_target_within(previous_hit, victim, time_ms, 200) =>
        {
            Some(WeaponComboAward::LasergunToElectrobolt)
        }
        (WeaponId::Gunblade, WeaponId::Gunblade)
            if same_target_within(previous_hit, victim, time_ms, 400) =>
        {
            Some(WeaponComboAward::GunbladeCombo)
        }
        _ => None,
    }
}

fn same_target_within(
    previous_hit: Option<LastHit>,
    victim: u8,
    time_ms: i64,
    window_ms: i64,
) -> bool {
    previous_hit
        .is_some_and(|hit| hit.victim == victim && time_ms < hit.time_ms.saturating_add(window_ms))
}

#[cfg(test)]
mod tests;
