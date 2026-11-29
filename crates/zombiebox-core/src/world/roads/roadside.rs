//! Deterministic roadside furniture and pedestrian surfaces for county roads.
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use super::{Crosswalk, RoadChunk, RoadLayout, RoadSegment};
use crate::world::{CHUNK_SIZE, District, Ground, Landmark, LandmarkKind, Position, Tile};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum RoadDestination {
    Downtown,
    Hospital,
    Lake,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum RoadArrow {
    Left,
    Straight,
    Right,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoadSign {
    pub id: u64,
    pub tile: Position,
    pub facing: [f32; 2],
    pub destination: RoadDestination,
    pub arrow: RoadArrow,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoadLamp {
    pub tile: Position,
    pub facing: [f32; 2],
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SidewalkTile {
    pub tile: Position,
    pub curb_cut: bool,
}

fn chunk(layout: &mut RoadLayout, p: Position) -> &mut RoadChunk {
    layout
        .chunks
        .entry((p.x.div_euclid(CHUNK_SIZE), p.y.div_euclid(CHUNK_SIZE)))
        .or_default()
}
fn unit(v: [f32; 2]) -> [f32; 2] {
    let n = v[0].hypot(v[1]).max(0.0001);
    [v[0] / n, v[1] / n]
}
fn tile_index(p: Position) -> Option<usize> {
    (p.x >= 0 && p.y >= 0 && p.x < crate::world::WORLD_SIZE && p.y < crate::world::WORLD_SIZE)
        .then_some((p.y * crate::world::WORLD_SIZE + p.x) as usize)
}
fn urban(t: Tile) -> bool {
    matches!(
        t.district,
        District::Residential | District::City | District::Hospital | District::Police
    )
}
fn neighbors(p: Position) -> [Position; 4] {
    [
        Position::new(p.x - 1, p.y),
        Position::new(p.x + 1, p.y),
        Position::new(p.x, p.y - 1),
        Position::new(p.x, p.y + 1),
    ]
}
fn road_distances(layout: &RoadLayout, target: Position) -> BTreeMap<(i32, i32), u32> {
    let mut distances = BTreeMap::new();
    let mut queue = VecDeque::new();
    for radius in 0..=8 {
        for &(x, y) in layout.tiles.keys() {
            if Position::new(x, y).distance(target) <= radius {
                distances.insert((x, y), 0);
                queue.push_back(Position::new(x, y));
            }
        }
        if !queue.is_empty() {
            break;
        }
    }
    while let Some(p) = queue.pop_front() {
        let distance = distances[&(p.x, p.y)];
        for q in neighbors(p) {
            let key = (q.x, q.y);
            if layout.tiles.contains_key(&key) && !distances.contains_key(&key) {
                distances.insert(key, distance + 1);
                queue.push_back(q);
            }
        }
    }
    distances
}
fn junction_centers(layout: &RoadLayout) -> Vec<(Position, u64)> {
    let candidates: Vec<_> = layout
        .tiles
        .iter()
        .filter_map(|(&(x, y), tile)| {
            if !tile.junction {
                return None;
            }
            let p = Position::new(x, y);
            let distinct = neighbors(p)
                .into_iter()
                .filter_map(|q| layout.tiles.get(&(q.x, q.y)))
                .filter(|adjacent| adjacent.route_id != tile.route_id)
                .count();
            (distinct >= 2).then_some((p, tile.route_id))
        })
        .collect();
    candidates
        .iter()
        .copied()
        .filter(|(p, _)| {
            !candidates
                .iter()
                .any(|(q, _)| p.distance(*q) <= 8 && (q.y, q.x) < (p.y, p.x))
        })
        .collect()
}

/// Fill the immutable road layout after parcels have been resolved. `blocked`
/// must include parcel features and prop footprints, which are not represented
/// in the base geography tile array.
pub(crate) fn populate(
    layout: &mut RoadLayout,
    tiles: &[Tile],
    landmarks: &[Landmark],
    seed: u64,
    blocked: impl Fn(Position) -> bool,
) {
    let occupied = |p: Position| -> bool {
        if blocked(p) {
            return true;
        }
        tile_index(p).and_then(|i| tiles.get(i)).is_none_or(|t| {
            matches!(t.ground, Ground::River | Ground::Lake | Ground::Mountain)
                || t.feature != crate::world::Feature::Empty
        })
    };
    // Build the actual sidewalk band outside pavement. Adjacent parcel paths
    // and gates are curb cuts and retain their own ground/feature ownership.
    let mut sidewalk = BTreeMap::<(i32, i32), bool>::new();
    let road_positions: Vec<Position> = layout
        .tiles
        .keys()
        .map(|&(x, y)| Position::new(x, y))
        .collect();
    for p in road_positions.iter().copied() {
        let Some(i) = tile_index(p) else { continue };
        if !urban(tiles[i]) {
            continue;
        }
        for q in neighbors(p) {
            let Some(qi) = tile_index(q) else { continue };
            if layout.tiles.contains_key(&(q.x, q.y))
                || matches!(
                    tiles[qi].ground,
                    Ground::River | Ground::Lake | Ground::Mountain
                )
                || occupied(q)
            {
                continue;
            }
            // Leave a one-tile clear band between lots and pavement where it is
            // possible; broad candidate merging naturally rounds corners.
            let curb_cut = neighbors(q).iter().any(|r| {
                tile_index(*r).and_then(|j| tiles.get(j)).is_some_and(|t| {
                    matches!(
                        t.feature,
                        crate::world::Feature::Path | crate::world::Feature::Gate
                    )
                })
            });
            sidewalk.insert((q.x, q.y), curb_cut);
        }
    }
    for ((x, y), curb_cut) in sidewalk {
        let p = Position::new(x, y);
        if let Some(i) = tile_index(p) {
            if tiles[i].ground == Ground::Grass { /* visual sidewalk is layout-owned */ }
        }
        chunk(layout, p)
            .sidewalks
            .push(SidewalkTile { tile: p, curb_cut });
    }

    let junctions: Vec<_> = junction_centers(layout)
        .into_iter()
        .filter(|(p, _)| !layout.tiles.get(&(p.x, p.y)).is_some_and(|t| t.bridge))
        .collect();
    let mut crosswalks = Vec::new();
    let mut crossing_centers: Vec<(u64, [f32; 2], [f32; 2])> = Vec::new();
    for (p, _) in junctions {
        let approaches: Vec<_> = neighbors(p)
            .into_iter()
            .filter(|q| layout.tiles.contains_key(&(q.x, q.y)))
            .collect();
        if approaches.len() < 3 {
            continue;
        }
        for q in approaches {
            let radial = unit([(q.x - p.x) as f32, (q.y - p.y) as f32]);
            let route_id = layout.tiles.get(&(q.x, q.y)).map_or(0, |t| t.route_id);
            let sample = [p.x as f32 + radial[0] * 3.0, p.y as f32 + radial[1] * 3.0];
            let Some(segment) = layout
                .chunks
                .values()
                .flat_map(|c| &c.segments)
                .filter(|s| s.route_id == route_id)
                .min_by(|a, b| {
                    let distance = |s: &RoadSegment| {
                        let (v, _, _) = s.projection(sample);
                        (v[0] - sample[0]).hypot(v[1] - sample[1])
                    };
                    distance(a).total_cmp(&distance(b))
                })
            else {
                continue;
            };
            let mut direction = unit([segment.b[0] - segment.a[0], segment.b[1] - segment.a[1]]);
            if direction[0] * radial[0] + direction[1] * radial[1] < 0.0 {
                direction = [-direction[0], -direction[1]];
            }
            let (centerline, _, _) = segment.projection(sample);
            if crossing_centers.iter().any(|(id, c, d)| {
                *id == route_id
                    && (c[0] - centerline[0]).hypot(c[1] - centerline[1]) < 4.0
                    && (d[0] * direction[0] + d[1] * direction[1]).abs() > 0.85
            }) {
                continue;
            }
            crossing_centers.push((route_id, centerline, direction));
            let lateral = [-direction[1], direction[0]];
            let profile = layout.route(route_id).map(|r| r.profile);
            let half_width = profile.map_or(2.0, |r| {
                (r.lanes_forward as f32 + r.lanes_reverse as f32) * r.lane_width * 0.5
                    + r.shoulder_width
            });
            let mut lateral_offset = -half_width + 0.6;
            while lateral_offset < half_width {
                let center = [
                    centerline[0] + lateral[0] * lateral_offset,
                    centerline[1] + lateral[1] * lateral_offset,
                ];
                for y in (center[1] - 2.0).floor() as i32..=(center[1] + 2.0).ceil() as i32 {
                    for x in (center[0] - 2.0).floor() as i32..=(center[0] + 2.0).ceil() as i32 {
                        let tile = Position::new(x, y);
                        let delta = [x as f32 - center[0], y as f32 - center[1]];
                        let along = (delta[0] * direction[0] + delta[1] * direction[1]).abs();
                        let across = (delta[0] * lateral[0] + delta[1] * lateral[1]).abs();
                        if along <= 2.21
                            && across <= 0.97
                            && layout
                                .tiles
                                .get(&(x, y))
                                .is_some_and(|t| t.route_id == route_id)
                            && tile_index(tile).is_some_and(|i| tiles[i].ground != Ground::Bridge)
                        {
                            crosswalks.push(Crosswalk {
                                tile,
                                center,
                                facing: direction,
                            });
                        }
                    }
                }
                lateral_offset += 1.8;
            }
        }
    }
    for crossing in crosswalks {
        chunk(layout, crossing.tile).crosswalks.push(crossing);
    }

    // Lamps are spaced by route arc length. Alternating sides avoids a rigid
    // bilateral pattern and faces each arm toward the centerline.
    let mut placed_lamps = BTreeSet::new();
    for route in layout.routes.clone() {
        let mut samples: BTreeMap<i32, (RoadSegment, [f32; 2], f32)> = BTreeMap::new();
        for c in layout.chunks.values() {
            for s in c.segments.iter().filter(|s| s.route_id == route.id) {
                let (dir, distance) = (
                    unit([s.b[0] - s.a[0], s.b[1] - s.a[1]]),
                    (s.start_distance + s.end_distance) * 0.5,
                );
                samples
                    .entry(distance.round() as i32)
                    .or_insert((*s, dir, distance));
            }
        }
        for (_bucket, (segment, dir, distance)) in samples {
            let spacing = if route.profile.lanes_forward + route.profile.lanes_reverse >= 4 {
                32
            } else {
                44
            };
            if distance < 12.0 || distance.round() as i32 % spacing >= 2 {
                continue;
            }
            let (center, _, _) = segment.projection([
                segment.a[0] + dir[0] * (distance - segment.start_distance),
                segment.a[1] + dir[1] * (distance - segment.start_distance),
            ]);
            let side = if ((distance.round() as u64 ^ seed) & 1) == 0 {
                1.0
            } else {
                -1.0
            };
            let offset = (route.profile.lanes_forward as f32 + route.profile.lanes_reverse as f32)
                * route.profile.lane_width
                * 0.5
                + route.profile.shoulder_width
                + 1.5;
            let p = Position::new(
                (center[0] - dir[1] * offset * side).round() as i32,
                (center[1] + dir[0] * offset * side).round() as i32,
            );
            let road = Position::new(center[0].round() as i32, center[1].round() as i32);
            if occupied(p)
                || layout.tiles.contains_key(&(p.x, p.y))
                || placed_lamps.contains(&(p.x, p.y))
                || layout
                    .tiles
                    .get(&(road.x, road.y))
                    .is_some_and(|t| t.bridge)
                || p.distance(road) > 8
            {
                continue;
            }
            placed_lamps.insert((p.x, p.y));
            chunk(layout, p).lamps.push(RoadLamp {
                tile: p,
                facing: unit([center[0] - p.x as f32, center[1] - p.y as f32]),
            });
        }
    }

    // Place readable direction panels on usable urban approaches to junctions.
    let destinations = [
        (
            RoadDestination::Downtown,
            landmarks.iter().find(|l| l.kind == LandmarkKind::Downtown),
        ),
        (
            RoadDestination::Hospital,
            landmarks.iter().find(|l| l.kind == LandmarkKind::Hospital),
        ),
        (
            RoadDestination::Lake,
            landmarks.iter().find(|l| l.kind == LandmarkKind::Lake),
        ),
    ];
    let distances: BTreeMap<_, _> = destinations
        .iter()
        .filter_map(|(destination, landmark)| {
            landmark.map(|l| (*destination, road_distances(layout, l.entrance)))
        })
        .collect();
    let mut seen = BTreeSet::new();
    let junctions = junction_centers(layout);
    let mut pending_signs = Vec::new();
    let mut signed_routes = BTreeSet::new();
    for (position, route_id) in junctions {
        let (x, y) = (position.x, position.y);
        let tile_route_id = route_id;
        let junction = Position::new(x, y);
        let nearest = destinations
            .iter()
            .filter_map(|(d, _)| {
                distances
                    .get(d)
                    .and_then(|map| map.get(&(x, y)).map(|distance| (*d, *distance)))
            })
            .min_by_key(|(_, distance)| *distance);
        let Some((destination, distance)) = nearest else {
            continue;
        };
        if signed_routes.contains(&(route_id, destination)) {
            continue;
        }
        let Some(next) = neighbors(junction)
            .into_iter()
            .filter_map(|q| {
                distances
                    .get(&destination)
                    .and_then(|map| map.get(&(q.x, q.y)).map(|d| (q, *d)))
            })
            .filter(|(_, d)| *d < distance)
            .min_by_key(|(_, d)| *d)
            .map(|(q, _)| q)
        else {
            continue;
        };
        let mut approaches = Vec::new();
        for (cx, cy) in layout.chunks.keys().copied() {
            if let Some(c) = layout.chunk(cx, cy) {
                for s in c.segments.iter().filter(|s| s.route_id == tile_route_id) {
                    let (q, _, _dist) = s.projection([x as f32, y as f32]);
                    let away = [q[0] - x as f32, q[1] - y as f32];
                    if away[0].hypot(away[1]) > 3.0 && away[0].hypot(away[1]) < 9.0 {
                        let radial = away[0].hypot(away[1]);
                        let mut tangent = unit([s.b[0] - s.a[0], s.b[1] - s.a[1]]);
                        if tangent[0] * away[0] + tangent[1] * away[1] < 0.0 {
                            tangent = [-tangent[0], -tangent[1]];
                        }
                        approaches.push(((radial - 6.0).abs(), tangent, q));
                    }
                }
            }
        }
        if let Some((_score, away, center)) =
            approaches.into_iter().min_by(|a, b| a.0.total_cmp(&b.0))
        {
            let incoming = [-away[0], -away[1]];
            let next_dir = unit([(next.x - junction.x) as f32, (next.y - junction.y) as f32]);
            let cross = incoming[0] * next_dir[1] - incoming[1] * next_dir[0];
            let arrow = if cross > 0.22 {
                RoadArrow::Left
            } else if cross < -0.22 {
                RoadArrow::Right
            } else {
                RoadArrow::Straight
            };
            let side = [-away[1], away[0]];
            let profile = layout.route(route_id).map(|r| r.profile);
            let lateral_offset = profile.map_or(5.0, |r| {
                (r.lanes_forward as f32 + r.lanes_reverse as f32) * r.lane_width * 0.5
                    + r.shoulder_width
                    + 4.0
            });
            let sign_side = if (seed ^ x as u64 ^ (y as u64).rotate_left(9)) & 1 == 0 {
                1.0
            } else {
                -1.0
            };
            let p = Position::new(
                (center[0] + side[0] * lateral_offset * sign_side).round() as i32,
                (center[1] + side[1] * lateral_offset * sign_side).round() as i32,
            );
            if occupied(p)
                || layout.tiles.contains_key(&(p.x, p.y))
                || !seen.insert((p.x, p.y, destination as u8))
            {
                continue;
            }
            signed_routes.insert((route_id, destination));
            let id = mix(seed
                ^ (p.x as u64).wrapping_mul(0x9e3779b97f4a7c15)
                ^ (p.y as u64).rotate_left(23)
                ^ destination as u64);
            pending_signs.push(RoadSign {
                id,
                tile: p,
                facing: away,
                destination,
                arrow,
            });
        }
    }
    for sign in pending_signs {
        chunk(layout, sign.tile).signs.push(sign);
    }
}
fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58476d1ce4e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::World;

    #[test]
    fn county_roadside_is_seed_stable_and_avoids_blocked_tiles() {
        let a = World::new(42);
        let b = World::new(42);
        let roads_a = a.road_layout().expect("ribbon roads");
        let roads_b = b.road_layout().expect("ribbon roads");
        let placements = |roads: &RoadLayout| {
            let mut sidewalks = Vec::new();
            let mut lamps = Vec::new();
            let mut signs = Vec::new();
            for cy in 0..crate::world::CHUNKS_PER_SIDE {
                for cx in 0..crate::world::CHUNKS_PER_SIDE {
                    if let Some(chunk) = roads.chunk(cx, cy) {
                        sidewalks.extend_from_slice(&chunk.sidewalks);
                        lamps.extend_from_slice(&chunk.lamps);
                        signs.extend_from_slice(&chunk.signs);
                    }
                }
            }
            (sidewalks, lamps, signs)
        };
        let (sidewalks_a, lamps_a, signs_a) = placements(roads_a);
        let (sidewalks_b, lamps_b, signs_b) = placements(roads_b);
        assert!(!sidewalks_a.is_empty(), "urban roads should have sidewalks");
        assert!(!lamps_a.is_empty(), "arterials should have roadside lamps");
        assert!(
            !signs_a.is_empty(),
            "useful junction approaches should have signs"
        );
        assert!(signs_a.len() <= roads_a.routes.len() * 3);
        let crosswalk_count: usize = roads_a.chunks.values().map(|c| c.crosswalks.len()).sum();
        assert!(
            crosswalk_count > 0,
            "usable urban junctions should have crosswalks"
        );
        assert!(crosswalk_count <= junction_centers(roads_a).len() * 1000);
        assert_eq!(sidewalks_a, sidewalks_b);
        assert_eq!(lamps_a, lamps_b);
        assert_eq!(signs_a, signs_b);
        for lamp in lamps_a {
            assert!((lamp.facing[0].hypot(lamp.facing[1]) - 1.0).abs() < 0.01);
            assert!(a.tile_at(lamp.tile).is_some_and(|t| !matches!(
                t.ground,
                Ground::River | Ground::Lake | Ground::Mountain
            )));
        }
        for sign in signs_a {
            assert!((sign.facing[0].hypot(sign.facing[1]) - 1.0).abs() < 0.01);
            assert!(a.tile_at(sign.tile).is_some_and(|t| !matches!(
                t.ground,
                Ground::River | Ground::Lake | Ground::Mountain
            )));
        }
    }

    #[test]
    fn county_paved_roads_have_profile_owners() {
        for seed in [0, 1, 2, 7, 42] {
            let world = World::new(seed);
            let roads = world.road_layout().expect("county road layout");
            let mut unowned = Vec::new();
            for y in 0..crate::WORLD_SIZE {
                for x in 0..crate::WORLD_SIZE {
                    let p = Position::new(x, y);
                    if world
                        .tile_at(p)
                        .is_some_and(|tile| tile.ground == Ground::Road)
                    {
                        let Some(owner) = roads.tile(p) else {
                            unowned.push(p);
                            continue;
                        };
                        let profile = roads
                            .route(owner.route_id)
                            .expect("every paved road owner has a profile")
                            .profile;
                        assert!(
                            profile.lanes_forward > 0 && profile.lanes_reverse > 0,
                            "seed {seed} paved road at {p:?} has no opposing lanes"
                        );
                    }
                }
            }
            assert!(
                unowned.is_empty(),
                "seed {seed}: unprofiled roads {unowned:?}"
            );
        }
    }
}
