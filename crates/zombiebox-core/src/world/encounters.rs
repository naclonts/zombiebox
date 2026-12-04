//! Read-only encounter placement over the county's generated roads.

use std::collections::{HashMap, HashSet, VecDeque};

use super::town_planner::Road;
use super::{Feature, Position, World};
use crate::action::types::mix64;
use crate::spatial::{MoveParams, Vec2};

const ROAD_PACK_REVISION: u64 = 1;
const SAFE_DISTANCE: u32 = 20;
pub(crate) const COUNTY_ROAD_ENCOUNTER_COUNT: usize = 3;
const LEG_SAMPLES: usize = 12;
const WAYPOINT_STEP: usize = 2;
const ROAM_DISTANCE: u16 = 96;
const CARDINALS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

/// One compact out-and-back route through an existing road junction.
pub(crate) fn road_pack_route(
    world: &World,
    start: Position,
    reserved: &[Position],
) -> Option<Vec<Position>> {
    road_encounter_route(world, start, reserved, SAFE_DISTANCE, ROAD_PACK_REVISION)
}

pub(crate) fn road_encounter_route(
    world: &World,
    start: Position,
    reserved: &[Position],
    safe_distance: u32,
    salt: u64,
) -> Option<Vec<Position>> {
    let town = world.town_plan()?;
    let mut best = None;

    for junction in &town.junctions {
        let branch_road = &town.roads[junction.road];
        let parent_road = &town.roads[junction.parent_road];
        let Some(branch_sample) = raster_sample(branch_road, junction.sample) else {
            continue;
        };
        let Some(parent_sample) = raster_sample(parent_road, junction.parent_sample) else {
            continue;
        };
        let branch = &branch_road.centerline;
        let parent = &parent_road.centerline;
        if branch[branch_sample] != parent[parent_sample] {
            continue;
        }
        for (leg_direction, parent_leg) in [
            (
                0,
                (0..=parent_sample)
                    .rev()
                    .take(LEG_SAMPLES + 1)
                    .collect::<Vec<_>>(),
            ),
            (
                1,
                (parent_sample..parent.len())
                    .take(LEG_SAMPLES + 1)
                    .collect(),
            ),
        ] {
            let branch_end = (branch_sample + LEG_SAMPLES + 1).min(branch.len());
            let branch_leg = &branch[branch_sample..branch_end];
            if parent_leg.len() < 7 || branch_leg.len() < 7 {
                continue;
            }
            let mut path: Vec<_> = parent_leg
                .iter()
                .rev()
                .map(|index| parent[*index])
                .collect();
            let junction_index = path.len() - 1;
            path.extend_from_slice(&branch_leg[1..]);
            if path.iter().any(|&p| {
                start.distance(p) < safe_distance
                    || reserved.iter().any(|q| p.distance(*q) <= 1)
                    || !open_road(world, p)
            }) || path
                .windows(2)
                .any(|pair| !connected_road_step(world, pair[0], pair[1]))
            {
                continue;
            }

            let distance = path.iter().map(|&p| p.distance(start)).min().unwrap();
            let tie = mix64(world.seed() ^ salt ^ ((junction.road as u64) << 1) ^ leg_direction);
            let rank = (distance / 8, tie, junction.road, leg_direction);
            if best.as_ref().is_none_or(|(previous, _)| rank < *previous) {
                best = Some((rank, out_and_back(&path, Some(junction_index))));
            }
        }
    }

    best.map(|(_, route)| route)
}

/// A road leg away from junctions, for regions with few usable intersections.
pub(crate) fn linear_road_encounter_route(
    world: &World,
    start: Position,
    reserved: &[Position],
    safe_distance: u32,
    salt: u64,
) -> Option<Vec<Position>> {
    const SAMPLES: usize = 18;
    let blocked: HashSet<_> = reserved
        .iter()
        .flat_map(|&pos| std::iter::once(pos).chain(road_neighbors(pos)))
        .collect();
    let mut best = None;
    for (road_index, road) in world.town_plan()?.roads.iter().enumerate() {
        for (offset, path) in road.centerline.windows(SAMPLES).enumerate().step_by(3) {
            if path
                .iter()
                .any(|p| start.distance(*p) < safe_distance || blocked.contains(p))
            {
                continue;
            }
            let distance = path.iter().map(|&p| p.distance(start)).min().unwrap();
            let tie =
                mix64(world.seed() ^ salt ^ (road_index as u64).rotate_left(19) ^ offset as u64);
            let rank = (distance / 8, tie, road_index, offset);
            if best.as_ref().is_some_and(|(previous, _)| rank >= *previous)
                || path.iter().any(|&p| !open_road(world, p))
                || path
                    .windows(2)
                    .any(|pair| !connected_road_step(world, pair[0], pair[1]))
            {
                continue;
            }
            best = Some((rank, out_and_back(path, None)));
        }
    }
    best.map(|(_, route)| route)
}

fn out_and_back(path: &[Position], junction: Option<usize>) -> Vec<Position> {
    let last = path.len() - 1;
    let mut route: Vec<_> = (0..=last)
        .filter(|&i| i % WAYPOINT_STEP == 0 || Some(i) == junction || i == last)
        .map(|i| path[i])
        .collect();
    let leg_len = route.len();
    route.extend_from_within(1..leg_len - 1);
    route[leg_len..].reverse();
    route
}

