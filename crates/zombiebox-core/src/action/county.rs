//! Streaming `512 × 512 × 3` procedural county runtime implementing `CombatWorld`.

mod road_pack;
mod scavengers;

pub(in crate::action) use scavengers::{DefenderSpec, DefenseConfig};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};

use crate::spatial::action_adapter::{
    SpatialStageSource, resolve_tile_support, stage_colliders_in, stage_supports_at,
    stage_surface_quads_in,
};
use crate::spatial::{
    Aabb3, Collider, SpatialWorld, SupportSurface, SurfaceQuad, TerrainSample, Vec3,
};
use crate::world::roads::{RoadArrow, RoadDestination};
use crate::{
    Building, BuildingKind, CHUNK_SIZE, CHUNKS_PER_SIDE, District, Feature, Ground, MonsterId,
    PlacedStructure, Position, PropAnchor, ReadableId, RoomKind, StructureId, WORLD_LIMIT,
    WORLD_SIZE, World,
};

use super::ai::Monster;
use super::prop_catalog::PropId;
use super::props::{CellAttachment, PropFacing, PropSpan};
use road_pack::{RoadPack, is_any_road_pack};

fn road_sign_readable(destination: RoadDestination, arrow: RoadArrow) -> ReadableId {
    match (destination, arrow) {
        (RoadDestination::Downtown, RoadArrow::Left) => ReadableId::RoadDowntownLeft,
        (RoadDestination::Downtown, RoadArrow::Straight) => ReadableId::RoadDowntownStraight,
        (RoadDestination::Downtown, RoadArrow::Right) => ReadableId::RoadDowntownRight,
        (RoadDestination::Hospital, RoadArrow::Left) => ReadableId::RoadHospitalLeft,
        (RoadDestination::Hospital, RoadArrow::Straight) => ReadableId::RoadHospitalStraight,
        (RoadDestination::Hospital, RoadArrow::Right) => ReadableId::RoadHospitalRight,
        (RoadDestination::Lake, RoadArrow::Left) => ReadableId::RoadLakeLeft,
        (RoadDestination::Lake, RoadArrow::Straight) => ReadableId::RoadLakeStraight,
        (RoadDestination::Lake, RoadArrow::Right) => ReadableId::RoadLakeRight,
    }
}
use super::block::{
    Cell, DynamicFlash, INDOOR_AMBIENT, MAX_DYNAMIC_FLASHES, OUTDOOR_AMBIENT,
    PORCH_LIGHT_INTENSITY, PORCH_LIGHT_RADIUS, STREETLIGHT_F1_BLEED, STREETLIGHT_INTENSITY,
    STREETLIGHT_RADIUS, SupplyCache, VISIBILITY_RANGE, circle_walkable_world, damage_against,
    is_los_opaque_kind, is_room_barrier, light_cell_factor_kind, move_body_world, trace_grid_dda,
};
use super::types::{
    BuildingId, BuildingInfo, BuildingStyle, BuildingUid, COUNTY_FLOORS, CacheId, CacheKind,
    CacheLoot, CacheView, CombatWorld, CustomCellSpec, DamageKind, DynamicFlashView, Floor,
    LightKind, LightSourceView, MAX_COMPACT_BUILDING_ID, MAX_COUNTY_FLOORS, Material, PropKind,
    SpatialCell, StairSegment, Surface, Tile3D, TileDamageResult, TileKind, TileObstruction,
    TileRenderInfo, TileVisibility, Vec2, WallOrientation, Weapon, WingRect, mix64,
    pack_chunk_slot_id,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CacheClaimant {
    Player,
    Scavenger,
}

const AMMO_DROP_ID_PREFIX: u64 = 0x8001_0000_0000_0000;
const MAX_AMMO_DROPS: usize = 48;

#[derive(Clone, Copy, Debug)]
pub(crate) struct CountyCacheSpec {
    pub id: CacheId,
    pub pos: Tile3D,
    pub kind: CacheKind,
    pub loot: CacheLoot,
}

/// The canonical chunk-owned cache enumeration, shared by planners and streaming.
pub(crate) fn county_cache_specs(world: &World, cx: i32, cy: i32) -> Vec<CountyCacheSpec> {
    let Some(sites) = world.chunk_sites(cx, cy) else {
        return Vec::new();
    };
    let expansion = world.expansion_sites(cx, cy);
    let loot_sites: Vec<_> = sites
        .loot
        .iter()
        .map(|site| **site)
        .chain(expansion.loot.iter().copied())
        .collect();
    let mut used: HashSet<_> = loot_sites
        .iter()
        .map(|site| Tile3D::from_pos(site.position, site.floor))
        .collect();
    loot_sites
        .into_iter()
        .enumerate()
        .map(|(slot, site)| {
            let district = world
                .tile_at(site.position)
                .map_or(District::Farm, |t| t.district);
            let (kind, loot) =
                roll_cache_loot(world.seed(), site.position, site.floor, site.kind, district);
            let original = Tile3D::from_pos(site.position, site.floor);
            let feature_at = |p| {
                sites
                    .structures
                    .iter()
                    .find_map(|structure| {
                        structure
                            .cell_at_world(p, site.floor)
                            .map(|(cell, _)| cell.kind.to_feature(cell.material))
                    })
                    .or_else(|| expansion.feature_at(p, site.floor))
                    .or_else(|| world.authored_feature_at(p, site.floor))
                    .or_else(|| {
                        (site.floor == 0)
                            .then(|| world.tile_at(p).map(|tile| tile.feature))
                            .flatten()
                    })
            };
            let valid_crate_tile = |tile: Tile3D| {
                let feature = feature_at(tile.pos());
                if !matches!(feature, Some(Feature::Floor | Feature::Empty)) {
                    return false;
                }
                if feature == Some(Feature::Empty)
                    && !world
                        .tile_at(tile.pos())
                        .is_some_and(|tile| tile.ground.walkable() && !tile.ground.is_road())
                {
                    return false;
                }
                let neighbors = [(0, -1), (-1, 0), (1, 0), (0, 1)]
                    .map(|(dx, dy)| feature_at(Position::new(tile.x + dx, tile.y + dy)));
                if neighbors.iter().any(|feature| {
                    matches!(
                        feature,
                        Some(Feature::Door | Feature::Gate | Feature::Stairs)
                    )
                }) {
                    return false;
                }
                let open = neighbors.map(|feature| feature.is_some_and(|feat| feat.walkable()));
                // A side recess or a wide area leaves a route around the crate.
                let open_count = open.iter().filter(|&&side| side).count();
                open_count > 0 && (open_count != 2 || !(open[0] && open[3] || open[1] && open[2]))
            };
            let mut pos = original;
            if !valid_crate_tile(original) {
                let chunk_x = cx * CHUNK_SIZE;
                let chunk_y = cy * CHUNK_SIZE;
                let indoors = feature_at(original.pos()) == Some(Feature::Floor);
                pos = (chunk_y..chunk_y + CHUNK_SIZE)
                    .flat_map(|y| {
                        (chunk_x..chunk_x + CHUNK_SIZE).map(move |x| Tile3D::new(x, y, site.floor))
                    })
                    .filter(|tile| {
                        !used.contains(tile)
                            && (feature_at(tile.pos()) == Some(Feature::Floor)) == indoors
                            && valid_crate_tile(*tile)
                    })
                    .min_by_key(|tile| (original.manhattan_2d(*tile), tile.y, tile.x))
                    .unwrap_or(original);
            }
            used.insert(pos);
            CountyCacheSpec {
                id: pack_chunk_slot_id(cx, cy, slot as u16),
                pos,
                kind,
                loot,
            }
        })
        .collect()
}

/// Simulation/streaming window around the player. Kept one chunk wider than
/// the renderer's active radius so chunk snapshots stay fully populated.
pub const ACTIVE_CHUNK_RADIUS: i32 = 9;
pub const CHUNKS_PER_WINDOW: usize = (ACTIVE_CHUNK_RADIUS * 2 + 1) as usize; // 19
pub const WINDOW_SIZE: i32 = CHUNK_SIZE * CHUNKS_PER_WINDOW as i32; // 304
const WINDOW_LAYER_CELLS: usize = (WINDOW_SIZE as usize) * (WINDOW_SIZE as usize);
const PLAYER_COLLISION_RADIUS: f32 = 0.23;

#[derive(Clone, Copy, Debug)]
struct CountyLight {
    wx: i32,
    wy: i32,
    floor: Floor,
    radius: f32,
    intensity: u8,
    active: bool,
    kind: LightKind,
}

type ChunkLayer = [[Cell; CHUNK_SIZE as usize]; CHUNK_SIZE as usize];
const AIR_CELL: Cell = Cell::air();

struct CountyChunk {
    floors: Vec<Box<ChunkLayer>>,
    lights: Vec<CountyLight>,
}

impl CountyChunk {
    fn with_floors(num_floors: usize) -> Self {
        let n = num_floors.clamp(1, MAX_COUNTY_FLOORS);
        let mut floors = Vec::with_capacity(n);
        for _ in 0..n {
            floors.push(Box::new(
                [[Cell::air(); CHUNK_SIZE as usize]; CHUNK_SIZE as usize],
            ));
        }
        Self {
            floors,
            lights: Vec::new(),
        }
    }

    fn ensure_floors(&mut self, num_floors: usize) {
        let n = num_floors.clamp(1, MAX_COUNTY_FLOORS);
        while self.floors.len() < n {
            self.floors.push(Box::new(
                [[Cell::air(); CHUNK_SIZE as usize]; CHUNK_SIZE as usize],
            ));
        }
    }
}

#[derive(Clone, Debug)]
struct WindowLightCache {
    version: u64,
    levels: Vec<u8>,
}

/// Per-floor LOS opacity for the swept rectangle around the viewer. Tiles outside
/// the block read as opaque, matching `CountyStage::is_los_opaque` for tiles beyond
/// the window; the pad keeps every DDA corner probe inside the sampled rectangle.
struct LosOpacityBlock {
    origin: Position,
    width: i32,
    height: i32,
    cells: Vec<u8>,
}

impl LosOpacityBlock {
    #[inline]
    fn opaque(&self, x: i32, y: i32) -> bool {
        let lx = x - self.origin.x;
        let ly = y - self.origin.y;
        if lx < 0 || ly < 0 || lx >= self.width || ly >= self.height {
            return true;
        }
        self.cells[(ly * self.width + lx) as usize] != 0
    }
}

#[derive(Clone, Copy, Debug)]
enum BuildingReg {
    Single(BuildingId),
}

pub struct CountyStage {
    seed: u64,
    world: World,
    wake: Position,
    chunks: HashMap<(i32, i32), Box<CountyChunk>>,
    hibernated_monsters: HashMap<(i32, i32), Vec<Monster>>,
    evictable_chunks: HashSet<(i32, i32)>,
    scavenger_changed_chunks: HashSet<(i32, i32)>,
    scavenger_remote_doors: HashSet<Tile3D>,
    road_packs: Vec<RoadPack>,
    scavengers: Option<scavengers::Population>,
    window_cx: i32,
    window_cy: i32,
    window_origin: Position,
    all_buildings: Vec<BuildingInfo>,
    registered_buildings: HashMap<BuildingUid, BuildingReg>,
    registered_blueprints: HashMap<StructureId, BuildingId>,
    blueprint_stair_landings: HashMap<Tile3D, (i8, i8)>,
    blueprint_props: Vec<PropAnchor>,
    blueprint_prop_uids: HashSet<u64>,
    blueprint_readables: Vec<(ReadableId, PropAnchor)>,
    blueprint_readable_uids: HashSet<u64>,
    cache_index_by_id: HashMap<CacheId, usize>,
    cache_ids_by_tile: HashMap<Tile3D, Vec<CacheId>>,
    opened_cache_ids: HashSet<CacheId>,
    protected_cache_ids: HashSet<CacheId>,
    window_max_floors: u8,
    window_buildings: Vec<BuildingInfo>,
    caches: Vec<SupplyCache>,
    ammo_drops: VecDeque<SupplyCache>,
    next_ammo_drop_id: CacheId,
    flashes: Vec<DynamicFlash>,
    light_cache: RefCell<WindowLightCache>,
    window_rooms: Vec<u16>,
    rooms_version: u64,
    currently_visible: Vec<Tile3D>,
    /// `(quarter-tile viewer XY, floor, terrain version)` of the last LOS sweep.
    /// Quantizing to quarter-tile steps invalidates on sub-tile movement so
    /// approaching a doorway, window, or Keep embrasure updates room visibility
    /// smoothly while still skipping redundant sweeps when stationary.
    visibility_key: Option<(i32, i32, Floor, u64)>,
    terrain_version: u64,
    pending_collapses: Vec<Tile3D>,
    mech_roof_openings: HashSet<Tile3D>,
    starter_open_door: Option<Position>,
    suppress_ambient_monsters: bool,
    next_monster_id: u64,
    total_monsters_spawned: usize,
}

impl CountyStage {
    pub fn new(world: &World, seed: u64) -> (Self, Tile3D, Vec<Monster>) {
        Self::new_with_options(world, seed, false)
    }

    pub fn new_with_options(
        world: &World,
        seed: u64,
        suppress_ambient_monsters: bool,
    ) -> (Self, Tile3D, Vec<Monster>) {
        let wake = world.wake_position();
        let (wcx, wcy) = Self::window_focus_chunks(world, wake);
        let window_origin = Self::origin_for_chunks(wcx, wcy);

        let chunks = HashMap::new();
        let hibernated_monsters = HashMap::new();

        let mut stage = Self {
            seed,
            world: world.clone(),
            wake,
            chunks,
            hibernated_monsters,
            evictable_chunks: HashSet::new(),
            scavenger_changed_chunks: HashSet::new(),
            scavenger_remote_doors: HashSet::new(),
            road_packs: Vec::new(),
            scavengers: None,
            window_cx: wcx,
            window_cy: wcy,
            window_origin,
            all_buildings: Vec::new(),
            registered_buildings: HashMap::new(),
            registered_blueprints: HashMap::new(),
            blueprint_stair_landings: HashMap::new(),
            blueprint_props: Vec::new(),
            blueprint_prop_uids: HashSet::new(),
            blueprint_readables: Vec::new(),
            blueprint_readable_uids: HashSet::new(),
            cache_index_by_id: HashMap::new(),
            cache_ids_by_tile: HashMap::new(),
            opened_cache_ids: HashSet::new(),
            protected_cache_ids: HashSet::new(),
            window_max_floors: 1,
            window_buildings: Vec::new(),
            caches: Vec::new(),
            ammo_drops: VecDeque::new(),
            next_ammo_drop_id: AMMO_DROP_ID_PREFIX,
            flashes: Vec::new(),
            light_cache: RefCell::new(WindowLightCache {
                version: u64::MAX,
                levels: Vec::new(),
            }),
            window_rooms: Vec::new(),
            rooms_version: u64::MAX,
            currently_visible: Vec::with_capacity(512),
            visibility_key: None,
            terrain_version: 1,
            pending_collapses: Vec::new(),
            mech_roof_openings: HashSet::new(),
            starter_open_door: None,
            suppress_ambient_monsters,
            // Generated infected use the low ID range; reserve the high range for runtime spawns.
            next_monster_id: 1u64 << 63,
            total_monsters_spawned: 0,
        };

        // Wayfinding panels are registered through the same stable prop and
        // readable anchor lists as parcel signs, so streaming revisits are
        // idempotent and the visible panel shares its exact text ID.
        if let Some(roads) = world.road_layout() {
            for cy in 0..CHUNKS_PER_SIDE {
                for cx in 0..CHUNKS_PER_SIDE {
                    if let Some(chunk) = roads.chunk(cx, cy) {
                        for sign in &chunk.signs {
                            let facing = if sign.facing[0].abs() > sign.facing[1].abs() {
                                if sign.facing[0] >= 0.0 {
                                    PropFacing::East
                                } else {
                                    PropFacing::West
                                }
                            } else if sign.facing[1] >= 0.0 {
                                PropFacing::North
                            } else {
                                PropFacing::South
                            };
                            let anchor = PropAnchor {
                                anchor_uid: sign.id | (1u64 << 62),
                                tile: Tile3D::from_pos(sign.tile, 0),
                                id: PropId::Sign,
                                span: PropSpan::new(1, 1),
                                attachment: CellAttachment::Floor,
                                facing,
                                offset: Vec3::new(0.0, 0.0, 0.0),
                            };
                            stage.blueprint_props.push(anchor);
                            stage.blueprint_prop_uids.insert(anchor.anchor_uid);
                            let readable = road_sign_readable(sign.destination, sign.arrow);
                            stage.blueprint_readables.push((readable, anchor));
                            stage.blueprint_readable_uids.insert(anchor.anchor_uid);
                        }
                    }
                }
            }
        }

        // Locate the nearest Residential building around wake so its front door opens cleanly.
        let mut nearest_res: Option<(u32, Building)> = None;
        for dy in -ACTIVE_CHUNK_RADIUS..=ACTIVE_CHUNK_RADIUS {
            for dx in -ACTIVE_CHUNK_RADIUS..=ACTIVE_CHUNK_RADIUS {
                if let Some(sites) = world.chunk_sites(wcx + dx, wcy + dy) {
                    for b in sites.buildings {
                        if b.district == District::Residential {
                            let d = b.entry.distance(wake);
                            if nearest_res.as_ref().is_none_or(|(bd, _)| d < *bd) {
                                nearest_res = Some((d, b.clone()));
                            }
                        }
                    }
                }
            }
        }
        stage.starter_open_door = nearest_res.as_ref().map(|(_, b)| b.entry);

        // Materialize initial 7x7 window chunks.
        stage.materialize_window_chunks(world, wcx, wcy);

        // Starter supplies follow the furnished starter house when it replaces
        // the legacy parcel, whose cache sites are no longer generated.
        let starter_entry = if world.fixture() == crate::CountyFixture::ResidentialStreet
            && let Some(plan) = world.fixture_plan()
            && let Some(starter) = plan.structures.first()
        {
            let entry = starter.front_door;
            let (dx, dy) = plan.frontage.side.inward();
            let apron = Position::new(entry.x + dx, entry.y + dy);
            let fixtures = starter.props_world();
            let pistol = starter
                .world_cells()
                .filter_map(|(local, pos, cell)| {
                    let tile = Tile3D::from_pos(pos, local.floor);
                    (local.floor == 0
                        && pos != apron
                        && pos.distance(entry) >= 2
                        && cell.indoor
                        && matches!(cell.kind, crate::BlueprintKind::Floor)
                        && !any_cardinal_neighbor(pos, |neighbor| {
                            matches!(
                                stage.tile_kind(Tile3D::from_pos(neighbor, 0)),
                                TileKind::Door { .. } | TileKind::GarageDoor { .. }
                            )
                        })
                        && !stage.has_supply_crate(tile)
                        && !fixtures.iter().any(|prop| {
                            prop.span
                                .covered_tiles(prop.tile)
                                .any(|occupied| occupied == tile)
                        }))
                    .then_some(pos)
                })
                .min_by_key(|pos| (pos.distance(apron), pos.y, pos.x))
                .or_else(|| stage.find_starter_supply_tile(entry, wake))
                .unwrap_or(apron);
            stage.add_starter_cache(
                (1 << 63) | 1,
                pistol,
                CacheLoot {
                    weapon: Some(Weapon::Pistol),
                    pistol_ammo: 12,
                    ..CacheLoot::default()
                },
            );
            stage.ensure_starter_axe(entry, wake);
            if let Some(position) = stage.find_starter_supply_tile(entry, wake) {
                stage.add_starter_cache(
                    (1 << 63) | 2,
                    position,
                    CacheLoot {
                        weapon: Some(Weapon::Flamethrower),
                        flame_fuel: 120,
                        ..CacheLoot::default()
                    },
                );
            }
            Some(entry)
        } else if let Some((_, ref starter_b)) = nearest_res {
            stage.setup_starter_gear(starter_b, wake);
            Some(starter_b.entry)
        } else {
            None
        };

        if let Some(entry) = starter_entry {
            if let Some(position) = stage.find_starter_supply_tile(entry, wake) {
                stage.add_starter_cache(
                    (1 << 63) | 3,
                    position,
                    CacheLoot {
                        weapon: Some(Weapon::AssaultRifle),
                        rifle_ammo: 72,
                        ..CacheLoot::default()
                    },
                );
            }
        }
        stage.rebuild_window_buildings();

        let mut active_monsters = Vec::new();
        stage.activate_window_monsters(&mut active_monsters);

        let spawn_tile = stage.find_walkable_wake(wake);
        (stage, spawn_tile, active_monsters)
    }

    #[inline]
    pub fn window_focus_chunks(world: &World, p: Position) -> (i32, i32) {
        let (mut wcx, mut wcy) = (p.x.div_euclid(CHUNK_SIZE), p.y.div_euclid(CHUNK_SIZE));
        if !world.is_expanding() {
            wcx = wcx.clamp(
                ACTIVE_CHUNK_RADIUS,
                CHUNKS_PER_SIDE - 1 - ACTIVE_CHUNK_RADIUS,
            );
            wcy = wcy.clamp(
                ACTIVE_CHUNK_RADIUS,
                CHUNKS_PER_SIDE - 1 - ACTIVE_CHUNK_RADIUS,
            );
        }
        (wcx, wcy)
    }

    #[inline]
    const fn origin_for_chunks(wcx: i32, wcy: i32) -> Position {
        Position::new(
            (wcx - ACTIVE_CHUNK_RADIUS) * CHUNK_SIZE,
            (wcy - ACTIVE_CHUNK_RADIUS) * CHUNK_SIZE,
        )
    }

    #[inline]
    fn in_window(&self, pos: Position) -> bool {
        pos.x >= self.window_origin.x
            && pos.x < self.window_origin.x + WINDOW_SIZE
            && pos.y >= self.window_origin.y
            && pos.y < self.window_origin.y + WINDOW_SIZE
    }

    /// True when `pos` currently has materialized collision and support cells.
    #[inline]
    pub(crate) fn contains_world_tile(&self, pos: Position) -> bool {
        self.world.contains_tile(pos) && self.in_window(pos)
    }

    #[inline]
    fn window_cell_idx(&self, wx: i32, wy: i32, fl: usize) -> Option<usize> {
        let lx = wx - self.window_origin.x;
        let ly = wy - self.window_origin.y;
        if !(0..WINDOW_SIZE).contains(&lx)
            || !(0..WINDOW_SIZE).contains(&ly)
            || fl >= usize::from(self.window_max_floors)
        {
            return None;
        }
        Some((fl * WINDOW_SIZE as usize + ly as usize) * WINDOW_SIZE as usize + lx as usize)
    }

    #[inline]
    fn cell_at_world(&self, tile: Tile3D) -> Option<&Cell> {
        if !self.world.contains_tile(tile.pos()) || (tile.floor as usize) >= MAX_COUNTY_FLOORS {
            return None;
        }
        let cx = tile.x.div_euclid(CHUNK_SIZE);
        let cy = tile.y.div_euclid(CHUNK_SIZE);
        let lx = tile.x.rem_euclid(CHUNK_SIZE) as usize;
        let ly = tile.y.rem_euclid(CHUNK_SIZE) as usize;
        let chunk = self.chunks.get(&(cx, cy))?;
        if (tile.floor as usize) < chunk.floors.len() {
            Some(&chunk.floors[tile.floor as usize][ly][lx])
        } else {
            Some(&AIR_CELL)
        }
    }

    #[inline]
    fn cell_mut_world(&mut self, tile: Tile3D) -> Option<&mut Cell> {
        if !self.world.contains_tile(tile.pos()) || (tile.floor as usize) >= MAX_COUNTY_FLOORS {
            return None;
        }
        let cx = tile.x.div_euclid(CHUNK_SIZE);
        let cy = tile.y.div_euclid(CHUNK_SIZE);
        let lx = tile.x.rem_euclid(CHUNK_SIZE) as usize;
        let ly = tile.y.rem_euclid(CHUNK_SIZE) as usize;
        let chunk = self.chunks.get_mut(&(cx, cy))?;
        chunk
            .floors
            .get_mut(tile.floor as usize)
            .map(|layer| &mut layer[ly][lx])
    }

    pub fn sync_active_window(
        &mut self,
        world: &World,
        focus: Position,
        active_monsters: &mut Vec<Monster>,
    ) {
        let (new_wcx, new_wcy) = Self::window_focus_chunks(world, focus);
        if new_wcx != self.window_cx || new_wcy != self.window_cy {
            let (old_wcx, old_wcy) = (self.window_cx, self.window_cy);
            self.window_cx = new_wcx;
            self.window_cy = new_wcy;
            self.window_origin = Self::origin_for_chunks(new_wcx, new_wcy);

            self.materialize_window_chunks(world, new_wcx, new_wcy);
            self.hibernate_outside_monsters(active_monsters);
            self.activate_window_monsters(active_monsters);
            self.rebuild_window_buildings();
            self.evict_pristine_chunks(world, old_wcx, old_wcy, new_wcx, new_wcy);
            self.terrain_version += 1;
        }
        self.sync_road_packs(focus, active_monsters);
    }

    fn next_building_id(&self) -> BuildingId {
        let id = self.all_buildings.len() + 1;
        if id <= usize::from(MAX_COMPACT_BUILDING_ID) {
            id as BuildingId
        } else {
            // The compact cell ABI reserves zero as "no building". Once every
            // long-run slot has been used, keep geometry and collision playable
            // while omitting optional building-view metadata for later sites.
            0
        }
    }

    pub const fn window_max_floors(&self) -> u8 {
        self.window_max_floors
    }

    pub fn chunk_allocated_floors(&self, cx: i32, cy: i32) -> Option<usize> {
        self.chunks.get(&(cx, cy)).map(|c| c.floors.len())
    }

    pub fn alloc_monster_id(&mut self) -> MonsterId {
        let id = MonsterId(self.next_monster_id);
        self.next_monster_id += 1;
        id
    }

    pub fn total_monsters_spawned(&self) -> usize {
        self.total_monsters_spawned
    }

    fn chunk_in_active_window(&self, cx: i32, cy: i32) -> bool {
        (self.window_cx - ACTIVE_CHUNK_RADIUS..=self.window_cx + ACTIVE_CHUNK_RADIUS).contains(&cx)
            && (self.window_cy - ACTIVE_CHUNK_RADIUS..=self.window_cy + ACTIVE_CHUNK_RADIUS)
                .contains(&cy)
    }

    fn hibernate_outside_monsters(&mut self, active_monsters: &mut Vec<Monster>) {
        let mut kept = Vec::with_capacity(active_monsters.len());
        for m in active_monsters.drain(..) {
            if is_any_road_pack(m.id) {
                kept.push(m);
                continue;
            }
            if !m.is_alive() && !m.is_swelling() {
                continue;
            }
            // Runtime/siege spawns (bit 63 set) must never hibernate when the player walks away,
            // otherwise active siege waves could falsely clear or trigger unearned victory.
            if (m.id.0 & (1u64 << 63)) != 0 {
                kept.push(m);
                continue;
            }
            let pos = Tile3D::from_vec2(m.pos, m.floor).pos();
            let cx = pos.x.div_euclid(CHUNK_SIZE);
            let cy = pos.y.div_euclid(CHUNK_SIZE);
            if self.chunk_in_active_window(cx, cy) {
                kept.push(m);
            } else {
                self.hibernated_monsters
                    .entry((cx, cy))
                    .or_default()
                    .push(m);
            }
        }
        *active_monsters = kept;
    }

    fn activate_window_monsters(&mut self, active_monsters: &mut Vec<Monster>) {
        for cy in (self.window_cy - ACTIVE_CHUNK_RADIUS)..=(self.window_cy + ACTIVE_CHUNK_RADIUS) {
            for cx in
                (self.window_cx - ACTIVE_CHUNK_RADIUS)..=(self.window_cx + ACTIVE_CHUNK_RADIUS)
            {
                if let Some(mut monsters) = self.hibernated_monsters.remove(&(cx, cy)) {
                    active_monsters.append(&mut monsters);
                }
            }
        }
    }

    fn materialize_window_chunks(&mut self, world: &World, wcx: i32, wcy: i32) {
        for cy in (wcy - ACTIVE_CHUNK_RADIUS)..=(wcy + ACTIVE_CHUNK_RADIUS) {
            for cx in (wcx - ACTIVE_CHUNK_RADIUS)..=(wcx + ACTIVE_CHUNK_RADIUS) {
                self.materialize_chunk(world, cx, cy);
            }
        }
    }

    fn evict_pristine_chunks(
        &mut self,
        world: &World,
        old_wcx: i32,
        old_wcy: i32,
        new_wcx: i32,
        new_wcy: i32,
    ) {
        if !world.is_expanding() {
            return;
        }
        for cy in old_wcy - ACTIVE_CHUNK_RADIUS..=old_wcy + ACTIVE_CHUNK_RADIUS {
            for cx in old_wcx - ACTIVE_CHUNK_RADIUS..=old_wcx + ACTIVE_CHUNK_RADIUS {
                let still_active = (new_wcx - ACTIVE_CHUNK_RADIUS..=new_wcx + ACTIVE_CHUNK_RADIUS)
                    .contains(&cx)
                    && (new_wcy - ACTIVE_CHUNK_RADIUS..=new_wcy + ACTIVE_CHUNK_RADIUS)
                        .contains(&cy);
                if !still_active && self.evictable_chunks.remove(&(cx, cy)) {
                    self.chunks.remove(&(cx, cy));
                }
            }
        }
    }

    fn mark_chunk_dirty(&mut self, pos: Position) {
        let key = (pos.x.div_euclid(CHUNK_SIZE), pos.y.div_euclid(CHUNK_SIZE));
        self.evictable_chunks.remove(&key);
        self.scavenger_changed_chunks.insert(key);
    }

    fn rebuild_window_buildings(&mut self) {
        self.window_buildings.clear();
        let wx0 = self.window_origin.x;
        let wy0 = self.window_origin.y;
        let wx1 = wx0 + WINDOW_SIZE - 1;
        let wy1 = wy0 + WINDOW_SIZE - 1;
        for b in &self.all_buildings {
            let bx1 = b.x + b.width - 1;
            let by1 = b.y + b.height - 1;
            if b.width > 0 && b.height > 0 && b.x <= wx1 && bx1 >= wx0 && b.y <= wy1 && by1 >= wy0 {
                self.window_buildings.push(*b);
            }
        }
        let mut max_fl = 1u8;
        for cy in (self.window_cy - ACTIVE_CHUNK_RADIUS)..=(self.window_cy + ACTIVE_CHUNK_RADIUS) {
            for cx in
                (self.window_cx - ACTIVE_CHUNK_RADIUS)..=(self.window_cx + ACTIVE_CHUNK_RADIUS)
            {
                if let Some(c) = self.chunks.get(&(cx, cy)) {
                    max_fl = max_fl.max(c.floors.len() as u8);
                }
            }
        }
        self.window_max_floors = max_fl.min(MAX_COUNTY_FLOORS as u8);
    }

    fn register_building(&mut self, b: &Building) -> BuildingReg {
        let uid_key = BuildingUid::from_coords(b.min.x, b.min.y, 0);
        if let Some(&reg) = self.registered_buildings.get(&uid_key) {
            return reg;
        }

        let reg = {
            let id = self.next_building_id();
            let uid = uid_key;
            let floors = b.floors.min(MAX_COUNTY_FLOORS as u8);
            let (wings, wing_count) = BuildingInfo::from_wings_slice(
                &b.wings,
                WingRect::new(b.min.x, b.min.y, b.max.x, b.max.y, floors),
            );
            let (style, name) = building_style_and_name(b, self.seed);
            if id != 0 {
                self.all_buildings.push(BuildingInfo {
                    id,
                    uid,
                    name,
                    x: b.min.x,
                    y: b.min.y,
                    width: b.max.x - b.min.x + 1,
                    height: b.max.y - b.min.y + 1,
                    floors,
                    style,
                    front_door: b.entry,
                    foundation_z: b.foundation_z,
                    wings,
                    wing_count,
                });
            }
            BuildingReg::Single(id)
        };

        self.registered_buildings.insert(uid_key, reg);
        reg
    }

    fn register_blueprint_building(&mut self, structure: &PlacedStructure) -> BuildingId {
        if let Some(&id) = self.registered_blueprints.get(&structure.id) {
            return id;
        }
        let id = self.next_building_id();
        let floors = structure.floors().min(MAX_COUNTY_FLOORS as u8);
        // Blueprint wing IDs identify independently roofed masses. Derive their
        // world rectangles from the authored cells after applying the lot basis.
        let mut wing_bounds = std::collections::BTreeMap::new();
        for (local, pos, cell) in structure.world_cells() {
            let wing = wing_bounds
                .entry(cell.wing)
                .or_insert_with(|| WingRect::new(pos.x, pos.y, pos.x, pos.y, local.floor + 1));
            wing.min_x = wing.min_x.min(pos.x);
            wing.min_y = wing.min_y.min(pos.y);
            wing.max_x = wing.max_x.max(pos.x);
            wing.max_y = wing.max_y.max(pos.y);
            wing.floors = wing.floors.max(local.floor + 1);
        }
        let authored_wings: Vec<_> = wing_bounds.into_values().collect();
        let (wings, wing_count) = BuildingInfo::from_wings_slice(
            &authored_wings,
            WingRect::new(
                structure.bounds.min.x,
                structure.bounds.min.y,
                structure.bounds.max.x,
                structure.bounds.max.y,
                floors,
            ),
        );
        if id != 0 {
            self.all_buildings.push(BuildingInfo {
                id,
                uid: BuildingUid(structure.id.0),
                name: structure.name,
                x: structure.bounds.min.x,
                y: structure.bounds.min.y,
                width: structure.bounds.width(),
                height: structure.bounds.height(),
                floors,
                style: structure.style,
                front_door: structure.front_door,
                foundation_z: structure.foundation_z,
                wings,
                wing_count,
            });
        }
        self.registered_blueprints.insert(structure.id, id);
        for stair in &structure.blueprint.stairs {
            for (endpoint, landing) in [
                (stair.lower, stair.lower_landing),
                (stair.upper, stair.upper_landing),
            ] {
                let tile =
                    Tile3D::from_pos(structure.transform.local_to_world(endpoint), endpoint.floor);
                let direction = (
                    (landing.u - endpoint.u) as i8,
                    (landing.v - endpoint.v) as i8,
                );
                self.blueprint_stair_landings
                    .insert(tile, structure.transform.world_stair_dir(direction));
            }
        }
        for anchor in structure.planned_props() {
            if self.blueprint_prop_uids.insert(anchor.anchor_uid) {
                self.blueprint_props.push(anchor);
            }
        }
        for sign in structure.signs_world() {
            if self.blueprint_prop_uids.insert(sign.anchor.anchor_uid) {
                self.blueprint_props.push(sign.anchor);
            }
            if let Some(readable) = sign.readable
                && self.blueprint_readable_uids.insert(sign.anchor.anchor_uid)
            {
                self.blueprint_readables.push((readable, sign.anchor));
            }
        }
        id
    }

    /// Persistent prop anchors produced by authored blueprints. The action
    /// layer ingests these through the existing `PropAnchor` registry.
    pub fn blueprint_prop_anchors(&self) -> &[PropAnchor] {
        &self.blueprint_props
    }

    pub(crate) fn blueprint_stair_landing(&self, tile: Tile3D) -> Option<(i8, i8)> {
        self.blueprint_stair_landings.get(&tile).copied()
    }

    /// Readable signs/notes authored inside blueprint structures.
    pub fn blueprint_readables(&self) -> &[(ReadableId, PropAnchor)] {
        &self.blueprint_readables
    }

    fn materialize_chunk(&mut self, world: &World, cx: i32, cy: i32) {
        if !world.contains_chunk(cx, cy) {
            return;
        }
        if self.chunks.contains_key(&(cx, cy)) {
            return;
        }
        let town = world.expansion_town(cx, cy);
        let (sites, fallback) = if let Some(town) = &town {
            (town.chunk_sites(cx, cy), crate::Sites::default())
        } else {
            let Some(sites) = world.chunk_sites(cx, cy) else {
                return;
            };
            (sites, world.expansion_sites(cx, cy))
        };
        let site_free = sites.buildings.is_empty()
            && sites.structures.is_empty()
            && sites.loot.is_empty()
            && sites.infected.is_empty()
            && fallback.buildings.is_empty()
            && fallback.loot.is_empty()
            && fallback.infected.is_empty();
        let mut buildings: Vec<_> = sites.buildings.into_iter().cloned().collect();
        buildings.extend(fallback.buildings);
        let mut infected_sites: Vec<_> = sites.infected.into_iter().copied().collect();
        infected_sites.extend(fallback.infected);

        // Outdoor parked vehicles use the same stable anchor registry as interior
        // props and are registered by the chunk containing their minimum corner.
        for plan in world
            .fixture_plans_iter()
            .chain(town.iter().flat_map(|town| town.plans()))
        {
            for (slot, &(pos, facing)) in plan.outdoor.vehicle_slots.iter().enumerate() {
                if pos.x.div_euclid(CHUNK_SIZE) != cx || pos.y.div_euclid(CHUNK_SIZE) != cy {
                    continue;
                }
                let span = crate::world::blueprint::world_span_for_facing(
                    super::PropId::Car.def().span,
                    facing,
                );
                let anchor = PropAnchor {
                    anchor_uid: mix64(plan.id.0 ^ 0x7374_7265_6574_6361 ^ slot as u64),
                    tile: Tile3D::from_pos(pos, 0),
                    id: super::PropId::Car,
                    span,
                    attachment: super::CellAttachment::Floor,
                    facing,
                    offset: Vec3::ZERO,
                };
                if self.blueprint_prop_uids.insert(anchor.anchor_uid) {
                    self.blueprint_props.push(anchor);
                }
            }
        }

        let mut regs = Vec::with_capacity(buildings.len());
        for b in &buildings {
            regs.push((b.clone(), self.register_building(b)));
        }
        let structures = sites.structures.clone();
        let mut blueprint_regs = Vec::with_capacity(structures.len());
        for structure in structures {
            let id = self.register_blueprint_building(structure);
            blueprint_regs.push((structure, id));
        }

        let mut chunk = Box::new(CountyChunk::with_floors(1));

        let base_x = cx * CHUNK_SIZE;
        let base_y = cy * CHUNK_SIZE;

        // 1. Outdoor Ground & Feature baseline on Floor 0.
        for ly in 0..CHUNK_SIZE as usize {
            let wy = base_y + ly as i32;
            for lx in 0..CHUNK_SIZE as usize {
                let wx = base_x + lx as i32;
                let p = Position::new(wx, wy);
                let tile = world.tile_at(p).expect("validated chunk world coords");

                let mut surface = if world
                    .road_layout()
                    .is_some_and(|roads| roads.sidewalk_at(p).is_some())
                {
                    Surface::Sidewalk
                } else {
                    match tile.ground {
                        Ground::Bridge => Surface::Bridge,
                        Ground::River | Ground::Lake => Surface::Water,
                        Ground::Mountain => Surface::Mountain,
                        Ground::Street => {
                            if world
                                .road_layout()
                                .is_some_and(|roads| roads.sidewalk_at(p).is_some())
                            {
                                Surface::Sidewalk
                            } else {
                                Surface::Road
                            }
                        }
                        Ground::Road => Surface::Road,
                        Ground::Pavement => Surface::Sidewalk,
                        Ground::Trail => Surface::Trail,
                        Ground::Gravel => Surface::Gravel,
                        Ground::Forest => Surface::Forest,
                        Ground::Field => Surface::Field,
                        Ground::Grass => Surface::Grass,
                    }
                };

                let kind = match tile.feature {
                    Feature::Streetlight => {
                        chunk.lights.push(CountyLight {
                            wx,
                            wy,
                            floor: 0,
                            radius: STREETLIGHT_RADIUS,
                            intensity: STREETLIGHT_INTENSITY,
                            active: true,
                            kind: LightKind::Streetlight,
                        });
                        TileKind::Streetlight
                    }
                    Feature::Tree => TileKind::Prop(PropKind::BirchTree),
                    Feature::Fence => TileKind::Prop(PropKind::Fence),
                    Feature::Gate => {
                        surface = Surface::Driveway;
                        TileKind::Door {
                            open: true,
                            exterior: true,
                        }
                    }
                    Feature::Path => {
                        if matches!(tile.district, District::Residential | District::Woods)
                            && any_cardinal_neighbor(p, |q| {
                                world
                                    .tile_at(q)
                                    .is_some_and(|nt| nt.feature == Feature::Door)
                            })
                        {
                            surface = Surface::Porch;
                        } else if tile.ground == Ground::Pavement {
                            surface = Surface::Sidewalk;
                        } else {
                            surface = Surface::Gravel;
                        }
                        TileKind::Empty
                    }
                    Feature::Empty => {
                        if p != self.wake && p.distance(self.wake) > 1 {
                            if world
                                .road_layout()
                                .is_some_and(|roads| roads.lamp_at(p).is_some())
                                || (world.road_layout().is_none()
                                    && surface == Surface::Sidewalk
                                    && !tile.cache
                                    && matches!(
                                        tile.district,
                                        District::Residential
                                            | District::City
                                            | District::Hospital
                                            | District::Police
                                    )
                                    && ((wx.rem_euclid(16) == 0 && wy.rem_euclid(8) == 0)
                                        || (wy.rem_euclid(16) == 0 && wx.rem_euclid(8) == 0))
                                    && !any_8_neighbor(p, |q| {
                                        world.tile_at(q).is_some_and(|nt| {
                                            matches!(
                                                nt.feature,
                                                Feature::Door
                                                    | Feature::Gate
                                                    | Feature::Path
                                                    | Feature::Streetlight
                                            )
                                        })
                                    }))
                            {
                                chunk.lights.push(CountyLight {
                                    wx,
                                    wy,
                                    floor: 0,
                                    radius: STREETLIGHT_RADIUS,
                                    intensity: STREETLIGHT_INTENSITY,
                                    active: true,
                                    kind: LightKind::Streetlight,
                                });
                                TileKind::Streetlight
                            } else if tile.ground == Ground::Forest
                                && !tile.cache
                                && wx.rem_euclid(3) == 1
                                && wy.rem_euclid(3) == 1
                                && !mix64(
                                    self.seed
                                        ^ ((wx as u64 as u32 as u64) << 32)
                                        ^ (wy as u64 as u32 as u64),
                                )
                                .is_multiple_of(3)
                                && all_cardinal_neighbors(p, |q| {
                                    world.tile_at(q).is_some_and(|nt| {
                                        nt.ground == Ground::Forest && nt.feature == Feature::Empty
                                    })
                                })
                            {
                                TileKind::Prop(PropKind::BirchTree)
                            } else {
                                TileKind::Empty
                            }
                        } else {
                            TileKind::Empty
                        }
                    }
                    _ => TileKind::Empty,
                };

                let cell = &mut chunk.floors[0][ly][lx];
                cell.surface = surface;
                cell.set_kind(kind, Material::None);
            }
        }

        // 2. Stamp buildings intersecting this chunk.
        for (b, reg) in regs {
            let x0 = b.min.x.max(base_x);
            let x1 = b.max.x.min(base_x + CHUNK_SIZE - 1);
            let y0 = b.min.y.max(base_y);
            let y1 = b.max.y.min(base_y + CHUNK_SIZE - 1);

            match reg {
                BuildingReg::Single(bid) => {
                    let max_fl = (b.floors as usize).clamp(1, MAX_COUNTY_FLOORS);
                    for floor in 0..max_fl {
                        for wy in y0..=y1 {
                            let ly = (wy - base_y) as usize;
                            for wx in x0..=x1 {
                                let lx = (wx - base_x) as usize;
                                let p = Position::new(wx, wy);
                                let feat =
                                    b.feature_at(p, floor as Floor).unwrap_or(Feature::Empty);
                                if feat == Feature::Empty {
                                    continue;
                                }
                                if floor >= chunk.floors.len() {
                                    chunk.ensure_floors(floor + 1);
                                }

                                let w_out = b
                                    .feature_at(Position::new(wx - 1, wy), floor as Floor)
                                    .unwrap_or(Feature::Empty)
                                    == Feature::Empty;
                                let e_out = b
                                    .feature_at(Position::new(wx + 1, wy), floor as Floor)
                                    .unwrap_or(Feature::Empty)
                                    == Feature::Empty;
                                let n_out = b
                                    .feature_at(Position::new(wx, wy - 1), floor as Floor)
                                    .unwrap_or(Feature::Empty)
                                    == Feature::Empty;
                                let s_out = b
                                    .feature_at(Position::new(wx, wy + 1), floor as Floor)
                                    .unwrap_or(Feature::Empty)
                                    == Feature::Empty;
                                let on_x = w_out || e_out;
                                let on_y = n_out || s_out;
                                let on_perimeter = on_x || on_y;
                                let is_corner = on_x && on_y;

                                let room = room_at_building(&b, p, floor as Floor);
                                let surface = surface_for_room(room);
                                let supports_above = b
                                    .feature_at(p, floor as Floor + 1)
                                    .is_some_and(|above| above != Feature::Empty);

                                let (kind, wall_mat, load_bearing, stair_dir, stair_segment) = match feat {
                                    Feature::Wall(mat) => {
                                        if on_perimeter {
                                            (
                                                if is_corner {
                                                    TileKind::Pillar
                                                } else {
                                                    TileKind::ExteriorWall
                                                },
                                                b.material,
                                                supports_above,
                                                (0, 0),
                                                StairSegment::Single,
                                            )
                                        } else {
                                            let imat = if mat == Material::MetalPole {
                                                Material::MetalPole
                                            } else {
                                                Material::Drywall
                                            };
                                            (
                                                TileKind::InteriorWall,
                                                imat,
                                                false,
                                                (0, 0),
                                                StairSegment::Single,
                                            )
                                        }
                                    }
                                    Feature::Window => {
                                        if is_corner {
                                            (
                                                TileKind::Pillar,
                                                b.material,
                                                supports_above,
                                                (0, 0),
                                                StairSegment::Single,
                                            )
                                        } else {
                                            (
                                                TileKind::Window,
                                                b.material,
                                                false,
                                                (0, 0),
                                                StairSegment::Single,
                                            )
                                        }
                                    }
                                    Feature::Door => {
                                        if floor == 0 && p == b.entry {
                                            chunk.lights.push(CountyLight {
                                                wx,
                                                wy,
                                                floor: 0,
                                                radius: PORCH_LIGHT_RADIUS,
                                                intensity: PORCH_LIGHT_INTENSITY,
                                                active: true,
                                                kind: LightKind::Porch,
                                            });
                                        }
                                        let open = floor == 0 && self.starter_open_door == Some(p);
                                        (
                                            TileKind::Door {
                                                open,
                                                exterior: on_perimeter,
                                            },
                                            Material::WoodDoor,
                                            false,
                                            (0, 0),
                                            StairSegment::Single,
                                        )
                                    }
                                    Feature::Stairs => {
                                        let (st_kind, dir, seg) =
                                            b.stair_cell_spec(p, floor as Floor);
                                        let dir = if seg == StairSegment::Single && b.stairs.is_empty() {
                                            compute_stair_dir(&b, p, floor as Floor)
                                        } else {
                                            dir
                                        };
                                        (st_kind, Material::None, false, dir, seg)
                                    }
                                    Feature::Furniture => (
                                        TileKind::Prop(prop_for_room(room, p)),
                                        Material::None,
                                        false,
                                        (0, 0),
                                        StairSegment::Single,
                                    ),
                                    _ => (
                                        TileKind::Empty,
                                        Material::None,
                                        false,
                                        (0, 0),
                                        StairSegment::Single,
                                    ),
                                };

                                let cell = &mut chunk.floors[floor][ly][lx];
                                cell.surface = surface;
                                cell.set_kind(kind, wall_mat);
                                cell.building_id = bid;
                                cell.indoor = !on_perimeter;
                                cell.load_bearing = load_bearing;
                                cell.stair_dir = stair_dir;
                                cell.stair_segment = stair_segment;
                                cell.door_axis = b.door_axis_at(p, floor as Floor);
                            }
                        }
                    }
                }
            }
        }

        let is_evictable = site_free && chunk.lights.is_empty();
        self.chunks.insert((cx, cy), chunk);
        if is_evictable {
            self.evictable_chunks.insert((cx, cy));
        }

        // 2b. Stamp authored blueprint structures. They share the same empty
        // chunk and building registry, but their authoritative cell data comes
        // from the sparse blueprint instead of the legacy site template.
        if let Some(chunk) = self.chunks.get_mut(&(cx, cy)) {
            for (structure, bid) in blueprint_regs {
                let floors = usize::from(structure.floors()).clamp(1, MAX_COUNTY_FLOORS);
                if chunk.floors.len() < floors {
                    chunk.ensure_floors(floors);
                }
                for (local, pos, blueprint_cell) in structure.world_cells() {
                    let lx = pos.x - base_x;
                    let ly = pos.y - base_y;
                    if !(0..CHUNK_SIZE).contains(&lx) || !(0..CHUNK_SIZE).contains(&ly) {
                        continue;
                    }
                    let floor = local.floor as usize;
                    let target = &mut chunk.floors[floor][ly as usize][lx as usize];
                    target.surface = blueprint_cell.surface;
                    target.building_id = bid;
                    target.indoor = blueprint_cell.indoor;
                    target.load_bearing = blueprint_cell.load_bearing;
                    target.stair_dir = structure
                        .transform
                        .world_stair_dir(blueprint_cell.stair_dir);
                    target.stair_segment = blueprint_cell.stair_segment;
                    target.door_axis = if matches!(
                        blueprint_cell.kind,
                        crate::BlueprintKind::Door { .. } | crate::BlueprintKind::GarageDoor { .. }
                    ) {
                        structure.door_axis_at(local)
                    } else {
                        None
                    };
                    target.set_kind(blueprint_cell.kind.to_tile_kind(), blueprint_cell.material);
                }
            }
        }

        // 3. Materialize chunk-owned loot caches.
        for spec in county_cache_specs(world, cx, cy) {
            self.cache_index_by_id.insert(spec.id, self.caches.len());
            self.cache_ids_by_tile
                .entry(spec.pos)
                .or_default()
                .push(spec.id);
            self.caches.push(SupplyCache {
                id: spec.id,
                pos: spec.pos,
                kind: spec.kind,
                loot: spec.loot,
                opened: self.opened_cache_ids.contains(&spec.id),
            });
        }

        // 4. Materialize chunk-owned infected spawns (skipping within 4.5 tiles of wake_position).
        if !self.suppress_ambient_monsters {
            let wake_vec = Vec2::new(self.wake.x as f32, self.wake.y as f32);
            for (spawn_index, site) in infected_sites.into_iter().enumerate() {
                let pos_vec = Vec2::new(site.position.x as f32, site.position.y as f32);
                if pos_vec.distance(wake_vec) < 4.5 {
                    continue;
                }
                let id = MonsterId::from_chunk_slot(cx, cy, spawn_index as u16);
                let h = mix64(
                    self.seed
                        ^ id.0
                        ^ ((site.position.x as u64 as u32 as u64) << 16)
                        ^ (site.position.y as u64 as u32 as u64),
                );
                let variant = (h % 4) as u8;
                let spawn = Tile3D::from_pos(site.position, site.floor);
                let monster = Monster::new_in_world(id, site.kind, variant, spawn, self);
                self.hibernated_monsters
                    .entry((cx, cy))
                    .or_default()
                    .push(monster);
                self.total_monsters_spawned += 1;
            }
        }
    }

    fn setup_starter_gear(&mut self, starter_b: &Building, wake: Position) {
        // Upgrade the nearest Residential house's first cache to Pistol + 12 rounds.
        let best_idx = self
            .caches
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                c.pos.x >= starter_b.min.x
                    && c.pos.x <= starter_b.max.x
                    && c.pos.y >= starter_b.min.y
                    && c.pos.y <= starter_b.max.y
            })
            .min_by_key(|(_, c)| (c.pos.floor, c.pos.y.div_euclid(CHUNK_SIZE), c.id))
            .map(|(i, _)| i);

        if let Some(idx) = best_idx {
            self.protected_cache_ids.insert(self.caches[idx].id);
            self.caches[idx].kind = CacheKind::Weapon;
            self.caches[idx].loot = CacheLoot {
                weapon: Some(Weapon::Pistol),
                pistol_ammo: 12,
                ..CacheLoot::default()
            };
        }

        self.ensure_starter_axe(starter_b.entry, wake);
    }

    fn ensure_starter_axe(&mut self, entry: Position, wake: Position) {
        let wake_vec = Vec2::new(wake.x as f32, wake.y as f32);
        let nearby_axe = self.caches.iter().find(|c| {
            c.pos.floor == 0
                && c.loot.weapon == Some(Weapon::Axe)
                && c.pos.center().distance(wake_vec) <= 8.0
        });
        if let Some(cache) = nearby_axe {
            self.protected_cache_ids.insert(cache.id);
            return;
        }

        if let Some(axe_pos) = self.find_starter_supply_tile(entry, wake) {
            self.add_starter_cache(
                1 << 63,
                axe_pos,
                CacheLoot {
                    weapon: Some(Weapon::Axe),
                    ..CacheLoot::default()
                },
            );
        }
    }

    fn add_starter_cache(&mut self, id: CacheId, pos: Position, loot: CacheLoot) {
        // Run-owned IDs live outside the generated chunk-slot space.
        self.protected_cache_ids.insert(id);
        self.cache_index_by_id.insert(id, self.caches.len());
        let pos = Tile3D::from_pos(pos, 0);
        self.cache_ids_by_tile.entry(pos).or_default().push(id);
        self.caches.push(SupplyCache {
            id,
            pos,
            kind: CacheKind::Weapon,
            loot,
            opened: false,
        });
    }

    fn find_starter_supply_tile(&self, entry: Position, wake: Position) -> Option<Position> {
        let mut candidates: Vec<(u32, u32, Position)> = Vec::new();
        for dy in -5..=5_i32 {
            for dx in -5..=5_i32 {
                let p = Position::new(entry.x + dx, entry.y + dy);
                if p == entry || p == wake {
                    continue;
                }
                let t = Tile3D::from_pos(p, 0);
                let Some(cell) = self.cell_at_world(t) else {
                    continue;
                };
                if cell.building_id != 0 {
                    continue;
                }
                if !self.is_walkable_world(t, false)
                    || !self.circle_walkable_world_pos(t.center(), 0, PLAYER_COLLISION_RADIUS)
                {
                    continue;
                }
                if self.caches.iter().any(|c| c.pos == t) {
                    continue;
                }
                if any_cardinal_neighbor(p, |neighbor| {
                    matches!(
                        self.tile_kind(Tile3D::from_pos(neighbor, 0)),
                        TileKind::Door { .. } | TileKind::GarageDoor { .. }
                    )
                }) {
                    continue;
                }
                if self
                    .world
                    .tile_at(p)
                    .is_some_and(|tile| tile.ground.is_road() || tile.feature == Feature::Path)
                {
                    continue;
                }
                if self.world.fixture_plans_iter().any(|plan| {
                    plan.frontage.access == p
                        || plan.outdoor.paths.iter().any(|&(a, b)| {
                            (a.x.min(b.x)..=a.x.max(b.x)).contains(&p.x)
                                && (a.y.min(b.y)..=a.y.max(b.y)).contains(&p.y)
                        })
                }) {
                    continue;
                }
                let d_entry = p.distance(entry);
                let d_wake = p.distance(wake);
                let surface_bias = u32::from(!matches!(
                    cell.surface,
                    Surface::Porch | Surface::Sidewalk | Surface::Gravel
                ));
                candidates.push((surface_bias * 10 + d_entry, d_wake, p));
            }
        }
        candidates.sort_by_key(|&(score, d_wake, p)| (score, d_wake, p.y, p.x));
        candidates.first().map(|&(_, _, p)| p)
    }

    fn find_walkable_wake(&self, wake: Position) -> Tile3D {
        let t0 = Tile3D::from_pos(wake, 0);
        if self.is_walkable_world(t0, false)
            && self.circle_walkable_world_pos(t0.center(), 0, PLAYER_COLLISION_RADIUS)
        {
            return t0;
        }
        for r in 1..=6_i32 {
            let mut ring: Vec<(i32, Position)> = Vec::new();
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dy.abs()) != r {
                        continue;
                    }
                    let p = Position::new(wake.x + dx, wake.y + dy);
                    let t = Tile3D::from_pos(p, 0);
                    if self.is_walkable_world(t, false)
                        && self.circle_walkable_world_pos(t.center(), 0, PLAYER_COLLISION_RADIUS)
                    {
                        ring.push((dx * dx + dy * dy, p));
                    }
                }
            }
            ring.sort_by_key(|&(d2, p)| (d2, p.y, p.x));
            if let Some(&(_, p)) = ring.first() {
                return Tile3D::from_pos(p, 0);
            }
        }
        t0
    }

    pub fn find_teleport_destination(&mut self, world: &World, target: Tile3D) -> Option<Tile3D> {
        if world.is_expanding() && !world.contains_tile(target.pos()) {
            return None;
        }
        let tx = if world.is_expanding() {
            target.x
        } else {
            target.x.clamp(0, WORLD_SIZE - 1)
        };
        let ty = if world.is_expanding() {
            target.y
        } else {
            target.y.clamp(0, WORLD_SIZE - 1)
        };
        let tfloor = target.floor.min((COUNTY_FLOORS - 1) as u8);
        let clamped = Tile3D::new(tx, ty, tfloor);

        // Ensure target chunk and immediate neighbor chunks are materialized without disturbing active_monsters.
        let tcx = tx.div_euclid(CHUNK_SIZE);
        let tcy = ty.div_euclid(CHUNK_SIZE);
        for dy in -2..=2 {
            for dx in -2..=2 {
                self.materialize_chunk(world, tcx + dx, tcy + dy);
            }
        }

        // 1. Exact tile check.
        if self.is_walkable_world(clamped, false)
            && self.circle_walkable_world_pos(clamped.center(), tfloor, PLAYER_COLLISION_RADIUS)
        {
            return Some(clamped);
        }

        // 2. Check if (tx, ty) falls inside a registered building's bounding box.
        let matching_building = self
            .all_buildings
            .iter()
            .find(|b| tx >= b.x && tx < b.x + b.width && ty >= b.y && ty < b.y + b.height)
            .copied();

        if let Some(b) = matching_building {
            let f = tfloor.min(b.floors.saturating_sub(1));
            let mut inside_cands: Vec<(i32, Position)> = Vec::new();
            for dy in -12..=12_i32 {
                for dx in -12..=12_i32 {
                    if dx * dx + dy * dy > 144 {
                        continue;
                    }
                    let px = tx + dx;
                    let py = ty + dy;
                    if px < b.x || px >= b.x + b.width || py < b.y || py >= b.y + b.height {
                        continue;
                    }
                    let cand = Tile3D::new(px, py, f);
                    if self.is_walkable_world(cand, false)
                        && self.circle_walkable_world_pos(cand.center(), f, PLAYER_COLLISION_RADIUS)
                    {
                        inside_cands.push((dx * dx + dy * dy, Position::new(px, py)));
                    }
                }
            }
            inside_cands.sort_by_key(|&(d2, p)| (d2, p.y, p.x));
            if let Some(&(_, p)) = inside_cands.first() {
                return Some(Tile3D::from_pos(p, f));
            }

            // Fallback to building front_door on floor 0 or r = 1..=4 around front_door.
            let door_t = Tile3D::from_pos(b.front_door, 0);
            if self.is_walkable_world(door_t, false)
                && self.circle_walkable_world_pos(door_t.center(), 0, PLAYER_COLLISION_RADIUS)
            {
                return Some(door_t);
            }
            let mut door_cands: Vec<(i32, Position)> = Vec::new();
            for dy in -4..=4_i32 {
                for dx in -4..=4_i32 {
                    let cand = Tile3D::new(b.front_door.x + dx, b.front_door.y + dy, 0);
                    if self.is_walkable_world(cand, false)
                        && self.circle_walkable_world_pos(cand.center(), 0, PLAYER_COLLISION_RADIUS)
                    {
                        door_cands.push((dx * dx + dy * dy, cand.pos()));
                    }
                }
            }
            door_cands.sort_by_key(|&(d2, p)| (d2, p.y, p.x));
            if let Some(&(_, p)) = door_cands.first() {
                return Some(Tile3D::from_pos(p, 0));
            }
        }

        // 3. Concentric r = 1..=8 on floor 0.
        for r in 1..=8_i32 {
            let mut ring: Vec<(i32, Position)> = Vec::new();
            for dy in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dy.abs()) != r {
                        continue;
                    }
                    let cand = Tile3D::new(tx + dx, ty + dy, 0);
                    if self.is_walkable_world(cand, false)
                        && self.circle_walkable_world_pos(cand.center(), 0, PLAYER_COLLISION_RADIUS)
                    {
                        ring.push((dx * dx + dy * dy, cand.pos()));
                    }
                }
            }
            ring.sort_by_key(|&(d2, p)| (d2, p.y, p.x));
            if let Some(&(_, p)) = ring.first() {
                return Some(Tile3D::from_pos(p, 0));
            }
        }

        None
    }

    fn is_walkable_world(&self, tile: Tile3D, can_vault_window: bool) -> bool {
        let Some(cell) = self.cell_at_world(tile) else {
            return false;
        };
        if matches!(cell.surface, Surface::Air | Surface::Water) {
            return false;
        }
        if tile.floor == 0
            && cell.building_id == 0
            && cell.surface != Surface::Bridge
            && !self.mountain_slope_walkable(tile)
        {
            return false;
        }
        match cell.kind {
            TileKind::Empty
            | TileKind::Rubble
            | TileKind::BrokenStreetlight
            | TileKind::Door { open: true, .. }
            | TileKind::GarageDoor { open: true, .. } => true,
            TileKind::StairsUp => {
                matches!(cell.stair_segment, StairSegment::Single | StairSegment::Lower)
            }
            TileKind::StairsDown => {
                matches!(cell.stair_segment, StairSegment::Single | StairSegment::Upper)
            }
            TileKind::StairsBoth => true,
            TileKind::BrokenWindow => can_vault_window && tile.floor == 0,
            _ => false,
        }
    }

    /// Mountain terrain is snow-covered ground, not an automatic wall. Only
    /// grades steeper than the walkable-slope limit block the survivor.
    fn mountain_slope_walkable(&self, tile: Tile3D) -> bool {
        const MAX_WALKABLE_SLOPE: f32 = 0.85;
        self.world.terrain_at(tile.center()).is_some_and(|sample| {
            sample.normal.xy().length() / sample.normal.z.max(1e-6) <= MAX_WALKABLE_SLOPE + 1e-4
        })
    }

    fn circle_walkable_world_pos(&self, center: Vec2, floor: Floor, radius: f32) -> bool {
        let min_x = (center.x - radius - 0.5).floor() as i32;
        let max_x = (center.x + radius + 0.5).ceil() as i32;
        let min_y = (center.y - radius - 0.5).floor() as i32;
        let max_y = (center.y + radius + 0.5).ceil() as i32;
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let tile = Tile3D::new(x, y, floor);
                if self.is_walkable_world(tile, false) {
                    continue;
                }
                let nearest_x = center.x.clamp(x as f32 - 0.5, x as f32 + 0.5);
                let nearest_y = center.y.clamp(y as f32 - 0.5, y as f32 + 0.5);
                let dx = center.x - nearest_x;
                let dy = center.y - nearest_y;
                if dx * dx + dy * dy < radius * radius {
                    return false;
                }
            }
        }
        true
    }

    // --- Public Query & Render Helpers ---

    pub fn buildings(&self) -> &[BuildingInfo] {
        &self.window_buildings
    }

    pub(crate) fn building_by_id(&self, id: BuildingId) -> Option<&BuildingInfo> {
        self.all_buildings.get(id.checked_sub(1)? as usize)
    }

    pub(crate) fn playable_bounds(&self) -> (Position, Position) {
        if self.world.is_expanding() {
            (
                Position::new(-WORLD_LIMIT, -WORLD_LIMIT),
                Position::new(WORLD_LIMIT - 1, WORLD_LIMIT - 1),
            )
        } else {
            (
                Position::new(0, 0),
                Position::new(WORLD_SIZE - 1, WORLD_SIZE - 1),
            )
        }
    }

    pub(crate) fn spatial_cell(&self, tile: Tile3D) -> Option<SpatialCell> {
        if !self.world.contains_tile(tile.pos()) || (tile.floor as usize) >= COUNTY_FLOORS {
            return None;
        }
        if let Some(cell) = self.cell_at_world(tile) {
            return Some(SpatialCell {
                surface: cell.surface,
                kind: cell.kind,
                material: cell.material,
                building_id: cell.building_id,
                orientation: self.wall_orientation(tile.x, tile.y, tile.floor),
                stair_dir: cell.stair_dir,
                stair_segment: cell.stair_segment,
            });
        }
        if tile.floor == 0 {
            let wt = self.world.tile_at(tile.pos())?;
            let surface = match wt.ground {
                Ground::Bridge => Surface::Bridge,
                Ground::River | Ground::Lake => Surface::Water,
                Ground::Mountain => Surface::Mountain,
                Ground::Street | Ground::Road => Surface::Road,
                Ground::Pavement => Surface::Sidewalk,
                Ground::Trail => Surface::Trail,
                Ground::Gravel => Surface::Gravel,
                Ground::Forest => Surface::Forest,
                Ground::Field => Surface::Field,
                Ground::Grass => Surface::Grass,
            };
            let kind = match wt.feature {
                Feature::Streetlight => TileKind::Streetlight,
                Feature::Tree => TileKind::Prop(PropKind::BirchTree),
                Feature::Fence => TileKind::Prop(PropKind::Fence),
                Feature::Gate => TileKind::Door {
                    open: true,
                    exterior: true,
                },
                _ => TileKind::Empty,
            };
            let (material, _) = super::block::tile_spec(kind, Material::None);
            let orientation = if kind == TileKind::Prop(PropKind::Fence) {
                let is_fence = |nx: i32, ny: i32| -> bool {
                    self.world
                        .tile_at(Position::new(nx, ny))
                        .is_some_and(|nt| nt.feature == Feature::Fence)
                };
                let has_x = is_fence(tile.x - 1, tile.y) || is_fence(tile.x + 1, tile.y);
                let has_y = is_fence(tile.x, tile.y - 1) || is_fence(tile.x, tile.y + 1);
                match (has_x, has_y) {
                    (true, true) => WallOrientation::Corner,
                    (false, true) => WallOrientation::AlongY,
                    _ => WallOrientation::AlongX,
                }
            } else {
                WallOrientation::AlongX
            };
            return Some(SpatialCell {
                surface,
                kind,
                material,
                building_id: 0,
                orientation,
                stair_dir: (0, 0),
                stair_segment: StairSegment::Single,
            });
        }
        None
    }

    pub fn caches(&self) -> &[SupplyCache] {
        &self.caches
    }

    pub(super) fn has_supply_crate(&self, tile: Tile3D) -> bool {
        self.in_window(tile.pos()) && self.cache_ids_by_tile.contains_key(&tile)
    }

    pub fn take_cache(&mut self, id: CacheId) -> Option<CacheLoot> {
        self.try_take_county_cache(id, CacheClaimant::Player, 0)
    }

    fn valid_ammo_drop_tile(&self, tile: Tile3D) -> bool {
        matches!(self.tile_kind(tile), TileKind::Empty | TileKind::Rubble)
            && self.is_walkable(tile, false)
            && !self.has_supply_crate(tile)
    }

    pub(super) fn ammo_drops(&self) -> impl Iterator<Item = &SupplyCache> {
        self.ammo_drops
            .iter()
            .filter(|drop| self.has_floor(drop.pos))
    }

    fn ammo_drop_by_id(&self, id: CacheId) -> Option<&SupplyCache> {
        if id >> 48 != AMMO_DROP_ID_PREFIX >> 48 {
            return None;
        }
        self.ammo_drops().find(|drop| drop.id == id)
    }

    pub(super) fn drop_infected_ammo(
        &mut self,
        seed: u64,
        monster: &Monster,
        occupied_by_prop: impl Fn(Tile3D) -> bool,
    ) {
        let Some(loot) = roll_infected_ammo_drop(seed, monster.id) else {
            return;
        };
        let origin = Tile3D::from_vec2(monster.pos, monster.floor);
        let candidates = [(0, 0), (0, -1), (1, 0), (0, 1), (-1, 0)];
        let Some(tile) = candidates.into_iter().find_map(|(dx, dy)| {
            let tile = Tile3D::new(origin.x + dx, origin.y + dy, origin.floor);
            (self.valid_ammo_drop_tile(tile)
                && !occupied_by_prop(tile)
                && !self.ammo_drops.iter().any(|drop| drop.pos == tile))
            .then_some(tile)
        }) else {
            return;
        };
        if self.ammo_drops.len() == MAX_AMMO_DROPS {
            self.ammo_drops.pop_front();
        }
        // Procedural and runtime infected can share the low bits of their IDs.
        // Allocate within the reserved cache range independently of the monster ID.
        let id = self.next_ammo_drop_id;
        self.next_ammo_drop_id += 1;
        self.ammo_drops.push_back(SupplyCache {
            id,
            pos: tile,
            kind: CacheKind::DroppedAmmo,
            loot,
            opened: false,
        });
    }

    /// Inspect the same immutable payload used by the subsequent atomic claim.
    fn preview_scavenger_cache(&self, id: CacheId) -> Option<CacheLoot> {
        if self.opened_cache_ids.contains(&id) || self.protected_cache_ids.contains(&id) {
            return None;
        }
        if let Some(&index) = self.cache_index_by_id.get(&id) {
            let cache = &self.caches[index];
            return (!cache.opened).then_some(cache.loot);
        }
        if let Some(drop) = self.ammo_drop_by_id(id) {
            return Some(drop.loot);
        }
        if id >> 63 != 0 {
            return None;
        }
        let cx = ((id >> 39) as i32) - (1 << 23);
        let cy = (((id >> 15) & 0xff_ffff) as i32) - (1 << 23);
        county_cache_specs(&self.world, cx, cy)
            .into_iter()
            .find(|spec| spec.id == id)
            .map(|spec| spec.loot)
    }

    /// Atomically opens a cache, including one outside the materialized window.
    /// Callers must validate actor reachability and completed search before claiming.
    pub(crate) fn try_take_county_cache(
        &mut self,
        id: CacheId,
        claimant: CacheClaimant,
        _tick: u64,
    ) -> Option<CacheLoot> {
        if self.opened_cache_ids.contains(&id)
            || (claimant == CacheClaimant::Scavenger && self.protected_cache_ids.contains(&id))
        {
            return None;
        }
        if id >> 48 == AMMO_DROP_ID_PREFIX >> 48 {
            let drop = self.ammo_drop_by_id(id)?;
            let loot = drop.loot;
            self.ammo_drops.retain(|drop| drop.id != id);
            return Some(loot);
        }
        let loot = if let Some(&index) = self.cache_index_by_id.get(&id) {
            let cache = &mut self.caches[index];
            if cache.opened {
                return None;
            }
            cache.opened = true;
            cache.loot
        } else {
            if id >> 63 != 0 {
                return None;
            }
            let cx = ((id >> 39) as i32) - (1 << 23);
            let cy = (((id >> 15) & 0xff_ffff) as i32) - (1 << 23);
            county_cache_specs(&self.world, cx, cy)
                .into_iter()
                .find(|spec| spec.id == id)?
                .loot
        };
        self.opened_cache_ids.insert(id);
        Some(loot)
    }

    pub fn cache_views(
        &self,
        player_pos: Vec2,
        player_floor: Floor,
        interact_radius: f32,
    ) -> Vec<CacheView> {
        self.caches
            .iter()
            .filter(|c| self.in_window(c.pos.pos()))
            .chain(self.ammo_drops())
            .map(|c| {
                let (z, _, _) = resolve_tile_support(self, c.pos);
                CacheView {
                    id: c.id,
                    pos: c.pos,
                    world_pos: c.pos.center().extend(z),
                    kind: c.kind,
                    loot: c.loot,
                    opened: c.opened,
                    nearby: !c.opened
                        && c.pos.floor == player_floor
                        && c.pos.center().distance(player_pos) <= interact_radius,
                }
            })
            .collect()
    }

    pub(super) fn tile_visibility(&self, tile: Tile3D) -> Option<TileVisibility> {
        if !self.in_window(tile.pos()) {
            return None;
        }
        self.cell_at_world(tile).map(|cell| cell.visibility)
    }

    pub(super) fn copy_tile_visibility_grid(
        &self,
        origin: Position,
        side: usize,
        floor_count: Floor,
        cells: &mut [TileVisibility],
    ) {
        let side_tiles = side as i32;
        let min = Position::new(
            origin.x.max(self.window_origin.x),
            origin.y.max(self.window_origin.y),
        );
        let max = Position::new(
            (origin.x + side_tiles).min(self.window_origin.x + WINDOW_SIZE),
            (origin.y + side_tiles).min(self.window_origin.y + WINDOW_SIZE),
        );
        if min.x >= max.x || min.y >= max.y {
            return;
        }

        // Read only materialized layers, with one chunk lookup for every floor.
        for cy in min.y.div_euclid(CHUNK_SIZE)..=(max.y - 1).div_euclid(CHUNK_SIZE) {
            for cx in min.x.div_euclid(CHUNK_SIZE)..=(max.x - 1).div_euclid(CHUNK_SIZE) {
                let Some(chunk) = self.chunks.get(&(cx, cy)) else {
                    continue;
                };
                let x0 = cx * CHUNK_SIZE;
                let y0 = cy * CHUNK_SIZE;
                let x_start = x0.max(min.x);
                let x_end = (x0 + CHUNK_SIZE).min(max.x);
                let columns = (x_start - x0) as usize..(x_end - x0) as usize;
                for (floor, layer) in chunk.floors.iter().take(usize::from(floor_count)).enumerate() {
                    for y in y0.max(min.y)..(y0 + CHUNK_SIZE).min(max.y) {
                        let offset = (floor * side + (y - origin.y) as usize) * side
                            + (x_start - origin.x) as usize;
                        let row = &layer[(y - y0) as usize][columns.clone()];
                        for (out, cell) in cells[offset..offset + row.len()].iter_mut().zip(row) {
                            *out = cell.visibility;
                        }
                    }
                }
            }
        }
    }

    pub fn tile_render_info(&self, pos: Position, floor: Floor) -> Option<TileRenderInfo> {
        if !self.in_window(pos) {
            return None;
        }
        let tile = Tile3D::from_pos(pos, floor);
        let cell = self.cell_at_world(tile)?;
        let light = self.effective_light_u8(tile);
        let orientation = self.wall_orientation(pos.x, pos.y, floor);
        Some(TileRenderInfo {
            surface: cell.surface,
            kind: cell.kind,
            material: cell.material,
            hp: cell.hp,
            max_hp: cell.max_hp,
            building_id: cell.building_id,
            indoor: cell.indoor,
            light,
            visibility: cell.visibility,
            orientation,
            stair_dir: cell.stair_dir,
            stair_segment: cell.stair_segment,
        })
    }

    pub fn light_sources(&self) -> Vec<LightSourceView> {
        let mut views = Vec::new();
        for cy in (self.window_cy - ACTIVE_CHUNK_RADIUS)..=(self.window_cy + ACTIVE_CHUNK_RADIUS) {
            for cx in
                (self.window_cx - ACTIVE_CHUNK_RADIUS)..=(self.window_cx + ACTIVE_CHUNK_RADIUS)
            {
                if let Some(chunk) = self.chunks.get(&(cx, cy)) {
                    for light in &chunk.lights {
                        let tile = Tile3D::new(light.wx, light.wy, light.floor);
                        let (surface_z, _, _) = resolve_tile_support(self, tile);
                        let bulb_offset = match light.kind {
                            LightKind::Streetlight => 1.65,
                            LightKind::Porch => 1.10,
                            LightKind::Cache => 0.35,
                        };
                        views.push(LightSourceView {
                            pos: Vec2::new(light.wx as f32, light.wy as f32),
                            position: tile.center().extend(surface_z + bulb_offset),
                            floor: light.floor,
                            radius: light.radius,
                            intensity: light.intensity,
                            active: light.active,
                            kind: light.kind,
                        });
                    }
                }
            }
        }
        for cache in &self.caches {
            if self.in_window(cache.pos.pos()) {
                let (surface_z, _, _) = resolve_tile_support(self, cache.pos);
                views.push(LightSourceView {
                    pos: cache.pos.center(),
                    position: cache.pos.center().extend(surface_z + 0.35),
                    floor: cache.pos.floor,
                    radius: 1.8,
                    intensity: 48,
                    active: !cache.opened,
                    kind: LightKind::Cache,
                });
            }
        }
        views
    }

    pub fn dynamic_flashes(&self) -> Vec<DynamicFlashView> {
        self.flashes
            .iter()
            .map(|f| DynamicFlashView {
                position: f.pos,
                floor: f.floor,
                radius: f.radius,
                intensity: f.intensity,
                ttl_ticks: f.ttl_ticks,
            })
            .collect()
    }

    pub fn is_indoor(&self, tile: Tile3D) -> bool {
        self.cell_at_world(tile).is_some_and(|c| c.indoor)
    }

    pub fn tile_kind(&self, tile: Tile3D) -> TileKind {
        self.cell_at_world(tile)
            .map_or(TileKind::ExteriorWall, |c| c.kind)
    }

    pub fn tick_flashes(&mut self) {
        for flash in &mut self.flashes {
            flash.ttl_ticks = flash.ttl_ticks.saturating_sub(1);
        }
        self.flashes.retain(|flash| flash.ttl_ticks > 0);
    }

    pub fn take_collapsed_tiles(&mut self) -> Vec<Tile3D> {
        std::mem::take(&mut self.pending_collapses)
    }

    pub fn circle_walkable(
        &self,
        center: Vec2,
        floor: Floor,
        radius: f32,
        can_vault_window: bool,
    ) -> bool {
        circle_walkable_world(self, center, floor, radius, can_vault_window)
    }

    #[allow(dead_code)]
    pub fn move_body(
        &self,
        position: &mut Vec2,
        floor: Floor,
        delta: Vec2,
        radius: f32,
        can_vault_window: bool,
        doorway_assist: bool,
    ) {
        move_body_world(
            self,
            position,
            floor,
            delta,
            radius,
            can_vault_window,
            doorway_assist,
        );
    }

    pub fn effective_light_u8(&self, tile: Tile3D) -> u8 {
        let Some(idx) = self.window_cell_idx(tile.x, tile.y, tile.floor as usize) else {
            return OUTDOOR_AMBIENT as u8;
        };
        self.ensure_static_light();
        let base = self.light_cache.borrow().levels[idx] as u16;
        if self.flashes.is_empty() {
            return base as u8;
        }
        let center = tile.center();
        let mut extra = 0.0_f32;
        for flash in &self.flashes {
            if flash.ttl_ticks == 0 || flash.radius <= 0.0 {
                continue;
            }
            let floor_scale = if flash.floor == tile.floor { 1.0 } else { 0.25 };
            let dist = center.distance(flash.pos.xy());
            if dist < flash.radius {
                let att = (1.0 - dist / flash.radius) * floor_scale;
                extra += flash.intensity as f32 * att;
            }
        }
        (base + extra.round() as u16).min(255) as u8
    }

    fn wall_orientation(&self, wx: i32, wy: i32, fl: Floor) -> WallOrientation {
        let Some(cell) = self.cell_at_world(Tile3D::new(wx, wy, fl)) else {
            return WallOrientation::AlongX;
        };
        if matches!(
            cell.kind,
            TileKind::Door { .. } | TileKind::GarageDoor { .. }
        ) && let Some(axis) = cell.door_axis
        {
            return axis.to_wall_orientation();
        }
        match cell.kind {
            TileKind::Pillar => WallOrientation::Corner,
            TileKind::ExteriorWall
            | TileKind::InteriorWall
            | TileKind::Window
            | TileKind::BrokenWindow
            | TileKind::Door { .. }
            | TileKind::GarageDoor { .. } => {
                let same_wall = |nx: i32, ny: i32| -> bool {
                    self.cell_at_world(Tile3D::new(nx, ny, fl))
                        .is_some_and(|other| {
                            other.building_id == cell.building_id && is_room_barrier(other.kind)
                        })
                };
                let has_x = same_wall(wx - 1, wy) || same_wall(wx + 1, wy);
                let has_y = same_wall(wx, wy - 1) || same_wall(wx, wy + 1);
                match (has_x, has_y) {
                    (true, true) => WallOrientation::Corner,
                    (false, true) => WallOrientation::AlongY,
                    _ => WallOrientation::AlongX,
                }
            }
            TileKind::Prop(PropKind::Fence) => {
                let is_fence = |nx: i32, ny: i32| -> bool {
                    self.cell_at_world(Tile3D::new(nx, ny, fl))
                        .is_some_and(|c| c.kind == TileKind::Prop(PropKind::Fence))
                };
                let has_x = is_fence(wx - 1, wy) || is_fence(wx + 1, wy);
                let has_y = is_fence(wx, wy - 1) || is_fence(wx, wy + 1);
                match (has_x, has_y) {
                    (true, true) => WallOrientation::Corner,
                    (false, true) => WallOrientation::AlongY,
                    _ => WallOrientation::AlongX,
                }
            }
            _ => WallOrientation::AlongX,
        }
    }

    fn ensure_static_light(&self) {
        let mut cache = self.light_cache.borrow_mut();
        if cache.version == self.terrain_version {
            return;
        }
        let mut accum =
            vec![OUTDOOR_AMBIENT; WINDOW_LAYER_CELLS * usize::from(self.window_max_floors)];
        let ox = self.window_origin.x;
        let oy = self.window_origin.y;
        let w = WINDOW_SIZE as usize;
        let chunk_size = CHUNK_SIZE as usize;

        // Absent chunks and floors have outdoor ambient light. Walk the
        // materialized layers directly to stamp indoor ambient before applying
        // any light sources, without a world/chunk lookup for every tile.
        let min_cx = self.window_cx - ACTIVE_CHUNK_RADIUS;
        let min_cy = self.window_cy - ACTIVE_CHUNK_RADIUS;
        for cy in 0..CHUNKS_PER_WINDOW {
            for cx in 0..CHUNKS_PER_WINDOW {
                let Some(chunk) = self.chunks.get(&(min_cx + cx as i32, min_cy + cy as i32)) else {
                    continue;
                };
                for (layer, levels) in chunk
                    .floors
                    .iter()
                    .zip(accum.chunks_exact_mut(WINDOW_LAYER_CELLS))
                {
                    for (ly, row) in layer.iter().enumerate() {
                        let start = (cy * chunk_size + ly) * w + cx * chunk_size;
                        for (cell, level) in row.iter().zip(&mut levels[start..][..chunk_size]) {
                            if cell.indoor {
                                *level = INDOOR_AMBIENT;
                            }
                        }
                    }
                }
            }
        }

        let max_wx = ox + WINDOW_SIZE - 1;
        let max_wy = oy + WINDOW_SIZE - 1;

        for cy in (self.window_cy - ACTIVE_CHUNK_RADIUS)..=(self.window_cy + ACTIVE_CHUNK_RADIUS) {
            for cx in
                (self.window_cx - ACTIVE_CHUNK_RADIUS)..=(self.window_cx + ACTIVE_CHUNK_RADIUS)
            {
                let Some(chunk) = self.chunks.get(&(cx, cy)) else {
                    continue;
                };
                for light in &chunk.lights {
                    if !light.active || light.intensity == 0 || light.radius <= 0.0 {
                        continue;
                    }
                    let r_ceil = light.radius.ceil() as i32;
                    let min_x = (light.wx - r_ceil).max(ox);
                    let max_x = (light.wx + r_ceil).min(max_wx);
                    let min_y = (light.wy - r_ceil).max(oy);
                    let max_y = (light.wy + r_ceil).min(max_wy);
                    let fl = light.floor;
                    let src_closed_door = self
                        .cell_at_world(Tile3D::new(light.wx, light.wy, fl))
                        .is_some_and(|c| {
                            matches!(
                                c.kind,
                                TileKind::Door { open: false, .. }
                                    | TileKind::GarageDoor { open: false, .. }
                            )
                        });

                    for wy in min_y..=max_y {
                        for wx in min_x..=max_x {
                            let dx = (wx - light.wx) as f32;
                            let dy = (wy - light.wy) as f32;
                            let dist = (dx * dx + dy * dy).sqrt();
                            if dist >= light.radius {
                                continue;
                            }
                            let falloff = (1.0 - dist / light.radius).powf(1.35);

                            if let Some(target_f0) = self.cell_at_world(Tile3D::new(wx, wy, fl))
                                && !(src_closed_door && target_f0.indoor)
                            {
                                let transmit =
                                    self.light_transmittance(light.wx, light.wy, wx, wy, fl);
                                if transmit > 0.0
                                    && let Some(idx) = self.window_cell_idx(wx, wy, fl as usize)
                                {
                                    accum[idx] += light.intensity as f32 * falloff * transmit;
                                }
                            }

                            if light.kind == LightKind::Streetlight
                                && fl == 0
                                && self.window_max_floors > 1
                                && let Some(f1_cell) = self.cell_at_world(Tile3D::new(wx, wy, 1))
                            {
                                let eligible = matches!(
                                    f1_cell.kind,
                                    TileKind::Window | TileKind::BrokenWindow
                                ) || f1_cell.surface == Surface::Air
                                    || f1_cell.indoor;
                                if eligible {
                                    let transmit_f1 =
                                        self.light_transmittance(light.wx, light.wy, wx, wy, 1);
                                    if transmit_f1 > 0.0
                                        && let Some(idx) = self.window_cell_idx(wx, wy, 1)
                                    {
                                        accum[idx] += light.intensity as f32
                                            * STREETLIGHT_F1_BLEED
                                            * falloff
                                            * transmit_f1;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        cache.levels.resize(accum.len(), 0);
        for (out, val) in cache.levels.iter_mut().zip(accum) {
            *out = val.round().clamp(0.0, 255.0) as u8;
        }
        cache.version = self.terrain_version;
    }

    fn light_transmittance(&self, sx: i32, sy: i32, tx: i32, ty: i32, fl: Floor) -> f32 {
        if sx == tx && sy == ty {
            return 1.0;
        }
        let direct = self.trace_light_ray(sx, sy, tx, ty, fl);
        if direct > 0.0 {
            return direct;
        }
        if self
            .cell_at_world(Tile3D::new(tx, ty, fl))
            .is_some_and(|c| matches!(c.kind, TileKind::Window | TileKind::BrokenWindow))
        {
            const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
            let ldx = sx - tx;
            let ldy = sy - ty;
            let mut best = 0.0_f32;
            for (nx, ny) in DIRS {
                if nx * ldx + ny * ldy <= 0 {
                    continue;
                }
                let ox = tx + nx;
                let oy = ty + ny;
                if !self.in_window(Position::new(ox, oy)) {
                    continue;
                }
                if self
                    .cell_at_world(Tile3D::new(ox, oy, fl))
                    .is_some_and(|c| c.building_id == 0)
                    && self.light_cell_factor(ox, oy, fl) > 0.0
                {
                    best = best.max(self.trace_light_ray(sx, sy, ox, oy, fl));
                }
            }
            return best;
        }
        0.0
    }

    fn trace_light_ray(&self, sx: i32, sy: i32, tx: i32, ty: i32, fl: Floor) -> f32 {
        if sx == tx && sy == ty {
            return 1.0;
        }
        let mut transmittance = 1.0_f32;
        let from = Vec2::new(sx as f32, sy as f32);
        let to = Vec2::new(tx as f32, ty as f32);
        let clear = trace_grid_dda(
            from,
            to,
            (WINDOW_SIZE as usize) * 4,
            |cx, cy, corner_a, corner_b| {
                if (cx == sx && cy == sy) || (cx == tx && cy == ty) {
                    return true;
                }
                if let (Some((ax, ay)), Some((bx, by))) = (corner_a, corner_b)
                    && self.light_cell_factor(ax, ay, fl) <= 0.0
                    && self.light_cell_factor(bx, by, fl) <= 0.0
                {
                    transmittance = 0.0;
                    return false;
                }
                let f = self.light_cell_factor(cx, cy, fl);
                transmittance *= f;
                transmittance > 0.001
            },
        );
        if clear { transmittance } else { 0.0 }
    }

    fn light_cell_factor(&self, wx: i32, wy: i32, fl: Floor) -> f32 {
        let Some(cell) = self.cell_at_world(Tile3D::new(wx, wy, fl)) else {
            return 0.0;
        };
        if cell.surface == Surface::Mountain
            && !self.mountain_slope_walkable(Tile3D::new(wx, wy, fl))
        {
            return 0.0;
        }
        light_cell_factor_kind(cell.kind)
    }

    fn ensure_window_rooms(&mut self) {
        if self.rooms_version == self.terrain_version {
            return;
        }
        self.window_rooms.clear();
        self.window_rooms
            .resize(WINDOW_LAYER_CELLS * usize::from(self.window_max_floors), 0);
        let side = WINDOW_SIZE as usize;
        let chunk_size = CHUNK_SIZE as usize;
        let x0 = self.window_cx - ACTIVE_CHUNK_RADIUS;
        let y0 = self.window_cy - ACTIVE_CHUNK_RADIUS;
        let mut room_buildings = vec![0; WINDOW_LAYER_CELLS];
        let mut next_room = 1u16;
        let mut queue = VecDeque::new();
        const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

        for (floor, rooms) in self
            .window_rooms
            .chunks_exact_mut(WINDOW_LAYER_CELLS)
            .enumerate()
        {
            room_buildings.fill(0);
            // Read only allocated layers, one chunk lookup at a time. Flood
            // fills then walk the compact row-major building array.
            for cy in 0..CHUNKS_PER_WINDOW {
                for cx in 0..CHUNKS_PER_WINDOW {
                    let Some(layer) = self
                        .chunks
                        .get(&(x0 + cx as i32, y0 + cy as i32))
                        .and_then(|chunk| chunk.floors.get(floor))
                    else {
                        continue;
                    };
                    for (ly, row) in layer.iter().enumerate() {
                        let start = (cy * chunk_size + ly) * side + cx * chunk_size;
                        for (cell, building) in
                            row.iter().zip(&mut room_buildings[start..][..chunk_size])
                        {
                            if cell.indoor && cell.building_id != 0 && !is_room_barrier(cell.kind) {
                                *building = cell.building_id;
                            }
                        }
                    }
                }
            }

            for (start, &building) in room_buildings.iter().enumerate() {
                if building == 0 || rooms[start] != 0 {
                    continue;
                }
                let room_id = next_room;
                next_room = next_room.saturating_add(1);
                rooms[start] = room_id;
                queue.push_back(((start % side) as i32, (start / side) as i32));

                while let Some((x, y)) = queue.pop_front() {
                    for (dx, dy) in DIRS {
                        let nx = x + dx;
                        let ny = y + dy;
                        if !(0..WINDOW_SIZE).contains(&nx) || !(0..WINDOW_SIZE).contains(&ny) {
                            continue;
                        }
                        let idx = ny as usize * side + nx as usize;
                        if rooms[idx] == 0 && room_buildings[idx] == building {
                            rooms[idx] = room_id;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }
        }
        self.rooms_version = self.terrain_version;
    }

    pub fn update_visibility(&mut self, viewer: Vec2, floor: Floor) {
        if floor >= self.window_max_floors {
            return;
        }
        let key = (
            (viewer.x * 4.0).round() as i32,
            (viewer.y * 4.0).round() as i32,
            floor,
            self.terrain_version,
        );
        if self.visibility_key == Some(key) {
            return;
        }
        self.visibility_key = Some(key);
        self.ensure_window_rooms();

        let mut visible_buf = std::mem::take(&mut self.currently_visible);
        for tile in visible_buf.drain(..) {
            if let Some(cell) = self.cell_mut_world(tile)
                && cell.visibility == TileVisibility::Visible
            {
                cell.visibility = TileVisibility::Explored;
            }
        }

        let vx = viewer.x.round() as i32;
        let vy = viewer.y.round() as i32;
        let fl = floor as usize;

        let mut revealed_rooms: Vec<(u16, BuildingId)> = Vec::new();
        let ox = self.window_origin.x;
        let oy = self.window_origin.y;
        let w = WINDOW_SIZE as usize;

        if let Some(room_idx) = self.window_cell_idx(vx, vy, fl) {
            let room_id = self.window_rooms[room_idx];
            let v_tile = Tile3D::new(vx, vy, floor);
            if let Some(cell) = self.cell_mut_world(v_tile) {
                let bid = cell.building_id;
                if cell.visibility != TileVisibility::Visible {
                    cell.visibility = TileVisibility::Visible;
                    visible_buf.push(v_tile);
                }
                if room_id != 0
                    && !revealed_rooms
                        .iter()
                        .any(|&(r, b)| r == room_id && b == bid)
                {
                    revealed_rooms.push((room_id, bid));
                }
            }
        }

        let r_ceil = VISIBILITY_RANGE.ceil() as i32;
        let min_x = (vx - r_ceil).max(ox);
        let max_x = (vx + r_ceil).min(ox + WINDOW_SIZE - 1);
        let min_y = (vy - r_ceil).max(oy);
        let max_y = (vy + r_ceil).min(oy + WINDOW_SIZE - 1);
        let range_sq = VISIBILITY_RANGE * VISIBILITY_RANGE;

        // Resolve LOS opacity once per swept tile so each ray step is an array
        // read instead of a windowed cell lookup.
        let opacity = self.los_opacity_block(min_x, min_y, max_x, max_y, floor);

        for wy in min_y..=max_y {
            for wx in min_x..=max_x {
                let dx = wx as f32 - viewer.x;
                let dy = wy as f32 - viewer.y;
                if dx * dx + dy * dy > range_sq {
                    continue;
                }
                if self.los_reaches(viewer, wx, wy, &opacity) {
                    let t = Tile3D::new(wx, wy, floor);
                    let room_id = self
                        .window_cell_idx(wx, wy, fl)
                        .map_or(0, |i| self.window_rooms[i]);
                    if let Some(cell) = self.cell_mut_world(t) {
                        let bid = cell.building_id;
                        if cell.visibility != TileVisibility::Visible {
                            cell.visibility = TileVisibility::Visible;
                            visible_buf.push(t);
                        }
                        if room_id != 0
                            && !revealed_rooms
                                .iter()
                                .any(|&(r, b)| r == room_id && b == bid)
                        {
                            revealed_rooms.push((room_id, bid));
                        }
                    }
                }
            }
        }

        // Full room reveal when standing in or peeking into any room via window/door/breach.
        if !revealed_rooms.is_empty() {
            let mut room_tiles: Vec<(i32, i32, BuildingId)> = Vec::new();
            for bi in 0..self.window_buildings.len() {
                let b = self.window_buildings[bi];
                if !revealed_rooms.iter().any(|&(_, bid)| bid == b.id) {
                    continue;
                }
                let bx0 = b.x.max(ox);
                let bx1 = (b.x + b.width - 1).min(ox + WINDOW_SIZE - 1);
                let by0 = b.y.max(oy);
                let by1 = (b.y + b.height - 1).min(oy + WINDOW_SIZE - 1);
                for wy in by0..=by1 {
                    for wx in bx0..=bx1 {
                        let idx = (fl * w + (wy - oy) as usize) * w + (wx - ox) as usize;
                        let rid = self.window_rooms[idx];
                        if rid != 0
                            && revealed_rooms
                                .iter()
                                .any(|&(r, bid)| r == rid && bid == b.id)
                        {
                            let t = Tile3D::new(wx, wy, floor);
                            if let Some(cell) = self.cell_mut_world(t) {
                                let bid = cell.building_id;
                                if cell.visibility != TileVisibility::Visible {
                                    cell.visibility = TileVisibility::Visible;
                                    visible_buf.push(t);
                                }
                                room_tiles.push((wx, wy, bid));
                            }
                        }
                    }
                }
            }

            for (wx, wy, bid) in room_tiles {
                for dy in -1..=1_i32 {
                    for dx in -1..=1_i32 {
                        let nt = Tile3D::new(wx + dx, wy + dy, floor);
                        if !self.in_window(nt.pos()) {
                            continue;
                        }
                        if let Some(ncell) = self.cell_mut_world(nt)
                            && ncell.building_id == bid
                            && is_room_barrier(ncell.kind)
                            && ncell.visibility != TileVisibility::Visible
                        {
                            ncell.visibility = TileVisibility::Visible;
                            visible_buf.push(nt);
                        }
                    }
                }
            }
        }

        // Upper-floor sighting of outdoor Floor 0 ground through Surface::Air.
        if floor >= 1 {
            for wy in min_y..=max_y {
                for wx in min_x..=max_x {
                    let upper_vis_air =
                        self.cell_at_world(Tile3D::new(wx, wy, floor))
                            .is_some_and(|c| {
                                c.visibility == TileVisibility::Visible && c.surface == Surface::Air
                            });
                    if upper_vis_air {
                        let f0_t = Tile3D::new(wx, wy, 0);
                        if let Some(f0) = self.cell_mut_world(f0_t)
                            && !f0.indoor
                            && f0.visibility != TileVisibility::Visible
                        {
                            f0.visibility = TileVisibility::Visible;
                            visible_buf.push(f0_t);
                        }
                    }
                }
            }
        }

        self.currently_visible = visible_buf;
    }

    /// Caches `is_los_opaque` for one floor across the sweep rectangle (plus a small
    /// pad for DDA corner probes).
    fn los_opacity_block(
        &self,
        min_x: i32,
        min_y: i32,
        max_x: i32,
        max_y: i32,
        fl: Floor,
    ) -> LosOpacityBlock {
        const PAD: i32 = 2;
        let ox = min_x - PAD;
        let oy = min_y - PAD;
        let width = (max_x - min_x + 1 + PAD * 2).max(1);
        let height = (max_y - min_y + 1 + PAD * 2).max(1);
        let mut cells = vec![0u8; (width * height) as usize];
        for ly in 0..height {
            for lx in 0..width {
                if self.is_los_opaque(ox + lx, oy + ly, fl) {
                    cells[(ly * width + lx) as usize] = 1;
                }
            }
        }
        LosOpacityBlock {
            origin: Position::new(ox, oy),
            width,
            height,
            cells,
        }
    }

    fn los_reaches(&self, viewer: Vec2, tx: i32, ty: i32, opacity: &LosOpacityBlock) -> bool {
        let vx = viewer.x.round() as i32;
        let vy = viewer.y.round() as i32;
        if vx == tx && vy == ty {
            return true;
        }
        let to = Vec2::new(tx as f32, ty as f32);
        trace_grid_dda(
            viewer,
            to,
            (WINDOW_SIZE as usize) * 4,
            |cx, cy, corner_a, corner_b| {
                if let (Some((ax, ay)), Some((bx, by))) = (corner_a, corner_b)
                    && opacity.opaque(ax, ay)
                    && opacity.opaque(bx, by)
                {
                    return false;
                }
                if cx == tx && cy == ty {
                    return true;
                }
                if cx == vx && cy == vy {
                    return true;
                }
                !opacity.opaque(cx, cy)
            },
        )
    }

    fn is_los_opaque(&self, wx: i32, wy: i32, fl: Floor) -> bool {
        if !self.in_window(Position::new(wx, wy)) {
            return true;
        }
        let Some(cell) = self.cell_at_world(Tile3D::new(wx, wy, fl)) else {
            return true;
        };
        if cell.surface == Surface::Mountain
            && !self.mountain_slope_walkable(Tile3D::new(wx, wy, fl))
        {
            return true;
        }
        is_los_opaque_kind(cell.kind)
    }

    fn count_load_bearing_3x3(&self, wx: i32, wy: i32, fl: Floor) -> u8 {
        let mut count = 0u8;
        for dy in -1..=1_i32 {
            for dx in -1..=1_i32 {
                if self
                    .cell_at_world(Tile3D::new(wx + dx, wy + dy, fl))
                    .is_some_and(|c| c.load_bearing)
                {
                    count += 1;
                }
            }
        }
        count
    }

    /// A breach drops unsupported floor cells and the occupied layers above them onto the damaged floor.
    fn resolve_structural_collapse(
        &mut self,
        breached_wx: i32,
        breached_wy: i32,
        breached_fl: Floor,
    ) -> u8 {
        let target_fl = breached_fl + 1;
        if (target_fl as usize) >= COUNTY_FLOORS {
            return 0;
        }
        const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
        let candidates = [
            (breached_wx, breached_wy),
            (breached_wx, breached_wy - 1),
            (breached_wx + 1, breached_wy),
            (breached_wx, breached_wy + 1),
            (breached_wx - 1, breached_wy),
        ];

        let mut pass1: Vec<(i32, i32)> = Vec::new();
        for (cx, cy) in candidates {
            if !self.in_window(Position::new(cx, cy)) {
                continue;
            }
            let Some(above) = self.cell_at_world(Tile3D::new(cx, cy, target_fl)) else {
                continue;
            };
            if above.surface == Surface::Air
                || matches!(above.kind, TileKind::StairsDown | TileKind::StairsBoth)
            {
                continue;
            }
            if self.count_load_bearing_3x3(cx, cy, breached_fl) < 2 {
                pass1.push((cx, cy));
            }
        }

        if pass1.is_empty() {
            return 0;
        }

        for &(ux, uy) in &pass1 {
            self.collapse_stack_from(ux, uy, target_fl, breached_fl);
        }

        let mut pass2: Vec<(i32, i32)> = Vec::new();
        for &(ux, uy) in &pass1 {
            for (dx, dy) in DIRS {
                let nx = ux + dx;
                let ny = uy + dy;
                if !self.in_window(Position::new(nx, ny)) || pass2.contains(&(nx, ny)) {
                    continue;
                }
                let Some(above) = self.cell_at_world(Tile3D::new(nx, ny, target_fl)) else {
                    continue;
                };
                if above.surface == Surface::Air
                    || matches!(above.kind, TileKind::StairsDown | TileKind::StairsBoth)
                {
                    continue;
                }
                let mut collapsed_neighbors = 0u8;
                for (adx, ady) in DIRS {
                    if self
                        .cell_at_world(Tile3D::new(nx + adx, ny + ady, target_fl))
                        .is_some_and(|c| c.collapsed)
                    {
                        collapsed_neighbors += 1;
                    }
                }
                if collapsed_neighbors >= 2 {
                    pass2.push((nx, ny));
                }
            }
        }

        for &(ux, uy) in &pass2 {
            self.collapse_stack_from(ux, uy, target_fl, breached_fl);
        }

        (pass1.len() + pass2.len()).min(u8::MAX as usize) as u8
    }

    fn collapse_stack_from(&mut self, wx: i32, wy: i32, from_fl: Floor, landing_fl: Floor) {
        self.clear_collapsed_cell(wx, wy, from_fl, landing_fl, true);
        for upper_fl in (from_fl + 1)..self.window_max_floors {
            let upper = Tile3D::new(wx, wy, upper_fl);
            if self.cell_at_world(upper).is_some_and(|c| {
                c.surface != Surface::Air
                    && !matches!(c.kind, TileKind::StairsDown | TileKind::StairsBoth)
            }) {
                self.clear_collapsed_cell(wx, wy, upper_fl, landing_fl, false);
            }
        }
    }

    pub fn stamp_custom_building(
        &mut self,
        world: &World,
        mut info: BuildingInfo,
        cells: &[CustomCellSpec],
        viewer_pos: Vec2,
        viewer_floor: Floor,
    ) -> BuildingId {
        assert!((1..=MAX_COUNTY_FLOORS).contains(&usize::from(info.floors)));
        assert!(cells.iter().all(|spec| {
            self.world.contains_tile(spec.pos)
                && spec.floor < info.floors
                && (info.x..info.x + info.width).contains(&spec.pos.x)
                && (info.y..info.y + info.height).contains(&spec.pos.y)
        }));
        for spec in cells {
            self.materialize_chunk(
                world,
                spec.pos.x.div_euclid(CHUNK_SIZE),
                spec.pos.y.div_euclid(CHUNK_SIZE),
            );
        }

        let id = self.next_building_id();
        info.id = id;
        if info.uid.0 == 0 {
            info.uid = BuildingUid::from_coords(info.x, info.y, (1 << 15) - 1);
        }
        assert!(self.all_buildings.iter().all(|b| b.uid != info.uid));
        if info.wing_count == 0 {
            let (wings, wing_count) = BuildingInfo::single_wing_array(
                info.x,
                info.y,
                info.width,
                info.height,
                info.floors,
            );
            info.wings = wings;
            info.wing_count = wing_count;
        }
        if id != 0 {
            self.all_buildings.push(info);
        }

        for spec in cells {
            let cx = spec.pos.x.div_euclid(CHUNK_SIZE);
            let cy = spec.pos.y.div_euclid(CHUNK_SIZE);
            let lx = spec.pos.x.rem_euclid(CHUNK_SIZE) as usize;
            let ly = spec.pos.y.rem_euclid(CHUNK_SIZE) as usize;
            if let Some(chunk) = self.chunks.get_mut(&(cx, cy)) {
                chunk.ensure_floors(usize::from(spec.floor) + 1);
                let mut cell = Cell::air();
                cell.surface = spec.surface;
                cell.set_kind(spec.kind, spec.material);
                cell.indoor = spec.indoor;
                cell.load_bearing = spec.load_bearing;
                cell.building_id = id;
                cell.door_axis = spec.door_axis;
                cell.stair_dir = spec.stair_dir;
                cell.stair_segment = spec.stair_segment;
                chunk.floors[usize::from(spec.floor)][ly][lx] = cell;
                if spec.floor == 0 {
                    chunk
                        .lights
                        .retain(|l| !(l.floor == 0 && l.wx == spec.pos.x && l.wy == spec.pos.y));
                }
            }
            if matches!(
                spec.kind,
                TileKind::StairsUp | TileKind::StairsDown | TileKind::StairsBoth
            ) && spec.stair_dir != (0, 0)
            {
                self.blueprint_stair_landings
                    .insert(Tile3D::from_pos(spec.pos, spec.floor), spec.stair_dir);
            }
            self.mark_chunk_dirty(spec.pos);
        }

        self.rebuild_window_buildings();
        self.terrain_version += 1;
        self.update_visibility(viewer_pos, viewer_floor);
        id
    }

    /// Clear outdoor F0 obstacles (trees, fences, props, streetlights) across the inclusive
    /// rectangle `min..=max`, optionally repainting the ground surface. Existing building
    /// cells are untouched, and every touched chunk is marked dirty so edits survive eviction.
    pub(in crate::action) fn clear_outdoor_rect(
        &mut self,
        world: &World,
        min: Position,
        max: Position,
        surface: Option<Surface>,
    ) {
        let min_x = min.x.min(max.x);
        let max_x = min.x.max(max.x);
        let min_y = min.y.min(max.y);
        let max_y = min.y.max(max.y);

        let min_cx = min_x.div_euclid(CHUNK_SIZE);
        let max_cx = max_x.div_euclid(CHUNK_SIZE);
        let min_cy = min_y.div_euclid(CHUNK_SIZE);
        let max_cy = max_y.div_euclid(CHUNK_SIZE);
        for cy in min_cy..=max_cy {
            for cx in min_cx..=max_cx {
                self.materialize_chunk(world, cx, cy);
            }
        }

        for wy in min_y..=max_y {
            for wx in min_x..=max_x {
                let p = Position::new(wx, wy);
                if !self.world.contains_tile(p) {
                    continue;
                }
                let cx = wx.div_euclid(CHUNK_SIZE);
                let cy = wy.div_euclid(CHUNK_SIZE);
                let lx = wx.rem_euclid(CHUNK_SIZE) as usize;
                let ly = wy.rem_euclid(CHUNK_SIZE) as usize;
                let mut cleared = false;
                if let Some(chunk) = self.chunks.get_mut(&(cx, cy)) {
                    let cell = &mut chunk.floors[0][ly][lx];
                    if cell.building_id == 0 {
                        cell.set_kind(TileKind::Empty, Material::None);
                        cell.door_axis = None;
                        if let Some(surf) = surface {
                            cell.surface = surf;
                        }
                        chunk
                            .lights
                            .retain(|l| !(l.floor == 0 && l.wx == wx && l.wy == wy));
                        cleared = true;
                    }
                }
                if cleared {
                    self.mark_chunk_dirty(p);
                }
            }
        }

        let in_rect = |tile: Tile3D| {
            tile.floor == 0
                && tile.x >= min_x
                && tile.x <= max_x
                && tile.y >= min_y
                && tile.y <= max_y
        };
        self.blueprint_props.retain(|anchor| !in_rect(anchor.tile));
        self.blueprint_readables
            .retain(|(_, anchor)| !in_rect(anchor.tile));

        self.terrain_version += 1;
        self.visibility_key = None;
    }

    pub(super) fn fort_keep_collapsed(&self, layout: &super::FortLayout) -> bool {
        let collapsed = (super::KEEP_OFFSET..super::KEEP_OFFSET + super::KEEP_SIZE)
            .flat_map(|y| (super::KEEP_OFFSET..super::KEEP_OFFSET + super::KEEP_SIZE).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                self.cell_at_world(Tile3D::new(layout.origin.x + x, layout.origin.y + y, 1))
                    .is_some_and(|cell| cell.collapsed)
            })
            .count();
        collapsed > (super::KEEP_SIZE * super::KEEP_SIZE / 2) as usize
    }

    pub(super) fn remove_county_fort(&mut self, layout: &super::FortLayout) {
        let (min, max) = layout.bounds;
        for y in min.y..=max.y {
            for x in min.x..=max.x {
                for floor in 0..=1 {
                    let tile = Tile3D::new(x, y, floor);
                    let Some(cell) = self.cell_mut_world(tile) else { continue };
                    *cell = Cell::air();
                    if floor == 0 {
                        cell.surface = Surface::Gravel;
                    }
                    self.blueprint_stair_landings.remove(&tile);
                }
            }
        }
        for tile in layout.streetlights {
            let cx = tile.x.div_euclid(CHUNK_SIZE);
            let cy = tile.y.div_euclid(CHUNK_SIZE);
            if let Some(chunk) = self.chunks.get_mut(&(cx, cy)) {
                chunk.lights.retain(|light| {
                    light.kind != LightKind::Streetlight
                        || light.wx != tile.x
                        || light.wy != tile.y
                        || light.floor != tile.floor
                });
            }
        }
        // Building IDs are dense indices. Retire the slots while preserving
        // IDs already assigned to other buildings and streamed chunks.
        for id in [layout.perimeter_id, layout.keep_id] {
            if let Some(building) = id.checked_sub(1).and_then(|index| self.all_buildings.get_mut(usize::from(index))) {
                building.width = 0;
                building.height = 0;
            }
        }
        let ids: HashSet<_> = layout.caches.iter().map(|cache| cache.id).collect();
        self.caches.retain(|cache| !ids.contains(&cache.id));
        self.ammo_drops.retain(|drop| !layout.contains(drop.pos.pos()));
        self.protected_cache_ids.retain(|id| !ids.contains(id));
        self.opened_cache_ids.retain(|id| !ids.contains(id));
        self.cache_index_by_id.clear();
        self.cache_ids_by_tile.clear();
        for (index, cache) in self.caches.iter().enumerate() {
            self.cache_index_by_id.insert(cache.id, index);
            self.cache_ids_by_tile.entry(cache.pos).or_default().push(cache.id);
        }
        self.rebuild_window_buildings();
        self.terrain_version += 1;
        self.visibility_key = None;
    }

    /// Register a custom run-owned supply cache (e.g., fort weapon/resupply caches).
    pub(in crate::action) fn add_custom_cache(
        &mut self,
        id: CacheId,
        pos: Tile3D,
        kind: CacheKind,
        loot: CacheLoot,
        protected: bool,
    ) {
        if protected {
            self.protected_cache_ids.insert(id);
        }
        if let Some(&idx) = self.cache_index_by_id.get(&id) {
            let previous = self.caches[idx].pos;
            if previous != pos {
                if let Some(ids) = self.cache_ids_by_tile.get_mut(&previous) {
                    ids.retain(|&cache_id| cache_id != id);
                    if ids.is_empty() {
                        self.cache_ids_by_tile.remove(&previous);
                    }
                }
                self.cache_ids_by_tile.entry(pos).or_default().push(id);
            }
            self.caches[idx] = SupplyCache {
                id,
                pos,
                kind,
                loot,
                opened: self.opened_cache_ids.contains(&id),
            };
            return;
        }
        self.cache_index_by_id.insert(id, self.caches.len());
        self.cache_ids_by_tile.entry(pos).or_default().push(id);
        self.caches.push(SupplyCache {
            id,
            pos,
            kind,
            loot,
            opened: self.opened_cache_ids.contains(&id),
        });
    }

    /// Register a custom streetlight: paint the F0 cell as a destructible pole
    /// and add a `LightKind::Streetlight` source alongside it. Returns `false`
    /// (leaving the cell and lights untouched) when the target cell is inside a
    /// building or not empty.
    pub(in crate::action) fn add_custom_streetlight(
        &mut self,
        world: &World,
        pos: Tile3D,
    ) -> bool {
        if pos.floor != 0 || !self.world.contains_tile(pos.pos()) {
            return false;
        }
        let cx = pos.x.div_euclid(CHUNK_SIZE);
        let cy = pos.y.div_euclid(CHUNK_SIZE);
        self.materialize_chunk(world, cx, cy);
        let lx = pos.x.rem_euclid(CHUNK_SIZE) as usize;
        let ly = pos.y.rem_euclid(CHUNK_SIZE) as usize;
        let Some(chunk) = self.chunks.get_mut(&(cx, cy)) else {
            return false;
        };
        {
            let cell = &chunk.floors[0][ly][lx];
            if cell.building_id != 0 || !matches!(cell.kind, TileKind::Empty) {
                return false;
            }
        }
        let cell = &mut chunk.floors[0][ly][lx];
        cell.set_kind(TileKind::Streetlight, Material::MetalPole);
        cell.indoor = false;
        cell.building_id = 0;
        chunk
            .lights
            .retain(|l| !(l.floor == 0 && l.wx == pos.x && l.wy == pos.y));
        chunk.lights.push(CountyLight {
            wx: pos.x,
            wy: pos.y,
            floor: 0,
            radius: STREETLIGHT_RADIUS,
            intensity: STREETLIGHT_INTENSITY,
            active: true,
            kind: LightKind::Streetlight,
        });
        self.mark_chunk_dirty(pos.pos());
        self.terrain_version += 1;
        self.visibility_key = None;
        true
    }

    pub(in crate::action) fn all_buildings(&self) -> &[BuildingInfo] {
        &self.all_buildings
    }

    pub(super) fn clear_mech_window(&mut self, tile: Tile3D) {
        if let Some(cell) = self.cell_mut_world(tile)
            && cell.kind == TileKind::BrokenWindow
        {
            cell.set_kind(TileKind::Rubble, Material::None);
            self.mark_chunk_dirty(tile.pos());
            self.terrain_version += 1;
        }
    }

    pub(super) fn mech_roof_open_at(&self, tile: Tile3D) -> bool {
        self.mech_roof_openings.contains(&tile)
    }

    pub(super) fn clear_mech_overhang(
        &mut self,
        building_id: BuildingId,
        at: Vec2,
        direction: Vec2,
        floor: Floor,
        is_roof: bool,
    ) {
        let center = at + direction * 0.45;
        let origin = Tile3D::from_vec2(center, if is_roof { floor.saturating_sub(1) } else { floor });
        let mut changed = false;
        for y in -2..=2 {
            for x in -2..=2 {
                let tile = Tile3D::new(origin.x + x, origin.y + y, origin.floor);
                if tile.center().distance(center) > 1.4
                    || !self.in_window(tile.pos())
                    || !self.cell_at_world(tile).is_some_and(|cell| {
                        cell.building_id == building_id && cell.surface != Surface::Air
                    })
                {
                    continue;
                }
                if is_roof {
                    if !self.mech_roof_openings.insert(tile) {
                        continue;
                    }
                    self.pending_collapses.push(tile);
                } else if tile.floor > 0 {
                    self.collapse_stack_from(tile.x, tile.y, tile.floor, 0);
                } else {
                    continue;
                }
                self.mark_chunk_dirty(tile.pos());
                changed = true;
            }
        }
        if changed {
            self.terrain_version += 1;
        }
    }

    fn clear_collapsed_cell(
        &mut self,
        wx: i32,
        wy: i32,
        from_fl: Floor,
        landing_fl: Floor,
        place_rubble_and_notify: bool,
    ) {
        let from_tile = Tile3D::new(wx, wy, from_fl);
        if let Some(cell) = self.cell_mut_world(from_tile) {
            cell.surface = Surface::Air;
            cell.set_kind(TileKind::Empty, Material::None);
            cell.indoor = false;
            cell.load_bearing = false;
            cell.collapsed = true;
            cell.room_id = 0;
        }

        let landing_tile = Tile3D::new(wx, wy, landing_fl);
        if place_rubble_and_notify {
            if let Some(landing) = self.cell_mut_world(landing_tile)
                && !landing.load_bearing
                && !matches!(
                    landing.kind,
                    TileKind::StairsUp
                        | TileKind::StairsDown
                        | TileKind::StairsBoth
                        | TileKind::Door { .. }
                )
            {
                landing.set_kind(TileKind::Rubble, Material::None);
            }
            self.pending_collapses.push(landing_tile);
        }

        for cache in &mut self.caches {
            if !cache.opened && cache.pos == from_tile {
                cache.pos = landing_tile;
            }
        }
    }
}

impl SpatialStageSource for CountyStage {
    fn world(&self) -> &World {
        &self.world
    }

    fn is_county(&self) -> bool {
        true
    }

    fn floors_at(&self, pos: Position) -> Floor {
        self.chunk_allocated_floors(pos.x.div_euclid(CHUNK_SIZE), pos.y.div_euclid(CHUNK_SIZE))
            .unwrap_or(1) as Floor
    }

    fn playable_bounds(&self) -> (Position, Position) {
        self.playable_bounds()
    }

    fn roof_open_at(&self, tile: Tile3D) -> bool {
        self.mech_roof_open_at(tile)
    }

    fn spatial_cell(&self, tile: Tile3D) -> Option<SpatialCell> {
        self.spatial_cell(tile)
    }

    fn has_supply_crate(&self, tile: Tile3D) -> bool {
        self.has_supply_crate(tile)
    }

    fn building_by_id(&self, id: BuildingId) -> Option<&BuildingInfo> {
        self.building_by_id(id)
    }

    fn authored_stair_landing(&self, tile: Tile3D) -> Option<(i8, i8)> {
        self.blueprint_stair_landing(tile)
    }
}

impl SpatialWorld for CountyStage {
    fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
        self.world.terrain_at(xy)
    }

    fn supports_at(&self, xy: Vec2, out: &mut Vec<SupportSurface>) {
        stage_supports_at(self, xy, out);
    }

    fn colliders_in(&self, bounds: Aabb3, out: &mut Vec<Collider>) {
        stage_colliders_in(self, bounds, out);
    }

    fn surface_quads_in(&self, min_tile: Position, max_tile: Position, out: &mut Vec<SurfaceQuad>) {
        stage_surface_quads_in(self, min_tile, max_tile, out);
    }
}

impl CombatWorld for CountyStage {
    fn bounds(&self) -> (Position, Position, u8) {
        (
            self.window_origin,
            Position::new(
                self.window_origin.x + WINDOW_SIZE - 1,
                self.window_origin.y + WINDOW_SIZE - 1,
            ),
            COUNTY_FLOORS as u8,
        )
    }

    fn terrain_version(&self) -> u64 {
        self.terrain_version
    }

    fn obstruction(&self, tile: Tile3D) -> TileObstruction {
        if !self.in_window(tile.pos()) {
            return TileObstruction::Wall(Material::BrickMasonry);
        }
        let Some(cell) = self.cell_at_world(tile) else {
            return TileObstruction::Wall(Material::BrickMasonry);
        };
        if cell.surface == Surface::Mountain && !self.mountain_slope_walkable(tile) {
            return TileObstruction::Wall(Material::BrickMasonry);
        }
        match cell.kind {
            TileKind::Empty
            | TileKind::Rubble
            | TileKind::StairsUp
            | TileKind::StairsDown
            | TileKind::StairsBoth
            | TileKind::BrokenStreetlight
            | TileKind::Door { open: true, .. }
            | TileKind::GarageDoor { open: true, .. } => TileObstruction::Open,
            TileKind::BrokenWindow => TileObstruction::BrokenWindow,
            TileKind::Window => TileObstruction::IntactWindow,
            TileKind::Door { open: false, .. } => TileObstruction::DoorClosed,
            TileKind::GarageDoor { open: false, .. } => TileObstruction::DoorClosed,
            TileKind::Streetlight => TileObstruction::LowProp(cell.material),
            TileKind::Prop(PropKind::Shed | PropKind::BirchTree) => {
                TileObstruction::Wall(cell.material)
            }
            TileKind::Prop(_) => TileObstruction::LowProp(cell.material),
            TileKind::ExteriorWall | TileKind::InteriorWall | TileKind::Pillar => {
                TileObstruction::Wall(cell.material)
            }
        }
    }

    fn has_floor(&self, tile: Tile3D) -> bool {
        self.in_window(tile.pos())
            && self
                .cell_at_world(tile)
                .is_some_and(|c| c.surface != Surface::Air)
    }

    fn is_walkable(&self, tile: Tile3D, can_vault_window: bool) -> bool {
        if !self.in_window(tile.pos()) {
            return false;
        }
        self.is_walkable_world(tile, can_vault_window)
    }

    fn has_supply_crate(&self, tile: Tile3D) -> bool {
        self.has_supply_crate(tile)
    }

    fn building_id(&self, tile: Tile3D) -> BuildingId {
        if !self.in_window(tile.pos()) {
            return 0;
        }
        self.cell_at_world(tile).map_or(0, |c| c.building_id)
    }

    fn stair_link(&self, tile: Tile3D) -> Option<(Tile3D, (i8, i8))> {
        let (links, count) = self.stair_links(tile);
        if count > 0 { links[0] } else { None }
    }

    fn stair_links(&self, tile: Tile3D) -> ([Option<(Tile3D, (i8, i8))>; 2], usize) {
        if !self.in_window(tile.pos()) {
            return ([None, None], 0);
        }
        let Some(cell) = self.cell_at_world(tile) else {
            return ([None, None], 0);
        };
        let mut out = [None, None];
        let mut count = 0usize;
        let landing_at = |dest: Tile3D| {
            self.blueprint_stair_landing(dest).unwrap_or_else(|| {
                if dest.pos() == tile.pos() {
                    cell.stair_dir
                } else {
                    // Each end of a generated flight has its own approach.
                    self.cell_at_world(dest).map_or(cell.stair_dir, |landing| landing.stair_dir)
                }
            })
        };

        match (cell.kind, cell.stair_segment) {
            (TileKind::StairsUp, StairSegment::Single) => {
                if tile.floor + 1 < COUNTY_FLOORS as u8 {
                    let above = Tile3D::new(tile.x, tile.y, tile.floor + 1);
                    if self.has_floor(above)
                        && self.cell_at_world(above).is_some_and(|c| {
                            matches!(c.kind, TileKind::StairsDown | TileKind::StairsBoth)
                                && c.stair_segment == StairSegment::Single
                        })
                    {
                        out[count] = Some((above, landing_at(above)));
                        count += 1;
                    }
                }
            }
            (TileKind::StairsUp, StairSegment::Lower) => {
                if tile.floor + 1 < COUNTY_FLOORS as u8 {
                    let mut cx = tile.x - i32::from(cell.stair_dir.0);
                    let mut cy = tile.y - i32::from(cell.stair_dir.1);
                    if let Some(mid) = self.cell_at_world(Tile3D::new(cx, cy, tile.floor))
                        && mid.building_id == cell.building_id
                        && mid.kind == TileKind::StairsUp
                        && mid.stair_segment == StairSegment::Landing
                    {
                        let out_dir = self
                            .cell_at_world(Tile3D::new(cx, cy, tile.floor + 1))
                            .map_or((0, 0), |c| c.stair_dir);
                        cx += i32::from(out_dir.0);
                        cy += i32::from(out_dir.1);
                    }
                    let upper = Tile3D::new(cx, cy, tile.floor + 1);
                    if self.has_floor(upper)
                        && self.cell_at_world(upper).is_some_and(|c| {
                            c.building_id == cell.building_id
                                && matches!(c.kind, TileKind::StairsDown | TileKind::StairsBoth)
                                && c.stair_segment == StairSegment::Upper
                        })
                    {
                        out[count] = Some((upper, landing_at(upper)));
                        count += 1;
                    }
                }
            }
            (TileKind::StairsDown, StairSegment::Single) => {
                if tile.floor > 0 {
                    let below = Tile3D::new(tile.x, tile.y, tile.floor - 1);
                    if self.has_floor(below)
                        && self.cell_at_world(below).is_some_and(|c| {
                            matches!(c.kind, TileKind::StairsUp | TileKind::StairsBoth)
                                && c.stair_segment == StairSegment::Single
                        })
                    {
                        out[count] = Some((below, landing_at(below)));
                        count += 1;
                    }
                }
            }
            (TileKind::StairsDown, StairSegment::Upper) => {
                if tile.floor > 0 {
                    let mut cx = tile.x - i32::from(cell.stair_dir.0);
                    let mut cy = tile.y - i32::from(cell.stair_dir.1);
                    if let Some(mid) = self.cell_at_world(Tile3D::new(cx, cy, tile.floor - 1))
                        && mid.building_id == cell.building_id
                        && mid.kind == TileKind::StairsUp
                        && mid.stair_segment == StairSegment::Landing
                    {
                        cx += i32::from(mid.stair_dir.0);
                        cy += i32::from(mid.stair_dir.1);
                    }
                    let lower = Tile3D::new(cx, cy, tile.floor - 1);
                    if self.has_floor(lower)
                        && self.cell_at_world(lower).is_some_and(|c| {
                            c.building_id == cell.building_id
                                && matches!(c.kind, TileKind::StairsUp | TileKind::StairsBoth)
                                && c.stair_segment == StairSegment::Lower
                        })
                    {
                        out[count] = Some((lower, landing_at(lower)));
                        count += 1;
                    }
                }
            }
            (TileKind::StairsBoth, _) => {
                if tile.floor + 1 < COUNTY_FLOORS as u8 {
                    let above = Tile3D::new(tile.x, tile.y, tile.floor + 1);
                    if self.has_floor(above)
                        && self.cell_at_world(above).is_some_and(|c| {
                            matches!(c.kind, TileKind::StairsDown | TileKind::StairsBoth)
                        })
                    {
                        out[count] = Some((above, landing_at(above)));
                        count += 1;
                    }
                }
                if tile.floor > 0 {
                    let below = Tile3D::new(tile.x, tile.y, tile.floor - 1);
                    if self.has_floor(below)
                        && self.cell_at_world(below).is_some_and(|c| {
                            matches!(c.kind, TileKind::StairsUp | TileKind::StairsBoth)
                        })
                    {
                        out[count] = Some((below, landing_at(below)));
                        count += 1;
                    }
                }
            }
            _ => {}
        }

        (out, count)
    }

    fn window_drop_target(&self, tile: Tile3D) -> Option<Tile3D> {
        if tile.floor == 0 || !self.in_window(tile.pos()) {
            return None;
        }
        let cell = self.cell_at_world(tile)?;

        if cell.collapsed {
            let mut drop_fl = tile.floor - 1;
            while drop_fl > 0 && !self.has_floor(Tile3D::new(tile.x, tile.y, drop_fl)) {
                drop_fl -= 1;
            }
            let below = Tile3D::new(tile.x, tile.y, drop_fl);
            return self.is_walkable(below, false).then_some(below);
        }

        if matches!(cell.kind, TileKind::BrokenWindow | TileKind::Rubble) {
            const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
            for (dx, dy) in DIRS {
                let adj_upper = Tile3D::new(tile.x + dx, tile.y + dy, tile.floor);
                if !self.has_floor(adj_upper) && self.building_id(adj_upper) == 0 {
                    let landing = Tile3D::new(tile.x + dx, tile.y + dy, 0);
                    if self.is_walkable(landing, false) {
                        return Some(landing);
                    }
                }
            }
        }
        None
    }

    fn window_vault_target(&self, from: Tile3D, window: Tile3D) -> Option<Tile3D> {
        if from.floor != 0 || window.floor != 0 || !self.in_window(window.pos()) {
            return None;
        }
        if self.cell_at_world(window)?.kind != TileKind::BrokenWindow {
            return None;
        }
        let dx = window.x - from.x;
        let dy = window.y - from.y;
        if dx.abs() + dy.abs() != 1 {
            return None;
        }
        let dest = Tile3D::new(window.x + dx, window.y + dy, 0);
        self.is_walkable(dest, false).then_some(dest)
    }

    fn light_level(&self, tile: Tile3D) -> f32 {
        self.effective_light_u8(tile) as f32 / 255.0
    }

    fn damage_tile(&mut self, tile: Tile3D, kind: DamageKind) -> Option<TileDamageResult> {
        if !self.in_window(tile.pos()) {
            return None;
        }
        let cell = *self.cell_at_world(tile)?;
        if cell.hp == 0 || cell.material == Material::None {
            return None;
        }
        let dmg = damage_against(cell.material, kind);
        if dmg == 0 {
            return None;
        }
        self.mark_chunk_dirty(tile.pos());

        let old_kind = cell.kind;
        let material = cell.material;
        let remaining = cell.hp.saturating_sub(dmg);
        self.cell_mut_world(tile)?.hp = remaining;

        if remaining > 0 {
            let sound_radius = match old_kind {
                TileKind::ExteriorWall | TileKind::InteriorWall | TileKind::Pillar => 4.5,
                _ => 3.5,
            };
            return Some(TileDamageResult {
                damaged: true,
                destroyed: false,
                material,
                old_kind,
                new_kind: old_kind,
                sound_radius,
                light_changed: false,
                collapsed_cells: 0,
            });
        }

        let was_load_bearing = cell.load_bearing;
        let (new_kind, sound_radius, light_changed) = match old_kind {
            TileKind::Window => (TileKind::BrokenWindow, 8.5, false),
            TileKind::Streetlight => (TileKind::BrokenStreetlight, 9.5, true),
            TileKind::Door { open, .. } | TileKind::GarageDoor { open, .. } => {
                (TileKind::Rubble, 7.5, !open)
            }
            TileKind::Prop(prop) => (
                TileKind::Rubble,
                7.5,
                matches!(prop, PropKind::Shed | PropKind::BirchTree),
            ),
            TileKind::InteriorWall | TileKind::ExteriorWall | TileKind::Pillar => {
                (TileKind::Rubble, 14.0, true)
            }
            other => (other, 0.0, false),
        };

        if let Some(target) = self.cell_mut_world(tile) {
            target.set_kind(new_kind, Material::None);
            target.load_bearing = false;
        }

        if old_kind == TileKind::Streetlight {
            let cx = tile.x.div_euclid(CHUNK_SIZE);
            let cy = tile.y.div_euclid(CHUNK_SIZE);
            if let Some(chunk) = self.chunks.get_mut(&(cx, cy)) {
                for light in &mut chunk.lights {
                    if light.kind == LightKind::Streetlight
                        && light.wx == tile.x
                        && light.wy == tile.y
                        && light.floor == tile.floor
                    {
                        light.active = false;
                    }
                }
            }
        }

        let mut collapsed_cells = 0u8;
        if was_load_bearing && tile.floor < (COUNTY_FLOORS - 1) as u8 {
            collapsed_cells = self.resolve_structural_collapse(tile.x, tile.y, tile.floor);
        }

        self.terrain_version += 1;

        Some(TileDamageResult {
            damaged: true,
            destroyed: true,
            material,
            old_kind,
            new_kind,
            sound_radius,
            light_changed: light_changed || collapsed_cells > 0,
            collapsed_cells,
        })
    }

    fn toggle_door(&mut self, tile: Tile3D) -> Option<bool> {
        if !self.in_window(tile.pos()) {
            return None;
        }
        let cell = self.cell_mut_world(tile)?;
        let (now_open, kind) = match cell.kind {
            TileKind::Door { open, exterior } => (
                !open,
                TileKind::Door {
                    open: !open,
                    exterior,
                },
            ),
            TileKind::GarageDoor { open, segment } => (
                !open,
                TileKind::GarageDoor {
                    open: !open,
                    segment,
                },
            ),
            _ => return None,
        };
        cell.kind = kind;
        self.mark_chunk_dirty(tile.pos());
        if self.rooms_version == self.terrain_version {
            // Doors bound room membership in either state. Only LOS and light
            // caches need invalidation when a door opens or closes.
            self.rooms_version = self.terrain_version + 1;
        }
        self.terrain_version += 1;
        Some(now_open)
    }

    fn register_dynamic_flash(
        &mut self,
        pos: Vec3,
        floor: Floor,
        radius: f32,
        intensity: u8,
        ttl_ticks: u8,
    ) {
        if ttl_ticks == 0 || intensity == 0 || radius <= 0.0 {
            return;
        }
        if self.flashes.len() >= MAX_DYNAMIC_FLASHES {
            self.flashes.remove(0);
        }
        self.flashes.push(DynamicFlash {
            pos,
            floor,
            radius,
            intensity,
            ttl_ticks,
        });
    }
}

fn any_cardinal_neighbor<F: FnMut(Position) -> bool>(p: Position, mut f: F) -> bool {
    [(0, -1), (1, 0), (0, 1), (-1, 0)]
        .into_iter()
        .any(|(dx, dy)| f(Position::new(p.x + dx, p.y + dy)))
}

fn all_cardinal_neighbors<F: FnMut(Position) -> bool>(p: Position, mut f: F) -> bool {
    [(0, -1), (1, 0), (0, 1), (-1, 0)]
        .into_iter()
        .all(|(dx, dy)| f(Position::new(p.x + dx, p.y + dy)))
}

fn any_8_neighbor<F: FnMut(Position) -> bool>(p: Position, mut f: F) -> bool {
    for dy in -1..=1 {
        for dx in -1..=1 {
            if (dx != 0 || dy != 0) && f(Position::new(p.x + dx, p.y + dy)) {
                return true;
            }
        }
    }
    false
}

fn building_style_and_name(b: &Building, seed: u64) -> (BuildingStyle, &'static str) {
    match b.kind {
        BuildingKind::Bungalow => {
            let h = mix64(seed ^ ((b.min.x as u64) << 16) ^ (b.min.y as u64));
            let style = if h.is_multiple_of(2) {
                BuildingStyle::BirchSage
            } else {
                BuildingStyle::WarmPutty
            };
            (style, "Bungalow")
        }
        BuildingKind::Duplex => (BuildingStyle::ColonialBrick, "Duplex"),
        BuildingKind::SplitLevel => (BuildingStyle::BlueClapboard, "Split-Level"),
        BuildingKind::Storefront => (BuildingStyle::DowntownStorefront, "Storefront"),
        BuildingKind::Office => (BuildingStyle::DowntownOffice, "Office"),
        BuildingKind::Apartments => (BuildingStyle::DowntownApartments, "Apartments"),
        BuildingKind::Hospital => (BuildingStyle::HospitalClinical, "Hospital"),
        BuildingKind::Precinct => (BuildingStyle::PolicePrecinct, "Police Precinct"),
        BuildingKind::ArmyBase => (BuildingStyle::ArmyBarracks, "Army Base"),
        BuildingKind::Cabin => (BuildingStyle::WoodlandCabin, "Woodland Cabin"),
        BuildingKind::Barn => (BuildingStyle::RuralBarn, "Rural Barn"),
    }
}

fn room_at_building(b: &Building, p: Position, floor: Floor) -> Option<RoomKind> {
    b.layout
        .iter()
        .find(|r| {
            r.floor == floor
                && (r.min.x..=r.max.x).contains(&p.x)
                && (r.min.y..=r.max.y).contains(&p.y)
        })
        .map(|r| r.kind)
}

fn surface_for_room(room: Option<RoomKind>) -> Surface {
    match room {
        Some(RoomKind::Kitchen | RoomKind::Bathroom | RoomKind::Pharmacy | RoomKind::Ward) => {
            Surface::KitchenTile
        }
        Some(RoomKind::Bedroom | RoomKind::Office | RoomKind::Apartment | RoomKind::Lobby) => {
            Surface::Carpet
        }
        Some(
            RoomKind::Garage
            | RoomKind::MotorPool
            | RoomKind::Cells
            | RoomKind::Armory
            | RoomKind::Storage
            | RoomKind::Barracks,
        ) => Surface::Driveway,
        Some(RoomKind::Living | RoomKind::Hall | RoomKind::Shop | RoomKind::Dining) | None => {
            Surface::WoodFloor
        }
    }
}

fn prop_for_room(room: Option<RoomKind>, p: Position) -> PropKind {
    match room {
        Some(RoomKind::Bedroom | RoomKind::Barracks | RoomKind::Ward) => PropKind::Bed,
        Some(RoomKind::Kitchen | RoomKind::Bathroom | RoomKind::Pharmacy | RoomKind::Shop) => {
            PropKind::Counter
        }
        Some(RoomKind::Living | RoomKind::Apartment | RoomKind::Lobby) => {
            if (p.x + p.y).rem_euclid(2) == 0 {
                PropKind::Sofa
            } else {
                PropKind::Table
            }
        }
        Some(RoomKind::Office | RoomKind::Hall | RoomKind::Dining) | None => PropKind::Table,
        Some(RoomKind::Cells) => PropKind::Bench,
        Some(RoomKind::Armory | RoomKind::Storage | RoomKind::Garage | RoomKind::MotorPool) => {
            PropKind::Crate
        }
    }
}

fn compute_stair_dir(b: &Building, p: Position, floor: Floor) -> (i8, i8) {
    for (dx, dy) in [(1, 0), (0, 1), (-1, 0), (0, -1)] {
        let q = Position::new(p.x + dx, p.y + dy);
        if matches!(b.feature_at(q, floor), Some(Feature::Floor | Feature::Door)) {
            return (dx as i8, dy as i8);
        }
    }
    (1, 0)
}

fn roll_infected_ammo_drop(seed: u64, id: MonsterId) -> Option<CacheLoot> {
    let roll = mix64(seed ^ id.0 ^ 0x4452_4f50_5045_4441);
    if !roll.is_multiple_of(5) {
        return None;
    }
    Some(match (roll >> 32) % 10 {
        0..=2 => CacheLoot {
            pistol_ammo: 20,
            ..CacheLoot::default()
        },
        3..=4 => CacheLoot {
            shotgun_ammo: 12,
            ..CacheLoot::default()
        },
        5..=7 => CacheLoot {
            rifle_ammo: 48,
            ..CacheLoot::default()
        },
        8 => CacheLoot {
            rockets: 3,
            ..CacheLoot::default()
        },
        _ => CacheLoot {
            flame_fuel: 120,
            ..CacheLoot::default()
        },
    })
}

fn roll_cache_loot(
    seed: u64,
    pos: Position,
    floor: Floor,
    loot_kind: crate::LootKind,
    district: District,
) -> (CacheKind, CacheLoot) {
    let h = mix64(
        seed ^ ((pos.x as u64 as u32 as u64) << 32)
            ^ (pos.y as u64 as u32 as u64)
            ^ ((floor as u64) << 48)
            ^ 0xca7c_4e01,
    );
    match loot_kind {
        crate::LootKind::Medkit => {
            let medkits = if district == District::Hospital && h.is_multiple_of(3) {
                2
            } else {
                1
            };
            (
                CacheKind::Medkit,
                CacheLoot {
                    medkits,
                    ..CacheLoot::default()
                },
            )
        }
        crate::LootKind::Firearm => {
            let loot = match district {
                District::Police | District::MilitaryBase => match h % 10 {
                    0..=1 => CacheLoot {
                        weapon: Some(Weapon::Pistol),
                        pistol_ammo: 12,
                        ..CacheLoot::default()
                    },
                    2..=6 => CacheLoot {
                        weapon: Some(Weapon::Shotgun),
                        shotgun_ammo: 8,
                        ..CacheLoot::default()
                    },
                    _ => CacheLoot {
                        weapon: Some(Weapon::RocketLauncher),
                        rockets: 3,
                        ..CacheLoot::default()
                    },
                },
                District::City => match h % 10 {
                    0..=4 => CacheLoot {
                        weapon: Some(Weapon::Pistol),
                        pistol_ammo: 10,
                        ..CacheLoot::default()
                    },
                    5..=8 => CacheLoot {
                        weapon: Some(Weapon::Shotgun),
                        shotgun_ammo: 6,
                        ..CacheLoot::default()
                    },
                    _ => CacheLoot {
                        weapon: Some(Weapon::RocketLauncher),
                        rockets: 2,
                        ..CacheLoot::default()
                    },
                },
                _ => match h % 6 {
                    0..=3 => CacheLoot {
                        weapon: Some(Weapon::Pistol),
                        pistol_ammo: 8,
                        ..CacheLoot::default()
                    },
                    4 => CacheLoot {
                        weapon: Some(Weapon::Shotgun),
                        shotgun_ammo: 6,
                        ..CacheLoot::default()
                    },
                    _ => CacheLoot {
                        weapon: Some(Weapon::Axe),
                        ..CacheLoot::default()
                    },
                },
            };
            (CacheKind::Weapon, loot)
        }
        crate::LootKind::Ammo => {
            let loot = match district {
                District::Police | District::MilitaryBase => match h % 5 {
                    0..=1 => CacheLoot {
                        pistol_ammo: 16,
                        ..CacheLoot::default()
                    },
                    2..=3 => CacheLoot {
                        shotgun_ammo: 10,
                        ..CacheLoot::default()
                    },
                    _ => CacheLoot {
                        rockets: 2,
                        pistol_ammo: 8,
                        ..CacheLoot::default()
                    },
                },
                _ => match h % 3 {
                    0 => CacheLoot {
                        pistol_ammo: 10,
                        ..CacheLoot::default()
                    },
                    1 => CacheLoot {
                        shotgun_ammo: 6,
                        ..CacheLoot::default()
                    },
                    _ => CacheLoot {
                        pistol_ammo: 6,
                        shotgun_ammo: 4,
                        ..CacheLoot::default()
                    },
                },
            };
            (CacheKind::Ammo, loot)
        }
        crate::LootKind::Tools => {
            if h.is_multiple_of(3) {
                (
                    CacheKind::Weapon,
                    CacheLoot {
                        weapon: Some(Weapon::Axe),
                        medkits: u8::from(h.is_multiple_of(6)),
                        ..CacheLoot::default()
                    },
                )
            } else {
                (
                    CacheKind::Mixed,
                    CacheLoot {
                        medkits: 1,
                        pistol_ammo: 4,
                        ..CacheLoot::default()
                    },
                )
            }
        }
        crate::LootKind::Household => {
            let loot = match h % 4 {
                0 => CacheLoot {
                    medkits: 1,
                    pistol_ammo: 4,
                    ..CacheLoot::default()
                },
                1 => CacheLoot {
                    pistol_ammo: 8,
                    ..CacheLoot::default()
                },
                2 => CacheLoot {
                    shotgun_ammo: 4,
                    medkits: 1,
                    ..CacheLoot::default()
                },
                _ => CacheLoot {
                    medkits: 1,
                    ..CacheLoot::default()
                },
            };
            (CacheKind::Mixed, loot)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{ActionEvent, ActionGame, ActionInput, InteractPrompt, MonsterKind, Stage};

    #[test]
    fn fort_infected_drop_can_be_searched_once_without_a_crate_collider() {
        let seed = 42;
        let mut game = ActionGame::fort_defense(seed).expect("Fort Defense");
        let origin = game.fort_layout().unwrap().origin;
        let player_tile = Tile3D::new(origin.x + 3, origin.y + 6, 0);
        let tile = Tile3D::new(player_tile.x + 1, player_tile.y, 0);
        assert_eq!(game.teleport(player_tile), Some(player_tile));
        let id = (1..100)
            .map(|i| MonsterId((1 << 63) | i))
            .find(|&id| roll_infected_ammo_drop(seed, id).is_some())
            .unwrap();
        let loot = roll_infected_ammo_drop(seed, id).unwrap();
        let mut monster = Monster::new_in_world(id, MonsterKind::Shambler, 0, tile, &game.stage);
        monster.hp = 1;
        game.monsters.push(monster);

        let before = game.hud();
        game.step(ActionInput {
            select_weapon: Some(Weapon::Pistol),
            aim: Some(Vec2::new(1.0, 0.0)),
            fire: true,
            ..ActionInput::default()
        });
        assert!(game.events().iter().any(|event| matches!(event,
            ActionEvent::MonsterDown { id: killed, .. } if *killed == id
        )));
        let drops: Vec<_> = game
            .caches()
            .into_iter()
            .filter(|cache| cache.kind == CacheKind::DroppedAmmo)
            .collect();
        assert_eq!(drops.len(), 1);
        assert_eq!(drops[0].pos, tile);
        assert_eq!(drops[0].loot, loot);
        assert!(!game.has_supply_crate(tile));
        assert_eq!(game.teleport(tile), Some(tile));
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Search);

        let reserve_before = game.inventory().reserve.iter().copied().sum::<u16>();
        let interact = ActionInput {
            interact: true,
            ..ActionInput::default()
        };
        game.step(interact);
        assert!(game.events().iter().any(|event| matches!(event,
            ActionEvent::Looted { at, loot: found, .. } if *at == tile && *found == loot
        )));
        let ammo =
            loot.pistol_ammo + loot.shotgun_ammo + loot.rockets + loot.flame_fuel + loot.rifle_ammo;
        assert_eq!(
            game.inventory().reserve.iter().copied().sum::<u16>(),
            reserve_before + ammo
        );
        assert!(!game.caches().iter().any(|cache| cache.id == drops[0].id));
        assert_eq!(game.hud().caches_total, before.caches_total);
        assert_eq!(game.hud().caches_found, before.caches_found);
        game.step(interact);
        assert!(
            !game
                .events()
                .iter()
                .any(|event| matches!(event, ActionEvent::Looted { .. }))
        );
    }

    #[test]
    fn county_infected_from_distinct_id_ranges_leave_separate_ammo_drops() {
        let seed = 42;
        let mut game = ActionGame::county(seed);
        let at = game.player_tile();
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        let tiles: Vec<_> = (-3..=3)
            .flat_map(|dy| (-3..=3).map(move |dx| Tile3D::new(at.x + dx, at.y + dy, at.floor)))
            .filter(|&tile| tile != at && county.valid_ammo_drop_tile(tile))
            .filter(|tile| !game.prop_index.by_tile.contains_key(tile))
            .take(2)
            .collect();
        assert_eq!(tiles.len(), 2);
        let ids = (1_000_000..)
            .map(|low| [MonsterId(low), MonsterId((1 << 63) | low)])
            .find(|ids| ids.iter().all(|&id| roll_infected_ammo_drop(seed, id).is_some()))
            .expect("both infected roll an ammo drop");
        game.monsters.clear();
        for (id, &tile) in ids.into_iter().zip(&tiles) {
            let mut infected = Monster::new_in_world(id, MonsterKind::Shambler, 0, tile, &game.stage);
            infected.hp = 0;
            infected.alive = false;
            game.monsters.push(infected);
        }

        game.step(ActionInput::default());

        let drops: Vec<_> = game
            .caches()
            .into_iter()
            .filter(|cache| cache.kind == CacheKind::DroppedAmmo)
            .collect();
        assert_eq!(drops.len(), 2);
        assert_ne!(drops[0].id, drops[1].id);
        for (id, tile) in ids.into_iter().zip(tiles) {
            let drop = drops.iter().find(|drop| drop.pos == tile).unwrap();
            assert_eq!(Some(drop.loot), roll_infected_ammo_drop(seed, id));
        }
    }

    #[test]
    fn infected_ammo_rolls_are_seeded_and_unclaimed_drops_are_bounded() {
        let mut game = ActionGame::fort_defense(42).expect("Fort Defense");
        let origin = game.fort_layout().unwrap().origin;
        let Stage::County(county) = &mut game.stage else {
            unreachable!()
        };
        let ids: Vec<_> = (0..500).map(|i| MonsterId((1 << 63) | i)).collect();
        let rolls = |seed| {
            ids.iter()
                .map(|&id| roll_infected_ammo_drop(seed, id))
                .collect::<Vec<_>>()
        };
        let first = rolls(42);
        let dropped = first.iter().flatten().count();
        assert!((75..=125).contains(&dropped));
        assert_eq!(first, rolls(42));
        assert_ne!(first, rolls(7));

        let tiles: Vec<_> = (1..=17)
            .flat_map(|dy| (1..=5).map(move |dx| Tile3D::new(origin.x + dx, origin.y + dy, 0)))
            .filter(|&tile| county.valid_ammo_drop_tile(tile))
            .collect();
        let winning_ids = ids
            .into_iter()
            .zip(first)
            .filter_map(|(id, roll)| roll.map(|_| id));
        let count = MAX_AMMO_DROPS + 1;
        for (id, tile) in winning_ids.zip(tiles).take(count) {
            let monster =
                Monster::new_in_world(id, MonsterKind::Shambler, 0, tile, county.as_ref());
            county.drop_infected_ammo(42, &monster, |_| false);
        }
        assert_eq!(county.ammo_drops.len(), MAX_AMMO_DROPS);
        let occupied_tiles: HashSet<_> = county.ammo_drops().map(|drop| drop.pos).collect();
        assert_eq!(occupied_tiles.len(), MAX_AMMO_DROPS);
    }

    #[test]
    fn signed_generated_site_keeps_door_cache_and_infected_on_revisit() {
        let world = World::new(42);
        let (cx, cy, site) = (-16..0)
            .flat_map(|cy| (-16..0).map(move |cx| (cx, cy)))
            .find_map(|(cx, cy)| {
                let sites = world.expansion_sites(cx, cy);
                (!sites.buildings.is_empty()
                    && !sites.loot.is_empty()
                    && !sites.infected.is_empty())
                .then(|| (cx, cy, sites))
            })
            .expect("signed expansion site has a building, cache and infected");
        let building = &site.buildings[0];
        let door = Tile3D::from_pos(building.entry, 0);
        let loot_pos = site.loot[0].position;
        let infected_ids: HashSet<_> = site
            .infected
            .iter()
            .enumerate()
            .map(|(slot, _)| MonsterId::from_chunk_slot(cx, cy, slot as u16))
            .collect();
        let mut stage = CountyStage::new(&world, 42).0;
        let mut active = Vec::new();
        stage.sync_active_window(&world, building.entry, &mut active);
        stage.materialize_chunk(&world, cx, cy);
        let cache_id = stage
            .caches()
            .iter()
            .find(|cache| cache.pos.pos() == loot_pos)
            .expect("generated cache materialized")
            .id;
        assert!(matches!(
            stage.cell_at_world(door).unwrap().kind,
            TileKind::Door { open: false, .. }
        ));
        assert_eq!(stage.toggle_door(door), Some(true));
        assert!(stage.take_cache(cache_id).is_some());
        assert!(stage.take_cache(cache_id).is_none());

        stage.sync_active_window(
            &world,
            Position::new((cx + 30) * CHUNK_SIZE, (cy + 30) * CHUNK_SIZE),
            &mut active,
        );
        assert!(
            !stage.in_window(loot_pos),
            "encounter leaves the active simulation window"
        );
        assert!(
            stage.chunks.contains_key(&(cx, cy)),
            "site chunks retain edits while hibernated"
        );
        stage.sync_active_window(&world, building.entry, &mut active);
        assert!(
            stage.chunks.contains_key(&(cx, cy)),
            "encounter chunk rematerializes"
        );
        assert!(matches!(
            stage.cell_at_world(door).unwrap().kind,
            TileKind::Door { open: true, .. }
        ));
        assert!(
            stage
                .caches()
                .iter()
                .find(|cache| cache.id == cache_id)
                .unwrap()
                .opened
        );
        assert!(infected_ids.iter().all(|id| {
            active.iter().any(|monster| monster.id == *id)
                || stage
                    .hibernated_monsters
                    .values()
                    .flatten()
                    .any(|monster| monster.id == *id)
        }));
        assert!(
            stage
                .find_teleport_destination(&world, Tile3D::new(i32::MIN, 0, 0))
                .is_none()
        );
        assert!(
            stage
                .find_teleport_destination(&world, Tile3D::new(i32::MAX, 0, 0))
                .is_none()
        );
    }

    #[test]
    fn signed_town_streams_blueprints_and_hospital_state_across_chunk_seams() {
        let seed = 7;
        let world = World::new(seed);
        let town = (-32..0)
            .flat_map(|cy| (-32..32).map(move |cx| (cx, cy)))
            .find_map(|(cx, cy)| world.expansion_town(cx, cy))
            .expect("signed town");
        let gas = town
            .plans()
            .find(|plan| plan.structures.iter().any(|s| s.archetype == "gas_mart"))
            .unwrap();
        let structures: Vec<_> = town.plans().flat_map(|plan| &plan.structures).collect();
        let mut chunks: Vec<_> = town
            .plans()
            .flat_map(|plan| {
                let min_x = plan.bounds.min.x.div_euclid(CHUNK_SIZE);
                let max_x = plan.bounds.max.x.div_euclid(CHUNK_SIZE);
                let min_y = plan.bounds.min.y.div_euclid(CHUNK_SIZE);
                let max_y = plan.bounds.max.y.div_euclid(CHUNK_SIZE);
                (min_y..=max_y).flat_map(move |cy| (min_x..=max_x).map(move |cx| (cx, cy)))
            })
            .collect();
        chunks.sort_unstable();
        chunks.dedup();
        let (mut forward, _, _) = CountyStage::new(&world, seed);
        let (mut reverse, _, _) = CountyStage::new(&world, seed);
        for &(cx, cy) in &chunks {
            forward.materialize_chunk(&world, cx, cy);
        }
        for &(cx, cy) in chunks.iter().rev() {
            reverse.materialize_chunk(&world, cx, cy);
        }
        for structure in structures {
            assert_eq!(
                blueprint_snapshot(&forward, structure),
                blueprint_snapshot(&reverse, structure)
            );
            assert_blueprint_door_sweep(&mut forward, structure);
        }
        for &(p, _) in &gas.outdoor.vehicle_slots {
            assert_eq!(
                forward
                    .blueprint_prop_anchors()
                    .iter()
                    .filter(|anchor| anchor.id == PropId::Car && anchor.tile.pos() == p)
                    .count(),
                1
            );
        }

        let (gas_cx, gas_cy) = (
            gas.bounds.min.x.div_euclid(CHUNK_SIZE),
            gas.bounds.min.y.div_euclid(CHUNK_SIZE),
        );
        let hospital = (gas_cy - 4..=gas_cy + 4)
            .flat_map(|cy| (gas_cx - 6..=gas_cx + 6).map(move |cx| (cx, cy)))
            .find_map(|(cx, cy)| town.chunk_sites(cx, cy).buildings.first().copied())
            .expect("hospital in signed town");
        let door = Tile3D::from_pos(hospital.entry, 0);
        let mut active = Vec::new();
        forward.sync_active_window(&world, hospital.entry, &mut active);
        let cache = forward
            .caches()
            .iter()
            .find(|cache| {
                cache.pos.floor > 0
                    && hospital
                        .feature_at(cache.pos.pos(), cache.pos.floor)
                        .is_some_and(|feature| {
                            feature == Feature::Floor || feature == Feature::Door
                        })
            })
            .expect("hospital upper floor cache")
            .id;
        assert_eq!(forward.toggle_door(door), Some(true));
        assert!(forward.take_cache(cache).is_some());

        forward.sync_active_window(&world, Position::new(900, -900), &mut active);
        assert!(!forward.in_window(hospital.entry));
        forward.sync_active_window(&world, hospital.entry, &mut active);
        assert!(matches!(
            forward.tile_kind(door),
            TileKind::Door { open: true, .. }
        ));
        assert!(forward.take_cache(cache).is_none());
    }

    #[test]
    fn clean_site_free_expansion_chunks_are_evicted_outside_the_window() {
        let world = World::new(42);
        let mut stage = CountyStage::new(&world, 42).0;
        let (cx, cy) = stage
            .evictable_chunks
            .iter()
            .copied()
            .min_by_key(|&(cx, cy)| (cy, cx))
            .expect("initial window contains clean site-free chunks");
        stage.sync_active_window(
            &world,
            Position::new((cx + 40) * CHUNK_SIZE, (cy + 40) * CHUNK_SIZE),
            &mut Vec::new(),
        );
        assert!(!stage.chunks.contains_key(&(cx, cy)));
        stage.materialize_chunk(&world, cx, cy);
        assert!(
            stage.chunks.contains_key(&(cx, cy)),
            "baseline can be regenerated"
        );
    }
    use crate::spatial::{Aabb3, ColliderKind, FLOOR_H, Vec3};
    use crate::{CountyFixture, DoorAxis};

    #[test]
    fn generated_doors_and_gates_pass_runtime_bilateral_capsule_sweep() {
        use crate::spatial::SpatialWorld;
        use crate::spatial::collision::sweep_circle_rect_2d;
        let mut failures = Vec::new();
        for seed in crate::test_support::audit_seeds(&[0, 1, 5, 42]) {
            let world = World::new(seed);
            let (mut stage, _, _) = CountyStage::new(&world, seed);
            for building in &world.sites().unwrap().buildings {
                for floor in 0..building.floors {
                    for y in building.min.y..=building.max.y {
                        for x in building.min.x..=building.max.x {
                            let pos = Position::new(x, y);
                            if !matches!(
                                building.feature_at(pos, floor),
                                Some(Feature::Door | Feature::Gate)
                            ) {
                                continue;
                            }
                            let axis = building
                                .door_axis_at(pos, floor)
                                .expect("generated door axis");
                            for cy in
                                ((y - 2).div_euclid(CHUNK_SIZE))..=((y + 2).div_euclid(CHUNK_SIZE))
                            {
                                for cx in ((x - 2).div_euclid(CHUNK_SIZE))
                                    ..=((x + 2).div_euclid(CHUNK_SIZE))
                                {
                                    if (0..CHUNKS_PER_SIDE).contains(&cx)
                                        && (0..CHUNKS_PER_SIDE).contains(&cy)
                                    {
                                        stage.materialize_chunk(&world, cx, cy);
                                    }
                                }
                            }
                            let tangent = axis.tangent();
                            for sign in [-1, 1] {
                                let anchor_pos =
                                    Position::new(x + sign * tangent.0, y + sign * tangent.1);
                                let anchor = building.feature_at(anchor_pos, floor);
                                if !matches!(anchor, Some(Feature::Wall(_)) | Some(Feature::Fence))
                                    && failures.len() < 30
                                {
                                    failures.push(format!("seed {seed} {:?} {pos:?} F{floor} {axis:?}: missing jamb anchor {anchor_pos:?}: {anchor:?}", building.kind));
                                }
                            }
                            let tile = Tile3D::from_pos(pos, floor);
                            let cell = stage.cell_at_world(tile).expect("door cell");
                            let TileKind::Door { exterior, .. } = cell.kind else {
                                panic!(
                                    "seed {seed} {:?} {tile:?}: generated door became {:?}",
                                    building.kind, cell.kind
                                );
                            };
                            assert_eq!(
                                cell.door_axis,
                                Some(axis),
                                "seed {seed} {:?} {tile:?}",
                                building.kind
                            );
                            let base = stage.building_by_id(cell.building_id).map_or_else(
                                || world.elevation_at(tile.center()).unwrap_or(0.0),
                                |info| info.foundation_z + floor as f32 * FLOOR_H,
                            );
                            let normal = axis.normal();
                            let direction = Vec2::new(normal.0 as f32, normal.1 as f32);
                            let center = tile.center();
                            for open in [true, false] {
                                stage.cell_mut_world(tile).unwrap().set_kind(
                                    TileKind::Door { open, exterior },
                                    Material::WoodDoor,
                                );
                                let query = Aabb3::new(
                                    center.extend(base) - Vec3::new(1.5, 1.5, 0.01),
                                    center.extend(base + super::super::PLAYER_HEIGHT)
                                        + Vec3::new(1.5, 1.5, 0.01),
                                );
                                let mut colliders = Vec::new();
                                stage.colliders_in(query, &mut colliders);
                                for sign in [-1.0, 1.0] {
                                    let start = center - direction * (sign * 0.8);
                                    let delta = direction * (sign * 1.6);
                                    let hit = colliders.iter().find(|c| {
                                        c.bounds.max.z > base + 0.001
                                            && c.bounds.min.z
                                                < base + super::super::PLAYER_HEIGHT - 0.001
                                            && sweep_circle_rect_2d(
                                                start,
                                                delta,
                                                super::super::PLAYER_RADIUS,
                                                c.bounds.min.xy(),
                                                c.bounds.max.xy(),
                                            )
                                            .is_some()
                                    });
                                    let valid = if open {
                                        hit.is_none()
                                    } else {
                                        hit.is_some_and(|c| matches!(c.kind, ColliderKind::ClosedDoor { tile: t } if t == tile))
                                    };
                                    if !valid && failures.len() < 30 {
                                        failures.push(format!("seed {seed} {:?} {tile:?} {axis:?} open={open} direction {sign}: {hit:?}", building.kind));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let plans = world.fixture_plans();
            assert!(
                !plans.is_empty(),
                "seed {seed}: default county fixtures must be enumerated"
            );
            for plan in &plans {
                for structure in &plan.structures {
                    for (cx, cy) in fixture_chunks(structure) {
                        stage.materialize_chunk(&world, cx, cy);
                    }
                    assert_blueprint_door_sweep(&mut stage, structure);
                }
            }
        }
        assert!(
            failures.is_empty(),
            "runtime doorway failures (first 30):\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn six_floor_structure_allocates_sparse_wings_and_collapses_through_the_tower() {
        let world = World::new(42);
        let (mut stage, _, _) = CountyStage::new(&world, 42);
        let (cx, cy) = (stage.window_cx, stage.window_cy);
        let adjacent = cx + 1;
        let tower = Position::new(adjacent * CHUNK_SIZE - 2, cy * CHUNK_SIZE + 4);
        let podium = Position::new(adjacent * CHUNK_SIZE, tower.y);
        assert_eq!(stage.chunk_allocated_floors(cx, cy), Some(1));
        assert_eq!(stage.chunk_allocated_floors(adjacent, cy), Some(1));
        let (wings, wing_count) = BuildingInfo::from_wings_slice(
            &[
                WingRect::new(tower.x, tower.y, tower.x + 1, tower.y, 6),
                WingRect::new(podium.x, podium.y, podium.x, podium.y, 2),
            ],
            WingRect::default(),
        );
        let info = BuildingInfo {
            id: 0,
            uid: BuildingUid::default(),
            name: "Stepped tower",
            x: tower.x,
            y: tower.y,
            width: 3,
            height: 1,
            floors: 6,
            style: BuildingStyle::HospitalClinical,
            front_door: tower,
            foundation_z: 0.0,
            wings,
            wing_count,
        };
        let mut cells = Vec::new();
        for (pos, height) in [
            (tower, 6),
            (Position::new(tower.x + 1, tower.y), 6),
            (podium, 2),
        ] {
            for floor in 0..height {
                let support = pos == tower && floor == 0;
                cells.push(CustomCellSpec {
                    pos,
                    floor,
                    surface: Surface::WoodFloor,
                    kind: if support {
                        TileKind::InteriorWall
                    } else {
                        TileKind::Empty
                    },
                    material: if support {
                        Material::Drywall
                    } else {
                        Material::None
                    },
                    indoor: true,
                    load_bearing: support,
                    stair_dir: (0, 0),
                    stair_segment: StairSegment::Single,
                    door_axis: None,
                });
            }
        }
        let id = stage.stamp_custom_building(
            &world,
            info,
            &cells,
            Tile3D::from_pos(tower, 0).center(),
            0,
        );
        assert_eq!(stage.window_max_floors(), 6);
        assert_eq!(stage.chunk_allocated_floors(cx, cy), Some(6));
        assert_eq!(stage.chunk_allocated_floors(adjacent, cy), Some(2));
        assert_eq!(
            stage.tile_render_info(podium, 2).unwrap().surface,
            Surface::Air
        );

        let roofs_at = |stage: &CountyStage, pos| {
            let xy = Tile3D::from_pos(pos, 0).center();
            let mut colliders = Vec::new();
            stage.colliders_in(
                Aabb3::new(
                    xy.extend(0.0) - Vec3::new(0.1, 0.1, 0.0),
                    xy.extend(8.0 * FLOOR_H) + Vec3::new(0.1, 0.1, 0.0),
                ),
                &mut colliders,
            );
            colliders
                .into_iter()
                .filter_map(|c| match c.kind {
                    ColliderKind::BuildingSlab {
                        building_id,
                        floor,
                        is_roof: true,
                    } if building_id == id => Some((floor, c.bounds.max.z)),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(roofs_at(&stage, tower), vec![(6, 6.0 * FLOOR_H)]);
        assert_eq!(roofs_at(&stage, podium), vec![(2, 2.0 * FLOOR_H)]);

        let base = Tile3D::from_pos(tower, 0);
        let damage = stage.damage_tile(base, DamageKind::RocketBlast).unwrap();
        assert!(damage.destroyed);
        assert!(damage.collapsed_cells > 0);
        for floor in 1..6 {
            let cell = stage.cell_at_world(Tile3D::from_pos(tower, floor)).unwrap();
            assert!(cell.collapsed);
            assert_eq!(cell.surface, Surface::Air);
        }
        assert!(roofs_at(&stage, tower).is_empty());
        assert_eq!(roofs_at(&stage, podium), vec![(2, 2.0 * FLOOR_H)]);
    }

    #[test]
    fn building_uid_and_cache_id_are_independent_of_chunk_visit_order() {
        let world = World::new(42);
        let (mut first, _, _) = CountyStage::new(&world, 42);
        let (mut second, _, _) = CountyStage::new(&world, 42);
        let chunks: Vec<_> = (0..CHUNKS_PER_SIDE)
            .flat_map(|cy| (0..CHUNKS_PER_SIDE).map(move |cx| (cx, cy)))
            .filter(|&(cx, cy)| {
                !first.chunks.contains_key(&(cx, cy))
                    && world
                        .chunk_sites(cx, cy)
                        .is_some_and(|sites| !sites.buildings.is_empty() && !sites.loot.is_empty())
            })
            .take(2)
            .collect();
        assert_eq!(chunks.len(), 2);
        for &(cx, cy) in &chunks {
            first.materialize_chunk(&world, cx, cy);
        }
        for &(cx, cy) in chunks.iter().rev() {
            second.materialize_chunk(&world, cx, cy);
        }
        let buildings = |stage: &CountyStage| {
            let mut buildings: Vec<_> = stage
                .all_buildings
                .iter()
                .map(|b| (b.uid, b.x, b.y))
                .collect();
            buildings.sort_unstable();
            buildings
        };
        let caches = |stage: &CountyStage| {
            let mut caches: Vec<_> = stage.caches.iter().map(|c| (c.id, c.pos)).collect();
            caches.sort_unstable_by_key(|&(id, _)| id);
            caches
        };
        assert_eq!(buildings(&first), buildings(&second));
        assert_eq!(caches(&first), caches(&second));
        for cache in first.caches.clone() {
            assert_eq!(first.take_cache(cache.id), Some(cache.loot));
            assert_eq!(first.take_cache(cache.id), None);
        }
    }

    #[test]
    fn infected_identity_is_independent_of_chunk_visit_order() {
        let world = World::new(42);
        let (mut first, _, _) = CountyStage::new(&world, 42);
        let (mut second, _, _) = CountyStage::new(&world, 42);
        let chunks: Vec<_> = (0..CHUNKS_PER_SIDE)
            .flat_map(|cy| (0..CHUNKS_PER_SIDE).map(move |cx| (cx, cy)))
            .filter(|&(cx, cy)| {
                !first.chunks.contains_key(&(cx, cy))
                    && world
                        .chunk_sites(cx, cy)
                        .is_some_and(|sites| !sites.infected.is_empty())
            })
            .take(2)
            .collect();
        assert_eq!(chunks.len(), 2);
        for &(cx, cy) in &chunks {
            first.materialize_chunk(&world, cx, cy);
        }
        for &(cx, cy) in chunks.iter().rev() {
            second.materialize_chunk(&world, cx, cy);
        }
        for (cx, cy) in chunks {
            let signature = |stage: &CountyStage| {
                stage
                    .hibernated_monsters
                    .get(&(cx, cy))
                    .into_iter()
                    .flatten()
                    .map(|m| (m.id, m.home, m.variant, m.facing))
                    .collect::<Vec<_>>()
            };
            assert_eq!(signature(&first), signature(&second));
        }
    }

    fn fixture_chunks(structure: &PlacedStructure) -> Vec<(i32, i32)> {
        let bounds = structure.bounds;
        let mut chunks = Vec::new();
        for cy in (bounds.min.y.div_euclid(CHUNK_SIZE))..=(bounds.max.y.div_euclid(CHUNK_SIZE)) {
            for cx in (bounds.min.x.div_euclid(CHUNK_SIZE))..=(bounds.max.x.div_euclid(CHUNK_SIZE))
            {
                if (0..CHUNKS_PER_SIDE).contains(&cx) && (0..CHUNKS_PER_SIDE).contains(&cy) {
                    chunks.push((cx, cy));
                }
            }
        }
        chunks
    }

    fn blueprint_snapshot(
        stage: &CountyStage,
        structure: &PlacedStructure,
    ) -> (
        BuildingInfo,
        Vec<(
            Position,
            Floor,
            BuildingUid,
            TileKind,
            Option<DoorAxis>,
            Surface,
            bool,
            bool,
        )>,
        Vec<PropAnchor>,
    ) {
        let mut info = stage
            .all_buildings
            .iter()
            .find(|b| b.uid == BuildingUid(structure.id.0))
            .copied()
            .expect("registered blueprint building");
        // The live numeric slot is assigned as chunks stream in. The UID is stable.
        info.id = 0;
        let mut cells = Vec::new();
        for (local, pos, _) in structure.world_cells() {
            let Some(cell) = stage.cell_at_world(Tile3D::from_pos(pos, local.floor)) else {
                continue;
            };
            let owner = stage
                .building_by_id(cell.building_id)
                .map_or(BuildingUid::default(), |b| b.uid);
            cells.push((
                pos,
                local.floor,
                owner,
                cell.kind,
                cell.door_axis,
                cell.surface,
                cell.indoor,
                cell.load_bearing,
            ));
        }
        cells.sort_by_key(|cell| (cell.0.x, cell.0.y, cell.1));
        let expected_props: std::collections::HashSet<_> = structure
            .props_world()
            .into_iter()
            .map(|prop| prop.anchor_uid)
            .collect();
        let mut props: Vec<_> = stage
            .blueprint_prop_anchors()
            .iter()
            .copied()
            .filter(|anchor| expected_props.contains(&anchor.anchor_uid))
            .collect();
        props.sort_by_key(|anchor| anchor.anchor_uid);
        (info, cells, props)
    }

    #[test]
    fn starter_rifle_is_reachable_reproducible_and_persists_in_both_county_paths() {
        use std::collections::{HashSet, VecDeque};

        for fixture in [CountyFixture::ResidentialStreet, CountyFixture::None] {
            let world = World::with_fixture(42, fixture);
            let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
            let (replay, _, _) = CountyStage::new(&world, 42);
            let rifle = stage
                .caches()
                .iter()
                .find(|cache| cache.loot.weapon == Some(Weapon::AssaultRifle))
                .expect("starter rifle");
            let (id, target) = (rifle.id, rifle.pos);
            assert_eq!(rifle.loot.rifle_ammo, 72);
            assert_eq!(
                replay
                    .caches()
                    .iter()
                    .find(|cache| cache.id == id)
                    .unwrap()
                    .pos,
                target
            );
            assert!(stage.circle_walkable_world_pos(target.center(), 0, PLAYER_COLLISION_RADIUS));
            let mut visited = HashSet::from([spawn]);
            let mut queue = VecDeque::from([spawn]);
            while let Some(tile) = queue.pop_front() {
                if tile == target {
                    break;
                }
                for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                    let next = Tile3D::new(tile.x + dx, tile.y + dy, 0);
                    if !visited.contains(&next) && stage.is_walkable_world(next, false) {
                        visited.insert(next);
                        queue.push_back(next);
                    }
                }
            }
            assert!(
                visited.contains(&target),
                "{fixture:?}: rifle unreachable from spawn"
            );
            assert_eq!(
                stage.take_cache(id).unwrap().weapon,
                Some(Weapon::AssaultRifle)
            );
            let far = Position::new(target.x + CHUNK_SIZE * 12, target.y + CHUNK_SIZE * 12);
            stage.sync_active_window(&world, far, &mut monsters);
            stage.sync_active_window(&world, target.pos(), &mut monsters);
            assert!(stage.take_cache(id).is_none());
        }
    }

    #[test]
    fn default_county_entry_uses_reference_street_and_legacy_is_explicit() {
        let seed = 42;
        let world = World::new(seed);
        assert_eq!(world.fixture(), CountyFixture::ResidentialStreet);
        let plans = world.fixture_plans();
        assert_eq!(
            plans
                .iter()
                .filter(|p| p.zone == crate::ZoneKind::Residential)
                .count(),
            5
        );
        assert_eq!(
            plans
                .iter()
                .filter(|p| p.zone == crate::ZoneKind::Commercial)
                .count(),
            2
        );
        let plan = world.fixture_plan().expect("default fixture plan");
        let fridge = plan.structures[0]
            .props_world()
            .into_iter()
            .find(|prop| prop.id == crate::action::PropId::Fridge)
            .expect("Craftsman fixture furnishes a fridge");
        assert_eq!(
            World::with_fixture(seed, CountyFixture::BlueprintLot).fixture(),
            CountyFixture::BlueprintLot
        );
        assert_eq!(
            World::with_fixture(seed, CountyFixture::None).fixture(),
            CountyFixture::None
        );
        assert!(
            World::with_fixture(seed, CountyFixture::None)
                .fixture_plan()
                .is_none()
        );

        let mut game = crate::action::ActionGame::county(seed);
        game.teleport(Tile3D::from_pos(plan.frontage.access, 0))
            .expect("fixture access");
        assert!(
            game.prop_anchors()
                .iter()
                .any(|anchor| anchor.anchor_uid == fridge.anchor_uid),
            "default county run should stream the Craftsman furniture"
        );
        let ranch = world
            .fixture_plans()
            .into_iter()
            .find(|plan| !plan.outdoor.vehicle_slots.is_empty())
            .expect("default county includes the ranch parcel");
        game.teleport(Tile3D::from_pos(ranch.frontage.access, 0))
            .expect("ranch access");
        let car = ranch.outdoor.vehicle_slots[0].0;
        assert!(
            game.prop_anchors()
                .iter()
                .any(|anchor| anchor.id == crate::action::PropId::Car && anchor.tile.pos() == car),
            "default county run should stream the ranch garage car"
        );
    }

    fn assert_blueprint_door_sweep(stage: &mut CountyStage, structure: &PlacedStructure) {
        use crate::spatial::SpatialWorld;
        use crate::spatial::collision::sweep_circle_rect_2d;
        let mut door_cells: Vec<_> = structure
            .blueprint
            .doors
            .iter()
            .map(|door| door.cell)
            .collect();
        door_cells.extend(structure.world_cells().filter_map(|(local, _, cell)| {
            matches!(
                cell.kind,
                crate::BlueprintKind::GarageDoor { segment: 0 | 2 }
            )
            .then_some(local)
        }));
        for local in door_cells {
            let door_pos = structure.transform.local_to_world(local);
            let axis = structure
                .door_axis_at(local)
                .expect("world door axis for authored intent");
            let tile = Tile3D::from_pos(door_pos, local.floor);
            let cell = *stage.cell_at_world(tile).expect("materialized door cell");
            assert!(
                matches!(
                    cell.kind,
                    TileKind::Door { .. } | TileKind::GarageDoor { .. }
                ),
                "authored door at {door_pos:?} became {:?}",
                cell.kind
            );
            assert_eq!(cell.door_axis, Some(axis));
            let info = stage.building_by_id(cell.building_id).expect("door owner");
            assert_eq!(info.uid, BuildingUid(structure.id.0));
            let base = info.foundation_z + f32::from(local.floor) * FLOOR_H;
            let normal = axis.normal();
            let direction = Vec2::new(normal.0 as f32, normal.1 as f32);
            let center = tile.center();
            for open in [true, false] {
                stage.cell_mut_world(tile).unwrap().set_kind(
                    match cell.kind {
                        TileKind::Door { exterior, .. } => TileKind::Door { open, exterior },
                        TileKind::GarageDoor { segment, .. } => {
                            TileKind::GarageDoor { open, segment }
                        }
                        _ => unreachable!(),
                    },
                    Material::WoodDoor,
                );
                let query = Aabb3::new(
                    center.extend(base) - Vec3::new(1.5, 1.5, 0.01),
                    center.extend(base + crate::action::PLAYER_HEIGHT) + Vec3::new(1.5, 1.5, 0.01),
                );
                let mut colliders = Vec::new();
                stage.colliders_in(query, &mut colliders);
                for sign in [-1.0, 1.0] {
                    let start = center - direction * (sign * 0.8);
                    let delta = direction * (sign * 1.6);
                    let hit = colliders.iter().find(|c| {
                        c.bounds.max.z > base + 0.001
                            && c.bounds.min.z < base + crate::action::PLAYER_HEIGHT - 0.001
                            && sweep_circle_rect_2d(
                                start,
                                delta,
                                crate::action::PLAYER_RADIUS,
                                c.bounds.min.xy(),
                                c.bounds.max.xy(),
                            )
                            .is_some()
                    });
                    let valid = if open {
                        hit.is_none()
                    } else {
                        hit.is_some_and(
                            |c| matches!(c.kind, ColliderKind::ClosedDoor { tile: t } if t == tile),
                        )
                    };
                    assert!(
                        valid,
                        "door at {door_pos:?} open={open} sign={sign} hit={hit:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn craftsman_fixture_selection_works_across_representative_seeds() {
        for seed in [0, 1, 2, 7, 42, 63, u64::MAX] {
            let world = World::with_fixture(seed, CountyFixture::CraftsmanLot);
            assert_eq!(world.fixture(), CountyFixture::CraftsmanLot, "seed {seed}");
            let plan = world
                .fixture_plan()
                .unwrap_or_else(|| panic!("seed {seed} selected no Craftsman fixture"));
            let structure = &plan.structures[0];
            assert_eq!(plan.structures.len(), 1);
            assert!(plan.bounds.contains(structure.bounds.min));
            assert!(plan.bounds.contains(structure.bounds.max));
            assert_eq!(structure.floors(), 1);
            assert!(
                !structure.blueprint.doors.is_empty(),
                "seed {seed} house must have doors"
            );
        }
    }

    #[test]
    fn blueprint_fixture_streams_across_seams_in_any_chunk_order() {
        // u64::MAX places the fixture outside the initial 7x7 window, so the
        // test actually exercises first-time streaming order.
        let seed = u64::MAX;
        let world = World::with_fixture(seed, CountyFixture::BlueprintLot);
        let plan = world.fixture_plan().expect("fixture plan");
        let structure = &plan.structures[0];
        assert!(plan.bounds.contains(structure.bounds.min));
        let props = structure.props_world();
        assert_eq!(props.len(), 1);
        let prop_tiles: Vec<_> = props[0].span.covered_tiles(props[0].tile).collect();
        assert!(
            prop_tiles.iter().any(|a| prop_tiles.iter().any(|b| {
                a.x.div_euclid(CHUNK_SIZE) != b.x.div_euclid(CHUNK_SIZE)
                    || a.y.div_euclid(CHUNK_SIZE) != b.y.div_euclid(CHUNK_SIZE)
            })),
            "fixture prop must straddle a chunk seam"
        );

        let chunks = fixture_chunks(structure);
        let (mut forward, _, _) = CountyStage::new(&world, seed);
        for &(cx, cy) in &chunks {
            forward.materialize_chunk(&world, cx, cy);
        }
        let (mut reverse, _, _) = CountyStage::new(&world, seed);
        for &(cx, cy) in chunks.iter().rev() {
            reverse.materialize_chunk(&world, cx, cy);
        }

        let a = blueprint_snapshot(&forward, structure);
        let b = blueprint_snapshot(&reverse, structure);
        assert_eq!(a.0.uid, BuildingUid(structure.id.0));
        assert_eq!(a.0.x, structure.bounds.min.x);
        assert_eq!(a.0.width, structure.bounds.width());
        assert_eq!(a.0.floors, structure.floors());
        assert_eq!(a.0, b.0);
        assert_eq!(a.1, b.1);
        assert_eq!(a.1.len(), structure.blueprint.cells.len());
        assert_eq!(a.2, b.2);
        assert_eq!(a.2.len(), 1, "exactly one fixture prop anchor");
        assert!(a.1.iter().all(|cell| cell.2 == BuildingUid(structure.id.0)));
        assert_eq!(a.2[0].tile, props[0].tile);
        assert_eq!(a.2[0].span, props[0].span);
        assert_eq!(a.2[0].id, props[0].id);
    }

    #[test]
    fn blueprint_fixture_door_passes_runtime_bilateral_capsule_sweep() {
        use crate::spatial::SpatialWorld;
        use crate::spatial::collision::sweep_circle_rect_2d;
        let seed = 42;
        let world = World::with_fixture(seed, CountyFixture::BlueprintLot);
        let plan = world.fixture_plan().expect("fixture plan");
        let structure = &plan.structures[0];
        let door = structure.blueprint.doors[0].cell;
        let door_pos = structure.transform.local_to_world(door);
        let axis = structure.door_axis_at(door).expect("world door axis");
        let (mut stage, _, _) = CountyStage::new(&world, seed);
        for cy in
            ((door_pos.y - 2).div_euclid(CHUNK_SIZE))..=((door_pos.y + 2).div_euclid(CHUNK_SIZE))
        {
            for cx in ((door_pos.x - 2).div_euclid(CHUNK_SIZE))
                ..=((door_pos.x + 2).div_euclid(CHUNK_SIZE))
            {
                if (0..CHUNKS_PER_SIDE).contains(&cx) && (0..CHUNKS_PER_SIDE).contains(&cy) {
                    stage.materialize_chunk(&world, cx, cy);
                }
            }
        }
        let tile = Tile3D::from_pos(door_pos, 0);
        let cell = stage.cell_at_world(tile).expect("door cell");
        let TileKind::Door { exterior, .. } = cell.kind else {
            panic!("fixture door became {:?}", cell.kind);
        };
        assert_eq!(cell.door_axis, Some(axis));
        let info = stage.building_by_id(cell.building_id).expect("door owner");
        assert_eq!(info.uid, BuildingUid(structure.id.0));
        let base = info.foundation_z;
        let normal = axis.normal();
        let direction = Vec2::new(normal.0 as f32, normal.1 as f32);
        let center = tile.center();
        for open in [true, false] {
            stage
                .cell_mut_world(tile)
                .unwrap()
                .set_kind(TileKind::Door { open, exterior }, Material::WoodDoor);
            let query = Aabb3::new(
                center.extend(base) - Vec3::new(1.5, 1.5, 0.01),
                center.extend(base + crate::action::PLAYER_HEIGHT) + Vec3::new(1.5, 1.5, 0.01),
            );
            let mut colliders = Vec::new();
            stage.colliders_in(query, &mut colliders);
            for sign in [-1.0, 1.0] {
                let start = center - direction * (sign * 0.8);
                let delta = direction * (sign * 1.6);
                let hit = colliders.iter().find(|c| {
                    c.bounds.max.z > base + 0.001
                        && c.bounds.min.z < base + crate::action::PLAYER_HEIGHT - 0.001
                        && sweep_circle_rect_2d(
                            start,
                            delta,
                            crate::action::PLAYER_RADIUS,
                            c.bounds.min.xy(),
                            c.bounds.max.xy(),
                        )
                        .is_some()
                });
                let valid = if open {
                    hit.is_none()
                } else {
                    hit.is_some_and(
                        |c| matches!(c.kind, ColliderKind::ClosedDoor { tile: t } if t == tile),
                    )
                };
                assert!(valid, "open={open} sign={sign} hit={hit:?}");
            }
        }
    }

    #[test]
    fn craftsman_fixture_streams_stable_cells_and_every_door_passes_capsule_sweep() {
        let seed = 42;
        let world = World::with_fixture(seed, CountyFixture::CraftsmanLot);
        let plan = world.fixture_plan().expect("Craftsman fixture plan");
        let structure = &plan.structures[0];
        assert_eq!(structure.floors(), 1);
        let ids: Vec<crate::action::PropId> = structure
            .props_world()
            .into_iter()
            .map(|prop| prop.id)
            .collect();
        for required in [
            crate::action::PropId::KitchenSink,
            crate::action::PropId::KitchenStove,
            crate::action::PropId::Fridge,
            crate::action::PropId::Sofa,
            crate::action::PropId::Toilet,
            crate::action::PropId::BathroomSink,
            crate::action::PropId::Bathtub,
        ] {
            assert!(ids.contains(&required), "missing {required:?}");
        }
        assert!(!structure.blueprint.signs.is_empty());

        let chunks = fixture_chunks(structure);
        let (mut forward, _, _) = CountyStage::new(&world, seed);
        for &(cx, cy) in &chunks {
            forward.materialize_chunk(&world, cx, cy);
        }
        let (mut reverse, _, _) = CountyStage::new(&world, seed);
        for &(cx, cy) in chunks.iter().rev() {
            reverse.materialize_chunk(&world, cx, cy);
        }
        let a = blueprint_snapshot(&forward, structure);
        let b = blueprint_snapshot(&reverse, structure);
        assert_eq!(a.0.uid, BuildingUid(structure.id.0));
        assert_eq!(a.0.floors, 1);
        assert_eq!(a.1.len(), structure.blueprint.cells.len());
        assert_eq!(a, b, "chunk visitation order must not change the plan");
        assert!(a.1.iter().all(|cell| cell.2 == BuildingUid(structure.id.0)));

        assert_blueprint_door_sweep(&mut forward, structure);
        assert_blueprint_door_sweep(&mut reverse, structure);
    }

    #[test]
    fn reference_street_doors_pass_capsule_sweeps_in_both_chunk_orders() {
        for seed in [42, 63] {
            let world = World::new(seed);
            let plans = world.fixture_plans();
            assert_eq!(
                plans
                    .iter()
                    .filter(|p| p.zone == crate::ZoneKind::Residential)
                    .count(),
                5
            );
            assert_eq!(
                plans
                    .iter()
                    .filter(|p| p.zone == crate::ZoneKind::Commercial)
                    .count(),
                2
            );
            let mut chunks: Vec<_> = plans
                .iter()
                .flat_map(|plan| plan.structures.iter())
                .flat_map(fixture_chunks)
                .collect();
            chunks.sort_unstable();
            chunks.dedup();
            let (mut forward, _, _) = CountyStage::new(&world, seed);
            let (mut reverse, _, _) = CountyStage::new(&world, seed);
            for &(cx, cy) in &chunks {
                forward.materialize_chunk(&world, cx, cy);
            }
            for &(cx, cy) in chunks.iter().rev() {
                reverse.materialize_chunk(&world, cx, cy);
            }
            for structure in plans.iter().flat_map(|plan| &plan.structures) {
                assert_eq!(
                    blueprint_snapshot(&forward, structure),
                    blueprint_snapshot(&reverse, structure)
                );
                assert_blueprint_door_sweep(&mut forward, structure);
                assert_blueprint_door_sweep(&mut reverse, structure);
            }
        }
    }

    #[test]
    fn colonial_lot_streams_two_floors_in_both_chunk_orders() {
        for seed in [42, u64::MAX] {
            let world = World::with_fixture(seed, CountyFixture::ColonialLot);
            let plan = world.fixture_plan().expect("Colonial review lot");
            let structure = &plan.structures[0];
            assert_eq!(structure.blueprint.floors(), 2);
            assert!(!structure.blueprint.doors.is_empty());
            assert!(
                structure
                    .blueprint
                    .doors
                    .iter()
                    .any(|door| door.cell.floor == 1),
                "the sweep must include upstairs doors"
            );
            let chunks = fixture_chunks(structure);
            let (mut forward, _, _) = CountyStage::new(&world, seed);
            let (mut reverse, _, _) = CountyStage::new(&world, seed);
            for &(cx, cy) in &chunks {
                forward.materialize_chunk(&world, cx, cy);
            }
            for &(cx, cy) in chunks.iter().rev() {
                reverse.materialize_chunk(&world, cx, cy);
            }
            assert_eq!(
                blueprint_snapshot(&forward, structure),
                blueprint_snapshot(&reverse, structure)
            );
            assert_blueprint_door_sweep(&mut forward, structure);
            assert_blueprint_door_sweep(&mut reverse, structure);
        }
    }

    #[test]
    fn wp35_split_level_and_duplex_materialize_and_replay_live_contracts() {
        use crate::world::blueprint::{BlueprintKind, DoorKind, SpaceId};
        use std::collections::{BTreeSet, VecDeque};

        fn reachable(
            stage: &CountyStage,
            start: Tile3D,
            allowed: &BTreeSet<Tile3D>,
        ) -> BTreeSet<Tile3D> {
            let mut found = BTreeSet::from([start]);
            let mut queue = VecDeque::from([start]);
            while let Some(tile) = queue.pop_front() {
                for next in [
                    Tile3D::new(tile.x - 1, tile.y, tile.floor),
                    Tile3D::new(tile.x + 1, tile.y, tile.floor),
                    Tile3D::new(tile.x, tile.y - 1, tile.floor),
                    Tile3D::new(tile.x, tile.y + 1, tile.floor),
                ] {
                    if allowed.contains(&next)
                        && stage.is_walkable_world(next, false)
                        && found.insert(next)
                    {
                        queue.push_back(next);
                    }
                }
            }
            found
        }

        for (fixture, expected) in [
            (
                CountyFixture::SplitLevelLot,
                ["split_level_a", "split_level_b"],
            ),
            (CountyFixture::DuplexLot, ["duplex_a", "duplex_b"]),
        ] {
            let mut seen = BTreeSet::new();
            let mut seam_seen = BTreeSet::new();
            for seed in crate::test_support::audit_seeds(&[5, 12, 27]) {
                let world = World::with_fixture(seed, fixture);
                let plan = world.fixture_plan().expect("WP 3.5 fixture plan");
                assert_eq!(plan.structures.len(), 1, "seed {seed} {fixture:?}");
                let structure = &plan.structures[0];
                let first_layout = seen.insert(structure.archetype);
                let crossing_prop = structure.props_world().into_iter().find(|prop| {
                    let tiles: Vec<_> = prop.span.covered_tiles(prop.tile).collect();
                    tiles.iter().any(|a| {
                        tiles.iter().any(|b| {
                            a.x.div_euclid(CHUNK_SIZE) != b.x.div_euclid(CHUNK_SIZE)
                                || a.y.div_euclid(CHUNK_SIZE) != b.y.div_euclid(CHUNK_SIZE)
                        })
                    })
                });
                if let Some(prop) = crossing_prop {
                    seam_seen.insert(structure.archetype);
                    let mut game = crate::action::ActionGame::county_with_world(world.clone());
                    game.teleport(Tile3D::from_pos(prop.tile.pos(), prop.tile.floor))
                        .expect("seam prop streams");
                    let first = game
                        .prop_anchors()
                        .iter()
                        .filter(|anchor| anchor.anchor_uid == prop.anchor_uid)
                        .count();
                    assert_eq!(
                        first, 1,
                        "seed {seed} crossing prop has one registered anchor"
                    );
                    let prop_pos = prop.tile.pos();
                    let far_corner = [
                        Position::new(32, 32),
                        Position::new(480, 32),
                        Position::new(32, 480),
                        Position::new(480, 480),
                    ]
                    .into_iter()
                    .max_by_key(|corner| {
                        (corner.x - prop_pos.x).abs() + (corner.y - prop_pos.y).abs()
                    })
                    .unwrap();
                    let away = game
                        .teleport(Tile3D::from_pos(far_corner, 0))
                        .expect("stream away from seam prop");
                    assert!(
                        away.pos().distance(prop_pos) > 30,
                        "seam revisit must leave active streaming range"
                    );
                    game.teleport(Tile3D::from_pos(prop.tile.pos(), prop.tile.floor))
                        .expect("revisit seam prop");
                    let revisited = game
                        .prop_anchors()
                        .iter()
                        .filter(|anchor| anchor.anchor_uid == prop.anchor_uid)
                        .count();
                    assert_eq!(
                        revisited, 1,
                        "seed {seed} revisit must not duplicate crossing prop"
                    );
                }
                let chunks = fixture_chunks(structure);
                let (mut forward, _, _) = CountyStage::new(&world, seed);
                let (mut reverse, _, _) = CountyStage::new(&world, seed);
                for &(cx, cy) in &chunks {
                    forward.materialize_chunk(&world, cx, cy);
                }
                for &(cx, cy) in chunks.iter().rev() {
                    reverse.materialize_chunk(&world, cx, cy);
                }
                let a = blueprint_snapshot(&forward, structure);
                let b = blueprint_snapshot(&reverse, structure);
                assert_eq!(a, b, "fixture replay differs by chunk order, seed {seed}");
                assert!(a.1.iter().all(|cell| cell.2 == BuildingUid(structure.id.0)));
                for door in &structure.blueprint.doors {
                    let pos = structure.transform.local_to_world(door.cell);
                    if let Some(cell) =
                        forward.cell_mut_world(Tile3D::from_pos(pos, door.cell.floor))
                    {
                        let exterior = matches!(cell.kind, TileKind::Door { exterior: true, .. });
                        cell.set_kind(
                            TileKind::Door {
                                open: true,
                                exterior,
                            },
                            Material::WoodDoor,
                        );
                    }
                }
                assert_blueprint_door_sweep(&mut forward, structure);
                assert_blueprint_door_sweep(&mut reverse, structure);

                if fixture == CountyFixture::SplitLevelLot {
                    assert!(!structure.blueprint.stairs.is_empty(), "seed {seed}");
                    for link in &structure.blueprint.stairs {
                        let lower = structure.transform.local_to_world(link.lower);
                        let upper = structure.transform.local_to_world(link.upper);
                        let low_tile = Tile3D::from_pos(lower, link.lower.floor);
                        let high_tile = Tile3D::from_pos(upper, link.upper.floor);
                        assert_eq!(forward.stair_link(low_tile).unwrap().0, high_tile);
                        assert_eq!(forward.stair_link(high_tile).unwrap().0, low_tile);
                    }
                    let info = forward
                        .all_buildings
                        .iter()
                        .find(|b| b.uid == BuildingUid(structure.id.0))
                        .unwrap();
                    let wings: Vec<_> = structure
                        .blueprint
                        .rooms
                        .iter()
                        .map(|room| {
                            let p = structure.transform.local_to_world(room.cells[0]);
                            let index = info.wing_index_at(p, room.floor);
                            (index, info.wing_at(index).floors)
                        })
                        .collect();
                    assert!(
                        wings.iter().any(|(_, floors)| *floors == 1),
                        "seed {seed} {} wings {wings:?}",
                        structure.archetype
                    );
                    assert!(
                        wings.iter().any(|(_, floors)| *floors >= 2),
                        "seed {seed} {} wings {wings:?}",
                        structure.archetype
                    );
                    if first_layout {
                        let link = structure.blueprint.stairs[0];
                        let world_tile = |local: crate::LocalCell| {
                            Tile3D::from_pos(structure.transform.local_to_world(local), local.floor)
                        };
                        let lower = world_tile(link.lower_landing);
                        let upper = world_tile(link.upper_landing);
                        let mut game = crate::action::ActionGame::county_with_world(world.clone());
                        assert_eq!(game.teleport(lower), Some(lower));
                        game.monsters.clear();
                        game.robot = super::super::Robot::disabled(game.player, game.player_body);
                        for target in [upper, lower] {
                            super::super::tests::walk_stair_waypoint(&mut game, target.center());
                            assert_eq!(game.player_pose().floor, target.floor, "seed {seed}");
                        }
                    }
                } else {
                    for door in &structure.blueprint.doors {
                        let pos = structure.transform.local_to_world(door.cell);
                        if let Some(cell) =
                            forward.cell_mut_world(Tile3D::from_pos(pos, door.cell.floor))
                        {
                            let exterior =
                                matches!(cell.kind, TileKind::Door { exterior: true, .. });
                            cell.set_kind(
                                TileKind::Door {
                                    open: true,
                                    exterior,
                                },
                                Material::WoodDoor,
                            );
                        }
                    }
                    let exterior: Vec<_> = structure
                        .blueprint
                        .doors
                        .iter()
                        .filter(|door| door.kind == DoorKind::Exterior)
                        .collect();
                    assert_eq!(
                        exterior.len(),
                        2,
                        "seed {seed} must have both unit entrances"
                    );
                    let units: BTreeSet<_> = exterior
                        .iter()
                        .map(|door| {
                            let room_id = match door.connects.0 {
                                SpaceId::Room(id) => id,
                                _ => match door.connects.1 {
                                    SpaceId::Room(id) => id,
                                    _ => panic!("entry door must name a room"),
                                },
                            };
                            structure
                                .blueprint
                                .rooms
                                .iter()
                                .find(|room| room.id == room_id)
                                .and_then(|room| room.unit)
                                .expect("entry room has unit ownership")
                        })
                        .collect();
                    assert_eq!(
                        units.len(),
                        2,
                        "seed {seed} has distinct unit entry ownership"
                    );
                    let room_units: BTreeSet<_> = structure
                        .blueprint
                        .rooms
                        .iter()
                        .filter_map(|room| room.unit)
                        .collect();
                    assert_eq!(room_units, units, "seed {seed} room ownership");
                    let mut party_wall = None;
                    for (&local, cell) in &structure.blueprint.cells {
                        if cell.kind != BlueprintKind::InteriorWall {
                            continue;
                        }
                        for (du, dv) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                            let neighbor =
                                crate::LocalCell::new(local.u + du, local.v + dv, local.floor);
                            let Some(other) = structure.blueprint.cells.get(&neighbor) else {
                                continue;
                            };
                            let room_a = structure
                                .blueprint
                                .rooms
                                .iter()
                                .find(|r| r.cells.contains(&neighbor));
                            let room_b = structure.blueprint.rooms.iter().find(|r| {
                                r.cells.contains(&crate::LocalCell::new(
                                    local.u - du,
                                    local.v - dv,
                                    local.floor,
                                ))
                            });
                            if let (Some(a), Some(b)) = (room_a, room_b) {
                                if a.unit != b.unit
                                    && a.unit.is_some()
                                    && b.unit.is_some()
                                    && other.kind == BlueprintKind::Floor
                                {
                                    party_wall = Some(local);
                                }
                            }
                        }
                    }
                    let party_wall = party_wall.expect("seed must retain a solid party wall");
                    let wall_world = structure.transform.local_to_world(party_wall);
                    assert_eq!(
                        forward
                            .cell_at_world(Tile3D::from_pos(wall_world, party_wall.floor))
                            .unwrap()
                            .kind,
                        TileKind::InteriorWall,
                        "seed {seed} party wall must materialize intact"
                    );
                    let mut unit_reachable = BTreeSet::new();
                    for door in exterior {
                        let entry_room = match door.connects.0 {
                            SpaceId::Room(id) => id,
                            _ => match door.connects.1 {
                                SpaceId::Room(id) => id,
                                _ => panic!("entry door must name its room"),
                            },
                        };
                        let room = structure
                            .blueprint
                            .rooms
                            .iter()
                            .find(|room| room.id == entry_room)
                            .expect("entry room");
                        let unit = room.unit.expect("unit-owned entry room");
                        let mut allowed: BTreeSet<_> = structure
                            .blueprint
                            .rooms
                            .iter()
                            .filter(|candidate| candidate.unit == Some(unit))
                            .flat_map(|candidate| candidate.cells.iter())
                            .map(|cell| {
                                Tile3D::from_pos(
                                    structure.transform.local_to_world(*cell),
                                    cell.floor,
                                )
                            })
                            .collect();
                        for intent in &structure.blueprint.doors {
                            let joins_unit =
                                [intent.connects.0, intent.connects.1].iter().any(|space| {
                                    match space {
                                        SpaceId::Room(id) => structure
                                            .blueprint
                                            .rooms
                                            .iter()
                                            .find(|r| r.id == *id)
                                            .is_some_and(|r| r.unit == Some(unit)),
                                        SpaceId::Unit(id) => *id == unit,
                                        SpaceId::Exterior => false,
                                    }
                                });
                            if joins_unit {
                                let pos = structure.transform.local_to_world(intent.cell);
                                allowed.insert(Tile3D::from_pos(pos, intent.cell.floor));
                            }
                        }
                        let door_pos = structure.transform.local_to_world(door.cell);
                        let (dx, dy) = plan.frontage.side.inward();
                        let entry_room_cells: BTreeSet<_> = room
                            .cells
                            .iter()
                            .map(|cell| {
                                Tile3D::from_pos(
                                    structure.transform.local_to_world(*cell),
                                    cell.floor,
                                )
                            })
                            .collect();
                        let start = [
                            Tile3D::new(door_pos.x - 1, door_pos.y, door.cell.floor),
                            Tile3D::new(door_pos.x + 1, door_pos.y, door.cell.floor),
                            Tile3D::new(door_pos.x, door_pos.y - 1, door.cell.floor),
                            Tile3D::new(door_pos.x, door_pos.y + 1, door.cell.floor),
                        ]
                        .into_iter()
                        .find(|candidate| {
                            entry_room_cells.contains(candidate)
                                && forward.is_walkable_world(*candidate, false)
                        })
                        .unwrap_or_else(|| {
                            Tile3D::from_pos(
                                Position::new(door_pos.x + dx, door_pos.y + dy),
                                door.cell.floor,
                            )
                        });
                        let reached = reachable(&forward, start, &allowed);
                        assert!(
                            reached.contains(&start),
                            "seed {seed} unit entry not walkable"
                        );
                        for target_room in structure
                            .blueprint
                            .rooms
                            .iter()
                            .filter(|candidate| candidate.unit == Some(unit))
                        {
                            assert!(
                                target_room.cells.iter().any(|cell| reached.contains(
                                    &Tile3D::from_pos(
                                        structure.transform.local_to_world(*cell),
                                        cell.floor
                                    )
                                )),
                                "seed {seed} unit {unit} cannot reach room {}",
                                target_room.id
                            );
                        }
                        unit_reachable.insert(unit);
                    }
                    assert_eq!(
                        unit_reachable, units,
                        "both duplex homes must be reachable from their doors"
                    );
                }
                if expected
                    .iter()
                    .all(|key| seen.contains(key) && seam_seen.contains(key))
                {
                    break;
                }
            }
            for key in expected {
                assert!(seen.contains(key), "missing layout {key} for {fixture:?}");
                assert!(
                    seam_seen.contains(key),
                    "missing chunk-crossing prop for {key}"
                );
            }
        }
    }

    #[test]
    fn support_fixture_streams_stairs_wings_and_collapses_after_breach() {
        let world = World::with_fixture(42, CountyFixture::SupportLot);
        let structure = &world.fixture_plan().expect("support fixture").structures[0];
        let (mut stage, _, _) = CountyStage::new(&world, 42);
        for (cx, cy) in fixture_chunks(structure) {
            stage.materialize_chunk(&world, cx, cy);
        }
        let info = stage
            .all_buildings
            .iter()
            .find(|b| b.uid == BuildingUid(structure.id.0))
            .unwrap();
        assert_eq!(info.wing_count, 2);
        let tower = structure
            .transform
            .local_to_world(crate::LocalCell::new(2, 3, 0));
        let wing = structure
            .transform
            .local_to_world(crate::LocalCell::new(8, 3, 0));
        assert_eq!(info.wing_at(info.wing_index_at(tower, 0)).floors, 2);
        assert_eq!(info.wing_at(info.wing_index_at(wing, 0)).floors, 1);
        assert_ne!(
            info.cutaway_slot_at(tower, 0),
            info.cutaway_slot_at(wing, 0)
        );
        let id = info.id;
        for (pos, expected_floor) in [(tower, 2), (wing, 1)] {
            let center = Tile3D::from_pos(pos, 0).center();
            let mut colliders = Vec::new();
            stage.colliders_in(
                Aabb3::new(
                    center.extend(-100.0) - Vec3::new(0.1, 0.1, 0.0),
                    center.extend(100.0) + Vec3::new(0.1, 0.1, 0.0),
                ),
                &mut colliders,
            );
            assert!(colliders.iter().any(|c| matches!(c.kind, ColliderKind::BuildingSlab { building_id, floor, is_roof: true } if building_id == id && floor == expected_floor)));
        }
        let stair = structure.blueprint.stairs[0];
        let lower = Tile3D::from_pos(structure.transform.local_to_world(stair.lower), 0);
        let upper = Tile3D::from_pos(structure.transform.local_to_world(stair.upper), 1);
        for (from, to, direction) in [(lower, upper, (-1, 0)), (upper, lower, (1, 0))] {
            assert_eq!(
                stage.stair_link(from),
                Some((to, structure.transform.world_stair_dir(direction)))
            );
        }
        let adjacent = structure
            .transform
            .local_to_world(crate::LocalCell::new(0, 2, 0));
        let _ = stage.damage_tile(Tile3D::from_pos(adjacent, 0), DamageKind::RocketBlast);
        let wall = structure
            .transform
            .local_to_world(crate::LocalCell::new(0, 3, 0));
        let damage = stage
            .damage_tile(Tile3D::from_pos(wall, 0), DamageKind::RocketBlast)
            .unwrap();
        assert!(damage.destroyed && damage.collapsed_cells > 0);
        assert!(
            stage
                .cell_at_world(Tile3D::from_pos(wall, 1))
                .unwrap()
                .collapsed
        );
    }

    #[test]
    fn gas_canopy_registers_outdoor_cells_and_roof_owner() {
        use crate::spatial::SpatialWorld;
        let world = World::new(42);
        let plans = world.fixture_plans();
        let plan = plans
            .iter()
            .find(|p| p.structures.iter().any(|s| s.archetype == "gas_canopy"))
            .expect("default gas station");
        let slot = world
            .town_plan()
            .unwrap()
            .frontages
            .iter()
            .find(|s| s.bounds == plan.bounds)
            .expect("reserved commercial frontage");
        assert!(world.tile_at(slot.connector.road).unwrap().ground.is_road());
        assert!(
            world
                .tile_at(slot.connector.frontage)
                .unwrap()
                .ground
                .walkable()
        );
        assert_eq!(
            plan.structures[0].foundation_z,
            plan.structures[1].foundation_z
        );
        let road = slot.connector.road;
        let front = slot.connector.frontage;
        let (dx, dy) = ((front.x - road.x).signum(), (front.y - road.y).signum());
        let mut pos = road;
        while pos != front {
            let next = Position::new(pos.x + dx, pos.y + dy);
            let height = world
                .elevation_at(Vec2::new(pos.x as f32, pos.y as f32))
                .unwrap();
            let next_height = world
                .elevation_at(Vec2::new(next.x as f32, next.y as f32))
                .unwrap();
            assert!(
                (height - next_height).abs() <= 0.25,
                "gas access grade from {pos:?} to {next:?}: {height} to {next_height}"
            );
            pos = next;
        }
        let canopy = &plan.structures[1];
        let (mut stage, _, _) = CountyStage::new(&world, 42);
        for &(cx, cy) in &fixture_chunks(canopy) {
            stage.materialize_chunk(&world, cx, cy);
        }
        let info = stage
            .all_buildings
            .iter()
            .find(|b| b.uid == BuildingUid(canopy.id.0))
            .copied()
            .unwrap();
        let tile = Tile3D::from_pos(
            canopy
                .transform
                .local_to_world(crate::LocalCell::new(8, 3, 0)),
            0,
        );
        assert!(!stage.is_indoor(tile));
        let center = tile.center();
        let mut colliders = Vec::new();
        stage.colliders_in(
            Aabb3::new(
                center.extend(info.foundation_z - 0.1) - Vec3::new(20.0, 20.0, 0.0),
                center.extend(info.foundation_z + FLOOR_H + 1.0) + Vec3::new(20.0, 20.0, 0.0),
            ),
            &mut colliders,
        );
        assert!(colliders.iter().any(|c| matches!(c.kind, ColliderKind::BuildingSlab { building_id, is_roof: true, .. } if building_id == info.id)));
    }

    #[test]
    fn gas_price_pylon_opens_read_prompt() {
        use crate::action::{ActionInput, InteractPrompt, ReadableId, Vec2};
        let world = World::with_fixture(42, CountyFixture::GasStationLot);
        let pylon = world.fixture_plan().unwrap().structures[1].signs_world()[0]
            .anchor
            .tile;
        let mut game = crate::action::ActionGame::county_with_world(world);
        let found = [(0, -1), (0, 1), (-1, 0), (1, 0)]
            .into_iter()
            .any(|(dx, dy)| {
                let tile = Tile3D::new(pylon.x + dx, pylon.y + dy, 0);
                if game.teleport(tile) != Some(tile) {
                    return false;
                }
                game.step(ActionInput {
                    aim: Some(Vec2::new(-dx as f32, -dy as f32)),
                    ..Default::default()
                });
                game.hud().interact_prompt == InteractPrompt::Read
            });
        assert!(found, "pylon should be readable from its approach");
        game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        assert!(game.hud().read_open);
        assert_eq!(game.hud().read_id, ReadableId::FuelPrices as u8);
    }

    #[test]
    fn gas_station_structures_and_props_keep_ids_across_revisit() {
        let world = World::with_fixture(42, CountyFixture::GasStationLot);
        let plan = world.fixture_plan().unwrap();
        let site = plan.structures[1].bounds.min;
        let structure_uids =
            [plan.structures[0].id, plan.structures[1].id].map(|id| BuildingUid(id.0));
        // Pick a corner far enough to leave the expanded streaming window.
        let away = Position::new(
            if site.x < WORLD_SIZE / 2 {
                WORLD_SIZE - 2
            } else {
                1
            },
            if site.y < WORLD_SIZE / 2 {
                WORLD_SIZE - 2
            } else {
                1
            },
        );
        assert!(away.distance(site) > (ACTIVE_CHUNK_RADIUS * CHUNK_SIZE) as u32);
        let mut game = crate::action::ActionGame::county_with_world(world);
        assert!(game.teleport(Tile3D::from_pos(site, 0)).is_some());
        let ids = |game: &crate::action::ActionGame| {
            let mut ids: Vec<_> = game
                .prop_anchors()
                .iter()
                .filter(|a| {
                    matches!(
                        a.id,
                        super::super::PropId::Car
                            | super::super::PropId::FuelPump
                            | super::super::PropId::FuelPylon
                    )
                })
                .filter(|a| a.tile.pos().distance(site) < 40)
                .map(|a| a.anchor_uid)
                .collect();
            ids.sort_unstable();
            ids
        };
        let structures = |game: &crate::action::ActionGame| {
            let mut ids: Vec<_> = game
                .buildings()
                .iter()
                .filter(|building| structure_uids.contains(&building.uid))
                .map(|building| (building.uid.0, building.id))
                .collect();
            ids.sort_unstable();
            ids
        };
        let before = ids(&game);
        let before_structures = structures(&game);
        assert_eq!(before_structures.len(), 2);
        assert_eq!(
            before.len(),
            5,
            "site={site:?} anchors={:?}",
            game.prop_anchors()
                .iter()
                .filter(|a| matches!(
                    a.id,
                    super::super::PropId::Car
                        | super::super::PropId::FuelPump
                        | super::super::PropId::FuelPylon
                ))
                .collect::<Vec<_>>()
        );
        game.teleport(Tile3D::from_pos(away, 0)).unwrap();
        assert!(structures(&game).is_empty());
        game.teleport(Tile3D::from_pos(site, 0)).unwrap();
        assert_eq!(before, ids(&game));
        assert_eq!(before_structures, structures(&game));
    }

    #[test]
    fn blueprint_fixture_registers_roof_owner_and_single_prop_after_revisit() {
        use crate::spatial::SpatialWorld;
        let seed = u64::MAX;
        let world = World::with_fixture(seed, CountyFixture::BlueprintLot);
        let plan = world.fixture_plan().expect("fixture plan");
        let structure = &plan.structures[0];
        let (mut stage, _, _) = CountyStage::new(&world, seed);
        for &(cx, cy) in &fixture_chunks(structure) {
            stage.materialize_chunk(&world, cx, cy);
        }
        let info = stage
            .all_buildings
            .iter()
            .find(|b| b.uid == BuildingUid(structure.id.0))
            .copied()
            .unwrap();
        let center = Tile3D::from_pos(structure.bounds.min, 0).center();
        let mut colliders = Vec::new();
        stage.colliders_in(
            Aabb3::new(
                center.extend(info.foundation_z - 0.1)
                    - Vec3::new(
                        structure.bounds.width() as f32,
                        structure.bounds.height() as f32,
                        0.0,
                    ),
                center.extend(info.foundation_z + FLOOR_H + 1.0)
                    + Vec3::new(
                        structure.bounds.width() as f32,
                        structure.bounds.height() as f32,
                        0.0,
                    ),
            ),
            &mut colliders,
        );
        assert!(colliders.iter().any(|c| matches!(
            c.kind,
            ColliderKind::BuildingSlab {
                building_id,
                is_roof: true,
                ..
            } if building_id == info.id
        )));

        let prop = structure.props_world()[0];
        let spawn = world.wake_position();
        let mut game = crate::action::ActionGame::county_with_world(world.clone());
        game.teleport(Tile3D::from_pos(prop.tile.pos(), 0))
            .expect("teleport to fixture");
        let count = |game: &crate::action::ActionGame| {
            game.prop_anchors()
                .iter()
                .filter(|a| a.anchor_uid == prop.anchor_uid)
                .count()
        };
        assert_eq!(count(&game), 1);
        game.teleport(Tile3D::from_pos(spawn, 0))
            .expect("teleport away");
        game.teleport(Tile3D::from_pos(prop.tile.pos(), 0))
            .expect("teleport back");
        assert_eq!(count(&game), 1);
    }

    #[test]
    fn county_light_uses_signed_chunk_rows_and_allocated_floors() {
        let world = World::new(42);
        let (mut stage, _, _) = CountyStage::new(&world, 42);
        stage.window_cx = -3;
        stage.window_cy = -7;
        stage.window_origin = CountyStage::origin_for_chunks(-3, -7);
        stage.window_max_floors = 3;
        stage.terrain_version += 1;
        stage.chunks.clear();
        stage.chunks.insert((-3, -7), Box::new(CountyChunk::with_floors(1)));
        stage.chunks.insert((-2, -7), Box::new(CountyChunk::with_floors(3)));

        let west = Tile3D::new(-33, -111, 0);
        let east_upper = Tile3D::new(-32, -111, 2);
        stage.cell_mut_world(west).unwrap().indoor = true;
        stage.cell_mut_world(east_upper).unwrap().indoor = true;
        for tile in [west, east_upper] {
            assert_eq!(stage.effective_light_u8(tile), INDOOR_AMBIENT as u8);
        }
        for tile in [
            Tile3D::new(west.x, west.y, 2), // No upper floor in the west chunk.
            Tile3D::new(east_upper.x, east_upper.y, 0),
            Tile3D::new(-31, -111, 2), // Adjacent outdoor tile.
            Tile3D::new(-16, -111, 0), // Absent chunk east of the stack.
        ] {
            assert_eq!(stage.effective_light_u8(tile), OUTDOOR_AMBIENT as u8);
        }

        stage.register_dynamic_flash(east_upper.center().extend(0.0), east_upper.floor, 2.0, 15, 1);
        assert_eq!(stage.effective_light_u8(east_upper), INDOOR_AMBIENT as u8 + 15);
        stage.tick_flashes();
        assert_eq!(stage.effective_light_u8(east_upper), INDOOR_AMBIENT as u8);
    }

    #[test]
    fn county_visibility_cache_invalidates_on_sub_tile_movement() {
        let world = World::new(42);
        let (mut stage, spawn, _) = CountyStage::new(&world, 42);
        let base = spawn.center();
        stage.update_visibility(base, spawn.floor);
        let key_center = stage.visibility_key.expect("visibility key set");

        // Sub-tile move of 0.35 tiles stays inside the same integer tile but must
        // invalidate the quantized cache key so peeking doorways/embrasures updates smoothly.
        let shifted = Vec2::new(base.x + 0.35, base.y);
        assert_eq!(
            Tile3D::from_vec2(base, spawn.floor),
            Tile3D::from_vec2(shifted, spawn.floor)
        );
        stage.update_visibility(shifted, spawn.floor);
        let key_shifted = stage.visibility_key.expect("visibility key updated");
        assert_ne!(
            key_center, key_shifted,
            "sub-tile movement must invalidate CountyStage::visibility_key"
        );
    }
}
