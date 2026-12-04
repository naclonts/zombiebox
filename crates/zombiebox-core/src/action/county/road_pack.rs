//! Run ownership for the roaming county infected.

use super::CountyStage;
use crate::action::ai::{AwarenessState, Monster};
use crate::action::groups::{GroupId, GroupMovement, GroupRoster, PatrolCursor};
use crate::action::{DT, MonsterId, MonsterKind, Tile3D, Vec2, mix64, monster_spec};
use crate::world::encounters::{COUNTY_ROAD_ENCOUNTER_COUNT, extend_road_pack_route, road_pack_route};
use crate::{Position, World};

// Generated chunk IDs use bits 0..62. Keep named road packs in the reserved
// runtime range (bit 63) with distinct high-nibble tags; this also prevents
// signed chunk coordinates from being mistaken for a roaming pack.
const PACK_ID_PREFIX: u64 = (1 << 63) | (1 << 60); // 1001
const EXTRA_PACK_ID_PREFIX: u64 = (1 << 63) | (2 << 60); // 1010
const PACK_ID_MASK: u64 = 15 << 60;
const ARRIVAL_RADIUS: f32 = 0.55;
const ROAMING_PERCENT: usize = 60;

#[cfg(test)]
pub(super) fn is_road_pack(id: MonsterId) -> bool {
    id.0 & PACK_ID_MASK == PACK_ID_PREFIX
}

pub(super) fn is_any_road_pack(id: MonsterId) -> bool {
    matches!(id.0 & PACK_ID_MASK, PACK_ID_PREFIX | EXTRA_PACK_ID_PREFIX)
}

pub(super) struct RoadPack {
    pub(super) route: Vec<Tile3D>,
    movement: GroupMovement,
    members: GroupRoster<Member>,
}

struct Member {
    id: MonsterId,
    patrol: PatrolCursor,
    interrupted: bool,
    location: MemberLocation,
}

enum MemberLocation {
    Waiting(Vec2),
    Active,
    Sleeping(Monster),
}

impl CountyStage {
    pub(in crate::action) fn road_pack_routes(&self) -> impl Iterator<Item = &[Tile3D]> {
        self.road_packs.iter().map(|pack| pack.route.as_slice())
    }

