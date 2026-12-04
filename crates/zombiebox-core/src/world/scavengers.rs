//! Regenerable scavenger site descriptors, independent of chunk visit order.
use super::{Building, CHUNK_SIZE, Feature, Position, StructureId, World};
use crate::action::groups::{REGION_SIDE_CHUNKS, RegionKey};
use crate::action::{BuildingUid, Tile3D};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum SiteKey {
    Legacy(BuildingUid),
    Blueprint(StructureId),
}
#[derive(Clone, Debug)]
pub(crate) struct SitePlan {
    pub key: SiteKey,
    pub entrance: Tile3D,
    pub shelter_slots: Vec<Tile3D>,
    pub search_points: Vec<Tile3D>,
    walkable: BTreeSet<Tile3D>,
    stairs: BTreeSet<(Tile3D, Tile3D)>,
}

impl SitePlan {
    pub(crate) fn custom(key: SiteKey, entrance: Tile3D, shelter_slots: Vec<Tile3D>) -> Self {
        Self {
            key,
            entrance,
            shelter_slots,
            search_points: Vec::new(),
            walkable: BTreeSet::new(),
            stairs: BTreeSet::new(),
        }
    }
}
#[derive(Clone, Debug)]
pub(crate) struct TripRoute {
    pub waypoints: Vec<Tile3D>,
    pub length_tiles: u32,
}
#[derive(Clone, Debug)]
pub(crate) struct RegionPlan {
    pub region: RegionKey,
    pub home: Option<SitePlan>,
    pub sites: Vec<SitePlan>,
    /// Routes to building interiors, selected without reference to cache placement.
    pub search_routes: Vec<(SiteKey, TripRoute)>,
}

fn legacy_site(b: &Building, wake: Position) -> Option<SitePlan> {
    if wake.x >= b.min.x && wake.x <= b.max.x && wake.y >= b.min.y && wake.y <= b.max.y {
        return None;
    }
    if b.feature_at(b.entry, 0) != Some(Feature::Door) {
        return None;
    }
    let mut slots = Vec::new();
    for y in b.min.y + 1..b.max.y {
        for x in b.min.x + 1..b.max.x {
            let p = Position::new(x, y);
            if matches!(b.feature_at(p, 0), Some(Feature::Floor | Feature::Stairs)) {
                slots.push(Tile3D::from_pos(p, 0));
            }
        }
    }
    slots.sort_by_key(|p| (p.x.abs_diff(b.entry.x) + p.y.abs_diff(b.entry.y), p.y, p.x));
    if slots.len() < 2 || slots[0].x.abs_diff(b.entry.x) + slots[0].y.abs_diff(b.entry.y) != 1 {
        return None;
    }
    let mut walkable = BTreeSet::new();
    let mut search_points = Vec::new();
    let mut stairs = BTreeSet::new();
    for floor in 0..b.floors {
        for y in b.min.y..=b.max.y {
            for x in b.min.x..=b.max.x {
                let pos = Position::new(x, y);
                let tile = Tile3D::from_pos(pos, floor);
                let walkable_cell = b.feature_at(pos, floor).is_some_and(|f| {
                    f.walkable() && (f != Feature::Stairs || b.is_stair_endpoint(pos, floor))
                });
                if walkable_cell {
                    walkable.insert(tile);
                    if x > b.min.x
                        && x < b.max.x
                        && y > b.min.y
                        && y < b.max.y
                        && (tile == slots[0] || (x.rem_euclid(2) == 0 && y.rem_euclid(2) == 0))
                    {
                        search_points.push(tile);
                    }
                }
            }
        }
    }
    for flight in &b.stairs {
        let lo = Tile3D::from_pos(flight.lower, flight.floor);
        let hi = Tile3D::from_pos(flight.upper, flight.floor + 1);
        stairs.insert((lo, hi));
        stairs.insert((hi, lo));
    }
    let search_points = order_search_points(slots[0], search_points, &walkable, &stairs);
    Some(SitePlan {
        key: SiteKey::Legacy(BuildingUid::from_coords(b.min.x, b.min.y, 0)),
        entrance: Tile3D::from_pos(b.entry, 0),
        shelter_slots: slots,
        search_points,
        walkable,
        stairs,
    })
}

