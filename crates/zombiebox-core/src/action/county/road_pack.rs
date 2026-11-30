//! Run ownership for the roaming county infected.

use super::CountyStage;
use crate::action::ai::{AwarenessState, Monster};
use crate::action::{MonsterId, MonsterKind, Tile3D, Vec2, mix64, monster_spec};
use crate::world::encounters::road_pack_route;
use crate::{Position, World};

// Generated chunk IDs use bits 0..62. Keep named road packs in the reserved
// runtime range (bit 63) with distinct high-nibble tags; this also prevents
// signed chunk coordinates from being mistaken for a roaming pack.
const PACK_ID_PREFIX: u64 = (1 << 63) | (1 << 60); // 1001
const EXTRA_PACK_ID_PREFIX: u64 = (1 << 63) | (2 << 60); // 1010
const PACK_ID_MASK: u64 = 15 << 60;
const ARRIVAL_RADIUS: f32 = 0.55;
const COUNTY_PACK_COUNT: usize = 3;

#[cfg(test)]
pub(super) fn is_road_pack(id: MonsterId) -> bool {
    id.0 & PACK_ID_MASK == PACK_ID_PREFIX
}

pub(super) fn is_any_road_pack(id: MonsterId) -> bool {
    matches!(id.0 & PACK_ID_MASK, PACK_ID_PREFIX | EXTRA_PACK_ID_PREFIX)
}

#[derive(Clone)]
pub(super) struct RoadPack {
    pub(super) route: Vec<Tile3D>,
    members: Vec<Member>,
}

#[derive(Clone)]
struct Member {
    id: MonsterId,
    waypoint: usize,
    interrupted: bool,
    location: MemberLocation,
}

#[derive(Clone)]
enum MemberLocation {
    Waiting,
    Active,
    Sleeping(Monster),
    Killed,
}

