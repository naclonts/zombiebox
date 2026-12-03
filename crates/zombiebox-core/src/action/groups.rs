//! Stable identities and run-owned member slots for procedural action groups.
//!
//! A group's task state and its members' local or distant simulation remain
//! typed to that population. Member slots survive changes in simulation detail
//! and remain vacant for the rest of the run after a casualty.

use super::types::pack_chunk_slot_id;

/// Side length of a county population planning region, measured in chunks.
pub const REGION_SIDE_CHUNKS: i32 = 8;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RegionKey {
    pub x: i32,
    pub y: i32,
}

impl RegionKey {
    pub const fn from_chunk(cx: i32, cy: i32) -> Self {
        Self {
            x: cx.div_euclid(REGION_SIDE_CHUNKS),
            y: cy.div_euclid(REGION_SIDE_CHUNKS),
        }
    }

    pub(crate) fn scavenger_seed(self, world_seed: u64) -> u64 {
        super::mix64(world_seed ^ ((self.x as u32 as u64) << 32 | self.y as u32 as u64))
    }
}

/// A seed-local identity whose domain distinguishes different group types.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum GroupId {
    RoadPack(u8),
    Scavengers(RegionKey),
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct GroupMemberId {
    pub group: GroupId,
    pub slot: u8,
}

impl GroupMemberId {
    /// Stable packed identifier for group-member views. Returns `None` for a
    /// region outside the supported 24-bit signed coordinate range.
    pub const fn view_id(self) -> Option<u64> {
        match self.group {
            GroupId::RoadPack(ordinal) => {
                Some((1 << 63) | ((ordinal as u64) << 8) | self.slot as u64)
            }
            GroupId::Scavengers(region) => {
                const LIMIT: i32 = 1 << 23;
                if region.x < -LIMIT || region.x >= LIMIT || region.y < -LIMIT || region.y >= LIMIT
                {
                    return None;
                }
                Some(pack_chunk_slot_id(region.x, region.y, self.slot as u16))
            }
        }
    }
}

/// An ordered roster with fixed member slots. A population can store a
/// detailed actor, a distant record, or a handle to its existing actor pool.
pub(crate) struct GroupRoster<M> {
    group: GroupId,
    members: Vec<Option<M>>,
}

impl<M> GroupRoster<M> {
    pub(crate) fn new(
        group: GroupId,
        member_count: usize,
        mut make_member: impl FnMut(GroupMemberId) -> M,
    ) -> Self {
        assert!(member_count <= usize::from(u8::MAX) + 1);
        let members = (0..member_count)
            .map(|slot| {
                Some(make_member(GroupMemberId {
                    group,
                    slot: slot as u8,
                }))
            })
            .collect();
        Self { group, members }
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (GroupMemberId, &M)> {
        self.members
            .iter()
            .enumerate()
            .filter_map(move |(slot, member)| {
                member.as_ref().map(|member| {
                    (
                        GroupMemberId {
                            group: self.group,
                            slot: slot as u8,
                        },
                        member,
                    )
                })
            })
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = (GroupMemberId, &mut M)> {
        let group = self.group;
        self.members
            .iter_mut()
            .enumerate()
            .filter_map(move |(slot, member)| {
                member.as_mut().map(|member| {
                    (
                        GroupMemberId {
                            group,
                            slot: slot as u8,
                        },
                        member,
                    )
                })
            })
    }

    pub(crate) fn get_mut(&mut self, id: GroupMemberId) -> Option<&mut M> {
        (id.group == self.group)
            .then(|| self.members.get_mut(id.slot as usize))
            .flatten()?
            .as_mut()
    }

    /// Updates live slots in stable order. Returning `false` retires that slot.
    pub(crate) fn retain_mut(&mut self, mut keep: impl FnMut(GroupMemberId, &mut M) -> bool) {
        for (slot, entry) in self.members.iter_mut().enumerate() {
            if let Some(member) = entry {
                let id = GroupMemberId {
                    group: self.group,
                    slot: slot as u8,
                };
                if !keep(id, member) {
                    *entry = None;
                }
            }
        }
    }

    pub(crate) fn total_slots(&self) -> usize {
        self.members.len()
    }

    #[cfg(test)]
    pub(crate) fn slots(&self) -> &[Option<M>] {
        &self.members
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_region_boundaries_pack_distinct_member_ids() {
        let west = RegionKey::from_chunk(-1, -9);
        let east = RegionKey::from_chunk(0, -8);
        assert_eq!(west, RegionKey { x: -1, y: -2 });
        assert_eq!(east, RegionKey { x: 0, y: -1 });

        let west_member = GroupMemberId {
            group: GroupId::Scavengers(west),
            slot: 0,
        };
        let ids = [
            west_member,
            GroupMemberId {
                slot: 1,
                ..west_member
            },
            GroupMemberId {
                group: GroupId::Scavengers(east),
                ..west_member
            },
            GroupMemberId {
                group: GroupId::RoadPack(0),
                ..west_member
            },
        ];
        for (index, id) in ids.iter().enumerate() {
            let packed = id.view_id().expect("supported group identity");
            assert!(
                ids[..index]
                    .iter()
                    .all(|prior| prior.view_id() != Some(packed))
            );
        }
        let outside = GroupMemberId {
            group: GroupId::Scavengers(RegionKey { x: i32::MAX, y: 0 }),
            ..west_member
        };
        assert_eq!(outside.view_id(), None);
    }

    #[test]
    fn retired_slots_do_not_shift_or_reappear() {
        let mut roster = GroupRoster::new(GroupId::RoadPack(2), 4, |id| id.slot);
        roster.retain_mut(|id, _| id.slot != 1);
        let mut visited = Vec::new();
        roster.retain_mut(|id, member| {
            visited.push((id.slot, *member));
            true
        });
        assert_eq!(visited, [(0, 0), (2, 2), (3, 3)]);
        assert_eq!(roster.slots(), &[Some(0), None, Some(2), Some(3)]);
    }
}