    /// Install a sparse, deterministic set of independent road encounters.
    /// Route selection is repeated with prior route tiles reserved, so each
    /// successful pack gets a distinct connected circuit when the county has
    /// enough junctions. A small county may legitimately produce fewer packs.
    pub(in crate::action) fn install_road_packs(
        &mut self,
        world: &World,
        start: Position,
        reserved: &[Position],
        active: &mut Vec<Monster>,
    ) {
        let mut blocked = reserved.to_vec();
        let mut routes = Vec::new();
        for _ in 0..COUNTY_ROAD_ENCOUNTER_COUNT {
            let Some(route) = road_pack_route(world, start, &blocked) else {
                break;
            };
            blocked.extend_from_slice(&route);
            routes.push(route);
        }
        let movement = GroupMovement::seeded_mix(world.seed(), routes.len(), ROAMING_PERCENT);
        for (ordinal, movement) in movement.into_iter().enumerate() {
            let mut route = routes[ordinal].clone();
            let first_leg_len = route.len() / 2 + 1;
            if movement == GroupMovement::Roam {
                let others = routes
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != ordinal)
                    .flat_map(|(_, route)| route.iter().copied());
                extend_road_pack_route(world, &mut route, reserved.iter().copied().chain(others));
                routes[ordinal] = route.clone();
            }
            self.install_road_pack_number(world, route, first_leg_len, movement, ordinal as u8);
        }
        self.sync_road_packs(start, active);
    }

    fn install_road_pack_number(
        &mut self,
        world: &World,
        route: Vec<Position>,
        first_leg_len: usize,
        movement: GroupMovement,
        ordinal: u8,
    ) {
        // Named encounter and slot identities stay independent of chunk slots.
        let group_key = mix64(
            world.seed() ^ 0x726f_6164_7061_636b ^ u64::from(ordinal).wrapping_mul(0x9e37_79b9),
        ) & ((1 << 60) - 4);
        let prefix = if ordinal == 0 {
            PACK_ID_PREFIX
        } else {
            EXTRA_PACK_ID_PREFIX
        };
        let route: Vec<_> = route.into_iter().map(|p| Tile3D::from_pos(p, 0)).collect();
        let first_leg_distance: f32 = route[..first_leg_len]
            .windows(2)
            .map(|pair| pair[0].center().distance(pair[1].center()))
            .sum();
        let pack_size = seeded_pack_size(world.seed(), u64::from(ordinal));
        let members = GroupRoster::new(GroupId::RoadPack(ordinal), pack_size, |member| {
            let mut patrol = PatrolCursor::at(1);
            let mut pos = route[0].center();
            patrol.advance(
                &route,
                &mut pos,
                first_leg_distance * f32::from(member.slot) / pack_size as f32,
            );
            Member {
                id: MonsterId(prefix | (group_key & ((1 << 60) - 32)) | u64::from(member.slot)),
                patrol,
                interrupted: false,
                location: MemberLocation::Waiting(pos),
            }
        });
        let pack = RoadPack {
            route,
            movement,
            members,
        };
        self.total_monsters_spawned += pack_size;
        self.road_packs.push(pack);
    }

    /// The coarse movement clock only runs on gameplay ticks. Streaming and
    /// atlas visits reconcile ownership without advancing the pack.
    pub(in crate::action) fn step_distant_road_packs(&mut self) {
        for pack in &mut self.road_packs {
            if pack.movement == GroupMovement::Roam {
                for (_, member) in pack.members.iter_mut() {
                    member.step_distant(&pack.route);
                }
            }
        }
    }

    pub(super) fn sync_road_packs(&mut self, focus: Position, active: &mut Vec<Monster>) {
        let mut packs = std::mem::take(&mut self.road_packs);
        for pack in &mut packs {
            pack.members.retain_mut(|_, member| {
                member.sync(self, &pack.route, pack.movement, focus, active)
            });
        }
        self.road_packs = packs;
    }

    pub(in crate::action) fn record_road_pack_losses(&mut self, active: &[Monster]) {
        for pack in &mut self.road_packs {
            pack.members.retain_mut(|_, member| {
                !matches!(member.location, MemberLocation::Active)
                    || !active.iter().any(|m| m.id == member.id && !m.is_alive())
            });
        }
    }
}

/// Three independent 0..=9 draws produce a symmetric, center-weighted roster
/// without clamping a random tail at either endpoint.
fn seeded_pack_size(seed: u64, ordinal: u64) -> usize {
    let h = mix64(seed ^ 0x7061_636b_7369_7a65 ^ ordinal.wrapping_mul(0x9e37_79b9));
    let sum = (h % 10) + ((h >> 11) % 10) + ((h >> 22) % 10);
    5 + (sum * 25 / 27) as usize
}

impl Member {
    fn step_distant(&mut self, route: &[Tile3D]) {
        let distance = monster_spec(MonsterKind::Shambler).wander_speed * DT;
        match &mut self.location {
            MemberLocation::Waiting(pos) => self.patrol.advance(route, pos, distance),
            MemberLocation::Sleeping(monster)
                if !self.interrupted
                    && monster.floor == 0
                    && self.patrol.near_segment(route, monster.pos, 0.75) =>
            {
                let before = monster.pos;
                self.patrol.advance(route, &mut monster.pos, distance);
                let moved = monster.pos - before;
                if moved.length_squared() > 0.0 {
                    monster.facing = moved.normalized();
                }
            }
            _ => {}
        }
    }

