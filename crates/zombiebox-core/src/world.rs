//! Immutable, seed-generated county baseline. A chunk is a window onto the
//! same plan regardless of the order in which a caller visits its neighbors.
pub mod archetypes;
pub mod blueprint;
mod dressing;
pub(crate) mod encounters;
mod expansion;
pub(crate) use expansion::ExpansionTown;
mod floorplan;
mod frontage;
pub mod furnish;
mod geography;
pub mod massing;
mod parcels;
use parcels::{ParcelTiles, Parcels};
mod relief;
pub mod roads;
pub(crate) mod scavengers;
mod sites;
pub mod town_planner;
mod vehicles;
pub use archetypes::CountyFixture;
pub use blueprint::{
    BlueprintCell, BlueprintGrid, BlueprintKind, BlueprintPropPlacement, BlueprintSignPlacement,
    CardinalDir, CompoundPlanner, DoorIntent, DoorKind, FitError, Frontage, GridRect, LocalCell,
    LocalPlacementKey, LocalPropOffset, LotTransform, ParcelContext, ParcelId, ParcelPlan,
    PlacedStructure, PlacementId, PlacementStrategy, PlannedProp, RoomMeta, RuleKey,
    StructureContext, StructureGenerator, StructureId, WallPreference, ZoneKind,
};
pub use frontage::{FrontageConnector, FrontageSlot, FrontageUse};
pub use relief::NaturalTerrainSample;
pub use sites::*;
#[cfg(test)]
pub(crate) use vehicles::MOTORCYCLE_SLOTS;
pub(crate) use vehicles::{MotorcycleSpawn, motorcycle_spawns};

use crate::spatial::{
    CHUNK_VERTICES, TerrainGrid, TerrainSample, TerrainTriangle, Vec2, Vec3, WATER_SURFACE_Z,
    sample_quad_00_11,
};
use std::sync::Arc;

pub const CHUNK_SIZE: i32 = 16;
pub const CHUNKS_PER_SIDE: i32 = 32;
pub const WORLD_SIZE: i32 = CHUNK_SIZE * CHUNKS_PER_SIDE;
/// Supported signed tile coordinates are [-WORLD_LIMIT, WORLD_LIMIT).
/// The corresponding corner-vertex range includes WORLD_LIMIT.
pub const WORLD_LIMIT: i32 = 1 << 18;
pub use town_planner::{BridgeSpan, RoadClass, RoadJunction, TownMorphology};

pub const GENERATOR_VERSION: u32 = 6;
const LEGACY_WORLD_NOISE_VERSION: u64 = 2;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Position {
    pub x: i32,
    pub y: i32,
}

impl Position {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    pub(crate) fn distance(self, other: Self) -> u32 {
        self.x.abs_diff(other.x) + self.y.abs_diff(other.y)
    }

    fn index(self) -> Option<usize> {
        ((0..WORLD_SIZE).contains(&self.x) && (0..WORLD_SIZE).contains(&self.y))
            .then(|| (self.y * WORLD_SIZE + self.x) as usize)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Default)]
pub enum District {
    Residential,
    City,
    Hospital,
    Police,
    #[default]
    Farm,
    MilitaryBase,
    Woods,
}

impl District {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Residential => "Residential",
            Self::City => "Downtown",
            Self::Hospital => "Hospital",
            Self::Police => "Police",
            Self::Farm => "Countryside",
            Self::MilitaryBase => "Army Base",
            Self::Woods => "Woods",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Default)]
pub enum Ground {
    Road,
    Street,
    Trail,
    Bridge,
    #[default]
    Grass,
    Pavement,
    Field,
    Gravel,
    Forest,
    Mountain,
    River,
    Lake,
}

impl Ground {
    pub fn is_road(self) -> bool {
        matches!(self, Self::Road | Self::Street | Self::Trail | Self::Bridge)
    }

