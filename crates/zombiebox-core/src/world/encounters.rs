//! Read-only encounter placement over the county's generated roads.

use super::town_planner::Road;
use super::{Feature, Position, World};
use crate::action::types::mix64;

pub(crate) const ROAD_PACK_SIZE: usize = 3;
const ROAD_PACK_REVISION: u64 = 1;
const SAFE_DISTANCE: u32 = 20;
const LEG_SAMPLES: usize = 12;
const WAYPOINT_STEP: usize = 2;

/// One out-and-back circuit through an existing road junction. The first
/// three waypoints are distinct starting posts, one for each roster slot.
pub(crate) fn road_pack_route(
    world: &World,
    start: Position,
    reserved: &[Position],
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
                start.distance(p) < SAFE_DISTANCE
                    || reserved.iter().any(|q| p.distance(*q) <= 1)
                    || !world.tile_at(p).is_some_and(|t| {
                        t.ground.is_road() && t.feature == Feature::Empty && !t.cache
                    })
            }) || path
                .windows(2)
                .any(|pair| !connected_road_step(world, pair[0], pair[1]))
            {
                continue;
            }

            let distance = path.iter().map(|&p| p.distance(start)).min().unwrap();
            let tie = mix64(
                world.seed() ^ ROAD_PACK_REVISION ^ ((junction.road as u64) << 1) ^ leg_direction,
            );
            let rank = (distance / 8, tie, junction.road, leg_direction);
            if best.as_ref().is_none_or(|(previous, _)| rank < *previous) {
                let last = path.len() - 1;
                let mut route: Vec<_> = (0..=last)
                    .filter(|&i| i % WAYPOINT_STEP == 0 || i == junction_index || i == last)
                    .map(|i| path[i])
                    .collect();
                let leg_len = route.len();
                route.extend_from_within(1..leg_len - 1);
                route[leg_len..].reverse();
                best = Some((rank, route));
            }
        }
    }

    best.map(|(_, route)| route)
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
        && (dx == 0
            || dy == 0
            || [Position::new(from.x, to.y), Position::new(to.x, from.y)]
                .into_iter()
                .all(|corner| world.tile_at(corner).is_some_and(|t| t.walkable())))
}