    fn sync(
        &mut self,
        stage: &CountyStage,
        route: &[Tile3D],
        movement: GroupMovement,
        focus: Position,
        active: &mut Vec<Monster>,
    ) -> bool {
        let roaming = movement == GroupMovement::Roam;
        let goal_in_window = !roaming || stage.contains_world_tile(self.patrol.goal(route).pos());
        let (pos, floor) = match &self.location {
            MemberLocation::Active => {
                let Some(index) = active.iter().position(|m| m.id == self.id) else {
                    return false;
                };
                let monster = &mut active[index];
                // The action tick records a pending casualty and its drop
                // before compacting the active actors.
                if !monster.is_alive() {
                    return true;
                }
                let at = Tile3D::from_vec2(monster.pos, monster.floor);
                if roaming && !matches!(monster.state, AwarenessState::Wander { .. }) {
                    self.interrupted = true;
                }
                if stage.contains_world_tile(at.pos()) && (goal_in_window || self.interrupted) {
                    if roaming {
                        self.set_route_goal(monster, route);
                    }
                } else {
                    monster.invalidate_path();
                    self.location = MemberLocation::Sleeping(active.remove(index));
                }
                return true;
            }
            MemberLocation::Waiting(pos) => (*pos, 0),
            MemberLocation::Sleeping(monster) => (monster.pos, monster.floor),
        };

        let tile = Tile3D::from_vec2(pos, floor);
        if !stage.contains_world_tile(tile.pos()) || (!goal_in_window && !self.interrupted) {
            return true;
        }
        let radius = monster_spec(MonsterKind::Shambler).radius;
        let player = Tile3D::from_pos(focus, tile.floor).center();
        let clear = |p: Vec2| {
            p.distance(player) > 0.6
                && stage.contains_world_tile(Tile3D::from_vec2(p, tile.floor).pos())
                && stage.circle_walkable_world_pos(p, tile.floor, radius)
                && active.iter().all(|m| {
                    !m.is_alive()
                        || m.floor != tile.floor
                        || m.pos.distance(p) > m.radius() + radius
                })
        };
        let Some(spawn_pos) = std::iter::once(pos)
            .chain(
                [(1, 0), (0, 1), (-1, 0), (0, -1)]
                    .map(|(dx, dy)| Tile3D::new(tile.x + dx, tile.y + dy, tile.floor).center()),
            )
            .find(|&p| clear(p))
        else {
            return true;
        };
        let mut monster = match std::mem::replace(&mut self.location, MemberLocation::Active) {
            MemberLocation::Sleeping(monster) => monster,
            MemberLocation::Waiting(_) => {
                let mut monster = Monster::new_in_world(
                    self.id,
                    MonsterKind::Shambler,
                    (mix64(self.id.0) % 4) as u8,
                    tile,
                    stage,
                );
                if roaming {
                    monster.state = AwarenessState::Wander {
                        goal: None,
                        pause_ticks: 0,
                    };
                }
                monster
            }
            _ => unreachable!("only dormant road pack members can activate"),
        };
        if monster.pos != spawn_pos {
            monster.pos = spawn_pos;
            monster.invalidate_path();
        }
        monster.ensure_body_synced(stage);
        if roaming {
            self.set_route_goal(&mut monster, route);
        }
        active.push(monster);
        true
    }