    pub fn walkable(self) -> bool {
        !matches!(self, Self::Mountain | Self::River | Self::Lake)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Water {
    River,
    Lake,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub struct Tile {
    pub ground: Ground,
    pub district: District,
    pub elevation: u8,
    /// Original water body, including the channel beneath bridge decks.
    pub water: Option<Water>,
    pub feature: Feature,
    /// Initial ground-floor cache. Upper floors are recorded in the site's loot.
    pub cache: bool,
}

impl Tile {
    pub fn walkable(self) -> bool {
        self.ground.walkable() && self.feature.walkable()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum LandmarkKind {
    Residential,
    Downtown,
    Hospital,
    Police,
    ArmyBase,
    Cabin,
    Lake,
    Mountain,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Landmark {
    pub kind: LandmarkKind,
    pub entrance: Position,
}

/// Inclusive parcel with a designated public frontage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Lot {
    min: Position,
    max: Position,
    district: District,
    front: Position,
}

/// Buildings intersecting this chunk, and spawn sites owned by it on any floor.
#[derive(Debug, Default)]
pub struct ChunkSites<'a> {
    pub buildings: Vec<&'a Building>,
    /// Authored Phase 3 structures that intersect this chunk but materialize
    /// through the blueprint path instead of the legacy site path.
    pub structures: Vec<&'a PlacedStructure>,
    pub loot: Vec<&'a LootSite>,
    pub infected: Vec<&'a InfectedSite>,
}

/// Type of a small discoverable expansion encounter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExpansionEncounterKind {
    ForestCamp,
    MountainCache,
    CityBlock,
    RuralCamp,
}

#[derive(Debug)]
struct County {
    tiles: Vec<Tile>,
    landmarks: Vec<Landmark>,
    parcels: Parcels,
    terrain: TerrainGrid,
    spawn: Position,
    fixture: CountyFixture,
    town: Option<town_planner::TownPlan>,
    road_layout: Option<roads::RoadLayout>,
    expansion_towns: expansion::TownCache,
    expansion_samples: expansion::SampleCache,
}

#[derive(Clone, Debug)]
pub struct World {
    seed: u64,
    // The original encounter uses its authored grid as a low-cost backdrop.
    // Only the two fixed encounter constructors use this variant.
    county: Option<Arc<County>>,
    expanding: bool,
}

impl World {
    /// Default highway-ribbon county with all five furnished house families.
    pub fn new(seed: u64) -> Self {
        let mut world = Self::with_fixture(seed, CountyFixture::ResidentialStreet);
        world.expanding = true;
        world.open_exits();
        world
    }

    /// Select the generation fixture explicitly. `ResidentialStreet` uses
    /// highway-ribbon geography. Individual building fixtures and `None`
    /// keep the legacy geography for repeatable comparisons.
    pub fn with_fixture(seed: u64, fixture: CountyFixture) -> Self {
        Self::generate(seed, fixture, fixture == CountyFixture::ResidentialStreet)
    }

    fn generate(seed: u64, fixture: CountyFixture, ribbon: bool) -> Self {
        let mut tiles = vec![Tile::default(); (WORLD_SIZE * WORLD_SIZE) as usize];
        let (landmarks, mut lots, meta, ribbon) = if ribbon {
            let (landmarks, lots, meta, natural, mut town) =
                geography::generate_ribbon(seed, &mut tiles);
            town.frontages = frontage::reserve(seed, &town, &natural, &tiles, &lots);
            (landmarks, lots, meta, Some((natural, town)))
        } else {
            let (landmarks, lots, meta) = geography::generate_with_meta(seed, &mut tiles, false);
            (landmarks, lots, meta, None)
        };
        let mut retail_lots = Vec::new();
        if let Some((_, town)) = &ribbon {
            for fixture in [CountyFixture::GasStationLot, CountyFixture::GroceryLot] {
                for slot in town
                    .frontages
                    .iter()
                    .filter(|s| s.use_hint == frontage::FrontageUse::Commercial)
                {
                    if retail_lots.iter().any(|(lot, _): &(Lot, CountyFixture)| {
                        blueprint::GridRect::new(lot.min, lot.max).intersects(slot.bounds)
                    }) {
                        continue;
                    }
                    let lot = Lot {
                        min: slot.bounds.min,
                        max: slot.bounds.max,
                        district: District::City,
                        front: slot.connector.frontage,
                    };
                    let context = archetypes::ParcelContext {
                        seed,
                        bounds: slot.bounds,
                        frontage: blueprint::Frontage {
                            side: slot.side,
                            access: slot.connector.frontage,
                        },
                        zone: blueprint::ZoneKind::Commercial,
                    };
                    if archetypes::plan_fixture(fixture, &context).is_err() {
                        continue;
                    }
                    let a = slot.connector.road;
                    let b = slot.connector.frontage;
                    for y in a.y.min(b.y)..=a.y.max(b.y) {
                        for x in a.x.min(b.x)..=a.x.max(b.x) {
                            let pos = Position::new(x, y);
                            if pos == b {
                                continue;
                            } // Parcel paving owns the frontage tile.
                            let tile = &mut tiles[pos.index().unwrap()];
                            if !tile.ground.is_road() {
                                tile.ground = Ground::Trail;
                            }
                        }
                    }
                    lots.push(lot);
                    retail_lots.push((lot, fixture));
                    break;
                }
            }
        }
        let spawn = landmarks
            .iter()
            .find(|l| l.kind == LandmarkKind::Residential)
            .expect("county has a residential entrance")
            .entrance;
        let mut parcels = Parcels::new(seed, lots, spawn, fixture, &tiles, &retail_lots);
        let planned = parcels.planned_pads(seed, &tiles);
        let pads: Vec<_> = planned.iter().map(|(_, pad)| *pad).collect();
        let (terrain, foundations, town) = if let Some((natural, mut town)) = ribbon {
            let (terrain, foundations) = relief::generate_ribbon(&tiles, &pads, natural, &town);
            for slot in &mut town.frontages {
                let [a, _, _, d] = terrain.quad(slot.connector.road).expect("fronting road");
                let road_z = (a + d) * 0.5;
                let run = slot.connector.road.distance(slot.connector.frontage) as f32;
                let max_rise = 0.12 * run;
                slot.foundation_z = (0.7 * road_z + 0.3 * slot.foundation_z)
                    .clamp(road_z - max_rise, road_z + max_rise);
            }
            (terrain, foundations, Some(town))
        } else {
            let (terrain, foundations) = relief::generate(seed, &tiles, &meta, &pads);
            (terrain, foundations, None)
        };
        for ((parcel_idx, _), foundation_z) in planned.into_iter().zip(foundations) {
            parcels.set_foundation(parcel_idx, foundation_z);
        }
        let road_layout = town.as_ref().map(|town| {
            let mut layout = roads::RoadLayout::build(town, &tiles);
            let effective: Vec<_> = (0..WORLD_SIZE)
                .flat_map(|y| (0..WORLD_SIZE).map(move |x| Position::new(x, y)))
                .map(|p| parcels.tile_at(p, p.index().unwrap(), seed, &tiles))
                .collect();
            roads::roadside::populate(&mut layout, &effective, &landmarks, seed, |p| {
                p.distance(spawn) <= 3
                    || p.index()
                        .and_then(|i| parcels.feature_at(p, i, 0, seed, &tiles))
                        .is_some_and(|f| f != Feature::Empty)
            });
            layout
        });
        Self {
            seed,
            expanding: false,
            county: Some(Arc::new(County {
                tiles,
                landmarks,
                parcels,
                terrain,
                spawn,
                fixture,
                town,
                road_layout,
                expansion_towns: expansion::TownCache::default(),
                expansion_samples: expansion::SampleCache::default(),
            })),
        }
    }

    /// Cut graded road connections through the starter county's mountain rim.
    fn open_exits(&mut self) {
        let Some(county) = self.county.as_mut().and_then(Arc::get_mut) else {
            return;
        };
        // The exit's grading skirt can reach a foundation even when the road clears it.
        let grid_side = WORLD_SIZE + 1;
        let mut foundation_vertices = vec![false; (grid_side * grid_side) as usize];
        for (_, pad) in county.parcels.planned_pads(self.seed, &county.tiles) {
            for y in pad.min.y..=pad.max.y + 1 {
                let start = (y * grid_side + pad.min.x) as usize;
                let end = (y * grid_side + pad.max.x + 1) as usize;
                foundation_vertices[start..=end].fill(true);
            }
        }
        for side in 0..4 {
            let tile_pos = |x: i32, y: i32| match side {
                0 => Position::new(x, y),
                1 => Position::new(WORLD_SIZE - 1 - x, y),
                2 => Position::new(y, x),
                _ => Position::new(y, WORLD_SIZE - 1 - x),
            };
            let vertex_pos = |x: i32, y: i32| match side {
                0 => Position::new(x, y),
                1 => Position::new(WORLD_SIZE - x, y),
                2 => Position::new(y, x),
                _ => Position::new(y, WORLD_SIZE - x),
            };
            let mut exit = None;
            'search: for x in (1..WORLD_SIZE - 1).rev() {
                for y in 3..WORLD_SIZE - 3 {
                    let p = tile_pos(x, y);
                    let anchor =
                        county
                            .parcels
                            .tile_at(p, p.index().unwrap(), self.seed, &county.tiles);
                    if !anchor.ground.is_road() || anchor.water.is_some() {
                        continue;
                    }
                    if !(y - 1..=y + 1).all(|py| {
                        let q = tile_pos(x, py);
                        let t =
                            county
                                .parcels
                                .tile_at(q, q.index().unwrap(), self.seed, &county.tiles);
                        t.ground.is_road() && t.water.is_none()
                    }) {
                        continue;
                    }
                    let clear = (x + 1..WORLD_SIZE).all(|px| {
                        (y - 1..=y + 1).all(|py| {
                            let q = tile_pos(px, py);
                            let t = county.parcels.tile_at(
                                q,
                                q.index().unwrap(),
                                self.seed,
                                &county.tiles,
                            );
                            t.water.is_none()
                                && matches!(
                                    t.feature,
                                    Feature::Empty | Feature::Tree | Feature::Path
                                )
                        })
                    });
                    if clear {
                        exit = Some((x, y));
                        break 'search;
                    }
                }
            }
            let Some((start, y)) = exit else {
                continue;
            };
            let mut exit_tiles = Vec::new();
            for x in start + 1..WORLD_SIZE {
                for py in y - 1..=y + 1 {
                    exit_tiles.push(tile_pos(x, py));
                    let tile = &mut county.tiles[tile_pos(x, py).index().unwrap()];
                    tile.ground = Ground::Road;
                    tile.feature = Feature::Empty;
                }
            }
            if let Some(layout) = county.road_layout.as_mut() {
                layout.add_exit(tile_pos(start, y), tile_pos(WORLD_SIZE - 1, y), &exit_tiles);
            }
            let mut heights = Vec::with_capacity(foundation_vertices.len());
            for gy in 0..=WORLD_SIZE {
                for gx in 0..=WORLD_SIZE {
                    let original = county.terrain.grid_height(gx, gy).unwrap();
                    if foundation_vertices[heights.len()] {
                        heights.push(original);
                        continue;
                    }
                    let (along, across) = match side {
                        0 => (gx, gy),
                        1 => (WORLD_SIZE - gx, gy),
                        2 => (gy, gx),
                        _ => (WORLD_SIZE - gy, gx),
                    };
                    let lateral = ((across - y).abs() - 2).max(0) as f32;
                    let blend = if along < start {
                        0.0
                    } else {
                        (1.0 - lateral / 8.0).clamp(0.0, 1.0)
                    };
                    let anchor = vertex_pos(start, across);
                    let z = county.terrain.grid_height(anchor.x, anchor.y).unwrap();
                    heights.push(original * (1.0 - blend) + z * blend);
                }
            }
            let mut bridges = std::collections::HashMap::new();
            for gy in 0..WORLD_SIZE {
                for gx in 0..WORLD_SIZE {
                    let p = Position::new(gx, gy);
                    if let Some(quad) = county.terrain.bridge_quad(p) {
                        bridges.insert(p, quad);
                    }
                }
            }
            county.terrain = TerrainGrid::new(heights.into_boxed_slice(), bridges);
        }
    }

    pub fn road_layout(&self) -> Option<&roads::RoadLayout> {
        self.county.as_ref()?.road_layout.as_ref()
    }

    /// Immutable road geometry and reserved frontage for a ribbon county.
    pub fn town_plan(&self) -> Option<&town_planner::TownPlan> {
        self.county.as_ref()?.town.as_ref()
    }

    pub fn birch_street(seed: u64) -> Self {
        Self {
            seed,
            county: None,
            expanding: false,
        }
    }

    pub fn fixture(&self) -> CountyFixture {
        self.county
            .as_ref()
            .map_or(CountyFixture::None, |c| c.fixture)
    }

    /// The primary authored parcel plan. Returns `None` with legacy generation.
    pub fn fixture_plan(&self) -> Option<&ParcelPlan> {
        self.county.as_ref()?.parcels.fixture_plan()
    }

    /// All selected fixture parcels in stable county parcel order.
    pub fn fixture_plans(&self) -> Vec<&ParcelPlan> {
        self.county
            .as_ref()
            .map_or_else(Vec::new, |c| c.parcels.fixture_plans().collect())
    }

    pub(crate) fn fixture_plans_iter(&self) -> impl Iterator<Item = &ParcelPlan> {
        self.county.iter().flat_map(|c| c.parcels.fixture_plans())
    }

    #[inline]
    pub fn is_flat(&self) -> bool {
        self.county.is_none()
    }

    pub fn is_expanding(&self) -> bool {
        self.expanding
    }

    pub fn contains_tile(&self, p: Position) -> bool {
        p.index().is_some()
            || (self.expanding
                && (-WORLD_LIMIT..WORLD_LIMIT).contains(&p.x)
                && (-WORLD_LIMIT..WORLD_LIMIT).contains(&p.y))
    }

    pub fn contains_chunk(&self, cx: i32, cy: i32) -> bool {
        if !self.expanding {
            return (0..CHUNKS_PER_SIDE).contains(&cx) && (0..CHUNKS_PER_SIDE).contains(&cy);
        }
        let limit = WORLD_LIMIT / CHUNK_SIZE;
        (-limit..limit).contains(&cx) && (-limit..limit).contains(&cy)
    }

    fn resolve_cell(&self, xy: Vec2) -> Option<(Position, f32, f32)> {
        let max = WORLD_SIZE as f32 - 0.5;
        if !xy.x.is_finite()
            || !xy.y.is_finite()
            || (!self.expanding && xy.x < -0.5)
            || (!self.expanding && xy.x > max)
            || (!self.expanding && xy.y < -0.5)
            || (!self.expanding && xy.y > max)
        {
            return None;
        }
        let gx_f = xy.x + 0.5;
        let gy_f = xy.y + 0.5;
        let tx = if self.expanding {
            gx_f.floor() as i32
        } else {
            (gx_f.floor() as i32).clamp(0, WORLD_SIZE - 1)
        };
        let ty = if self.expanding {
            gy_f.floor() as i32
        } else {
            (gy_f.floor() as i32).clamp(0, WORLD_SIZE - 1)
        };
        if !self.contains_tile(Position::new(tx, ty)) {
            return None;
        }
        let u = (gx_f - tx as f32).clamp(0.0, 1.0);
        let v = (gy_f - ty as f32).clamp(0.0, 1.0);
        Some((Position::new(tx, ty), u, v))
    }

    pub fn grid_height(&self, gx: i32, gy: i32) -> Option<f32> {
        if self.expanding
            && (!(-WORLD_LIMIT..=WORLD_LIMIT).contains(&gx)
                || !(-WORLD_LIMIT..=WORLD_LIMIT).contains(&gy))
        {
            return None;
        }
        if !(0..=WORLD_SIZE).contains(&gx) || !(0..=WORLD_SIZE).contains(&gy) {
            return self
                .expanding
                .then(|| expansion::height(self.seed, self.county.as_ref().unwrap(), gx, gy));
        }
        Some(self.county.as_ref().map_or(0.0, |c| {
            c.terrain
                .grid_height(gx, gy)
                .expect("validated grid vertex")
        }))
    }

    pub fn grid_normal(&self, gx: i32, gy: i32) -> Option<Vec3> {
        if self.expanding
            && (!(-WORLD_LIMIT..=WORLD_LIMIT).contains(&gx)
                || !(-WORLD_LIMIT..=WORLD_LIMIT).contains(&gy))
        {
            return None;
        }
        if !(0..=WORLD_SIZE).contains(&gx) || !(0..=WORLD_SIZE).contains(&gy) {
            if !self.expanding {
                return None;
            }
            return Some(expansion::normal(
                self.seed,
                self.county.as_ref().unwrap(),
                gx,
                gy,
            ));
        }
        Some(self.county.as_ref().map_or(Vec3::Z, |c| {
            c.terrain
                .grid_normal(gx, gy)
                .expect("validated grid vertex")
        }))
    }

    pub fn terrain_quad(&self, p: Position) -> Option<[f32; 4]> {
        if p.index().is_none() {
            if !self.contains_tile(p) {
                return None;
            }
            return Some(expansion::terrain_quad(
                self.seed,
                self.county.as_ref().unwrap(),
                p,
            ));
        }
        Some(
            self.county
                .as_ref()
                .map_or([0.0; 4], |c| c.terrain.quad(p).expect("validated tile")),
        )
    }

    pub fn water_level_at(&self, p: Position) -> Option<f32> {
        self.tile_at(p)?.water.map(|_| WATER_SURFACE_Z)
    }

    pub fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
        let (tile, u, v) = self.resolve_cell(xy)?;
        let Some(_county) = &self.county else {
            let triangle = if u >= v {
                TerrainTriangle::LowerRight
            } else {
                TerrainTriangle::UpperLeft
            };
            return Some(TerrainSample {
                z: 0.0,
                normal: Vec3::Z,
                tile,
                water_z: None,
                triangle,
            });
        };
        let [z00, z10, z01, z11] = self.terrain_quad(tile)?;
        let (z, normal, triangle) = sample_quad_00_11(z00, z10, z01, z11, u, v);
        Some(TerrainSample {
            z,
            normal,
            tile,
            water_z: self.water_level_at(tile),
            triangle,
        })
    }

    #[inline]
    pub fn elevation_at(&self, xy: Vec2) -> Option<f32> {
        self.terrain_at(xy).map(|s| s.z)
    }

    #[inline]
    pub fn normal_at(&self, xy: Vec2) -> Option<Vec3> {
        self.terrain_at(xy).map(|s| s.normal)
    }

    #[inline]
    pub fn bridge_quad(&self, p: Position) -> Option<[f32; 4]> {
        if p.index().is_none() {
            if self.tile_at(p)?.ground != Ground::Bridge {
                return None;
            }
            let bed = self.terrain_quad(p)?;
            return Some(bed.map(|z| z.max(0.5)));
        }
        self.county.as_ref()?.terrain.bridge_quad(p)
    }

    pub fn bridge_deck_at(&self, xy: Vec2) -> Option<TerrainSample> {
        let (tile, u, v) = self.resolve_cell(xy)?;
        let [z00, z10, z01, z11] = self.bridge_quad(tile)?;
        let (z, normal, triangle) = sample_quad_00_11(z00, z10, z01, z11, u, v);
        Some(TerrainSample {
            z,
            normal,
            tile,
            water_z: self.water_level_at(tile),
            triangle,
        })
    }

    /// Row-major `17 x 17` chunk corner elevations, indexed `[ly][lx]`.
    pub fn chunk_heights(
        &self,
        cx: i32,
        cy: i32,
    ) -> Option<[[f32; CHUNK_VERTICES]; CHUNK_VERTICES]> {
        if !self.contains_chunk(cx, cy) {
            return None;
        }
        Some(std::array::from_fn(|ly| {
            let gy = cy * CHUNK_SIZE + ly as i32;
            std::array::from_fn(|lx| {
                self.grid_height(cx * CHUNK_SIZE + lx as i32, gy)
                    .expect("validated chunk vertex")
            })
        }))
    }

    /// Row-major `17 x 17` chunk corner smooth normals, indexed `[ly][lx]`.
    pub fn chunk_normals(
        &self,
        cx: i32,
        cy: i32,
    ) -> Option<[[Vec3; CHUNK_VERTICES]; CHUNK_VERTICES]> {
        if !self.contains_chunk(cx, cy) {
            return None;
        }
        Some(std::array::from_fn(|ly| {
            let gy = cy * CHUNK_SIZE + ly as i32;
            std::array::from_fn(|lx| {
                self.grid_normal(cx * CHUNK_SIZE + lx as i32, gy)
                    .expect("validated chunk vertex")
            })
        }))
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    pub fn spatial(&self) -> crate::spatial::WorldSpatialView<'_> {
        crate::spatial::WorldSpatialView::new(self)
    }

    pub fn wake_position(&self) -> Position {
        self.county
            .as_ref()
            .map_or_else(|| self.fixture_cache(8, 16), |c| c.spawn)
    }

    pub fn landmarks(&self) -> &[Landmark] {
        self.county.as_ref().map_or(&[], |c| &c.landmarks)
    }

    pub fn sites(&self) -> Option<&Sites> {
        self.county
            .as_ref()
            .map(|c| c.parcels.sites(self.seed, &c.tiles))
    }

    /// Resolve only the parcels intersecting this 16 × 16 chunk. Individual
    /// spawn sites belong to exactly one chunk, even when a building spans several.
    pub fn chunk_sites(&self, cx: i32, cy: i32) -> Option<ChunkSites<'_>> {
        if !self.contains_chunk(cx, cy) {
            return None;
        }
        if !(0..CHUNKS_PER_SIDE).contains(&cx) || !(0..CHUNKS_PER_SIDE).contains(&cy) {
            return Some(ChunkSites::default());
        }
        let min = Position::new(cx * CHUNK_SIZE, cy * CHUNK_SIZE);
        let max = Position::new(min.x + CHUNK_SIZE - 1, min.y + CHUNK_SIZE - 1);
        Some(self.county.as_ref().map_or_else(ChunkSites::default, |c| {
            c.parcels.chunk_sites(min, max, self.seed, &c.tiles)
        }))
    }