impl CountyStage {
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
        for ordinal in 0..COUNTY_PACK_COUNT {
            let before = self.road_packs.len();
            self.install_road_pack_number(world, start, &blocked, active, ordinal as u64);
            if self.road_packs.len() == before {
                break;
            }
            if let Some(pack) = self.road_packs.last() {
                blocked.extend(pack.route.iter().map(|tile| tile.pos()));
            }
        }
        self.road_pack = self.road_packs.first().cloned();
    }

    fn install_road_pack_number(
        &mut self,
        world: &World,
        start: Position,
        reserved: &[Position],
        active: &mut Vec<Monster>,
        ordinal: u64,
    ) {
        let Some(route) = road_pack_route(world, start, reserved) else {
            return;
        };
        // Named encounter and slot identities stay independent of chunk slots.
        let group_key =
            mix64(world.seed() ^ 0x726f_6164_7061_636b ^ ordinal.wrapping_mul(0x9e37_79b9))
                & ((1 << 60) - 4);
        let prefix = if ordinal == 0 {
            PACK_ID_PREFIX
        } else {
            EXTRA_PACK_ID_PREFIX
        };
        let route: Vec<_> = route.into_iter().map(|p| Tile3D::from_pos(p, 0)).collect();
        let pack_size = seeded_pack_size(world.seed(), ordinal);
        let pack = RoadPack {
            route: route.clone(),
            members: (0..pack_size)
                .map(|slot| Member {
                    id: MonsterId(prefix | (group_key & ((1 << 60) - 32)) | slot as u64),
                    waypoint: slot * route.len() / pack_size,
                    interrupted: false,
                    location: MemberLocation::Waiting,
                })
                .collect(),
        };
        self.total_monsters_spawned += pack_size;
        self.road_packs.push(pack);
        self.sync_road_packs(start, active);
    }

    pub(super) fn sync_road_pack(&mut self, focus: Position, active: &mut Vec<Monster>) {
        self.sync_road_packs(focus, active);
    }

    pub(super) fn sync_road_packs(&mut self, focus: Position, active: &mut Vec<Monster>) {
        let mut packs = std::mem::take(&mut self.road_packs);
        for pack in &mut packs {
            for member in &mut pack.members {
                member.sync(self, &pack.route, focus, active);
            }
        }
        self.road_pack = packs.first().cloned();
        self.road_packs = packs;
    }

    pub(in crate::action) fn record_road_pack_losses(&mut self, active: &[Monster]) {
        for pack in &mut self.road_packs {
            for member in &mut pack.members {
                if matches!(member.location, MemberLocation::Active)
                    && active.iter().any(|m| m.id == member.id && !m.is_alive())
                {
                    member.location = MemberLocation::Killed;
                }
            }
        }
        self.road_pack = self.road_packs.first().cloned();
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
    fn sync(
        &mut self,
        stage: &CountyStage,
        route: &[Tile3D],
        focus: Position,
        active: &mut Vec<Monster>,
    ) {
        let tile = match &self.location {
            MemberLocation::Killed => return,
            MemberLocation::Active => {
                let Some(index) = active.iter().position(|m| m.id == self.id) else {
                    self.location = MemberLocation::Killed;
                    return;
                };
                let monster = &mut active[index];
                let at = Tile3D::from_vec2(monster.pos, monster.floor);
                if stage.contains_world_tile(at.pos()) {
                    self.set_route_goal(monster, route);
                } else {
                    self.location = MemberLocation::Sleeping(active.remove(index));
                }
                return;
            }
            MemberLocation::Waiting => route[self.waypoint],
            MemberLocation::Sleeping(monster) => Tile3D::from_vec2(monster.pos, monster.floor),
        };

        if !stage.contains_world_tile(tile.pos()) {
            return;
        }
        let pos = match &self.location {
            MemberLocation::Sleeping(monster) => monster.pos,
            _ => tile.center(),
        };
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
            return;
        };
        let mut monster = match std::mem::replace(&mut self.location, MemberLocation::Active) {
            MemberLocation::Sleeping(monster) => monster,
            MemberLocation::Waiting => {
                let mut monster = Monster::new_in_world(
                    self.id,
                    MonsterKind::Shambler,
                    (mix64(self.id.0) % 4) as u8,
                    tile,
                    stage,
                );
                monster.state = AwarenessState::Wander {
                    goal: None,
                    pause_ticks: 0,
                };
                monster
            }
            _ => unreachable!("only dormant road pack members can activate"),
        };
        if monster.pos != spawn_pos {
            monster.pos = spawn_pos;
            monster.ensure_body_synced(stage);
            monster.invalidate_path();
        }
        self.set_route_goal(&mut monster, route);
        active.push(monster);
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
            let offset = (0..route.len())
                .min_by(|&a, &b| {
                    let distance = |offset: usize| {
                        let tile = route[(self.waypoint + offset) % route.len()];
                        (tile.center() - monster.pos).length_squared()
                    };
                    distance(a).total_cmp(&distance(b))
                })
                .unwrap_or(0);
            self.waypoint = (self.waypoint + offset) % route.len();
            self.interrupted = false;
        }
        if monster.floor == 0
            && monster.pos.distance(route[self.waypoint].center()) <= ARRIVAL_RADIUS
        {
            self.waypoint = (self.waypoint + 1) % route.len();
        }
        let next = Some(route[self.waypoint]);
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
        county.road_pack.as_ref().expect("planned road pack")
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
        eprintln!("road pack start {start:?}, road pack waypoints {route:?}");
        let initial = live_members(&game);
        assert_eq!(initial.len(), pack(&game).members.len());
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
        assert_eq!(survivors.len(), pack(&game).members.len() - 1);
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
        assert!(matches!(
            pack(&game).members[0].location,
            MemberLocation::Killed
        ));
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
            .flat_map(|pack| pack.members.iter().map(|member| member.id))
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
        assert_eq!(county.road_packs.len(), COUNTY_PACK_COUNT);
        for pack in &county.road_packs {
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