    fn set_route_goal(&mut self, monster: &mut Monster, route: &[Tile3D]) {
        let AwarenessState::Wander { goal, pause_ticks } = monster.state else {
            self.interrupted = true;
            return;
        };
        if pause_ticks > 0 {
            return;
        }
        if self.interrupted {
            self.patrol.rejoin(route, monster.pos);
            self.interrupted = false;
        }
        if monster.floor == 0
            && monster.pos.distance(self.patrol.goal(route).center()) <= ARRIVAL_RADIUS
        {
            self.patrol.reach_goal(route);
        }
        let next = Some(self.patrol.goal(route));
        if goal != next {
            monster.state = AwarenessState::Wander {
                goal: next,
                pause_ticks: 0,
            };
            monster.invalidate_path();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Ground;
    use crate::action::ai::damage_monster;
    use crate::action::{ActionGame, ActionInput, Stage};

    fn pack(game: &ActionGame) -> &RoadPack {
        let Stage::County(county) = &game.stage else {
            panic!("expected county");
        };
        county.road_packs.first().expect("planned road pack")
    }

    fn live_members(game: &ActionGame) -> Vec<(MonsterId, Vec2, u8)> {
        let mut members: Vec<_> = game
            .monsters
            .iter()
            .filter(|m| is_road_pack(m.id) && m.is_alive())
            .map(|m| (m.id, m.pos, m.hp))
            .collect();
        members.sort_by_key(|member| member.0);
        members
    }

    fn distant_dest(game: &ActionGame) -> Tile3D {
        let start = pack(game).route[0].pos();
        let target = game
            .world()
            .landmarks()
            .iter()
            .map(|landmark| landmark.entrance)
            .max_by_key(|p| p.x.abs_diff(start.x).max(p.y.abs_diff(start.y)))
            .expect("distant atlas destination");
        Tile3D::from_pos(target, 0)
    }

    #[test]
    fn road_pack_walks_without_stimulus_and_revisits_keep_survivors() {
        // Seed 0's pack route sits near the western edge, so it can leave the
        // expanded active window. Seed 42's route lies inside the window that
        // is always materialized and cannot exercise hibernation.
        let mut game = ActionGame::county(0);
        let start = game.player_tile();
        let route = pack(&game).route.clone();
        let initial = live_members(&game);
        assert_eq!(initial.len(), pack(&game).members.slots().len());
        game.monsters.retain(|m| is_road_pack(m.id));
        for _ in 0..240 {
            game.step(ActionInput::default());
        }
        let moved = live_members(&game);
        assert_eq!(moved.len(), initial.len());
        let mut moved_count = 0;
        for ((id, old_pos, _), (new_id, new_pos, _)) in initial.iter().zip(&moved) {
            assert_eq!(id, new_id);
            moved_count += usize::from(old_pos.distance(*new_pos) > 1.0);
        }
        assert!(moved_count > 0, "road pack made no progress");
        assert_eq!(game.player_tile(), start);

        let road = route[0];
        let dormant_position = (3..=8)
            .flat_map(|d| [(0, d), (d, 0), (0, -d), (-d, 0)])
            .map(|(dx, dy)| Tile3D::new(road.x + dx, road.y + dy, 0))
            .find(|tile| {
                game.world()
                    .tile_at(tile.pos())
                    .is_some_and(|cell| !cell.ground.is_road() && cell.walkable())
                    && game.stage.circle_walkable(tile.center(), 0, 0.25, false)
            })
            .expect("walkable roadside position");
        let wounded_id = moved[1].0;
        let killed_id = moved[0].0;
        for monster in &mut game.monsters {
            if monster.id == killed_id {
                damage_monster(monster, 2, Vec2::ZERO, 0, false, &mut game.events);
            }
            if monster.id == wounded_id {
                damage_monster(monster, 1, Vec2::ZERO, 0, false, &mut game.events);
                // A member can leave the road during an investigation.
                monster.pos = dormant_position.center();
                monster.ensure_body_synced(&game.stage);
            }
        }
        game.step(ActionInput::default());
        let survivors = live_members(&game);
        assert_eq!(survivors.len(), pack(&game).members.slots().len() - 1);
        assert_eq!(survivors.iter().find(|m| m.0 == wounded_id).unwrap().2, 1);
        let away = distant_dest(&game);
        assert!(game.teleport(away).is_some());
        assert!(live_members(&game).is_empty());
        for _ in 0..30 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.teleport(start), Some(start));
        let revisited = live_members(&game);
        assert_eq!(
            revisited.iter().map(|m| (m.0, m.2)).collect::<Vec<_>>(),
            survivors.iter().map(|m| (m.0, m.2)).collect::<Vec<_>>()
        );
        assert_eq!(game.teleport(start), Some(start));
        let revisited_again = live_members(&game);
        assert_eq!(
            revisited_again
                .iter()
                .map(|m| (m.0, m.2))
                .collect::<Vec<_>>(),
            revisited.iter().map(|m| (m.0, m.2)).collect::<Vec<_>>()
        );
        assert!(pack(&game).members.slots()[0].is_none());
    }

    #[test]
    fn county_installs_multiple_distinct_seeded_road_packs() {
        let first = ActionGame::county(0);
        let second = ActionGame::county(0);
        let Stage::County(a) = &first.stage else {
            panic!("expected county")
        };
        let Stage::County(b) = &second.stage else {
            panic!("expected county")
        };
        assert!(
            a.road_packs.len() >= 2,
            "seed 0 should expose multiple circuits"
        );
        let ids: Vec<_> = a
            .road_packs
            .iter()
            .flat_map(|pack| {
                pack.members
                    .slots()
                    .iter()
                    .flatten()
                    .map(|member| member.id)
            })
            .collect();
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "pack slots have stable unique IDs");
        let routes_a: Vec<_> = a.road_packs.iter().map(|pack| pack.route.clone()).collect();
        let routes_b: Vec<_> = b.road_packs.iter().map(|pack| pack.route.clone()).collect();
        assert_eq!(routes_a, routes_b, "pack routes are seed deterministic");
    }

