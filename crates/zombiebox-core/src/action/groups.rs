//! Stable identities and run-owned member slots for procedural action groups.
//!
//! A group's task state and its members' local or distant simulation remain
//! typed to that population. Member slots survive changes in simulation detail
//! and remain vacant for the rest of the run after a casualty.

use super::types::{Tile3D, Vec2, mix64, pack_chunk_slot_id};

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GroupMovement {
    Roam,
    Hold,
}

impl GroupMovement {
    /// Allocate a fraction of the groups to roaming, using the seed to round
    /// the fractional group and choose which groups move.
    pub(crate) fn seeded_mix(seed: u64, count: usize, roaming_percent: usize) -> Vec<Self> {
        let scaled_count = count * roaming_percent;
        let mut roaming = scaled_count / 100;
        if mix64(seed ^ 0x726f_616d_7765_6967) % 100 < (scaled_count % 100) as u64 {
            roaming += 1;
        }
        if count > 1 && (1..100).contains(&roaming_percent) {
            roaming = roaming.clamp(1, count - 1);
        }
        let mut order: Vec<_> = (0..count).collect();
        order.sort_by_key(|&index| mix64(seed ^ 0x726f_616d_6f72_6465 ^ index as u64));
        let mut movement = vec![Self::Hold; count];
        for index in order.into_iter().take(roaming) {
            movement[index] = Self::Roam;
        }
        movement
    }
}

/// Follows a cyclic route. The detailed actor can use its own locomotion
/// toward the goal, while a distant actor spends a simple distance budget.
pub(crate) struct PatrolCursor(usize);

impl PatrolCursor {
    pub(crate) fn at(waypoint: usize) -> Self {
        Self(waypoint)
    }

    pub(crate) fn goal(&self, route: &[Tile3D]) -> Tile3D {
        route[self.0]
    }

    pub(crate) fn reach_goal(&mut self, route: &[Tile3D]) {
        self.0 = (self.0 + 1) % route.len();
    }

    pub(crate) fn rejoin(&mut self, route: &[Tile3D], pos: Vec2) {
        if let Some(offset) = (0..route.len()).min_by(|&a, &b| {
            let distance = |offset: usize| {
                (route[(self.0 + offset) % route.len()].center() - pos).length_squared()
            };
            distance(a).total_cmp(&distance(b))
        }) {
            self.0 = (self.0 + offset) % route.len();
        }
    }

    pub(crate) fn near_segment(&self, route: &[Tile3D], pos: Vec2, radius: f32) -> bool {
        let start = route[(self.0 + route.len() - 1) % route.len()].center();
        let segment = self.goal(route).center() - start;
        let length_sq = segment.length_squared();
        if length_sq == 0.0 {
            return pos.distance(start) <= radius;
        }
        let t = ((pos - start).dot(segment) / length_sq).clamp(0.0, 1.0);
        pos.distance(start + segment * t) <= radius
    }

    pub(crate) fn advance(&mut self, route: &[Tile3D], pos: &mut Vec2, mut distance: f32) {
        // Bound the loop even if a caller supplies a cyclic route with repeated
        // points. Normal fixed ticks cover a small fraction of a segment.
        for _ in 0..route.len() {
            let goal = self.goal(route).center();
            let delta = goal - *pos;
            let length = delta.length();
            if length > distance {
                *pos += delta * (distance / length);
                break;
            }
            *pos = goal;
            distance -= length;
            self.reach_goal(route);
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

    pub(crate) fn get(&self, id: GroupMemberId) -> Option<&M> {
        (id.group == self.group)
            .then(|| self.members.get(id.slot as usize))
            .flatten()?
            .as_ref()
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

    #[test]
    fn seeded_movement_keeps_both_behaviors_and_matches_the_requested_share() {
        let mut roaming = 0;
        for seed in 0..1000 {
            let movement = GroupMovement::seeded_mix(seed, 3, 60);
            assert_eq!(movement, GroupMovement::seeded_mix(seed, 3, 60));
            let count = movement
                .iter()
                .filter(|movement| **movement == GroupMovement::Roam)
                .count();
            assert!((1..=2).contains(&count));
            roaming += count;
        }
        assert!(
            (1750..=1850).contains(&roaming),
            "roaming groups: {roaming}/3000"
        );
        assert_eq!(
            GroupMovement::seeded_mix(42, 5, 60)
                .iter()
                .filter(|movement| **movement == GroupMovement::Roam)
                .count(),
            3
        );
    }
}