/// Enumerates site candidates and baseline ground-floor routes within a one-chunk halo.
/// Runtime navigation must revalidate routes against changed terrain and doors.
pub(crate) fn describe_region(world: &World, region: RegionKey) -> RegionPlan {
    let x0 = region.x * REGION_SIDE_CHUNKS;
    let y0 = region.y * REGION_SIDE_CHUNKS;
    let mut sites = BTreeMap::<SiteKey, SitePlan>::new();
    for cy in y0 - 1..=y0 + REGION_SIDE_CHUNKS {
        for cx in x0 - 1..=x0 + REGION_SIDE_CHUNKS {
            if !world.contains_chunk(cx, cy) {
                continue;
            }
            let town = world.expansion_town(cx, cy);
            let Some(chunk) = town.as_ref().map_or_else(
                || world.chunk_sites(cx, cy),
                |town| Some(town.chunk_sites(cx, cy)),
            ) else {
                continue;
            };
            let expansion = if town.is_none() {
                world.expansion_sites(cx, cy)
            } else {
                crate::Sites::default()
            };
            for b in chunk
                .buildings
                .into_iter()
                .chain(expansion.buildings.iter())
            {
                if let Some(site) = legacy_site(b, world.wake_position()) {
                    sites.entry(site.key).or_insert(site);
                }
            }
            for structure in chunk.structures {
                let wake = world.wake_position();
                if wake.x >= structure.bounds.min.x
                    && wake.x <= structure.bounds.max.x
                    && wake.y >= structure.bounds.min.y
                    && wake.y <= structure.bounds.max.y
                {
                    continue;
                }
                let mut slots = Vec::new();
                let mut walls = 0;
                let mut walkable = BTreeSet::new();
                let mut search_points = Vec::new();
                for (local, pos, cell) in structure.world_cells() {
                    let stair_walkable = match cell.kind {
                        crate::world::blueprint::BlueprintKind::Stairs { up: true, down: false } => {
                            matches!(
                                cell.stair_segment,
                                crate::action::StairSegment::Single
                                    | crate::action::StairSegment::Lower
                            )
                        }
                        crate::world::blueprint::BlueprintKind::Stairs { up: false, down: true } => {
                            matches!(
                                cell.stair_segment,
                                crate::action::StairSegment::Single
                                    | crate::action::StairSegment::Upper
                            )
                        }
                        _ => cell.kind.walkable(),
                    };
                    if stair_walkable {
                        let tile = Tile3D::from_pos(pos, local.floor);
                        walkable.insert(tile);
                        if cell.indoor
                            && cell.roof
                            && pos.x.rem_euclid(2) == 0
                            && pos.y.rem_euclid(2) == 0
                        {
                            search_points.push(tile);
                        }
                    }
                    if local.floor == 0 && cell.kind.is_wall() {
                        walls += 1;
                    }
                    if local.floor == 0 && cell.indoor && cell.kind.walkable() && cell.roof {
                        slots.push(Tile3D::from_pos(pos, 0));
                    }
                }
                let entry = structure.front_door;
                slots.sort_by_key(|p| (p.x.abs_diff(entry.x) + p.y.abs_diff(entry.y), p.y, p.x));
                if walls < 4
                    || slots.len() < 2
                    || slots[0].x.abs_diff(entry.x) + slots[0].y.abs_diff(entry.y) != 1
                {
                    continue;
                }
                if !search_points.contains(&slots[0]) {
                    search_points.push(slots[0]);
                }
                let mut stairs = BTreeSet::new();
                for stair in &structure.blueprint.stairs {
                    let lower = Tile3D::from_pos(
                        structure.transform.local_to_world(stair.lower),
                        stair.lower.floor,
                    );
                    let upper = Tile3D::from_pos(
                        structure.transform.local_to_world(stair.upper),
                        stair.upper.floor,
                    );
                    if walkable.contains(&lower) && walkable.contains(&upper) {
                        stairs.insert((lower, upper));
                        stairs.insert((upper, lower));
                    }
                }
                let search_points = order_search_points(slots[0], search_points, &walkable, &stairs);
                let key = SiteKey::Blueprint(structure.id);
                sites.entry(key).or_insert(SitePlan {
                    key,
                    entrance: Tile3D::from_pos(entry, 0),
                    shelter_slots: slots,
                    search_points,
                    walkable,
                    stairs,
                });
            }
        }
    }
    let sites: Vec<_> = sites.into_values().collect();
    let mut homes: Vec<_> = sites
        .iter()
        .filter(|s| {
            RegionKey::from_chunk(
                s.entrance.x.div_euclid(CHUNK_SIZE),
                s.entrance.y.div_euclid(CHUNK_SIZE),
            ) == region
        })
        .collect();
    homes.sort_by_key(|s| {
        let key = match s.key {
            SiteKey::Legacy(id) => id.0,
            SiteKey::Blueprint(id) => id.0,
        };
        (
            crate::action::types::mix64(world.seed() ^ key ^ 0x73636176656e6765),
            s.key,
        )
    });
    let mut home = None;
    let mut search_routes = Vec::new();
    let density = crate::action::types::mix64(
        world.seed()
            ^ (region.x as u32 as u64).wrapping_mul(0x9e3779b1)
            ^ (region.y as u32 as u64).wrapping_mul(0x85ebca77)
            ^ 0x64656e73697479,
    );
    if density % 8 == 0 {
        homes.clear();
    }
    for candidate in homes {
        // Building choice and the initial search route must not depend on whether
        // any destination contains loot. Every destination is a supported indoor
        // position picked from the generator's geometry alone.
        let search_destinations = search_destinations(&sites, candidate.key);
        if search_destinations.is_empty() {
            break;
        }
        search_routes = ground_routes(
            world,
            candidate.shelter_slots[0],
            &search_destinations,
            x0,
            y0,
        );
        if !search_routes.is_empty() {
            home = Some(candidate.clone());
            break;
        }
    }
    RegionPlan {
        region,
        home,
        sites,
        search_routes,
    }
}

