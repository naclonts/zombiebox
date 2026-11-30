//! Stable and bounded strategic event scheduling.
use crate::action::groups::{GroupMemberId, RegionKey};
use std::collections::BTreeSet;

pub(super) const TRANSITIONS_PER_TICK: usize = 32;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Deadline {
    pub tick: u64,
    pub district: RegionKey,
    pub member: GroupMemberId,
}

#[derive(Default)]
pub(super) struct Schedule {
    due: BTreeSet<Deadline>,
}

impl Schedule {
    pub fn insert(&mut self, deadline: Deadline) {
        self.due.insert(deadline);
    }
    pub fn cancel(&mut self, deadline: Deadline) {
        self.due.remove(&deadline);
    }
    /// Wake a sleeping group when a nearby hazard needs immediate attention.
    pub fn wake(&mut self, district: RegionKey, now: u64) {
        if let Some(event) = self
            .due
            .iter()
            .copied()
            .find(|event| event.district == district && event.tick > now)
        {
            self.due.remove(&event);
            self.due.insert(Deadline { tick: now, ..event });
        }
    }
    /// Take only the next logical event; the caller must reinsert future work.
    pub fn pop_due(&mut self, now: u64) -> Option<Deadline> {
        let event = *self.due.first()?;
        if event.tick > now {
            return None;
        }
        self.due.pop_first()
    }
    pub fn backlog(&self, now: u64) -> usize {
        self.due
            .iter()
            .take_while(|event| event.tick <= now)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::groups::GroupId;
    #[test]
    fn due_events_are_ordered_and_can_be_budgeted() {
        let district = RegionKey { x: -1, y: 0 };
        let mut queue = Schedule::default();
        for slot in (0..40).rev() {
            queue.insert(Deadline {
                tick: 5,
                district,
                member: GroupMemberId {
                    group: GroupId::Scavengers(district),
                    slot,
                },
            });
        }
        assert_eq!(queue.pop_due(4), None);
        for slot in 0..TRANSITIONS_PER_TICK {
            assert_eq!(queue.pop_due(5).unwrap().member.slot, slot as u8);
        }
        assert_eq!(queue.backlog(5), 8);
        let next = queue.pop_due(5).unwrap();
        queue.insert(next);
        queue.cancel(next);
        assert_eq!(queue.backlog(5), 7);
    }
}