    pub(crate) fn expansion_town(&self, cx: i32, cy: i32) -> Option<Arc<ExpansionTown>> {
        if !self.expanding
            || !self.contains_chunk(cx, cy)
            || ((0..CHUNKS_PER_SIDE).contains(&cx) && (0..CHUNKS_PER_SIDE).contains(&cy))
        {
            return None;
        }
        expansion::town_for_chunk(self.seed, self.county.as_ref()?, cx, cy)
    }

    pub fn expansion_encounter(&self, cx: i32, cy: i32) -> Option<ExpansionEncounterKind> {
        if !self.expanding
            || !self.contains_chunk(cx, cy)
            || ((0..CHUNKS_PER_SIDE).contains(&cx) && (0..CHUNKS_PER_SIDE).contains(&cy))
        {
            return None;
        }
        expansion::kind(self.seed, self.county.as_ref().unwrap(), cx, cy)
    }

    /// Resolve expansion buildings intersecting the chunk and spawns owned by it.
    pub fn expansion_sites(&self, cx: i32, cy: i32) -> Sites {
        if !self.expanding
            || !self.contains_chunk(cx, cy)
            || ((0..CHUNKS_PER_SIDE).contains(&cx) && (0..CHUNKS_PER_SIDE).contains(&cy))
        {
            return Sites::default();
        }
        expansion::sites(self.seed, self.county.as_ref().unwrap(), cx, cy)
    }