/// Search destinations are geometry-only; cache contents must never influence
/// which building is inspected or where a group initially enters it.
fn search_destinations(sites: &[SitePlan], home: SiteKey) -> Vec<(SiteKey, Tile3D)> {
    sites
        .iter()
        .filter(|s| s.key != home)
        .filter_map(|s| s.shelter_slots.first().map(|tile| (s.key, *tile)))
        .collect()
}

fn site_neighbors(
    stairs: &BTreeSet<(Tile3D, Tile3D)>,
    tile: Tile3D,
) -> impl Iterator<Item = Tile3D> + '_ {
    [(0, -1), (-1, 0), (1, 0), (0, 1)]
        .into_iter()
        .map(move |(dx, dy)| Tile3D::new(tile.x + dx, tile.y + dy, tile.floor))
        .chain(
            stairs
                .range((tile, Tile3D::new(i32::MIN, i32::MIN, 0))..=(tile, Tile3D::new(i32::MAX, i32::MAX, u8::MAX)))
                .map(|&(_, to)| to),
        )
}

fn order_search_points(
    first: Tile3D,
    points: Vec<Tile3D>,
    walkable: &BTreeSet<Tile3D>,
    stairs: &BTreeSet<(Tile3D, Tile3D)>,
) -> Vec<Tile3D> {
    let mut remaining: BTreeSet<_> = points.into_iter().map(|p| (p.floor, p)).collect();
    remaining.remove(&(first.floor, first));
    let mut ordered = vec![first];
    let mut queue = VecDeque::new();
    let mut seen = HashSet::new();
    // Finish each floor in walking-distance order from the last checkpoint.
    // Entrance distance alone makes scouts alternate between branches of a hall.
    while let Some(&(floor, _)) = remaining.first() {
        let start = *ordered.last().unwrap();
        queue.clear();
        seen.clear();
        queue.push_back(start);
        seen.insert(start);
        let mut found = false;
        while let Some(tile) = queue.pop_front() {
            if tile.floor == floor && remaining.remove(&(floor, tile)) {
                ordered.push(tile);
                found = true;
                break;
            }
            for next in site_neighbors(stairs, tile) {
                if walkable.contains(&next) && seen.insert(next) {
                    queue.push_back(next);
                }
            }
        }
        if !found {
            // A complete search from the current point also identifies any
            // disconnected checkpoints on the remaining floors.
            remaining.retain(|(_, tile)| seen.contains(tile));
        }
    }
    ordered
}

