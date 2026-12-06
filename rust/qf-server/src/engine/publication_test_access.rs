use super::*;

pub(crate) struct PublicationFields<'a> {
    pub(crate) locals: &'a Vec<(SlotId, LocalPlayerSnap)>,
    pub(crate) roster: &'a Vec<PlayerRosterEntry>,
    pub(crate) roster_disclosures: &'a Vec<(SlotId, Vec<RosterDisclosure>)>,
    pub(crate) projectile_views: &'a Arc<Vec<(SlotId, Vec<Projectile>)>>,
}

pub(crate) struct PublicationFieldsMut<'a> {
    pub(crate) replication: &'a mut ReplicationDelta,
    pub(crate) locals: &'a mut Vec<(SlotId, LocalPlayerSnap)>,
    pub(crate) roster: &'a mut Vec<PlayerRosterEntry>,
    pub(crate) roster_disclosures: &'a mut Vec<(SlotId, Vec<RosterDisclosure>)>,
    pub(crate) hud: &'a mut Vec<(SlotId, GametypeHudWire)>,
    pub(crate) projectile_views: &'a mut Arc<Vec<(SlotId, Vec<Projectile>)>>,
}

impl Publication {
    pub(crate) fn test_fields(&self) -> PublicationFields<'_> {
        PublicationFields {
            locals: &self.locals,
            roster: &self.roster,
            roster_disclosures: &self.roster_disclosures,
            projectile_views: &self.projectile_views,
        }
    }

    pub(crate) fn test_fields_mut(&mut self) -> PublicationFieldsMut<'_> {
        PublicationFieldsMut {
            replication: &mut self.replication,
            locals: &mut self.locals,
            roster: &mut self.roster,
            roster_disclosures: &mut self.roster_disclosures,
            hud: &mut self.hud,
            projectile_views: &mut self.projectile_views,
        }
    }
}