    pub fn walkable_at(&self, p: Position, floor: u8) -> bool {
        if floor == 0 {
            return self.tile_at(p).is_some_and(Tile::walkable);
        }
        self.authored_feature_at(p, floor)
            .is_some_and(|f| f != Feature::Empty && f.walkable())
    }

    pub(crate) fn authored_feature_at(&self, p: Position, floor: u8) -> Option<Feature> {
        if let Some(i) = p.index() {
            let c = self.county.as_ref()?;
            c.parcels.feature_at(p, i, floor, self.seed, &c.tiles)
        } else {
            let town =
                self.expansion_town(p.x.div_euclid(CHUNK_SIZE), p.y.div_euclid(CHUNK_SIZE))?;
            town.feature_at(p, floor)
        }
    }

    pub fn district_at(&self, p: Position) -> Option<District> {
        Some(self.tile_at(p)?.district)
    }

    pub fn tile_at(&self, p: Position) -> Option<Tile> {
        let Some(index) = p.index() else {
            return self
                .contains_tile(p)
                .then(|| expansion::tile(self.seed, self.county.as_ref().unwrap(), p));
        };
        if let Some(county) = &self.county {
            return Some(county.parcels.tile_at(p, index, self.seed, &county.tiles));
        }
        // Preserve the original residential fixture's road alignment and scatter
        // across the native camera apron as well as the headless encounter.
        let ground = if p.x % CHUNK_SIZE == 8 || p.y % CHUNK_SIZE == 8 {
            Ground::Road
        } else if fixture_hash(self.seed, p.x, p.y).is_multiple_of(8) {
            Ground::Gravel
        } else {
            Ground::Grass
        };
        Some(Tile {
            ground,
            district: District::Residential,
            cache: p == self.fixture_cache(p.x / CHUNK_SIZE, p.y / CHUNK_SIZE),
            ..Tile::default()
        })
    }