/// Routes inside an authored site over its supported cells and stair links.
/// The caller must revalidate live changes when executing the route.
pub(crate) fn site_route(site: &SitePlan, start: Tile3D, goal: Tile3D) -> Option<TripRoute> {
    if !site.walkable.contains(&start) || !site.walkable.contains(&goal) {
        return None;
    }
    let mut previous = BTreeMap::from([(start, start)]);
    let mut queue = VecDeque::from([start]);
    while let Some(tile) = queue.pop_front() {
        if tile == goal {
            break;
        }
        for next in site_neighbors(&site.stairs, tile) {
            if site.walkable.contains(&next) && !previous.contains_key(&next) {
                previous.insert(next, tile);
                queue.push_back(next);
            }
        }
    }
    if !previous.contains_key(&goal) {
        return None;
    }
    let mut at = goal;
    let mut waypoints = vec![at];
    while at != start {
        at = previous[&at];
        waypoints.push(at);
    }
    waypoints.reverse();
    Some(TripRoute {
        length_tiles: (waypoints.len() - 1) as u32,
        waypoints,
    })
}

pub(crate) fn site_stair_link(site: &SitePlan, from: Tile3D, to: Tile3D) -> bool {
    site.stairs.contains(&(from, to))
}

/// Plan a baseline ground route to a physically chosen search point. This
/// queries geometry only; callers must revalidate live edits and door state.
pub(crate) fn search_route(
    world: &World,
    region: RegionKey,
    start: Tile3D,
    goal: Tile3D,
) -> Option<TripRoute> {
    if start.floor != 0 || goal.floor != 0 {
        return None;
    }
    ground_routes(
        world,
        start,
        &[(0_u8, goal)],
        region.x * REGION_SIDE_CHUNKS,
        region.y * REGION_SIDE_CHUNKS,
    )
    .pop()
    .map(|(_, route)| route)
}