/// Extend the outbound leg of a local circuit along the existing road surface.
/// Search by walking distance and favor progress along the leg's last heading.
/// Intersections can turn the route when they offer a longer path.
pub(crate) fn extend_road_pack_route(
    world: &World,
    route: &mut Vec<Position>,
    reserved: impl IntoIterator<Item = Position>,
) {
    extend_road_encounter_route(world, route, reserved, ROAM_DISTANCE, |_| true);
}

pub(crate) fn extend_road_encounter_route(
    world: &World,
    route: &mut Vec<Position>,
    reserved: impl IntoIterator<Item = Position>,
    distance: u16,
    permitted: impl Fn(Position) -> bool,
) {
    let leg_len = route.len() / 2 + 1;
    let start = route[leg_len - 1];
    let approach = route[leg_len - 2];
    let heading = (start.x - approach.x, start.y - approach.y);
    let reserved: HashSet<_> = reserved
        .into_iter()
        .flat_map(|p| std::iter::once(p).chain(road_neighbors(p)))
        .collect();
    let mut blocked = reserved.clone();
    blocked.extend(route[..leg_len - 1].iter().copied());

    let mut best = (0, 0, start);
    let previous = search_road_tiles(world, start, &blocked, distance, &permitted, |next| {
        let x = next.x - start.x;
        let y = next.y - start.y;
        let forward = x * heading.0 + y * heading.1;
        let displacement = x.abs() + y.abs();
        let rank = (displacement * 3 + forward, displacement);
        if rank > (best.0, best.1) {
            best = (rank.0, rank.1, next);
        }
    });
    let mut extension = Vec::new();
    let mut at = best.2;
    while at != start {
        extension.push(at);
        at = previous[&at];
    }

    route.truncate(leg_len);
    route.extend(extension.into_iter().rev());
    // Follow a separate lane back when the road supports it. A single file
    // of solid bodies would otherwise meet head-on after the first turns.
    let mut blocked = reserved;
    blocked.extend(route.iter().skip(1).copied());
    let home = route[0];
    let return_path = search_road_tiles(world, home, &blocked, distance * 2, &permitted, |_| {});
    if let Some((turn, first_return)) =
        route
            .iter()
            .enumerate()
            .skip(leg_len - 1)
            .rev()
            .find_map(|(index, &tile)| {
                road_neighbors(tile)
                    .into_iter()
                    .find(|next| {
                        return_path.contains_key(next) && walkable_grade(world, tile, *next)
                    })
                    .map(|next| (index, next))
            })
    {
        route.truncate(turn + 1);
        let mut at = first_return;
        while at != home {
            route.push(at);
            at = return_path[&at];
        }
        return;
    }
    let leg_len = route.len();
    route.extend_from_within(1..leg_len - 1);
    route[leg_len..].reverse();
}

fn road_neighbors(p: Position) -> [Position; 4] {
    CARDINALS.map(|(dx, dy)| Position::new(p.x + dx, p.y + dy))
}

fn search_road_tiles(
    world: &World,
    start: Position,
    blocked: &HashSet<Position>,
    max_distance: u16,
    permitted: &impl Fn(Position) -> bool,
    mut visit: impl FnMut(Position),
) -> HashMap<Position, Position> {
    let mut previous = HashMap::from([(start, start)]);
    let mut frontier = VecDeque::from([(start, 0)]);
    while let Some((pos, distance)) = frontier.pop_front() {
        if distance == max_distance {
            continue;
        }
        for next in road_neighbors(pos) {
            if blocked.contains(&next)
                || !permitted(next)
                || previous.contains_key(&next)
                || !open_road(world, next)
                || !walkable_grade(world, pos, next)
            {
                continue;
            }
            previous.insert(next, pos);
            frontier.push_back((next, distance + 1));
            visit(next);
        }
    }
    previous
}

fn open_road(world: &World, p: Position) -> bool {
    world
        .tile_at(p)
        .is_some_and(|tile| tile.ground.is_road() && tile.feature == Feature::Empty && !tile.cache)
}

fn walkable_grade(world: &World, from: Position, to: Position) -> bool {
    let a = Vec2::new(from.x as f32, from.y as f32);
    let b = Vec2::new(to.x as f32, to.y as f32);
    let max_slope = MoveParams::default().max_walkable_slope;
    let support = |xy| {
        let sample = world
            .bridge_deck_at(xy)
            .or_else(|| world.terrain_at(xy).filter(|sample| !sample.is_submerged()))?;
        (sample.normal.xy().length() <= sample.normal.z * max_slope).then_some(sample.z)
    };
    let (Some(z_a), Some(z_b), Some(_)) = (support(a), support(b), support((a + b) * 0.5)) else {
        return false;
    };
    (z_b - z_a).abs() <= a.distance(b) * max_slope
}

fn raster_sample(road: &Road, sample: usize) -> Option<usize> {
    // The centerline removes duplicate tiles when rounding continuous samples.
    let [x, y] = *road.continuous_centerline.get(sample)?;
    let position = Position::new(x.round() as i32, y.round() as i32);
    road.centerline.iter().position(|&tile| tile == position)
}

fn connected_road_step(world: &World, from: Position, to: Position) -> bool {
    let dx = from.x.abs_diff(to.x);
    let dy = from.y.abs_diff(to.y);
    dx <= 1
        && dy <= 1
        && (dx != 0 || dy != 0)
        && walkable_grade(world, from, to)
        && (dx == 0
            || dy == 0
            || [Position::new(from.x, to.y), Position::new(to.x, from.y)]
                .into_iter()
                .all(|corner| world.tile_at(corner).is_some_and(|t| t.walkable())))
}