    /// Row-major baseline tiles, indexed by local y then local x.
    pub fn chunk(
        &self,
        cx: i32,
        cy: i32,
    ) -> Option<[[Tile; CHUNK_SIZE as usize]; CHUNK_SIZE as usize]> {
        if !self.contains_chunk(cx, cy) {
            return None;
        }
        Some(std::array::from_fn(|y| {
            std::array::from_fn(|x| {
                self.tile_at(Position::new(
                    cx * CHUNK_SIZE + x as i32,
                    cy * CHUNK_SIZE + y as i32,
                ))
                .expect("validated chunk coordinates")
            })
        }))
    }

    fn fixture_cache(&self, cx: i32, cy: i32) -> Position {
        let offset = 1 + (fixture_hash(self.seed, cx, cy) % 14) as i32;
        Position::new(cx * CHUNK_SIZE + offset, cy * CHUNK_SIZE + 8)
    }
}

fn fixture_hash(seed: u64, x: i32, y: i32) -> u64 {
    let packed = (u64::from(x as u32) << 32) | u64::from(y as u32);
    crate::mix64(seed ^ packed)
}

/// Dedicated deterministic hash stream for vehicle roster tie-breaks.
pub(crate) fn noise_for_vehicles(seed: u64, key: u64) -> u64 {
    crate::mix64(seed ^ 0x6d6f_746f_7263_7963 ^ key)
}

