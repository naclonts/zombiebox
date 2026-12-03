//! Road-front districts outside the starter. A region owns whole parcels;
//! streaming chunks only select intersecting structures and local spawns.
use super::*;
use crate::world::parcels::apply_plan_ground;
use std::collections::HashMap;
use std::sync::Mutex;

type Region = (i32, i32);

const SPACING: i32 = 128;
const CACHE_SIZE: usize = 24;

#[derive(Debug, Default)]
pub(in crate::world) struct TownCache {
    // Keep failed sites too, so surveying an unsuitable river crossing is cheap.
    towns: Mutex<HashMap<Region, Option<Arc<ExpansionTown>>>>,
}

#[derive(Debug)]
pub(crate) struct ExpansionTown {
    parcels: Vec<TownParcel>,
}

#[derive(Debug)]
struct TownParcel {
    bounds: GridRect,
    foundation_z: f32,
    front: CardinalDir,
    cells: ParcelTiles,
    plan: Option<ParcelPlan>,
    sites: Sites,
}

fn chunk_rect(cx: i32, cy: i32) -> GridRect {
    let (x, y) = (cx * CHUNK_SIZE, cy * CHUNK_SIZE);
    GridRect::new(
        Position::new(x, y),
        Position::new(x + CHUNK_SIZE - 1, y + CHUNK_SIZE - 1),
    )
}

impl ExpansionTown {
    pub(crate) fn chunk_sites(&self, cx: i32, cy: i32) -> ChunkSites<'_> {
        let chunk = chunk_rect(cx, cy);
        let mut sites = ChunkSites::default();
        for parcel in self.parcels.iter().filter(|p| p.bounds.intersects(chunk)) {
            sites.buildings.extend(
                parcel
                    .sites
                    .buildings
                    .iter()
                    .filter(|b| GridRect::new(b.min, b.max).intersects(chunk)),
            );
            sites.structures.extend(parcel.plan.iter().flat_map(|plan| {
                plan.structures
                    .iter()
                    .filter(|s| s.bounds.intersects(chunk))
            }));
            sites.loot.extend(
                parcel
                    .sites
                    .loot
                    .iter()
                    .filter(|s| chunk.contains(s.position)),
            );
            sites.infected.extend(
                parcel
                    .sites
                    .infected
                    .iter()
                    .filter(|s| chunk.contains(s.position)),
            );
        }
        sites
    }

    pub(crate) fn plans(&self) -> impl Iterator<Item = &ParcelPlan> {
        self.parcels
            .iter()
            .filter_map(|parcel| parcel.plan.as_ref())
    }

    fn parcel_at(&self, p: Position) -> Option<&TownParcel> {
        self.parcels.iter().find(|parcel| parcel.bounds.contains(p))
    }

    pub(in crate::world) fn feature_at(&self, p: Position, floor: u8) -> Option<Feature> {
        let parcel = self.parcel_at(p)?;
        if let Some(plan) = &parcel.plan {
            plan.structures.iter().find_map(|s| {
                s.cell_at_world(p, floor)
                    .map(|(cell, _)| cell.kind.to_feature(cell.material))
            })
        } else {
            parcel.sites.feature_at(p, floor)
        }
    }
}

/// Parcels extend east of each north/south arterial and on either side of
/// its east/west crossing. The wide gap between districts ensures that a
/// chunk, even when a road is off the chunk grid, queries at most one district.
fn region_origin(seed: u64, p: Position, margin: i32) -> Option<Position> {
    let (ox, oy) = road_offsets(seed);
    let x = p.x - ox;
    let y = p.y - oy;
    let lx = (x + margin).rem_euclid(SPACING) - margin;
    let ly = (y + SPACING / 2).rem_euclid(SPACING) - SPACING / 2;
    if !(5 - margin..=96 + margin).contains(&lx) || ly.abs() > 32 + margin {
        return None;
    }
    Some(Position::new(p.x - lx, p.y - ly))
}

fn town_at(seed: u64, county: &County, p: Position, margin: i32) -> Option<Arc<ExpansionTown>> {
    let origin = region_origin(seed, p, margin)?;
    let key = (origin.x, origin.y);
    if let Some(town) = county.expansion_towns.towns.lock().unwrap().get(&key) {
        return town.clone();
    }
    let town = build_town(seed, county, origin).map(Arc::new);
    let mut cache = county.expansion_towns.towns.lock().unwrap();
    if cache.len() >= CACHE_SIZE {
        cache.clear();
    }
    cache.entry(key).or_insert(town).clone()
}