/// Breadth-first traversal of baseline ground tiles. Doors are operable, and
/// deterministic cardinal ordering makes the chosen shortest path repeatable.
fn ground_routes<K: Copy + Ord>(
    world: &World,
    start: Tile3D,
    destinations: &[(K, Tile3D)],
    x0: i32,
    y0: i32,
) -> Vec<(K, TripRoute)> {
    const SIDE: i32 = (REGION_SIDE_CHUNKS + 2) * CHUNK_SIZE;
    const STEPS: [(i32, i32); 4] = [(0, -1), (-1, 0), (1, 0), (0, 1)];
    const UNSEEN: u8 = 0;
    const BLOCKED: u8 = 1;
    const START: u8 = 2;
    const FIRST_STEP: u8 = 3;
    let min_x = (x0 - 1) * CHUNK_SIZE;
    let min_y = (y0 - 1) * CHUNK_SIZE;
    let index = |p: Position| {
        let x = p.x - min_x;
        let y = p.y - min_y;
        ((0..SIDE).contains(&x) && (0..SIDE).contains(&y)).then(|| (y * SIDE + x) as usize)
    };
    let start_pos = Position::new(start.x, start.y);
    let mut pending: HashSet<_> = destinations
        .iter()
        .map(|(_, tile)| Position::new(tile.x, tile.y))
        .filter(|&p| p != start_pos && index(p).is_some())
        .collect();
    // One byte per cell records the incoming direction or a blocked tile.
    // Repeated encounters with the same blocked tile avoid terrain sampling.
    let mut previous = vec![UNSEEN; (SIDE * SIDE) as usize];
    if let Some(start_index) = index(start_pos) {
        previous[start_index] = START;
    }
    let mut queue = VecDeque::from([start_pos]);
    while !pending.is_empty() {
        let Some(p) = queue.pop_front() else { break };
        for (step, (dx, dy)) in STEPS.into_iter().enumerate() {
            let next = Position::new(p.x + dx, p.y + dy);
            let Some(slot) = index(next) else { continue };
            if previous[slot] != UNSEEN {
                continue;
            }
            if !world.walkable_at(next, 0) {
                previous[slot] = BLOCKED;
                continue;
            }
            previous[slot] = FIRST_STEP + step as u8;
            pending.remove(&next);
            queue.push_back(next);
        }
    }
    let mut routes = Vec::new();
    for &(id, target) in destinations {
        let mut at = Position::new(target.x, target.y);
        if at != start_pos && index(at).is_none_or(|slot| previous[slot] < FIRST_STEP) {
            continue;
        }
        let mut waypoints = vec![Tile3D::from_pos(at, 0)];
        while at != start_pos {
            let (dx, dy) = STEPS[usize::from(previous[index(at).unwrap()] - FIRST_STEP)];
            at = Position::new(at.x - dx, at.y - dy);
            waypoints.push(Tile3D::from_pos(at, 0));
        }
        waypoints.reverse();
        routes.push((
            id,
            TripRoute {
                length_tiles: (waypoints.len() - 1) as u32,
                waypoints,
            },
        ));
    }
    routes.sort_by_key(|(id, _)| *id);
    routes
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search_destinations_do_not_disclose_or_depend_on_caches() {
        let world = World::new(42);
        let plan = (0..4)
            .flat_map(|y| (0..4).map(move |x| RegionKey { x, y }))
            .map(|region| describe_region(&world, region))
            .find(|plan| plan.home.is_some())
            .expect("seed 42 has a group");
        let home = plan.home.as_ref().unwrap();
        let original = search_destinations(&plan.sites, home.key);
        assert!(!original.is_empty());
        for (key, route) in &plan.search_routes {
            let destination = original.iter().find(|(site, _)| site == key).unwrap().1;
            assert_eq!(route.waypoints.last(), Some(&destination));
            let home_tile = home.shelter_slots[0];
            let reversed = search_route(&world, plan.region, destination, home_tile)
                .expect("search point has a return route");
            assert_eq!(reversed.waypoints.first(), Some(&destination));
            assert_eq!(reversed.waypoints.last(), Some(&home_tile));
        }
    }
    #[test]
    fn upper_floor_search_routes_use_authored_stairs() {
        let world = World::new(42);
        let site = (0..4)
            .flat_map(|y| (0..4).map(move |x| RegionKey { x, y }))
            .flat_map(|region| describe_region(&world, region).sites)
            .find(|site| {
                site.search_points
                    .iter()
                    .any(|p| p.floor > 0 && site_route(site, site.entrance, *p).is_some())
            })
            .expect("seed 42 has a reachable upper-floor search point");
        let target = *site
            .search_points
            .iter()
            .find(|p| p.floor > 0 && site_route(&site, site.entrance, **p).is_some())
            .unwrap();
        let route = site_route(&site, site.entrance, target).unwrap();
        assert!(
            route
                .waypoints
                .windows(2)
                .any(|pair| pair[0].floor != pair[1].floor)
        );
        for pair in route.waypoints.windows(2) {
            if pair[0].floor != pair[1].floor {
                assert!(site_stair_link(&site, pair[0], pair[1]));
            }
        }
    }
    #[test]
    fn report_starter_and_signed_coverage() {
        for seed in [42, 7, 99] {
            let world = World::new(seed);
            let mut groups = 0;
            for y in 0..4 {
                for x in 0..4 {
                    let plan = describe_region(&world, RegionKey { x, y });
                    if plan.home.is_some() {
                        groups += 1;
                    }
                    for (_, route) in &plan.search_routes {
                        assert_eq!(route.length_tiles as usize + 1, route.waypoints.len());
                        assert!(
                            route
                                .waypoints
                                .iter()
                                .all(|p| world.walkable_at(Position::new(p.x, p.y), 0))
                        );
                        assert!(
                            route
                                .waypoints
                                .windows(2)
                                .all(|w| w[0].x.abs_diff(w[1].x) + w[0].y.abs_diff(w[1].y) == 1)
                        );
                    }
                }
            }
            eprintln!("seed {seed}: {groups} starter groups");
            assert!(groups > 0);
            let mut outer = 0;
            for y in -3..0 {
                for x in -3..0 {
                    if describe_region(&world, RegionKey { x, y }).home.is_some() {
                        outer += 1;
                    }
                }
            }
            eprintln!("seed {seed}: {outer} signed groups");
            assert!(outer > 0);
            let region = RegionKey { x: -1, y: -1 };
            let first = describe_region(&world, region);
            let second = describe_region(&world, region);
            assert_eq!(
                first.home.as_ref().map(|s| s.key),
                second.home.as_ref().map(|s| s.key)
            );
            assert_eq!(
                first
                    .search_routes
                    .iter()
                    .map(|(id, route)| (*id, &route.waypoints))
                    .collect::<Vec<_>>(),
                second
                    .search_routes
                    .iter()
                    .map(|(id, route)| (*id, &route.waypoints))
                    .collect::<Vec<_>>()
            );
        }
    }
}