fn noise(seed: u64, domain: u64, x: i32, y: i32) -> u64 {
    let stream = crate::mix64(domain.wrapping_add(LEGACY_WORLD_NOISE_VERSION << 32));
    fixture_hash(seed ^ stream, x, y)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ribbon_plan_is_independent_of_furnished_building_templates() {
        for seed in [7, 42] {
            let furnished = World::new(seed);
            let plain = World::generate(seed, CountyFixture::None, true);
            assert!(!furnished.fixture_plans().is_empty());
            assert!(plain.fixture_plans().is_empty());
            assert_eq!(
                furnished.town_plan().unwrap().canonical_hash(),
                plain.town_plan().unwrap().canonical_hash(),
                "seed {seed}"
            );
        }
    }
}

#[cfg(test)]
mod expansion_tests {
    use super::*;

    #[test]
    fn signed_expansion_is_deterministic_and_fixtures_remain_bounded() {
        let a = World::new(42);
        let b = World::new(42);
        let fixture = World::with_fixture(42, CountyFixture::ResidentialStreet);
        assert!(a.is_expanding());
        assert!(!fixture.is_expanding());
        assert!(!fixture.contains_tile(Position::new(-1, 10)));
        assert!(a.contains_tile(Position::new(-WORLD_LIMIT, WORLD_LIMIT - 1)));
        assert!(!a.contains_tile(Position::new(WORLD_LIMIT, 0)));
        assert!(!a.contains_tile(Position::new(i32::MIN, 0)));
        assert!(!a.contains_chunk(i32::MAX, 0));
        assert!(a.grid_normal(WORLD_LIMIT, -WORLD_LIMIT).is_some());
        assert!(a.grid_height(WORLD_LIMIT + 1, 0).is_none());
        for (cx, cy) in [(-7, -3), (-1, 8), (32, 10), (81, -33)] {
            assert!(a.contains_chunk(cx, cy));
            assert_eq!(a.chunk(cx, cy), b.chunk(cx, cy));
            assert_eq!(a.expansion_sites(cx, cy), b.expansion_sites(cx, cy));
            assert_eq!(a.chunk_heights(cx, cy), b.chunk_heights(cx, cy));
        }
        assert_eq!(a.wake_position(), fixture.wake_position());
    }