    #[test]
    fn reference_seed_reaches_pack_budget_with_connected_separate_routes() {
        let game = ActionGame::county(42);
        let Stage::County(county) = &game.stage else {
            panic!("expected county")
        };
        assert_eq!(county.road_packs.len(), COUNTY_ROAD_ENCOUNTER_COUNT);
        for pack in &county.road_packs {
            let begin = pack.route[0];
            let end = pack
                .route
                .iter()
                .max_by_key(|&&tile| begin.manhattan_2d(tile))
                .unwrap();
            let last_start = pack.members.iter().last().and_then(|(_, member)| {
                game.monsters.iter().find(|monster| monster.id == member.id)
            });
            eprintln!(
                "{:?} horde of {}: {begin:?} to {end:?}, last starting member {:?}",
                pack.movement,
                pack.members.total_slots(),
                last_start.map(|monster| monster.pos)
            );
            assert!(pack.route.len() >= 8);
            assert!(pack.route.windows(2).all(|pair| {
                let dx = pair[0].x.abs_diff(pair[1].x);
                let dy = pair[0].y.abs_diff(pair[1].y);
                dx <= 2 && dy <= 2 && (dx != 0 || dy != 0)
            }));
        }
        for (a, b) in county.road_packs.iter().enumerate() {
            for c in county.road_packs.iter().skip(a + 1) {
                assert!(
                    b.route
                        .iter()
                        .all(|p| { c.route.iter().all(|q| p.manhattan_2d(*q) > 1) })
                );
            }
        }
    }

    #[test]
    fn seed_42_roaming_members_cross_the_county_while_holding_members_remain_near_home() {
        let mut game = ActionGame::county(42);
        let Stage::County(county) = &game.stage else {
            panic!("expected county");
        };
        let roster: Vec<_> = county
            .road_packs
            .iter()
            .flat_map(|pack| {
                pack.members
                    .iter()
                    .map(|(_, member)| (member.id, pack.movement))
            })
            .collect();
        assert!(
            roster
                .iter()
                .any(|&(_, movement)| movement == GroupMovement::Hold)
        );
        assert!(
            roster
                .iter()
                .any(|&(_, movement)| movement == GroupMovement::Roam)
        );
        game.monsters.retain(|monster| is_any_road_pack(monster.id));
        let start: Vec<_> = game.monsters.iter().map(|m| (m.id, m.pos)).collect();
        for _ in 0..1_200 {
            game.step(ActionInput::default());
        }
        let mut travelers = 0;
        let mut holders = 0;
        for ((id, movement), before) in roster.iter().filter_map(|slot| {
            start
                .iter()
                .find(|(id, _)| slot.0 == *id)
                .map(|(_, pos)| (slot, pos))
        }) {
            let Some(monster) = game.monsters.iter().find(|m| m.id == *id) else {
                continue;
            };
            let displacement = monster.pos.distance(*before);
            match movement {
                GroupMovement::Roam => travelers += usize::from(displacement > 8.0),
                GroupMovement::Hold => {
                    holders += 1;
                    assert!(displacement < 7.0, "holding member traveled {displacement}");
                }
            }
        }
        assert!(
            travelers >= 3,
            "roaming packs should travel together over several tiles"
        );
        assert!(
            holders >= 3,
            "the holding pack should remain near its posts"
        );
    }