pub(in crate::world) fn town_for_chunk(
    seed: u64,
    county: &County,
    cx: i32,
    cy: i32,
) -> Option<Arc<ExpansionTown>> {
    let chunk = chunk_rect(cx, cy);
    let center = Position::new(chunk.min.x + CHUNK_SIZE / 2, chunk.min.y + CHUNK_SIZE / 2);
    let town = town_at(seed, county, center, CHUNK_SIZE / 2)?;
    town.parcels
        .iter()
        .any(|p| p.bounds.intersects(chunk))
        .then_some(town)
}

pub(super) fn tile(seed: u64, county: &County, p: Position) -> Option<Tile> {
    let town = town_at(seed, county, p, 0)?;
    Some(town.parcel_at(p)?.cells[p])
}

pub(super) fn height(seed: u64, county: &County, p: Position, raw: f32) -> Option<f32> {
    let town = town_at(seed, county, p, 0)?;
    // Pads are flat through the footprints. Blend toward natural terrain
    // along the parcel edges, and match the adjacent road at the front.
    let parcel = town.parcel_at(p)?;
    let bounds = parcel.bounds;
    let outside_pad =
        p.x == bounds.min.x || (parcel.front == CardinalDir::South && p.y == bounds.min.y);
    Some(if outside_pad {
        raw
    } else {
        parcel.foundation_z
    })
}

fn build_town(seed: u64, county: &County, origin: Position) -> Option<ExpansionTown> {
    let at = |x, y| Position::new(origin.x + x, origin.y + y);
    let center = at(48, 0);
    let roll = noise(seed, 0x4f55544552544f57, origin.x, origin.y);
    // City regions follow the broader urban field. The separate low roll
    // allows an occasional smaller town along a rural highway as well.
    let urban = value(seed, center.x, center.y, 256, 0x45585032);
    if urban <= 0.59 && !roll.is_multiple_of(12) {
        return None;
    }

    let mut frontages = Vec::new();
    for side in [CardinalDir::North, CardinalDir::South] {
        for (left, right) in [(5, 32), (35, 62), (68, 95)] {
            let (top, bottom, front_y, road_y) = if side == CardinalDir::North {
                (3, 30, 3, 2)
            } else {
                (-28, -1, -1, 0)
            };
            let bounds = GridRect::new(at(left, top), at(right, bottom));
            let x = (left + right) / 2;
            let frontage = Frontage {
                side,
                access: at(x, front_y),
            };
            let road = at(x, road_y);
            if suitable(seed, county, bounds, road) {
                frontages.push((bounds, frontage, road));
            }
        }
    }
    frontages.sort_unstable_by_key(|(b, _, _)| noise(seed, roll, b.min.x, b.min.y));
    if frontages.len() < 3 {
        return None;
    }

    let mut parcels = Vec::new();
    let fixtures = [
        Some(CountyFixture::GasStationLot),
        None,
        Some(
            [
                CountyFixture::CraftsmanLot,
                CountyFixture::ColonialLot,
                CountyFixture::DuplexLot,
            ][(roll % 3) as usize],
        ),
        Some(CountyFixture::GroceryLot),
    ];
    for ((bounds, frontage, road), fixture) in frontages.into_iter().zip(fixtures) {
        let (district, zone) = match fixture {
            None => (District::Hospital, ZoneKind::Civic),
            Some(fixture)
                if !matches!(
                    fixture,
                    CountyFixture::GasStationLot | CountyFixture::GroceryLot
                ) =>
            {
                (District::Residential, ZoneKind::Residential)
            }
            Some(_) => (District::City, ZoneKind::Commercial),
        };
        let lot = Lot {
            min: bounds.min,
            max: bounds.max,
            district,
            front: frontage.access,
        };
        let foundation_z = raw_height(seed, county, road.x, road.y);
        let mut cells = ParcelTiles::filled(
            lot,
            Tile {
                district,
                ground: if district == District::Residential {
                    Ground::Grass
                } else {
                    Ground::Pavement
                },
                ..Tile::default()
            },
        );
        cells[lot.front].feature = Feature::Path;
        let (plan, sites) = if let Some(fixture) = fixture {
            let mut plan = archetypes::plan_fixture(
                fixture,
                &ParcelContext {
                    seed,
                    bounds,
                    frontage,
                    zone,
                },
            )
            .ok()?;
            for structure in &mut plan.structures {
                structure.set_foundation(foundation_z);
            }
            apply_plan_ground(&plan, &mut cells, true);
            let mut sites = Sites::default();
            sites::populate_plan(seed, &plan, &mut sites);
            (Some(plan), sites)
        } else {
            (
                None,
                sites::generate(seed, &lot, 0, false, foundation_z, &mut cells),
            )
        };
        parcels.push(TownParcel {
            bounds,
            foundation_z,
            front: frontage.side,
            cells,
            plan,
            sites,
        });
    }
    Some(ExpansionTown { parcels })
}