    #[test]
    fn terrain_and_corridors_join_across_signed_chunk_and_starter_edges() {
        let world = World::new(42);
        for (cx, cy) in [(-2, -1), (-1, 10), (31, 9), (32, 9), (64, -16)] {
            let left = world.chunk_heights(cx, cy).unwrap();
            let right = world.chunk_heights(cx + 1, cy).unwrap();
            for y in 0..CHUNK_VERTICES {
                assert_eq!(left[y][16], right[y][0]);
            }
        }
        let bridge_x = (-2000..-1000)
            .find(|&x| world.tile_at(Position::new(x, 83)).unwrap().ground == Ground::Bridge)
            .unwrap();
        for y in [80, 86] {
            let deck = world
                .bridge_quad(Position::new(bridge_x, if y == 80 { 80 } else { 85 }))
                .unwrap();
            let edge = world.grid_height(bridge_x, y).unwrap();
            let deck_edge = if y == 80 { deck[0] } else { deck[2] };
            assert!((edge - deck_edge).abs() < 0.01);
        }
        for x in [-1025, -1024, -1, 512, 1023, 1024] {
            for y in -256..0 {
                let p = Position::new(x, y);
                if world.tile_at(p).unwrap().ground == Ground::Bridge {
                    let bed = world.terrain_quad(p).unwrap();
                    let deck = world.bridge_quad(p).unwrap();
                    for i in 0..4 {
                        assert!(deck[i] >= bed[i]);
                        assert!(deck[i] >= 0.5);
                    }
                }
            }
        }
    }

    #[test]
    fn lake_bridges_meet_adjacent_road_quads() {
        let world = World::new(42);
        let mut checked = 0;
        for y in -1500..-1150 {
            for x in 600..1000 {
                let p = Position::new(x, y);
                let tile = world.tile_at(p).unwrap();
                if tile.ground != Ground::Bridge || tile.water != Some(Water::Lake) {
                    continue;
                }
                let deck = world.bridge_quad(p).unwrap();
                for (dx, dy, a, b) in [
                    (1, 0, [1, 3], [0, 2]),
                    (-1, 0, [0, 2], [1, 3]),
                    (0, 1, [2, 3], [0, 1]),
                    (0, -1, [0, 1], [2, 3]),
                ] {
                    let q = Position::new(x + dx, y + dy);
                    if world.tile_at(q).unwrap().ground != Ground::Road {
                        continue;
                    }
                    let road = world.terrain_quad(q).unwrap();
                    for i in 0..2 {
                        assert!(
                            (deck[a[i]] - road[b[i]]).abs() < 0.01,
                            "bridge {p:?}, road {q:?}"
                        );
                    }
                    checked += 1;
                }
            }
        }
        assert!(
            checked > 0,
            "reference area must contain a lake-road crossing"
        );
    }

