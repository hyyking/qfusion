use qf_math::Vec3;
use qf_protocol::{InventoryWire, PlayerRosterEntry, PlayerRosterPose, SlotId};
use qf_sim::combat::{Team, WeaponId, WeaponState};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RosterDisclosure(u8);

impl RosterDisclosure {
    const POSE: u8 = 1;
    const INVENTORY: u8 = 2;
    const CARRIER: u8 = 4;

    pub(crate) fn new(pose: bool, inventory: bool, carrier: bool) -> Self {
        Self(
            (u8::from(pose) * Self::POSE)
                | (u8::from(inventory) * Self::INVENTORY)
                | (u8::from(carrier) * Self::CARRIER),
        )
    }

    fn pose(self) -> bool {
        self.0 & Self::POSE != 0
    }

    fn inventory(self) -> bool {
        self.0 & Self::INVENTORY != 0
    }

    fn carrier(self) -> bool {
        self.0 & Self::CARRIER != 0
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RosterView<'a> {
    rows: &'a [PlayerRosterEntry],
    disclosure: &'a [RosterDisclosure],
}

impl<'a> RosterView<'a> {
    pub(crate) fn new(rows: &'a [PlayerRosterEntry], disclosure: &'a [RosterDisclosure]) -> Self {
        Self { rows, disclosure }
    }

    pub(crate) fn empty() -> Self {
        Self::new(&[], &[])
    }

    pub(crate) fn iter(self) -> impl Iterator<Item = RosterRow<'a>> {
        self.rows
            .iter()
            .zip(self.disclosure.iter().copied())
            .map(|(row, disclosure)| RosterRow { row, disclosure })
    }

    pub(crate) fn find(self, slot: SlotId) -> Option<RosterRow<'a>> {
        let index = self
            .rows
            .binary_search_by_key(&slot.as_u8(), |entry| entry.slot.as_u8())
            .ok()?;
        Some(RosterRow {
            row: &self.rows[index],
            disclosure: *self.disclosure.get(index)?,
        })
    }

    #[cfg(test)]
    pub(crate) fn is_empty(self) -> bool {
        self.rows.is_empty() || self.disclosure.is_empty()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct RosterRow<'a> {
    row: &'a PlayerRosterEntry,
    disclosure: RosterDisclosure,
}

impl<'a> RosterRow<'a> {
    pub(crate) fn slot(self) -> SlotId {
        self.row.slot
    }

    pub(crate) fn same_name(self, other: Self) -> bool {
        self.row.name == other.row.name
    }

    fn pose(self) -> Option<&'a PlayerRosterPose> {
        self.disclosure
            .pose()
            .then_some(self.row.pose.as_ref())
            .flatten()
    }

    pub(crate) fn inventory(self) -> Option<&'a InventoryWire> {
        self.pose().map(|pose| {
            if self.disclosure.inventory() {
                &pose.inventory
            } else {
                &InventoryWire::Absent
            }
        })
    }

    pub(crate) fn same_as(self, other: Self) -> bool {
        // Raw changes to hidden fields must not produce an authorized delta.
        (self.disclosure == other.disclosure && self.row == other.row)
            || self.comparison() == other.comparison()
    }

    pub(crate) fn to_owned(self) -> PlayerRosterEntry {
        let mut row = self.row.clone();
        row.is_carrier &= self.disclosure.carrier();
        if !self.disclosure.pose() {
            row.pose = None;
        } else if !self.disclosure.inventory()
            && let Some(pose) = &mut row.pose
        {
            pose.inventory = InventoryWire::Absent;
        }
        row
    }

    fn comparison(self) -> RowComparison<'a> {
        let PlayerRosterEntry {
            slot,
            name,
            is_bot,
            team,
            alive,
            ready,
            is_carrier,
            teleport_seq,
            pose: _,
        } = self.row;
        RowComparison {
            slot,
            name,
            is_bot,
            team,
            alive,
            ready,
            is_carrier: *is_carrier && self.disclosure.carrier(),
            teleport_seq,
            pose: self.pose().map(|pose| {
                let PlayerRosterPose {
                    origin,
                    velocity,
                    yaw,
                    pitch,
                    held_weapon,
                    weapon_phase,
                    crouch,
                    firing_laser,
                    health,
                    armor,
                    inventory: _,
                } = pose;
                PoseComparison {
                    origin,
                    velocity,
                    yaw,
                    pitch,
                    held_weapon,
                    weapon_phase,
                    crouch,
                    firing_laser,
                    health,
                    armor,
                    inventory: self
                        .inventory()
                        .expect("visible pose has an inventory value"),
                }
            }),
        }
    }
}

#[derive(PartialEq)]
struct RowComparison<'a> {
    slot: &'a SlotId,
    name: &'a Option<String>,
    is_bot: &'a bool,
    team: &'a Team,
    alive: &'a bool,
    ready: &'a bool,
    is_carrier: bool,
    teleport_seq: &'a u8,
    pose: Option<PoseComparison<'a>>,
}

#[derive(PartialEq)]
struct PoseComparison<'a> {
    origin: &'a Vec3,
    velocity: &'a Vec3,
    yaw: &'a f32,
    pitch: &'a f32,
    held_weapon: &'a Option<WeaponId>,
    weapon_phase: &'a Option<WeaponState>,
    crouch: &'a bool,
    firing_laser: &'a bool,
    health: &'a i16,
    armor: &'a i16,
    inventory: &'a InventoryWire,
}