fn suitable(seed: u64, county: &County, bounds: GridRect, road: Position) -> bool {
    // Leave the starter rim and its graded approach intact.
    let starter = GridRect::new(
        Position::new(-CHUNK_SIZE, -CHUNK_SIZE),
        Position::new(WORLD_SIZE + CHUNK_SIZE - 1, WORLD_SIZE + CHUNK_SIZE - 1),
    );
    let approach = base_tile(seed, county, road);
    if bounds.intersects(starter)
        || bounds.min.x < -WORLD_LIMIT
        || bounds.min.y < -WORLD_LIMIT
        || bounds.max.x >= WORLD_LIMIT
        || bounds.max.y >= WORLD_LIMIT
        || !approach.ground.is_road()
        || approach.water.is_some()
    {
        return false;
    }
    // A level pad must meet a gently graded section of road. Reject a
    // candidate near a bridge or steep starter spur rather than piling fill
    // across its frontage.
    let pad_z = raw_height(seed, county, road.x, road.y);
    if (bounds.min.x..=bounds.max.x)
        .any(|x| (raw_height(seed, county, x, road.y) - pad_z).abs() > 0.45)
    {
        return false;
    }
    (bounds.min.y..=bounds.max.y).all(|y| {
        (bounds.min.x..=bounds.max.x).all(|x| {
            let tile = base_tile(seed, county, Position::new(x, y));
            tile.ground.walkable() && !tile.ground.is_road() && tile.water.is_none()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_towns_have_distinct_destinations_with_road_access_and_chunk_ownership() {
        let mut house_types = std::collections::HashSet::new();
        for seed in [7, 42, 99, u64::MAX] {
            let world = World::new(seed);
            let town = (-32..0)
                .flat_map(|cy| (-32..32).map(move |cx| (cx, cy)))
                .find_map(|(cx, cy)| world.expansion_town(cx, cy))
                .unwrap_or_else(|| panic!("seed {seed} has no signed town"));
            let hospital = town
                .parcels
                .iter()
                .find_map(|p| p.sites.buildings.first())
                .unwrap();
            assert_eq!(hospital.kind, BuildingKind::Hospital);
            assert!(hospital.floors >= 2);
            assert!(
                hospital
                    .layout
                    .iter()
                    .any(|room| room.kind == RoomKind::Pharmacy)
            );
            assert!(
                town.plans()
                    .any(|p| p.structures.iter().any(|s| s.archetype == "gas_canopy"))
            );
            let house = town
                .plans()
                .find(|p| p.zone == ZoneKind::Residential)
                .unwrap();
            house_types.insert(house.structures[0].archetype);
            eprintln!(
                "seed {seed} hospital {:?}, house {:?}, gas {:?}",
                hospital.entry,
                house.structures[0].front_door,
                town.plans()
                    .flat_map(|p| &p.structures)
                    .find(|s| s.archetype == "gas_mart")
                    .unwrap()
                    .front_door
            );
            for parcel in &town.parcels {
                let (front, entry) = if let Some(plan) = &parcel.plan {
                    (plan.frontage.access, plan.structures[0].front_door)
                } else {
                    let building = &parcel.sites.buildings[0];
                    let y = if parcel.front == CardinalDir::North {
                        parcel.bounds.min.y
                    } else {
                        parcel.bounds.max.y
                    };
                    (
                        Position::new((parcel.bounds.min.x + parcel.bounds.max.x) / 2, y),
                        building.entry,
                    )
                };
                let (dx, dy) = parcel.front.inward();
                let road = Position::new(front.x - dx, front.y - dy);
                assert!(world.tile_at(road).unwrap().ground.is_road());
                assert!(world.walkable_at(front, 0));
                assert_eq!(world.tile_at(entry).unwrap().feature, Feature::Door);
                let a = world
                    .elevation_at(Vec2::new(road.x as f32, road.y as f32))
                    .unwrap();
                let b = world
                    .elevation_at(Vec2::new(front.x as f32, front.y as f32))
                    .unwrap();
                assert!((a - b).abs() < 0.3, "seed {seed} frontage at {front:?}");
            }
            let min_cx = hospital.min.x.div_euclid(CHUNK_SIZE);
            let max_cx = hospital.max.x.div_euclid(CHUNK_SIZE);
            let cy = hospital.entry.y.div_euclid(CHUNK_SIZE);
            assert!(min_cx < max_cx);
            for cx in [min_cx, max_cx] {
                assert!(world.expansion_sites(cx, cy).buildings.contains(hospital));
            }
        }
        assert!(
            house_types.len() > 1,
            "different seeds select different house layouts"
        );
    }
}