    #[test]
    fn starter_has_graded_road_exits_on_all_sides() {
        for seed in [42, 7, u64::MAX] {
            let w = World::new(seed);
            for side in 0..4 {
                let pairs = (3..WORLD_SIZE - 3).map(|n| match side {
                    0 => (Position::new(511, n), Position::new(512, n)),
                    1 => (Position::new(0, n), Position::new(-1, n)),
                    2 => (Position::new(n, 511), Position::new(n, 512)),
                    _ => (Position::new(n, 0), Position::new(n, -1)),
                });
                let (a, _) = pairs
                    .filter(|(a, b)| {
                        w.tile_at(*a).unwrap().ground.is_road()
                            && w.tile_at(*a).unwrap().walkable()
                            && w.tile_at(*b).unwrap().ground.is_road()
                            && w.tile_at(*b).unwrap().walkable()
                    })
                    .find(|(_, b)| {
                        let d = match side {
                            0 => (1, 0),
                            1 => (-1, 0),
                            2 => (0, 1),
                            _ => (0, -1),
                        };
                        (0..8).all(|i| {
                            let p = Position::new(b.x + d.0 * i, b.y + d.1 * i);
                            let t = w.tile_at(p).unwrap();
                            if !t.walkable() || !t.ground.is_road() {
                                return false;
                            }
                            let q = w.terrain_quad(p).unwrap();
                            q.into_iter().fold(f32::NEG_INFINITY, f32::max)
                                - q.into_iter().fold(f32::INFINITY, f32::min)
                                < 0.5
                        })
                    })
                    .unwrap_or_else(|| panic!("seed {seed}, side {side} lacks a graded exit"));
                eprintln!("seed {seed} side {side}: {},{}", a.x, a.y);
            }
        }
    }

    #[test]
    fn reference_expansion_has_variety_and_nearby_encounters() {
        let world = World::new(42);
        let mut first = None;
        let mut types = [None; 4];
        let mut lake = None;
        let mut mountain = None;
        for cy in -32..64 {
            for cx in -32..64 {
                if let Some(kind) = world.expansion_encounter(cx, cy) {
                    let idx = match kind {
                        ExpansionEncounterKind::ForestCamp => 0,
                        ExpansionEncounterKind::MountainCache => 1,
                        ExpansionEncounterKind::CityBlock => 2,
                        ExpansionEncounterKind::RuralCamp => 3,
                    };
                    let dist = |v: i32| if v < 0 { -v } else { (v - 31).max(0) };
                    let d_site = dist(cx).max(dist(cy));
                    if types[idx].is_none_or(|(x, y)| d_site < dist(x).max(dist(y))) {
                        types[idx] = Some((cx, cy));
                    }
                    let d = cx.max(-cx - 1).max(cy.max(-cy - 1));
                    if first.is_none_or(|(best, _, _)| d < best) {
                        first = Some((d, cx, cy));
                    }
                }
                let p = Position::new(cx * CHUNK_SIZE + 8, cy * CHUNK_SIZE + 8);
                let t = world.tile_at(p).unwrap();
                if t.ground == Ground::Lake {
                    lake.get_or_insert(p);
                }
                if t.ground == Ground::Mountain {
                    mountain.get_or_insert(p);
                }
            }
        }
        eprintln!("seed 42 nearby={first:?} kinds={types:?} lake={lake:?} mountain={mountain:?}");
        assert!(first.is_some_and(|(d, _, _)| d <= 3));
        assert!(types.iter().all(Option::is_some));
        assert!(lake.is_some() && mountain.is_some());
    }

    #[test]
    fn expansion_sites_are_playable_and_stable_in_different_visit_orders() {
        let a = World::new(42);
        let b = World::new(42);
        let coords: Vec<_> = (-16..0)
            .flat_map(|y| (-16..0).map(move |x| (x, y)))
            .collect();
        let expected: Vec<_> = coords
            .iter()
            .map(|&(x, y)| a.expansion_sites(x, y))
            .collect();
        assert!(expected.iter().filter(|s| !s.loot.is_empty()).count() > 10);
        for (&(x, y), sites) in coords.iter().zip(&expected).rev() {
            assert_eq!(*sites, b.expansion_sites(x, y));
            for building in &sites.buildings {
                assert_eq!(a.tile_at(building.entry).unwrap().feature, Feature::Door);
                let front_y = if building.entry.y == building.min.y {
                    building.entry.y - 1
                } else {
                    building.entry.y + 1
                };
                assert!(a.walkable_at(Position::new(building.entry.x, front_y), 0));
                for y in building.min.y..=building.max.y {
                    for x in building.min.x..=building.max.x {
                        let p = Position::new(x, y);
                        assert_eq!(
                            a.tile_at(p).unwrap().feature,
                            building.feature_at(p, 0).unwrap(),
                            "site {x},{y}"
                        );
                    }
                }
                for y in building.min.y..=building.max.y + 1 {
                    for x in building.min.x..=building.max.x + 1 {
                        assert!(
                            (a.grid_height(x, y).unwrap() - building.foundation_z).abs() < 0.001
                        );
                    }
                }
            }
            for site in &sites.loot {
                assert!(a.walkable_at(site.position, site.floor));
            }
            for site in &sites.infected {
                assert!(a.walkable_at(site.position, site.floor));
            }
        }
    }
}