    #[test]
    fn dormant_roamers_advance_on_game_ticks_and_wake_with_their_wounds() {
        fn sleeping_pose(game: &ActionGame, id: MonsterId) -> Vec2 {
            let Stage::County(county) = &game.stage else {
                panic!("expected county");
            };
            county
                .road_packs
                .iter()
                .find_map(|pack| {
                    pack.members.iter().find_map(|(_, member)| {
                        if member.id != id {
                            return None;
                        }
                        match &member.location {
                            MemberLocation::Sleeping(monster) => Some(monster.pos),
                            _ => panic!("expected a dormant group member"),
                        }
                    })
                })
                .expect("member should still be in its group")
        }

        let mut game = ActionGame::county(42);
        let start = game.player_tile();
        let Stage::County(county) = &game.stage else {
            panic!("expected county");
        };
        let first_member = |movement| {
            county
                .road_packs
                .iter()
                .find(|pack| pack.movement == movement)
                .and_then(|pack| pack.members.iter().next())
                .unwrap()
                .1
                .id
        };
        let roamer = first_member(GroupMovement::Roam);
        let holder = first_member(GroupMovement::Hold);
        game.monsters
            .iter_mut()
            .find(|m| m.id == roamer)
            .unwrap()
            .hp = 1;

        let destination = game
            .teleport(Tile3D::new(700, 700, 0))
            .expect("distant atlas target");
        let old_roamer = sleeping_pose(&game, roamer);
        let old_holder = sleeping_pose(&game, holder);
        assert_eq!(game.teleport(destination), Some(destination));
        assert_eq!(sleeping_pose(&game, roamer), old_roamer);
        game.monsters.retain(|monster| is_any_road_pack(monster.id));
        for _ in 0..240 {
            game.step(ActionInput::default());
        }
        let traveled = sleeping_pose(&game, roamer);
        assert!(traveled.distance(old_roamer) > 2.0);
        assert_eq!(sleeping_pose(&game, holder), old_holder);

        assert_eq!(game.teleport(start), Some(start));
        let mut restored = game.monsters.iter().filter(|monster| monster.id == roamer);
        let monster = restored.next().expect("roamer should rematerialize");
        assert!(restored.next().is_none());
        assert_eq!(monster.hp, 1);
        assert_eq!(monster.pos, traveled);
    }

    #[test]
    fn roaming_members_can_pass_at_the_turnaround() {
        let mut game = ActionGame::county(42);
        game.teleport(Tile3D::new(89, 257, 0))
            .expect("western road view");
        let Stage::County(county) = &mut game.stage else {
            unreachable!();
        };
        let pack = county
            .road_packs
            .iter_mut()
            .find(|p| p.movement == GroupMovement::Roam)
            .unwrap();
        let end = pack
            .route
            .iter()
            .position(|tile| tile.x <= 75)
            .expect("west end of the roaming route");
        let mut kept = Vec::new();
        for ((_, member), offset) in pack.members.iter_mut().zip([2, 6]) {
            let start = end - offset;
            member.patrol = PatrolCursor::at(start + 1);
            member.interrupted = false;
            member.location = MemberLocation::Active;
            kept.push(Monster::new(
                member.id,
                MonsterKind::Shambler,
                0,
                pack.route[start],
            ));
        }
        game.monsters = kept;
        for _ in 0..1_440 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.monsters.len(), 2);
        assert!(
            game.monsters.iter().all(|m| m.pos.x > 80.0),
            "infected trying to turn cannot pass each other: {:?}",
            game.monsters.iter().map(|m| m.pos).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn atlas_visit_order_and_failed_probe_do_not_change_pack_baseline() {
        let mut game = ActionGame::county(42);
        let mut replay = ActionGame::county(42);
        let start = game.player_tile();
        let away = distant_dest(&game);
        let before = live_members(&game);
        assert!(replay.teleport(away).is_some());
        assert_eq!(replay.teleport(start), Some(start));
        assert_eq!(live_members(&replay), before);
        assert_eq!(pack(&replay).route, pack(&game).route);

        let world = game.world().clone();
        let impassable = (0..crate::WORLD_SIZE)
            .flat_map(|y| (0..crate::WORLD_SIZE).map(move |x| Position::new(x, y)))
            .find(|&p| {
                (-8..=8).all(|dy| {
                    (-8..=8).all(|dx| {
                        world
                            .tile_at(Position::new(p.x + dx, p.y + dy))
                            .is_some_and(|tile| matches!(tile.ground, Ground::River | Ground::Lake))
                    })
                })
            })
            .expect("impassable atlas destination");
        assert_eq!(game.teleport(Tile3D::from_pos(impassable, 0)), None);
        assert_eq!(game.player_tile(), start);
        assert_eq!(live_members(&game), before);
    }
}
