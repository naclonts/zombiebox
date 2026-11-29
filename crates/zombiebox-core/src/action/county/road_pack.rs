//! Run ownership for the roaming county infected.

use super::CountyStage;
use crate::action::ai::{AwarenessState, Monster};
use crate::action::{MonsterId, MonsterKind, Tile3D, Vec2, mix64, monster_spec};
use crate::world::encounters::{ROAD_PACK_SIZE, road_pack_route};
use crate::{Position, World};

// Bounded county chunk slots start with 0b010 and runtime additions use bit 63.
const PACK_ID_PREFIX: u64 = 1 << 61;
const PACK_ID_MASK: u64 = 7 << 61;
const ARRIVAL_RADIUS: f32 = 0.55;

pub(super) fn is_road_pack(id: MonsterId) -> bool {
    id.0 & PACK_ID_MASK == PACK_ID_PREFIX
}

pub(super) struct RoadPack {
    route: Vec<Tile3D>,
    members: [Member; ROAD_PACK_SIZE],
}

struct Member {
    id: MonsterId,
    waypoint: usize,
    interrupted: bool,
    location: MemberLocation,
}

enum MemberLocation {
    Waiting,
    Active,
    Sleeping(Monster),
    Killed,
}

impl CountyStage {
    pub(in crate::action) fn install_road_pack(
        &mut self,
        world: &World,
        start: Position,
        reserved: &[Position],
        active: &mut Vec<Monster>,
    ) {
        let Some(route) = road_pack_route(world, start, reserved) else {
            return;
        };
        // Named encounter and slot identities stay independent of chunk slots.
        let group_key = mix64(world.seed() ^ 0x726f_6164_7061_636b) & ((1 << 61) - 4);
        self.road_pack = Some(RoadPack {
            route: route.into_iter().map(|p| Tile3D::from_pos(p, 0)).collect(),
            members: std::array::from_fn(|slot| Member {
                id: MonsterId(PACK_ID_PREFIX | group_key | slot as u64),
                waypoint: slot,
                interrupted: false,
                location: MemberLocation::Waiting,
            }),
        });
        self.total_monsters_spawned += ROAD_PACK_SIZE;
        self.sync_road_pack(start, active);
    }

    pub(super) fn sync_road_pack(&mut self, focus: Position, active: &mut Vec<Monster>) {
        let Some(mut pack) = self.road_pack.take() else {
            return;
        };
        for member in &mut pack.members {
            member.sync(self, &pack.route, focus, active);
        }
        self.road_pack = Some(pack);
    }

    pub(in crate::action) fn record_road_pack_losses(&mut self, active: &[Monster]) {
        if let Some(pack) = &mut self.road_pack {
            for member in &mut pack.members {
                if matches!(member.location, MemberLocation::Active)
                    && active.iter().any(|m| m.id == member.id && !m.is_alive())
                {
                    member.location = MemberLocation::Killed;
                }
            }
        }
    }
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
            .find(|p| p.x.abs_diff(start.x).max(p.y.abs_diff(start.y)) > 130)
            .expect("distant atlas destination");
        Tile3D::from_pos(target, 0)
    }

    #[test]
    fn seed_42_pack_walks_without_stimulus_and_revisits_keep_survivors() {
        let mut game = ActionGame::county(42);
        let start = game.player_tile();
        let route = pack(&game).route.clone();
        eprintln!("seed 42 start {start:?}, road pack waypoints {route:?}");
        let initial = live_members(&game);
        assert_eq!(initial.len(), ROAD_PACK_SIZE);
        game.monsters.retain(|m| is_road_pack(m.id));
        for _ in 0..240 {
            game.step(ActionInput::default());
        }
        let moved = live_members(&game);
        assert_eq!(moved.len(), initial.len());
        for ((id, old_pos, _), (new_id, new_pos, _)) in initial.iter().zip(&moved) {
            assert_eq!(id, new_id);
            assert!(
                old_pos.distance(*new_pos) > 1.0,
                "{id:?} stayed at {old_pos:?}"
            );
        }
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
        assert_eq!(survivors.len(), ROAD_PACK_SIZE - 1);
        assert_eq!(survivors.iter().find(|m| m.0 == wounded_id).unwrap().2, 1);
        let away = distant_dest(&game);
        assert!(game.teleport(away).is_some());
        assert!(live_members(&game).is_empty());
        for _ in 0..30 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.teleport(start), Some(start));
        assert_eq!(live_members(&game), survivors);
        assert_eq!(game.teleport(start), Some(start));
        assert_eq!(live_members(&game), survivors);
        assert!(matches!(
            pack(&game).members[0].location,
            MemberLocation::Killed
        ));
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
                            .is_some_and(|tile| !tile.ground.walkable())
                    })
                })
            })
            .expect("impassable atlas destination");
        assert_eq!(game.teleport(Tile3D::from_pos(impassable, 0)), None);
        assert_eq!(game.player_tile(), start);
        assert_eq!(live_members(&game), before);
    }
}
