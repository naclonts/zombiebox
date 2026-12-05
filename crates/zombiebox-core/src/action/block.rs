//! Destructible multi-level Birch Street residential block, lighting, visibility, and physics.

use std::cell::RefCell;
use std::collections::VecDeque;

use crate::spatial::action_adapter::{
    SpatialStageSource, resolve_tile_support, stage_colliders_in, stage_supports_at,
    stage_surface_quads_in,
};
use crate::spatial::{
    Aabb3, Collider, SpatialWorld, SupportSurface, SurfaceQuad, TerrainSample, Vec3,
};
use crate::{CHUNK_SIZE, House, Position, World};

use super::types::{
    BLOCK_HEIGHT, BLOCK_WIDTH, BuildingId, BuildingInfo, BuildingStyle, BuildingUid, CacheId,
    CacheKind, CacheLoot, CacheView, CombatWorld, DamageKind, DoorAxis, DynamicFlashView, Floor,
    LightKind, LightSourceView, Material, MonsterKind, NUM_FLOORS, PropKind, SpatialCell,
    StairSegment, Surface, Tile3D, TileDamageResult, TileKind, TileObstruction, TileRenderInfo,
    TileVisibility, Vec2, WallOrientation, Weapon, mix64,
};

pub(super) const OUTDOOR_AMBIENT: f32 = 92.0;
pub(super) const INDOOR_AMBIENT: f32 = 42.0;
pub(super) const STREETLIGHT_RADIUS: f32 = 6.5;
pub(super) const STREETLIGHT_INTENSITY: u8 = 155;
pub(super) const STREETLIGHT_F1_BLEED: f32 = 0.55;
pub(super) const PORCH_LIGHT_RADIUS: f32 = 3.5;
pub(super) const PORCH_LIGHT_INTENSITY: u8 = 125;
pub(super) const WINDOW_LIGHT_TRANSMIT: f32 = 0.85;
pub(super) const TREE_LIGHT_TRANSMIT: f32 = 0.65;
/// Tile-reveal/sight radius in world units
pub const VISIBILITY_RANGE: f32 = 56.0;
pub(super) const MAX_DYNAMIC_FLASHES: usize = 32;

mod roster;
const EXTERIOR_MAP: &str = include_str!("../../../../content/story/scenarios/birch/exterior.txt");

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct HouseDef {
    id: BuildingId,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    front_door: [usize; 2],
    f0: Vec<String>,
    f1: Vec<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BirchContent {
    schema_version: u16,
    houses: Vec<HouseDef>,
    streetlights: Vec<[usize; 2]>,
    porch_lights: Vec<[usize; 2]>,
    caches: Vec<[usize; 3]>,
    pub(super) spawn: [usize; 2],
    canopy: [usize; 4],
    service: [usize; 4],
    service_lamp: [usize; 2],
    pub(super) pylon: [usize; 2],
    pub(super) pumps: Vec<[usize; 2]>,
    pub(super) panel: [usize; 2],
    pub(super) sprinkler_tiles: Vec<[usize; 2]>,
    pub(super) group_export: String,
    #[serde(skip)]
    exterior: String,
    #[serde(skip)]
    members: Vec<roster::Member>,
    #[serde(skip)]
    pub(super) objective: Option<super::objectives::ObjectiveDef>,
}

impl BirchContent {
    pub(crate) fn parse(
        block: &str,
        exterior: &str,
        roster: &str,
        objective: &str,
    ) -> Result<Self, String> {
        let mut data: Self = serde_json::from_str(block).map_err(|e| format!("block: {e}"))?;
        if data.schema_version != 1 {
            return Err(format!("unsupported block schema {}", data.schema_version));
        }
        let valid = |p: [usize; 2]| p[0] < BLOCK_WIDTH && p[1] < BLOCK_HEIGHT;
        let rect = |r: [usize; 4]| {
            r[2] >= 3
                && r[3] >= 3
                && r[0].checked_add(r[2]).is_some_and(|v| v <= BLOCK_WIDTH)
                && r[1].checked_add(r[3]).is_some_and(|v| v <= BLOCK_HEIGHT)
        };
        if !rect(data.canopy)
            || !rect(data.service)
            || !valid(data.spawn)
            || !valid(data.service_lamp)
            || !valid(data.pylon)
            || !valid(data.panel)
            || data.pumps.len() != 2
            || data.caches.len() != 9
            || data
                .caches
                .iter()
                .any(|p| p[0] >= BLOCK_WIDTH || p[1] >= BLOCK_HEIGHT || p[2] >= NUM_FLOORS)
            || data
                .pumps
                .iter()
                .chain(&data.sprinkler_tiles)
                .chain(&data.streetlights)
                .chain(&data.porch_lights)
                .any(|p| !valid(*p))
            || data.group_export.is_empty()
        {
            return Err("invalid Birch placement or empty group".into());
        }
        if data.houses.len() != HOUSE_BLUEPRINTS.len() {
            return Err("expected three house definitions".into());
        }
        for (i, house) in data.houses.iter().enumerate() {
            if house.id as usize != i + 1
                || !rect([house.x, house.y, house.width, house.height])
                || !valid(house.front_door)
                || [&house.f0, &house.f1].iter().any(|floor| {
                    floor.len() != house.height
                        || floor.iter().any(|row| {
                            row.len() != house.width
                                || !row.bytes().all(|c| b"P#WODidLRUV.k,ctqsb".contains(&c))
                        })
                })
            {
                return Err(format!("invalid house {} geometry", house.id));
            }
            for y in 0..house.height {
                for x in 0..house.width {
                    let f0c = house.f0[y].as_bytes()[x];
                    let f1c = house.f1[y].as_bytes()[x];
                    let is_f0_stair = matches!(f0c, b'L' | b'R' | b'U');
                    let is_f1_stair = f1c == b'V';
                    if is_f0_stair != is_f1_stair {
                        return Err(format!("invalid stairs in house {}", house.id));
                    }
                    if f0c == b'U' {
                        let ortho = |bx: usize, by: usize| -> [(usize, usize); 4] {
                            [
                                (bx.wrapping_sub(1), by),
                                (bx + 1, by),
                                (bx, by.wrapping_sub(1)),
                                (bx, by + 1),
                            ]
                        };
                        let at = |floor: &[String], bx: usize, by: usize| -> Option<u8> {
                            (bx < house.width && by < house.height)
                                .then(|| floor[by].as_bytes()[bx])
                        };
                        let adj_r = ortho(x, y)
                            .into_iter()
                            .find(|&(nx, ny)| at(&house.f0, nx, ny) == Some(b'R'));
                        let adj_l = ortho(x, y)
                            .into_iter()
                            .find(|&(nx, ny)| at(&house.f0, nx, ny) == Some(b'L'));
                        if let Some((rx, ry)) = adj_r {
                            let Some((lx, ly)) = ortho(rx, ry)
                                .into_iter()
                                .find(|&(nx, ny)| (nx, ny) != (x, y) && at(&house.f0, nx, ny) == Some(b'L'))
                            else {
                                return Err(format!("invalid L-landing stairs in house {}", house.id));
                            };
                            let (ax, ay) = (lx as isize + (lx as isize - rx as isize), ly as isize + (ly as isize - ry as isize));
                            let (ex, ey) = (x as isize + (x as isize - rx as isize), y as isize + (y as isize - ry as isize));
                            if ax < 0
                                || ay < 0
                                || ex < 0
                                || ey < 0
                                || !at(&house.f0, ax as usize, ay as usize).is_some_and(|c| b".k,".contains(&c))
                                || !at(&house.f1, ex as usize, ey as usize).is_some_and(|c| b".k,".contains(&c))
                            {
                                return Err(format!("blocked L-landing stair approach/exit in house {}", house.id));
                            }
                        } else if let Some((lx, ly)) = adj_l {
                            let (ax, ay) = (lx as isize + (lx as isize - x as isize), ly as isize + (ly as isize - y as isize));
                            let (ex, ey) = (x as isize + (x as isize - lx as isize), y as isize + (y as isize - ly as isize));
                            if ax < 0
                                || ay < 0
                                || ex < 0
                                || ey < 0
                                || !at(&house.f0, ax as usize, ay as usize).is_some_and(|c| b".k,".contains(&c))
                                || !at(&house.f1, ex as usize, ey as usize).is_some_and(|c| b".k,".contains(&c))
                            {
                                return Err(format!("blocked 2-tile stair approach/exit in house {}", house.id));
                            }
                        } else if x == 0
                            || !b".k,".contains(&house.f0[y].as_bytes()[x - 1])
                            || !b".k,".contains(&house.f1[y].as_bytes()[x - 1])
                        {
                            return Err(format!("invalid stairs in house {}", house.id));
                        }
                    }
                }
            }
        }
        let rows: Vec<_> = exterior.lines().collect();
        if rows.len() != BLOCK_HEIGHT
            || rows.iter().any(|row| {
                row.len() != BLOCK_WIDTH
                    || !row
                        .bytes()
                        .all(|c| b"Rs dpg.LTfbmMcS".contains(&c) && c != b' ')
            })
        {
            return Err("invalid Birch exterior dimensions or glyph".into());
        }
        data.exterior = exterior.to_owned();
        data.members = roster::parse(roster)?;
        data.objective =
            Some(serde_json::from_str(objective).map_err(|e| format!("objective: {e}"))?);
        Ok(data)
    }
    pub(super) fn bundled() -> Self {
        Self::parse(
            include_str!("../../../../content/story/scenarios/birch/block.json"),
            EXTERIOR_MAP,
            include_str!("../../../../content/story/scenarios/birch/roster.json"),
            include_str!("../../../../content/story/scenarios/birch/objective.json"),
        )
        .expect("valid bundled Birch content")
    }
}

struct HouseAppearance {
    name: &'static str,
    style: BuildingStyle,
    wall_mat: Material,
    corner_mat: Material,
}

const HOUSE_BLUEPRINTS: [HouseAppearance; 3] = [
    HouseAppearance {
        name: "Birch Bungalow",
        style: BuildingStyle::BirchSage,
        wall_mat: Material::WoodSiding,
        corner_mat: Material::WoodSiding,
    },
    HouseAppearance {
        name: "Elm Corner Duplex",
        style: BuildingStyle::ColonialBrick,
        wall_mat: Material::BrickMasonry,
        corner_mat: Material::BrickMasonry,
    },
    HouseAppearance {
        name: "Oak Ridge Split-Level",
        style: BuildingStyle::BlueClapboard,
        wall_mat: Material::WoodSiding,
        corner_mat: Material::BrickMasonry,
    },
];

#[cfg(test)]
const STREETLIGHT_POSITIONS: [(usize, usize); 7] = [
    (16, 26),
    (18, 28),
    (4, 26),
    (31, 26),
    (16, 12),
    (6, 10),
    (26, 5),
];

/// Material specification `(Material, max_hp)` for any tile kind.
pub fn tile_spec(kind: TileKind, wall_mat: Material) -> (Material, u16) {
    match kind {
        TileKind::Empty
        | TileKind::BrokenWindow
        | TileKind::BrokenStreetlight
        | TileKind::Rubble
        | TileKind::StairsUp
        | TileKind::StairsDown
        | TileKind::StairsBoth => (Material::None, 0),
        TileKind::Window => (Material::Glass, 20),
        TileKind::Door { .. } => (Material::WoodDoor, 60),
        TileKind::GarageDoor { .. } => (Material::MetalPole, 60),
        TileKind::Streetlight => (Material::MetalPole, 50),
        TileKind::InteriorWall => {
            let mat = match wall_mat {
                Material::None => Material::Drywall,
                other => other,
            };
            (mat, 1000)
        }
        TileKind::ExteriorWall | TileKind::Pillar => {
            let mat = match wall_mat {
                Material::None => Material::WoodSiding,
                other => other,
            };
            (mat, 1000)
        }
        TileKind::Prop(prop) => match prop {
            PropKind::Mailbox => (Material::WoodLight, 25),
            PropKind::Fence => (Material::WoodLight, 40),
            PropKind::Crate | PropKind::Table | PropKind::Bench => (Material::WoodLight, 50),
            PropKind::Sofa | PropKind::Bed | PropKind::Counter => (Material::WoodLight, 75),
            PropKind::Shed => (Material::WoodLight, 80),
            PropKind::BirchTree => (Material::TreeWood, 120),
        },
    }
}

/// Damage dealt by `kind` against a structure or prop of material `mat`.
pub fn damage_against(mat: Material, kind: DamageKind) -> u16 {
    use DamageKind::{
        Axe, Bullet, CausticBurst, MonsterMelee, RocketBlast, RocketSplash, ShotgunPellet, Thermal,
        VehicleImpact,
    };
    match mat {
        Material::Glass => match kind {
            Axe | Bullet | CausticBurst => 25,
            VehicleImpact => 80,
            ShotgunPellet | MonsterMelee => 15,
            RocketBlast => 200,
            RocketSplash => 100,
            Thermal => 20,
        },
        Material::WoodLight => match kind {
            Axe | CausticBurst => 25,
            Bullet => 15,
            ShotgunPellet => 10,
            RocketBlast => 300,
            RocketSplash => 120,
            MonsterMelee => 12,
            VehicleImpact => 100,
            Thermal => 8,
        },
        Material::WoodDoor => match kind {
            Axe => 20,
            Bullet => 15,
            ShotgunPellet | MonsterMelee => 12,
            RocketBlast => 300,
            RocketSplash => 120,
            CausticBurst => 25,
            VehicleImpact => 120,
            Thermal => 8,
        },
        Material::TreeWood => match kind {
            Axe | CausticBurst => 20,
            Bullet => 10,
            ShotgunPellet | MonsterMelee => 8,
            RocketBlast => 300,
            RocketSplash => 120,
            VehicleImpact => 160,
            Thermal => 8,
        },
        Material::MetalPole => match kind {
            Axe | Bullet => 25,
            ShotgunPellet => 12,
            RocketBlast => 300,
            RocketSplash => 120,
            MonsterMelee => 5,
            CausticBurst => 20,
            VehicleImpact => 200,
            Thermal => 12,
        },
        Material::Drywall => match kind {
            Axe | ShotgunPellet | MonsterMelee => 2,
            Bullet => 4,
            RocketBlast => 1200,
            RocketSplash => 350,
            CausticBurst => 15,
            VehicleImpact => 90,
            Thermal => 8,
        },
        Material::WoodSiding | Material::BrickMasonry => match kind {
            Axe | ShotgunPellet | MonsterMelee => 1,
            Bullet => 2,
            RocketBlast => 1200,
            RocketSplash => 380,
            CausticBurst => 10,
            VehicleImpact => 120,
            Thermal => 16,
        },
        Material::None | Material::Flesh | Material::Caustic => 0,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SupplyCache {
    pub id: CacheId,
    pub pos: Tile3D,
    pub kind: CacheKind,
    pub loot: CacheLoot,
    pub opened: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MonsterSpawn {
    pub id: super::MonsterId,
    pub pos: Tile3D,
    pub kind: MonsterKind,
    pub variant: u8,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Cell {
    pub(super) surface: Surface,
    pub(super) kind: TileKind,
    pub(super) material: Material,
    pub(super) hp: u16,
    pub(super) max_hp: u16,
    pub(super) building_id: BuildingId,
    pub(super) indoor: bool,
    pub(super) load_bearing: bool,
    pub(super) collapsed: bool,
    pub(super) room_id: u16,
    pub(super) visibility: TileVisibility,
    pub(super) door_axis: Option<DoorAxis>,
    pub(super) stair_dir: (i8, i8),
    pub(super) stair_segment: StairSegment,
}

impl Cell {
    pub(super) const fn air() -> Self {
        Self {
            surface: Surface::Air,
            kind: TileKind::Empty,
            material: Material::None,
            hp: 0,
            max_hp: 0,
            building_id: 0,
            indoor: false,
            load_bearing: false,
            collapsed: false,
            room_id: 0,
            visibility: TileVisibility::Hidden,
            door_axis: None,
            stair_dir: (0, 0),
            stair_segment: StairSegment::Single,
        }
    }

    pub(super) fn set_kind(&mut self, kind: TileKind, wall_mat: Material) {
        let (material, max_hp) = tile_spec(kind, wall_mat);
        self.kind = kind;
        self.material = material;
        self.hp = max_hp;
        self.max_hp = max_hp;
    }
}

#[derive(Clone, Copy, Debug)]
struct StaticLight {
    lx: usize,
    ly: usize,
    floor: Floor,
    radius: f32,
    intensity: u8,
    active: bool,
    kind: LightKind,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DynamicFlash {
    pub(super) pos: Vec3,
    pub(super) floor: Floor,
    pub(super) radius: f32,
    pub(super) intensity: u8,
    pub(super) ttl_ticks: u8,
}

#[derive(Clone, Debug)]
struct StaticLightCache {
    version: u64,
    levels: Vec<u8>,
}

pub struct ResidentialBlock {
    world: World,
    origin: Position,
    cells: Vec<Cell>,
    buildings: Vec<BuildingInfo>,
    caches: Vec<SupplyCache>,
    monster_spawns: Vec<MonsterSpawn>,
    static_lights: Vec<StaticLight>,
    flashes: Vec<DynamicFlash>,
    light_cache: RefCell<StaticLightCache>,
    terrain_version: u64,
    pending_collapses: Vec<Tile3D>,
    spawn: [usize; 2],
    houses: Vec<HouseDef>,
}

impl ResidentialBlock {
    pub fn new(world: &World, seed: u64) -> Self {
        Self::from_content(world, seed, &BirchContent::bundled())
    }

    pub(super) fn from_content(world: &World, seed: u64, content: &BirchContent) -> Self {
        let wake = world.wake_position();
        let cx = wake.x.div_euclid(CHUNK_SIZE) * CHUNK_SIZE;
        let cy = wake.y.div_euclid(CHUNK_SIZE) * CHUNK_SIZE;
        let origin = Position::new(cx - 9, cy - 19);

        let total_cells = NUM_FLOORS * BLOCK_HEIGHT * BLOCK_WIDTH;
        let mut block = Self {
            world: world.clone(),
            origin,
            cells: vec![Cell::air(); total_cells],
            buildings: Vec::with_capacity(HOUSE_BLUEPRINTS.len()),
            caches: Vec::with_capacity(9),
            monster_spawns: Vec::with_capacity(12),
            static_lights: Vec::with_capacity(11),
            flashes: Vec::new(),
            light_cache: RefCell::new(StaticLightCache {
                version: u64::MAX,
                levels: vec![0; total_cells],
            }),
            terrain_version: 1,
            pending_collapses: Vec::new(),
            spawn: content.spawn,
            houses: content.houses.clone(),
        };

        block.stamp_exterior(content);
        block.stamp_houses();
        block.buildings.rotate_left(2);
        block.init_lights(content);
        block.init_caches(content);
        block.init_monster_spawns(&content.members);
        block.apply_seeded_scatter(seed);
        block.recompute_rooms();
        block
    }

    pub fn origin(&self) -> Position {
        self.origin
    }

    pub fn player_spawn(&self) -> Tile3D {
        self.local_to_world(self.spawn[0], self.spawn[1], 0)
    }

    pub fn starter_house(&self) -> House {
        let bp = &self.houses[0];
        House {
            x: self.origin.x + bp.x as i32,
            y: self.origin.y + bp.y as i32,
            width: bp.width as i32,
            height: bp.height as i32,
            door: Position::new(
                self.origin.x + bp.front_door[0] as i32,
                self.origin.y + bp.front_door[1] as i32,
            ),
        }
    }

    pub fn buildings(&self) -> &[BuildingInfo] {
        &self.buildings
    }

    pub(crate) fn building_by_id(&self, id: BuildingId) -> Option<&BuildingInfo> {
        self.buildings.get(id.checked_sub(1)? as usize)
    }

    pub(crate) fn playable_bounds(&self) -> (Position, Position) {
        (
            self.origin,
            Position::new(
                self.origin.x + BLOCK_WIDTH as i32 - 1,
                self.origin.y + BLOCK_HEIGHT as i32 - 1,
            ),
        )
    }

    pub(crate) fn spatial_cell(&self, tile: Tile3D) -> Option<super::types::SpatialCell> {
        let (lx, ly, fl) = self.world_to_local(tile)?;
        let cell = self.cell_at(lx, ly, fl);
        Some(super::types::SpatialCell {
            surface: cell.surface,
            kind: cell.kind,
            material: cell.material,
            building_id: cell.building_id,
            orientation: self.wall_orientation(lx, ly, fl),
            stair_dir: cell.stair_dir,
            stair_segment: cell.stair_segment,
        })
    }

    pub fn caches(&self) -> &[SupplyCache] {
        &self.caches
    }

    pub(super) fn has_supply_crate(&self, tile: Tile3D) -> bool {
        self.caches.iter().any(|cache| cache.pos == tile)
    }

    pub fn take_cache(&mut self, id: CacheId) -> Option<CacheLoot> {
        let cache = self.caches.iter_mut().find(|c| c.id == id)?;
        if cache.opened {
            return None;
        }
        cache.opened = true;
        Some(cache.loot)
    }

    pub fn cache_views(
        &self,
        player_pos: Vec2,
        player_floor: Floor,
        interact_radius: f32,
    ) -> Vec<CacheView> {
        self.caches
            .iter()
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

    pub fn monster_spawns(&self) -> &[MonsterSpawn] {
        &self.monster_spawns
    }

    pub(super) fn tile_visibility(&self, tile: Tile3D) -> Option<TileVisibility> {
        let (x, y, floor) = self.world_to_local(tile)?;
        Some(self.cell_at(x, y, floor).visibility)
    }

    pub fn tile_render_info(&self, pos: Position, floor: Floor) -> Option<TileRenderInfo> {
        let tile = Tile3D::from_pos(pos, floor);
        let (lx, ly, fl) = self.world_to_local(tile)?;
        let cell = self.cell_at(lx, ly, fl);
        let light = self.effective_light_u8(tile);
        let orientation = self.wall_orientation(lx, ly, fl);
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
        let mut views = Vec::with_capacity(self.static_lights.len() + self.caches.len());
        for light in &self.static_lights {
            let world_tile = self.local_to_world(light.lx, light.ly, light.floor);
            let (surface_z, _, _) = resolve_tile_support(self, world_tile);
            let bulb_offset = match light.kind {
                LightKind::Streetlight => 1.65,
                LightKind::Porch => 1.10,
                LightKind::Cache => 0.35,
            };
            views.push(LightSourceView {
                pos: world_tile.center(),
                position: world_tile.center().extend(surface_z + bulb_offset),
                floor: light.floor,
                radius: light.radius,
                intensity: light.intensity,
                active: light.active,
                kind: light.kind,
            });
        }
        for cache in &self.caches {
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

    pub fn effective_light_u8(&self, tile: Tile3D) -> u8 {
        let Some((lx, ly, fl)) = self.world_to_local(tile) else {
            return OUTDOOR_AMBIENT as u8;
        };
        self.ensure_static_light();
        let base = self.light_cache.borrow().levels[Self::idx(lx, ly, fl)] as u16;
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

    pub fn is_indoor(&self, tile: Tile3D) -> bool {
        self.world_to_local(tile)
            .is_some_and(|(lx, ly, fl)| self.cell_at(lx, ly, fl).indoor)
    }

    pub fn tile_kind(&self, tile: Tile3D) -> TileKind {
        self.world_to_local(tile)
            .map_or(TileKind::ExteriorWall, |(lx, ly, fl)| {
                self.cell_at(lx, ly, fl).kind
            })
    }

    pub fn tick_flashes(&mut self) {
        for flash in &mut self.flashes {
            flash.ttl_ticks = flash.ttl_ticks.saturating_sub(1);
        }
        self.flashes.retain(|flash| flash.ttl_ticks > 0);
    }

    pub fn update_visibility(&mut self, viewer: Vec2, floor: Floor) {
        if floor as usize >= NUM_FLOORS {
            return;
        }
        for cell in &mut self.cells {
            if cell.visibility == TileVisibility::Visible {
                cell.visibility = TileVisibility::Explored;
            }
        }

        let viewer_local = Vec2::new(
            viewer.x - self.origin.x as f32,
            viewer.y - self.origin.y as f32,
        );
        let v_lx = viewer_local.x.round() as i32;
        let v_ly = viewer_local.y.round() as i32;
        let fl = floor as usize;

        let mut revealed_rooms: Vec<u16> = Vec::new();
        let mut mark_visible = |cells: &mut [Cell], lx: usize, ly: usize, f: usize| {
            let cell = &mut cells[Self::idx(lx, ly, f)];
            cell.visibility = TileVisibility::Visible;
            if cell.room_id != 0 && !revealed_rooms.contains(&cell.room_id) {
                revealed_rooms.push(cell.room_id);
            }
        };

        if (0..BLOCK_WIDTH as i32).contains(&v_lx) && (0..BLOCK_HEIGHT as i32).contains(&v_ly) {
            mark_visible(&mut self.cells, v_lx as usize, v_ly as usize, fl);
        }

        let r_ceil = VISIBILITY_RANGE.ceil() as i32;
        let min_x = (v_lx - r_ceil).max(0) as usize;
        let max_x = (v_lx + r_ceil).min(BLOCK_WIDTH as i32 - 1) as usize;
        let min_y = (v_ly - r_ceil).max(0) as usize;
        let max_y = (v_ly + r_ceil).min(BLOCK_HEIGHT as i32 - 1) as usize;
        let range_sq = VISIBILITY_RANGE * VISIBILITY_RANGE;

        for ly in min_y..=max_y {
            for lx in min_x..=max_x {
                let dx = lx as f32 - viewer_local.x;
                let dy = ly as f32 - viewer_local.y;
                if dx * dx + dy * dy > range_sq {
                    continue;
                }
                if self.los_reaches(viewer_local, lx, ly, fl) {
                    mark_visible(&mut self.cells, lx, ly, fl);
                }
            }
        }

        // Full room reveal when standing in or peeking into any room via window/door/breach.
        if !revealed_rooms.is_empty() {
            let mut room_tiles: Vec<(usize, usize, BuildingId)> = Vec::new();
            for ly in 0..BLOCK_HEIGHT {
                for lx in 0..BLOCK_WIDTH {
                    let cell = &mut self.cells[Self::idx(lx, ly, fl)];
                    if cell.room_id != 0 && revealed_rooms.contains(&cell.room_id) {
                        cell.visibility = TileVisibility::Visible;
                        room_tiles.push((lx, ly, cell.building_id));
                    }
                }
            }
            for (lx, ly, bid) in room_tiles {
                for dy in -1..=1_i32 {
                    for dx in -1..=1_i32 {
                        let nx = lx as i32 + dx;
                        let ny = ly as i32 + dy;
                        if !(0..BLOCK_WIDTH as i32).contains(&nx)
                            || !(0..BLOCK_HEIGHT as i32).contains(&ny)
                        {
                            continue;
                        }
                        let ncell = &mut self.cells[Self::idx(nx as usize, ny as usize, fl)];
                        if ncell.building_id == bid && is_room_barrier(ncell.kind) {
                            ncell.visibility = TileVisibility::Visible;
                        }
                    }
                }
            }
        }

        // F1-to-F0 exterior sighting through F1 windows, breached walls, and collapsed edges.
        if floor == 1 {
            for ly in 0..BLOCK_HEIGHT {
                for lx in 0..BLOCK_WIDTH {
                    let f1 = self.cells[Self::idx(lx, ly, 1)];
                    if f1.visibility == TileVisibility::Visible && f1.surface == Surface::Air {
                        let f0 = &mut self.cells[Self::idx(lx, ly, 0)];
                        if !f0.indoor {
                            f0.visibility = TileVisibility::Visible;
                        }
                    }
                }
            }
        }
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

    #[inline]
    const fn idx(lx: usize, ly: usize, floor: usize) -> usize {
        (floor * BLOCK_HEIGHT + ly) * BLOCK_WIDTH + lx
    }

    #[inline]
    fn cell_at(&self, lx: usize, ly: usize, floor: usize) -> &Cell {
        &self.cells[Self::idx(lx, ly, floor)]
    }

    #[inline]
    fn cell_mut(&mut self, lx: usize, ly: usize, floor: usize) -> &mut Cell {
        &mut self.cells[Self::idx(lx, ly, floor)]
    }

    #[inline]
    fn local_to_world(&self, lx: usize, ly: usize, floor: Floor) -> Tile3D {
        Tile3D::new(self.origin.x + lx as i32, self.origin.y + ly as i32, floor)
    }

    #[inline]
    fn world_to_local(&self, tile: Tile3D) -> Option<(usize, usize, usize)> {
        if tile.floor as usize >= NUM_FLOORS {
            return None;
        }
        let lx = tile.x - self.origin.x;
        let ly = tile.y - self.origin.y;
        if !(0..BLOCK_WIDTH as i32).contains(&lx) || !(0..BLOCK_HEIGHT as i32).contains(&ly) {
            return None;
        }
        Some((lx as usize, ly as usize, tile.floor as usize))
    }

    fn stamp_exterior(&mut self, content: &BirchContent) {
        assert_eq!(
            content.exterior.lines().count(),
            BLOCK_HEIGHT,
            "birch/exterior.txt height"
        );
        for (ly, row) in content.exterior.lines().enumerate() {
            assert_eq!(row.len(), BLOCK_WIDTH, "birch/exterior.txt row {ly}");
            for (lx, ch) in row.bytes().enumerate() {
                let cell = self.cell_mut(lx, ly, 0);
                let (surface, kind) = match ch {
                    b'R' => (Surface::Road, TileKind::Empty),
                    b's' => (Surface::Sidewalk, TileKind::Empty),
                    b'd' => (Surface::Driveway, TileKind::Empty),
                    b'p' => (Surface::Porch, TileKind::Empty),
                    b'g' => (Surface::Gravel, TileKind::Empty),
                    b'.' => (Surface::Grass, TileKind::Empty),
                    b'L' => (Surface::Sidewalk, TileKind::Streetlight),
                    b'T' => (Surface::Grass, TileKind::Prop(PropKind::BirchTree)),
                    b'f' => (Surface::Grass, TileKind::Prop(PropKind::Fence)),
                    b'b' => (Surface::Grass, TileKind::Prop(PropKind::Bench)),
                    b'm' => (Surface::Grass, TileKind::Prop(PropKind::Mailbox)),
                    b'M' => (Surface::Sidewalk, TileKind::Prop(PropKind::Mailbox)),
                    b'c' => (Surface::Grass, TileKind::Prop(PropKind::Crate)),
                    b'S' => (Surface::Gravel, TileKind::Prop(PropKind::Shed)),
                    other => panic!(
                        "birch/exterior.txt unknown glyph {:?} at ({lx}, {ly})",
                        char::from(other)
                    ),
                };
                cell.surface = surface;
                cell.set_kind(kind, Material::None);
            }
        }

        // Open, flat canopy over the forecourt. Its cells retain their authored
        // ground surfaces and contents, while the building roof supplies the
        // actual overhead support used by rain and rendering queries.
        let [x, y, width, height] = content.canopy;
        let (wx, wy) = (self.origin.x + x as i32, self.origin.y + y as i32);
        let (wings, wing_count) =
            BuildingInfo::single_wing_array(wx, wy, width as i32, height as i32, 1);
        self.buildings.push(BuildingInfo {
            id: 4,
            uid: BuildingUid::from_coords(wx, wy, 4),
            name: "Birch Street Fuel",
            x: wx,
            y: wy,
            width: width as i32,
            height: height as i32,
            floors: 1,
            style: BuildingStyle::DowntownOffice,
            front_door: Position::new(wx + 2, wy + height as i32),
            foundation_z: 0.0,
            wings,
            wing_count,
        });
        for ly in y..y + height {
            for lx in x..x + width {
                self.cell_mut(lx, ly, 0).building_id = 4;
            }
        }

        // Compact service kiosk faces the pump apron. It gives the sprinkler
        // control and electrical service panel a genuinely indoor fire route.
        let [kx, ky, kw, kh] = content.service;
        let (kwx, kwy) = (self.origin.x + kx as i32, self.origin.y + ky as i32);
        let (wings, wing_count) =
            BuildingInfo::single_wing_array(kwx, kwy, kw as i32, kh as i32, 1);
        self.buildings.push(BuildingInfo {
            id: 5,
            uid: BuildingUid::from_coords(kwx, kwy, 5),
            name: "Birch Street Fuel Service",
            x: kwx,
            y: kwy,
            width: kw as i32,
            height: kh as i32,
            floors: 1,
            style: BuildingStyle::DowntownStorefront,
            front_door: Position::new(kwx + 2, kwy + 3),
            foundation_z: 0.0,
            wings,
            wing_count,
        });
        for ly in ky..ky + kh {
            for lx in kx..kx + kw {
                let perimeter = lx == kx || lx + 1 == kx + kw || ly == ky || ly + 1 == ky + kh;
                let door = lx == kx + 2 && ly + 1 == ky + kh;
                let cell = self.cell_mut(lx, ly, 0);
                cell.building_id = 5;
                cell.surface = if door {
                    Surface::Porch
                } else {
                    Surface::WoodFloor
                };
                cell.indoor = !door;
                cell.load_bearing = perimeter && !door;
                if door {
                    cell.set_kind(
                        TileKind::Door {
                            open: true,
                            exterior: true,
                        },
                        Material::WoodDoor,
                    );
                } else if perimeter {
                    cell.set_kind(TileKind::ExteriorWall, Material::WoodSiding);
                } else {
                    cell.set_kind(TileKind::Empty, Material::None);
                }
            }
        }
        let service_lamp = self.cell_mut(content.service_lamp[0], content.service_lamp[1], 0);
        service_lamp.surface = Surface::Sidewalk;
        service_lamp.set_kind(TileKind::Streetlight, Material::MetalPole);
    }

    fn stamp_houses(&mut self) {
        for bp in self.houses.clone() {
            let appearance = &HOUSE_BLUEPRINTS[(bp.id - 1) as usize];
            self.buildings.push(BuildingInfo {
                id: bp.id,
                uid: BuildingUid::from_coords(
                    self.origin.x + bp.x as i32,
                    self.origin.y + bp.y as i32,
                    bp.id,
                ),
                name: appearance.name,
                x: self.origin.x + bp.x as i32,
                y: self.origin.y + bp.y as i32,
                width: bp.width as i32,
                height: bp.height as i32,
                floors: NUM_FLOORS as u8,
                style: appearance.style,
                front_door: Position::new(
                    self.origin.x + bp.front_door[0] as i32,
                    self.origin.y + bp.front_door[1] as i32,
                ),
                foundation_z: 0.0,
                wings: {
                    let (arr, _count) = BuildingInfo::single_wing_array(
                        self.origin.x + bp.x as i32,
                        self.origin.y + bp.y as i32,
                        bp.width as i32,
                        bp.height as i32,
                        NUM_FLOORS as u8,
                    );
                    arr
                },
                wing_count: 1,
            });

            for (floor, grid) in [&bp.f0, &bp.f1].iter().enumerate() {
                debug_assert_eq!(grid.len(), bp.height);
                for (by, row) in grid.iter().enumerate() {
                    debug_assert_eq!(row.len(), bp.width);
                    let ly = bp.y + by;
                    let on_y_edge = by == 0 || by + 1 == bp.height;
                    for (bx, ch) in row.bytes().enumerate() {
                        let lx = bp.x + bx;
                        let on_x_edge = bx == 0 || bx + 1 == bp.width;
                        let on_perimeter = on_x_edge || on_y_edge;

                        let (surface, kind, wall_mat, load_bearing, stair_dir) = match ch {
                            b'P' => (
                                Surface::WoodFloor,
                                TileKind::Pillar,
                                appearance.corner_mat,
                                floor == 0,
                                (0, 0),
                            ),
                            b'#' => (
                                Surface::WoodFloor,
                                TileKind::ExteriorWall,
                                appearance.wall_mat,
                                floor == 0,
                                (0, 0),
                            ),
                            b'W' => (
                                Surface::WoodFloor,
                                TileKind::Window,
                                appearance.wall_mat,
                                false,
                                (0, 0),
                            ),
                            b'O' => (
                                Surface::WoodFloor,
                                TileKind::Door {
                                    open: true,
                                    exterior: true,
                                },
                                appearance.wall_mat,
                                false,
                                (0, 0),
                            ),
                            b'D' => (
                                Surface::WoodFloor,
                                TileKind::Door {
                                    open: false,
                                    exterior: true,
                                },
                                appearance.wall_mat,
                                false,
                                (0, 0),
                            ),
                            b'i' => (
                                Surface::WoodFloor,
                                TileKind::InteriorWall,
                                Material::Drywall,
                                false,
                                (0, 0),
                            ),
                            b'd' => (
                                Surface::WoodFloor,
                                TileKind::Door {
                                    open: false,
                                    exterior: false,
                                },
                                Material::WoodDoor,
                                false,
                                (0, 0),
                            ),
                            b'L' | b'R' | b'U' => (
                                Surface::WoodFloor,
                                TileKind::StairsUp,
                                Material::None,
                                false,
                                (-1, 0),
                            ),
                            b'V' => (
                                Surface::WoodFloor,
                                TileKind::StairsDown,
                                Material::None,
                                false,
                                (-1, 0),
                            ),
                            b'.' => (
                                Surface::WoodFloor,
                                TileKind::Empty,
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            b'k' => (
                                Surface::KitchenTile,
                                TileKind::Empty,
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            b',' => (
                                Surface::Carpet,
                                TileKind::Empty,
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            b'c' => (
                                Surface::KitchenTile,
                                TileKind::Prop(PropKind::Counter),
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            b't' => (
                                Surface::WoodFloor,
                                TileKind::Prop(PropKind::Table),
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            b'q' => (
                                Surface::KitchenTile,
                                TileKind::Prop(PropKind::Table),
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            b's' => (
                                Surface::WoodFloor,
                                TileKind::Prop(PropKind::Sofa),
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            b'b' => (
                                Surface::Carpet,
                                TileKind::Prop(PropKind::Bed),
                                Material::None,
                                false,
                                (0, 0),
                            ),
                            other => panic!("unexpected house blueprint byte: {other}"),
                        };

                        let cell = self.cell_mut(lx, ly, floor);
                        cell.surface = surface;
                        cell.set_kind(kind, wall_mat);
                        cell.building_id = bp.id;
                        cell.indoor = !on_perimeter;
                        cell.load_bearing = load_bearing;
                        cell.stair_dir = stair_dir;
                        cell.stair_segment = match ch {
                            b'L' => StairSegment::Lower,
                            b'R' => StairSegment::Landing,
                            _ => StairSegment::Single,
                        };
                    }
                }
            }

            // Resolve multi-tile stair segment & directional links (`Lower -> [Landing ->] Upper`).
            for by in 0..bp.height {
                for bx in 0..bp.width {
                    if bp.f0[by].as_bytes()[bx] != b'U' {
                        continue;
                    }
                    let u_lx = bp.x + bx;
                    let u_ly = bp.y + by;
                    let find_adj = |tx: usize, ty: usize, byte: u8| -> Option<(usize, usize)> {
                        [
                            (tx.wrapping_sub(1), ty),
                            (tx + 1, ty),
                            (tx, ty.wrapping_sub(1)),
                            (tx, ty + 1),
                        ]
                        .into_iter()
                        .find(|&(nx, ny)| {
                            nx < bp.width && ny < bp.height && bp.f0[ny].as_bytes()[nx] == byte
                        })
                    };
                    if let Some((rx, ry)) = find_adj(bx, by, b'R') {
                        if let Some((lx_b, ly_b)) = find_adj(rx, ry, b'L') {
                            let low_dir = ((lx_b as i32 - rx as i32) as i8, (ly_b as i32 - ry as i32) as i8);
                            let high_dir = ((bx as i32 - rx as i32) as i8, (by as i32 - ry as i32) as i8);
                            let l_lx = bp.x + lx_b;
                            let l_ly = bp.y + ly_b;
                            let r_lx = bp.x + rx;
                            let r_ly = bp.y + ry;
                            for fl in 0..NUM_FLOORS {
                                let lc = self.cell_mut(l_lx, l_ly, fl);
                                lc.stair_segment = StairSegment::Lower;
                                lc.stair_dir = low_dir;
                                let rc = self.cell_mut(r_lx, r_ly, fl);
                                rc.stair_segment = StairSegment::Landing;
                                rc.stair_dir = if fl == 0 { low_dir } else { high_dir };
                                let uc = self.cell_mut(u_lx, u_ly, fl);
                                uc.stair_segment = StairSegment::Upper;
                                uc.stair_dir = high_dir;
                            }
                        }
                    } else if let Some((lx_b, ly_b)) = find_adj(bx, by, b'L') {
                        let high_dir = ((bx as i32 - lx_b as i32) as i8, (by as i32 - ly_b as i32) as i8);
                        let low_dir = (-high_dir.0, -high_dir.1);
                        let l_lx = bp.x + lx_b;
                        let l_ly = bp.y + ly_b;
                        for fl in 0..NUM_FLOORS {
                            let lc = self.cell_mut(l_lx, l_ly, fl);
                            lc.stair_segment = StairSegment::Lower;
                            lc.stair_dir = low_dir;
                            let uc = self.cell_mut(u_lx, u_ly, fl);
                            uc.stair_segment = StairSegment::Upper;
                            uc.stair_dir = high_dir;
                        }
                    }
                }
            }
        }
    }

    fn init_lights(&mut self, content: &BirchContent) {
        for &[lx, ly] in &content.streetlights {
            self.static_lights.push(StaticLight {
                lx,
                ly,
                floor: 0,
                radius: STREETLIGHT_RADIUS,
                intensity: STREETLIGHT_INTENSITY,
                active: true,
                kind: LightKind::Streetlight,
            });
        }
        for &[lx, ly] in &content.porch_lights {
            self.static_lights.push(StaticLight {
                lx,
                ly,
                floor: 0,
                radius: PORCH_LIGHT_RADIUS,
                intensity: PORCH_LIGHT_INTENSITY,
                active: true,
                kind: LightKind::Porch,
            });
        }
    }

    fn init_caches(&mut self, content: &BirchContent) {
        struct CacheSpec {
            id: CacheId,
            kind: CacheKind,
            loot: CacheLoot,
        }

        let specs = [
            CacheSpec {
                id: 0,
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::Axe),
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 1,
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::Pistol),
                    pistol_ammo: 12,
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 2,
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    medkits: 1,
                    pistol_ammo: 8,
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 3,
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::Shotgun),
                    shotgun_ammo: 10,
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 4,
                kind: CacheKind::Ammo,
                loot: CacheLoot {
                    pistol_ammo: 8,
                    shotgun_ammo: 6,
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 5,
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::RocketLauncher),
                    rockets: 4,
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 6,
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    medkits: 1,
                    pistol_ammo: 8,
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 7,
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    weapon: Some(Weapon::Flamethrower),
                    flame_fuel: 120,
                    shotgun_ammo: 6,
                    medkits: 1,
                    ..CacheLoot::default()
                },
            },
            CacheSpec {
                id: 8,
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::AssaultRifle),
                    rifle_ammo: 72,
                    ..CacheLoot::default()
                },
            },
        ];

        for (spec, &[x, y, floor]) in specs.into_iter().zip(&content.caches) {
            self.caches.push(SupplyCache {
                id: spec.id,
                pos: self.local_to_world(x, y, floor as Floor),
                kind: spec.kind,
                loot: spec.loot,
                opened: false,
            });
        }
    }

    fn init_monster_spawns(&mut self, members: &[roster::Member]) {
        for member in members {
            let [x, y, floor] = member.at;
            self.monster_spawns.push(MonsterSpawn {
                id: super::MonsterId(member.id.into()),
                pos: self.local_to_world(x, y, floor as Floor),
                kind: member.kind,
                variant: member.variant,
            });
        }
    }

    fn apply_seeded_scatter(&mut self, seed: u64) {
        let spawn = self.player_spawn();
        for ly in 1..BLOCK_HEIGHT - 1 {
            for lx in 1..BLOCK_WIDTH - 1 {
                let cell = *self.cell_at(lx, ly, 0);
                if cell.building_id != 0
                    || cell.surface != Surface::Grass
                    || cell.kind != TileKind::Empty
                {
                    continue;
                }
                let h = mix64(seed ^ ((lx as u64) << 16) ^ (ly as u64) ^ 0x51a7_7e01);
                if h.is_multiple_of(9) {
                    self.cell_mut(lx, ly, 0).surface = Surface::Gravel;
                    continue;
                }
                // Place occasional yard crates strictly away from houses, doors, windows,
                // caches, spawns, and narrow passages.
                if h.is_multiple_of(43) && self.is_safe_scatter_prop_tile(lx, ly, spawn) {
                    self.cell_mut(lx, ly, 0)
                        .set_kind(TileKind::Prop(PropKind::Crate), Material::None);
                }
            }
        }
    }

    fn is_safe_scatter_prop_tile(&self, lx: usize, ly: usize, spawn: Tile3D) -> bool {
        let world_tile = self.local_to_world(lx, ly, 0);
        if world_tile.x.abs_diff(spawn.x) <= 2 && world_tile.y.abs_diff(spawn.y) <= 2 {
            return false;
        }
        for bp in &self.houses {
            let min_x = bp.x.saturating_sub(2);
            let max_x = bp.x + bp.width + 1;
            let min_y = bp.y.saturating_sub(2);
            let max_y = bp.y + bp.height + 1;
            if (min_x..=max_x).contains(&lx) && (min_y..=max_y).contains(&ly) {
                return false;
            }
        }
        for cache in &self.caches {
            if cache.pos.floor == 0
                && cache.pos.x.abs_diff(world_tile.x) <= 2
                && cache.pos.y.abs_diff(world_tile.y) <= 2
            {
                return false;
            }
        }
        for m in &self.monster_spawns {
            if m.pos.floor == 0
                && m.pos.x.abs_diff(world_tile.x) <= 2
                && m.pos.y.abs_diff(world_tile.y) <= 2
            {
                return false;
            }
        }
        // Require all 8 neighbors to be open walkable grass so scatter never narrows or blocks paths.
        for dy in -1..=1_i32 {
            for dx in -1..=1_i32 {
                let nx = (lx as i32 + dx) as usize;
                let ny = (ly as i32 + dy) as usize;
                let n = self.cell_at(nx, ny, 0);
                if n.kind != TileKind::Empty
                    || !matches!(n.surface, Surface::Grass | Surface::Gravel)
                {
                    return false;
                }
            }
        }
        true
    }

    fn recompute_rooms(&mut self) {
        for cell in &mut self.cells {
            cell.room_id = 0;
        }
        let mut next_room = 1u16;
        let mut queue = VecDeque::new();
        const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

        for fl in 0..NUM_FLOORS {
            for ly in 0..BLOCK_HEIGHT {
                for lx in 0..BLOCK_WIDTH {
                    let start = self.cells[Self::idx(lx, ly, fl)];
                    if !start.indoor
                        || start.building_id == 0
                        || start.room_id != 0
                        || is_room_barrier(start.kind)
                    {
                        continue;
                    }
                    let room_id = next_room;
                    next_room = next_room.saturating_add(1);
                    self.cells[Self::idx(lx, ly, fl)].room_id = room_id;
                    queue.push_back((lx, ly));

                    while let Some((cx, cy)) = queue.pop_front() {
                        for (dx, dy) in DIRS {
                            let nx = cx as i32 + dx;
                            let ny = cy as i32 + dy;
                            if !(0..BLOCK_WIDTH as i32).contains(&nx)
                                || !(0..BLOCK_HEIGHT as i32).contains(&ny)
                            {
                                continue;
                            }
                            let (ux, uy) = (nx as usize, ny as usize);
                            let n = &mut self.cells[Self::idx(ux, uy, fl)];
                            if n.indoor
                                && n.building_id == start.building_id
                                && n.room_id == 0
                                && !is_room_barrier(n.kind)
                            {
                                n.room_id = room_id;
                                queue.push_back((ux, uy));
                            }
                        }
                    }
                }
            }
        }
    }

    fn wall_orientation(&self, lx: usize, ly: usize, fl: usize) -> WallOrientation {
        let cell = self.cell_at(lx, ly, fl);
        match cell.kind {
            TileKind::Pillar => WallOrientation::Corner,
            TileKind::ExteriorWall
            | TileKind::InteriorWall
            | TileKind::Window
            | TileKind::BrokenWindow
            | TileKind::Door { .. }
            | TileKind::GarageDoor { .. } => {
                let same_wall = |nx: i32, ny: i32| -> bool {
                    if !(0..BLOCK_WIDTH as i32).contains(&nx)
                        || !(0..BLOCK_HEIGHT as i32).contains(&ny)
                    {
                        return false;
                    }
                    let other = self.cell_at(nx as usize, ny as usize, fl);
                    other.building_id == cell.building_id && is_room_barrier(other.kind)
                };
                let has_x =
                    same_wall(lx as i32 - 1, ly as i32) || same_wall(lx as i32 + 1, ly as i32);
                let has_y =
                    same_wall(lx as i32, ly as i32 - 1) || same_wall(lx as i32, ly as i32 + 1);
                match (has_x, has_y) {
                    (true, true) => WallOrientation::Corner,
                    (false, true) => WallOrientation::AlongY,
                    _ => WallOrientation::AlongX,
                }
            }
            TileKind::Prop(PropKind::Fence) => {
                let is_fence = |nx: i32, ny: i32| -> bool {
                    if !(0..BLOCK_WIDTH as i32).contains(&nx)
                        || !(0..BLOCK_HEIGHT as i32).contains(&ny)
                    {
                        return false;
                    }
                    self.cell_at(nx as usize, ny as usize, fl).kind
                        == TileKind::Prop(PropKind::Fence)
                };
                let has_x =
                    is_fence(lx as i32 - 1, ly as i32) || is_fence(lx as i32 + 1, ly as i32);
                let has_y =
                    is_fence(lx as i32, ly as i32 - 1) || is_fence(lx as i32, ly as i32 + 1);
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
        let total = self.cells.len();
        let mut accum = vec![0.0_f32; total];
        for (i, cell) in self.cells.iter().enumerate() {
            accum[i] = if cell.indoor {
                INDOOR_AMBIENT
            } else {
                OUTDOOR_AMBIENT
            };
        }

        for light in &self.static_lights {
            if !light.active || light.intensity == 0 || light.radius <= 0.0 {
                continue;
            }
            let r_ceil = light.radius.ceil() as i32;
            let min_x = (light.lx as i32 - r_ceil).max(0) as usize;
            let max_x = (light.lx as i32 + r_ceil).min(BLOCK_WIDTH as i32 - 1) as usize;
            let min_y = (light.ly as i32 - r_ceil).max(0) as usize;
            let max_y = (light.ly as i32 + r_ceil).min(BLOCK_HEIGHT as i32 - 1) as usize;
            let fl = light.floor as usize;
            let src_closed_door = matches!(
                self.cell_at(light.lx, light.ly, fl).kind,
                TileKind::Door { open: false, .. } | TileKind::GarageDoor { open: false, .. }
            );

            for ly in min_y..=max_y {
                for lx in min_x..=max_x {
                    let dx = lx as f32 - light.lx as f32;
                    let dy = ly as f32 - light.ly as f32;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist >= light.radius {
                        continue;
                    }
                    let falloff = (1.0 - dist / light.radius).powf(1.35);

                    // Floor 0 illumination
                    let target_f0 = self.cell_at(lx, ly, fl);
                    if !(src_closed_door && target_f0.indoor) {
                        let transmit = self.light_transmittance(light.lx, light.ly, lx, ly, fl);
                        if transmit > 0.0 {
                            accum[Self::idx(lx, ly, fl)] +=
                                light.intensity as f32 * falloff * transmit;
                        }
                    }

                    // Active streetlights cast 0.55x bleed onto F1 windows & adjacent F1 tiles.
                    if light.kind == LightKind::Streetlight && fl == 0 && NUM_FLOORS > 1 {
                        let f1_cell = self.cell_at(lx, ly, 1);
                        let eligible =
                            matches!(f1_cell.kind, TileKind::Window | TileKind::BrokenWindow)
                                || f1_cell.surface == Surface::Air
                                || f1_cell.indoor;
                        if eligible {
                            let transmit_f1 =
                                self.light_transmittance(light.lx, light.ly, lx, ly, 1);
                            if transmit_f1 > 0.0 {
                                accum[Self::idx(lx, ly, 1)] += light.intensity as f32
                                    * STREETLIGHT_F1_BLEED
                                    * falloff
                                    * transmit_f1;
                            }
                        }
                    }
                }
            }
        }

        for (out, val) in cache.levels.iter_mut().zip(accum) {
            *out = val.round().clamp(0.0, 255.0) as u8;
        }
        cache.version = self.terrain_version;
    }

    fn light_transmittance(&self, sx: usize, sy: usize, tx: usize, ty: usize, fl: usize) -> f32 {
        if sx == tx && sy == ty {
            return 1.0;
        }
        let direct = self.trace_light_ray(sx, sy, tx, ty, fl);
        if direct > 0.0 {
            return direct;
        }
        // Windows sit flush on the exterior facade: if the light is on the exterior side
        // of the window wall and reaches the open cell directly outside the pane, it illuminates it.
        if matches!(
            self.cell_at(tx, ty, fl).kind,
            TileKind::Window | TileKind::BrokenWindow
        ) {
            const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
            let ldx = sx as i32 - tx as i32;
            let ldy = sy as i32 - ty as i32;
            let mut best = 0.0_f32;
            for (nx, ny) in DIRS {
                if nx * ldx + ny * ldy <= 0 {
                    continue;
                }
                let ox = tx as i32 + nx;
                let oy = ty as i32 + ny;
                if !(0..BLOCK_WIDTH as i32).contains(&ox) || !(0..BLOCK_HEIGHT as i32).contains(&oy)
                {
                    continue;
                }
                let (oux, ouy) = (ox as usize, oy as usize);
                if self.cell_at(oux, ouy, fl).building_id == 0
                    && self.light_cell_factor(ox, oy, fl) > 0.0
                {
                    best = best.max(self.trace_light_ray(sx, sy, oux, ouy, fl));
                }
            }
            return best;
        }
        0.0
    }

    fn trace_light_ray(&self, sx: usize, sy: usize, tx: usize, ty: usize, fl: usize) -> f32 {
        if sx == tx && sy == ty {
            return 1.0;
        }
        let mut transmittance = 1.0_f32;
        let from = Vec2::new(sx as f32, sy as f32);
        let to = Vec2::new(tx as f32, ty as f32);
        let clear = self.trace_grid_dda(from, to, |cx, cy, corner_a, corner_b| {
            if (cx == sx as i32 && cy == sy as i32) || (cx == tx as i32 && cy == ty as i32) {
                return true;
            }
            if let (Some((ax, ay)), Some((bx, by))) = (corner_a, corner_b) {
                if self.light_cell_factor(ax, ay, fl) <= 0.0
                    && self.light_cell_factor(bx, by, fl) <= 0.0
                {
                    transmittance = 0.0;
                    return false;
                }
            }
            let f = self.light_cell_factor(cx, cy, fl);
            transmittance *= f;
            transmittance > 0.001
        });
        if clear { transmittance } else { 0.0 }
    }

    fn light_cell_factor(&self, lx: i32, ly: i32, fl: usize) -> f32 {
        if !(0..BLOCK_WIDTH as i32).contains(&lx) || !(0..BLOCK_HEIGHT as i32).contains(&ly) {
            return 0.0;
        }
        match self.cell_at(lx as usize, ly as usize, fl).kind {
            TileKind::ExteriorWall
            | TileKind::InteriorWall
            | TileKind::Pillar
            | TileKind::Door { open: false, .. }
            | TileKind::GarageDoor { open: false, .. }
            | TileKind::Prop(PropKind::Shed) => 0.0,
            TileKind::Window => WINDOW_LIGHT_TRANSMIT,
            TileKind::Prop(PropKind::BirchTree) => TREE_LIGHT_TRANSMIT,
            _ => 1.0,
        }
    }

    fn los_reaches(&self, viewer_local: Vec2, tx: usize, ty: usize, fl: usize) -> bool {
        let vx = viewer_local.x.round() as i32;
        let vy = viewer_local.y.round() as i32;
        if vx == tx as i32 && vy == ty as i32 {
            return true;
        }
        let to = Vec2::new(tx as f32, ty as f32);
        self.trace_grid_dda(viewer_local, to, |cx, cy, corner_a, corner_b| {
            if let (Some((ax, ay)), Some((bx, by))) = (corner_a, corner_b) {
                if self.is_los_opaque(ax, ay, fl) && self.is_los_opaque(bx, by, fl) {
                    return false;
                }
            }
            if cx == tx as i32 && cy == ty as i32 {
                return true;
            }
            if cx == vx && cy == vy {
                return true;
            }
            !self.is_los_opaque(cx, cy, fl)
        })
    }

    fn is_los_opaque(&self, lx: i32, ly: i32, fl: usize) -> bool {
        if !(0..BLOCK_WIDTH as i32).contains(&lx) || !(0..BLOCK_HEIGHT as i32).contains(&ly) {
            return true;
        }
        is_los_opaque_kind(self.cell_at(lx as usize, ly as usize, fl).kind)
    }

    fn trace_grid_dda<F>(&self, from: Vec2, to: Vec2, visit: F) -> bool
    where
        F: FnMut(i32, i32, Option<(i32, i32)>, Option<(i32, i32)>) -> bool,
    {
        trace_grid_dda(from, to, (BLOCK_WIDTH + BLOCK_HEIGHT) * 2, visit)
    }

    fn count_f0_load_bearing_3x3(&self, lx: usize, ly: usize) -> u8 {
        let mut count = 0u8;
        for dy in -1..=1_i32 {
            for dx in -1..=1_i32 {
                let nx = lx as i32 + dx;
                let ny = ly as i32 + dy;
                if (0..BLOCK_WIDTH as i32).contains(&nx)
                    && (0..BLOCK_HEIGHT as i32).contains(&ny)
                    && self.cell_at(nx as usize, ny as usize, 0).load_bearing
                {
                    count += 1;
                }
            }
        }
        count
    }

    /// Deterministic 2-pass Floor 0 -> Floor 1 structural overhang collapse.
    fn resolve_structural_collapse(&mut self, breached_lx: usize, breached_ly: usize) -> u8 {
        const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
        let mut pass1: Vec<(usize, usize)> = Vec::new();

        // Pass 1: check F1 cell directly above and 4-adjacent to the destroyed F0 support.
        let candidates = [
            (breached_lx as i32, breached_ly as i32),
            (breached_lx as i32, breached_ly as i32 - 1),
            (breached_lx as i32 + 1, breached_ly as i32),
            (breached_lx as i32, breached_ly as i32 + 1),
            (breached_lx as i32 - 1, breached_ly as i32),
        ];
        for (cx, cy) in candidates {
            if !(0..BLOCK_WIDTH as i32).contains(&cx) || !(0..BLOCK_HEIGHT as i32).contains(&cy) {
                continue;
            }
            let (ux, uy) = (cx as usize, cy as usize);
            let f1 = self.cell_at(ux, uy, 1);
            if f1.surface == Surface::Air || f1.kind == TileKind::StairsDown {
                continue;
            }
            if self.count_f0_load_bearing_3x3(ux, uy) < 2 {
                pass1.push((ux, uy));
            }
        }

        if pass1.is_empty() {
            return 0;
        }

        for &(ux, uy) in &pass1 {
            self.collapse_f1_cell(ux, uy);
        }

        // Pass 2: 1-ring cascade into F1 neighbors with >= 2 collapsed 4-neighbors.
        let mut pass2: Vec<(usize, usize)> = Vec::new();
        for &(ux, uy) in &pass1 {
            for (dx, dy) in DIRS {
                let nx = ux as i32 + dx;
                let ny = uy as i32 + dy;
                if !(0..BLOCK_WIDTH as i32).contains(&nx) || !(0..BLOCK_HEIGHT as i32).contains(&ny)
                {
                    continue;
                }
                let (nxu, nyu) = (nx as usize, ny as usize);
                if pass2.contains(&(nxu, nyu)) {
                    continue;
                }
                let f1 = self.cell_at(nxu, nyu, 1);
                if f1.surface == Surface::Air || f1.kind == TileKind::StairsDown {
                    continue;
                }
                let mut collapsed_neighbors = 0u8;
                for (adx, ady) in DIRS {
                    let ax = nx + adx;
                    let ay = ny + ady;
                    if (0..BLOCK_WIDTH as i32).contains(&ax)
                        && (0..BLOCK_HEIGHT as i32).contains(&ay)
                        && self.cell_at(ax as usize, ay as usize, 1).collapsed
                    {
                        collapsed_neighbors += 1;
                    }
                }
                if collapsed_neighbors >= 2 {
                    pass2.push((nxu, nyu));
                }
            }
        }

        for &(ux, uy) in &pass2 {
            self.collapse_f1_cell(ux, uy);
        }

        (pass1.len() + pass2.len()).min(u8::MAX as usize) as u8
    }

    fn collapse_f1_cell(&mut self, lx: usize, ly: usize) {
        let f1 = self.cell_mut(lx, ly, 1);
        f1.surface = Surface::Air;
        f1.set_kind(TileKind::Empty, Material::None);
        f1.indoor = false;
        f1.load_bearing = false;
        f1.collapsed = true;
        f1.room_id = 0;

        let f0 = self.cell_mut(lx, ly, 0);
        if !f0.load_bearing
            && !matches!(
                f0.kind,
                TileKind::StairsUp | TileKind::Door { .. } | TileKind::GarageDoor { .. }
            )
        {
            f0.set_kind(TileKind::Rubble, Material::None);
        }

        let f0_world = self.local_to_world(lx, ly, 0);
        let f1_world = self.local_to_world(lx, ly, 1);
        for cache in &mut self.caches {
            if !cache.opened && cache.pos == f1_world {
                cache.pos = f0_world;
            }
        }
        self.pending_collapses.push(f0_world);
    }
}

impl SpatialStageSource for ResidentialBlock {
    fn world(&self) -> &World {
        &self.world
    }

    fn is_county(&self) -> bool {
        false
    }

    fn floors_at(&self, _pos: Position) -> Floor {
        NUM_FLOORS as Floor
    }

    fn playable_bounds(&self) -> (Position, Position) {
        self.playable_bounds()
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
}

impl SpatialWorld for ResidentialBlock {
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

impl CombatWorld for ResidentialBlock {
    fn bounds(&self) -> (Position, Position, u8) {
        (
            self.origin,
            Position::new(
                self.origin.x + BLOCK_WIDTH as i32 - 1,
                self.origin.y + BLOCK_HEIGHT as i32 - 1,
            ),
            NUM_FLOORS as u8,
        )
    }

    fn terrain_version(&self) -> u64 {
        self.terrain_version
    }

    fn obstruction(&self, tile: Tile3D) -> TileObstruction {
        let Some((lx, ly, fl)) = self.world_to_local(tile) else {
            return TileObstruction::Wall(Material::BrickMasonry);
        };
        let cell = self.cell_at(lx, ly, fl);
        match cell.kind {
            TileKind::Empty
            | TileKind::Rubble
            | TileKind::StairsUp
            | TileKind::StairsDown
            | TileKind::StairsBoth
            | TileKind::BrokenStreetlight
            | TileKind::Door { open: true, .. } => TileObstruction::Open,
            TileKind::GarageDoor { open: true, .. } => TileObstruction::Open,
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
        self.world_to_local(tile)
            .is_some_and(|(lx, ly, fl)| self.cell_at(lx, ly, fl).surface != Surface::Air)
    }

    fn is_walkable(&self, tile: Tile3D, can_vault_window: bool) -> bool {
        let Some((lx, ly, fl)) = self.world_to_local(tile) else {
            return false;
        };
        let cell = self.cell_at(lx, ly, fl);
        if cell.surface == Surface::Air {
            return false;
        }
        match cell.kind {
            TileKind::StairsUp => {
                matches!(cell.stair_segment, StairSegment::Single | StairSegment::Lower)
            }
            TileKind::StairsDown => {
                matches!(cell.stair_segment, StairSegment::Single | StairSegment::Upper)
            }
            _ => match self.obstruction(tile) {
                TileObstruction::Open => true,
                TileObstruction::BrokenWindow => can_vault_window && tile.floor == 0,
                _ => false,
            },
        }
    }

    fn building_id(&self, tile: Tile3D) -> BuildingId {
        self.world_to_local(tile)
            .map_or(0, |(lx, ly, fl)| self.cell_at(lx, ly, fl).building_id)
    }

    fn stair_link(&self, tile: Tile3D) -> Option<(Tile3D, (i8, i8))> {
        let (lx, ly, fl) = self.world_to_local(tile)?;
        let cell = self.cell_at(lx, ly, fl);
        match (fl, cell.kind, cell.stair_segment) {
            (0, TileKind::StairsUp, StairSegment::Single)
                if self.cell_at(lx, ly, 1).kind == TileKind::StairsDown =>
            {
                Some((Tile3D::new(tile.x, tile.y, 1), cell.stair_dir))
            }
            (1, TileKind::StairsDown, StairSegment::Single)
                if self.cell_at(lx, ly, 0).kind == TileKind::StairsUp =>
            {
                Some((Tile3D::new(tile.x, tile.y, 0), cell.stair_dir))
            }
            (0, TileKind::StairsUp, StairSegment::Lower) => {
                let mut cx = tile.x - i32::from(cell.stair_dir.0);
                let mut cy = tile.y - i32::from(cell.stair_dir.1);
                if let Some((nlx, nly, _)) = self.world_to_local(Tile3D::new(cx, cy, 0)) {
                    let mid = self.cell_at(nlx, nly, 0);
                    if mid.building_id == cell.building_id
                        && mid.kind == TileKind::StairsUp
                        && mid.stair_segment == StairSegment::Landing
                    {
                        let out_dir = self.cell_at(nlx, nly, 1).stair_dir;
                        cx += i32::from(out_dir.0);
                        cy += i32::from(out_dir.1);
                    }
                }
                let (ulx, uly, _) = self.world_to_local(Tile3D::new(cx, cy, 1))?;
                let upper = self.cell_at(ulx, uly, 1);
                (upper.building_id == cell.building_id
                    && upper.kind == TileKind::StairsDown
                    && upper.stair_segment == StairSegment::Upper)
                    .then_some((Tile3D::new(cx, cy, 1), upper.stair_dir))
            }
            (1, TileKind::StairsDown, StairSegment::Upper) => {
                let mut cx = tile.x - i32::from(cell.stair_dir.0);
                let mut cy = tile.y - i32::from(cell.stair_dir.1);
                if let Some((nlx, nly, _)) = self.world_to_local(Tile3D::new(cx, cy, 0)) {
                    let mid = self.cell_at(nlx, nly, 0);
                    if mid.building_id == cell.building_id
                        && mid.kind == TileKind::StairsUp
                        && mid.stair_segment == StairSegment::Landing
                    {
                        cx += i32::from(mid.stair_dir.0);
                        cy += i32::from(mid.stair_dir.1);
                    }
                }
                let (llx, lly, _) = self.world_to_local(Tile3D::new(cx, cy, 0))?;
                let lower = self.cell_at(llx, lly, 0);
                (lower.building_id == cell.building_id
                    && lower.kind == TileKind::StairsUp
                    && lower.stair_segment == StairSegment::Lower)
                    .then_some((Tile3D::new(cx, cy, 0), lower.stair_dir))
            }
            _ => None,
        }
    }

    fn window_orientation(&self, tile: Tile3D) -> Option<WallOrientation> {
        let (x, y, floor) = self.world_to_local(tile)?;
        matches!(
            self.cell_at(x, y, floor).kind,
            TileKind::Window | TileKind::BrokenWindow
        )
        .then(|| self.wall_orientation(x, y, floor))
    }

    fn window_drop_target(&self, tile: Tile3D) -> Option<Tile3D> {
        if tile.floor != 1 {
            return None;
        }
        let (lx, ly, _) = self.world_to_local(tile)?;
        let cell = self.cell_at(lx, ly, 1);

        if cell.collapsed {
            let below = Tile3D::new(tile.x, tile.y, 0);
            return self.is_walkable(below, false).then_some(below);
        }

        if matches!(cell.kind, TileKind::BrokenWindow | TileKind::Rubble) {
            const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];
            for (dx, dy) in DIRS {
                let adj_f1 = Tile3D::new(tile.x + dx, tile.y + dy, 1);
                if !self.has_floor(adj_f1) && self.building_id(adj_f1) == 0 {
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
        if from.floor != 0 || window.floor != 0 {
            return None;
        }
        let (lx, ly, _) = self.world_to_local(window)?;
        if self.cell_at(lx, ly, 0).kind != TileKind::BrokenWindow {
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
        let (lx, ly, fl) = self.world_to_local(tile)?;
        let cell = *self.cell_at(lx, ly, fl);
        if cell.hp == 0 || cell.material == Material::None {
            return None;
        }
        let dmg = damage_against(cell.material, kind);
        if dmg == 0 {
            return None;
        }

        let old_kind = cell.kind;
        let material = cell.material;
        let remaining = cell.hp.saturating_sub(dmg);
        self.cell_mut(lx, ly, fl).hp = remaining;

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

        {
            let target = self.cell_mut(lx, ly, fl);
            target.set_kind(new_kind, Material::None);
            target.load_bearing = false;
        }

        if old_kind == TileKind::Streetlight {
            for light in &mut self.static_lights {
                if light.kind == LightKind::Streetlight
                    && light.lx == lx
                    && light.ly == ly
                    && light.floor == tile.floor
                {
                    light.active = false;
                }
            }
        }

        let mut collapsed_cells = 0u8;
        if fl == 0 && was_load_bearing {
            collapsed_cells = self.resolve_structural_collapse(lx, ly);
        }

        if matches!(
            old_kind,
            TileKind::ExteriorWall | TileKind::InteriorWall | TileKind::Pillar
        ) || collapsed_cells > 0
        {
            self.recompute_rooms();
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
        let (lx, ly, fl) = self.world_to_local(tile)?;
        let cell = self.cell_mut(lx, ly, fl);
        let (open, exterior) = match cell.kind {
            TileKind::Door { open, exterior } => (open, exterior),
            TileKind::GarageDoor { open, .. } => (open, true),
            _ => return None,
        };
        let now_open = !open;
        cell.kind = match cell.kind {
            TileKind::Door { .. } => TileKind::Door {
                open: now_open,
                exterior,
            },
            TileKind::GarageDoor { segment, .. } => TileKind::GarageDoor {
                open: now_open,
                segment,
            },
            _ => unreachable!(),
        };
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

pub(crate) fn is_room_barrier(kind: TileKind) -> bool {
    matches!(
        kind,
        TileKind::ExteriorWall
            | TileKind::InteriorWall
            | TileKind::Pillar
            | TileKind::Window
            | TileKind::BrokenWindow
            | TileKind::Door { .. }
            | TileKind::GarageDoor { .. }
    )
}

pub(super) fn light_cell_factor_kind(kind: TileKind) -> f32 {
    match kind {
        TileKind::ExteriorWall
        | TileKind::InteriorWall
        | TileKind::Pillar
        | TileKind::Door { open: false, .. }
        | TileKind::GarageDoor { open: false, .. }
        | TileKind::Prop(PropKind::Shed) => 0.0,
        TileKind::Window => WINDOW_LIGHT_TRANSMIT,
        TileKind::Prop(PropKind::BirchTree) => TREE_LIGHT_TRANSMIT,
        _ => 1.0,
    }
}

pub(super) fn is_los_opaque_kind(kind: TileKind) -> bool {
    matches!(
        kind,
        TileKind::ExteriorWall
            | TileKind::InteriorWall
            | TileKind::Pillar
            | TileKind::Door { open: false, .. }
            | TileKind::GarageDoor { open: false, .. }
            | TileKind::Prop(PropKind::Shed)
    )
}

pub(super) fn circle_walkable_world(
    world: &dyn CombatWorld,
    center: Vec2,
    floor: Floor,
    radius: f32,
    can_vault_window: bool,
) -> bool {
    let min_x = (center.x - radius - 0.5).floor() as i32;
    let max_x = (center.x + radius + 0.5).ceil() as i32;
    let min_y = (center.y - radius - 0.5).floor() as i32;
    let max_y = (center.y + radius + 0.5).ceil() as i32;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let tile = Tile3D::new(x, y, floor);
            if world.is_walkable(tile, can_vault_window) {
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

pub(super) fn move_body_world(
    world: &dyn CombatWorld,
    position: &mut Vec2,
    floor: Floor,
    delta: Vec2,
    radius: f32,
    can_vault_window: bool,
    doorway_assist: bool,
) {
    let steps = ((delta.length() / 0.08).ceil() as usize).max(1);
    let part = delta * (1.0 / steps as f32);

    for _ in 0..steps {
        let cand_x = Vec2::new(position.x + part.x, position.y);
        if circle_walkable_world(world, cand_x, floor, radius, can_vault_window) {
            position.x = cand_x.x;
        } else if doorway_assist && part.x.abs() > 1e-4 {
            let ahead_x = (position.x + part.x.signum() * (radius + 0.18)).round() as i32;
            if let Some(target_y) =
                find_doorway_align_world(world, ahead_x, position.y, floor, can_vault_window, true)
            {
                let nudge =
                    (target_y - position.y).clamp(-part.x.abs() * 0.85, part.x.abs() * 0.85);
                let nudged = Vec2::new(position.x, position.y + nudge);
                if circle_walkable_world(world, nudged, floor, radius, can_vault_window) {
                    position.y = nudged.y;
                    let retry = Vec2::new(position.x + part.x, position.y);
                    if circle_walkable_world(world, retry, floor, radius, can_vault_window) {
                        position.x = retry.x;
                    }
                }
            }
        }

        let cand_y = Vec2::new(position.x, position.y + part.y);
        if circle_walkable_world(world, cand_y, floor, radius, can_vault_window) {
            position.y = cand_y.y;
        } else if doorway_assist && part.y.abs() > 1e-4 {
            let ahead_y = (position.y + part.y.signum() * (radius + 0.18)).round() as i32;
            if let Some(target_x) =
                find_doorway_align_world(world, ahead_y, position.x, floor, can_vault_window, false)
            {
                let nudge =
                    (target_x - position.x).clamp(-part.y.abs() * 0.85, part.y.abs() * 0.85);
                let nudged = Vec2::new(position.x + nudge, position.y);
                if circle_walkable_world(world, nudged, floor, radius, can_vault_window) {
                    position.x = nudged.x;
                    let retry = Vec2::new(position.x, position.y + part.y);
                    if circle_walkable_world(world, retry, floor, radius, can_vault_window) {
                        position.y = retry.y;
                    }
                }
            }
        }
    }
}

fn find_doorway_align_world(
    world: &dyn CombatWorld,
    ahead_axis: i32,
    perp_coord: f32,
    floor: Floor,
    can_vault_window: bool,
    ahead_is_x: bool,
) -> Option<f32> {
    let base = perp_coord.round() as i32;
    let mut best: Option<(f32, f32)> = None;
    for offset in [-1, 0, 1] {
        let cand = base + offset;
        let dist = (cand as f32 - perp_coord).abs();
        if dist > 0.42 || dist < 0.01 {
            continue;
        }
        let tile = if ahead_is_x {
            Tile3D::new(ahead_axis, cand, floor)
        } else {
            Tile3D::new(cand, ahead_axis, floor)
        };
        if world.is_walkable(tile, can_vault_window)
            && best.is_none_or(|(_, best_dist)| dist < best_dist)
        {
            best = Some((cand as f32, dist));
        }
    }
    best.map(|(coord, _)| coord)
}

/// 2D Amanatides & Woo grid DDA in tile-center coordinates (tile `(x, y)` spans `[x-0.5, x+0.5]`).
/// Calls `visit(cx, cy, corner_a, corner_b)` on every stepped cell after start; stops and returns
/// `false` if `visit` returns `false`.
pub(super) fn trace_grid_dda<F>(from: Vec2, to: Vec2, max_steps: usize, mut visit: F) -> bool
where
    F: FnMut(i32, i32, Option<(i32, i32)>, Option<(i32, i32)>) -> bool,
{
    let fx = from.x + 0.5;
    let fy = from.y + 0.5;
    let tx = to.x + 0.5;
    let ty = to.y + 0.5;

    let mut cx = fx.floor() as i32;
    let mut cy = fy.floor() as i32;
    let end_x = tx.floor() as i32;
    let end_y = ty.floor() as i32;

    if cx == end_x && cy == end_y {
        return true;
    }

    let dx = tx - fx;
    let dy = ty - fy;
    let step_x = if dx > 0.0 {
        1
    } else if dx < 0.0 {
        -1
    } else {
        0
    };
    let step_y = if dy > 0.0 {
        1
    } else if dy < 0.0 {
        -1
    } else {
        0
    };

    let t_delta_x = if step_x != 0 {
        (1.0 / dx).abs()
    } else {
        f32::INFINITY
    };
    let t_delta_y = if step_y != 0 {
        (1.0 / dy).abs()
    } else {
        f32::INFINITY
    };

    let mut t_max_x = if step_x > 0 {
        ((cx as f32 + 1.0) - fx) / dx
    } else if step_x < 0 {
        (cx as f32 - fx) / dx
    } else {
        f32::INFINITY
    };
    let mut t_max_y = if step_y > 0 {
        ((cy as f32 + 1.0) - fy) / dy
    } else if step_y < 0 {
        (cy as f32 - fy) / dy
    } else {
        f32::INFINITY
    };

    for _ in 0..max_steps {
        if cx == end_x && cy == end_y {
            return true;
        }
        let diff = t_max_x - t_max_y;
        let (corner_a, corner_b) = if diff.abs() < 1e-4 {
            let a = (cx + step_x, cy);
            let b = (cx, cy + step_y);
            cx += step_x;
            cy += step_y;
            t_max_x += t_delta_x;
            t_max_y += t_delta_y;
            (Some(a), Some(b))
        } else if diff < 0.0 {
            cx += step_x;
            t_max_x += t_delta_x;
            (None, None)
        } else {
            cy += step_y;
            t_max_y += t_delta_y;
            (None, None)
        };

        if !visit(cx, cy, corner_a, corner_b) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::collections::{HashSet, VecDeque};

    use super::*;
    use crate::Ground;

    fn block_for_seed(seed: u64) -> (World, ResidentialBlock) {
        let world = World::birch_street(seed);
        let block = ResidentialBlock::new(&world, seed);
        (world, block)
    }

    #[test]
    fn authored_content_rejects_invalid_geometry_and_links() {
        let source = include_str!("../../../../content/story/scenarios/birch/block.json");
        let roster = include_str!("../../../../content/story/scenarios/birch/roster.json");
        let objective = include_str!("../../../../content/story/scenarios/birch/objective.json");
        assert!(BirchContent::parse(source, EXTERIOR_MAP, roster, objective).is_ok());
        assert!(
            BirchContent::parse(source, &EXTERIOR_MAP.replace('R', "?"), roster, objective)
                .is_err()
        );
        assert!(
            BirchContent::parse(
                &source.replace("\"schema_version\": 1", "\"schema_version\": 2"),
                EXTERIOR_MAP,
                roster,
                objective
            )
            .is_err()
        );
        assert!(
            BirchContent::parse(
                &source.replace("W......U#", "W.......#"),
                EXTERIOR_MAP,
                roster,
                objective
            )
            .is_err()
        );
        assert!(BirchContent::parse(source, EXTERIOR_MAP, roster, "{} ").is_err());
    }

    #[test]
    fn birch_street_roads_align_with_backdrop_and_origin_matches_chunk() {
        for seed in [42, 7, 99] {
            let (world, block) = block_for_seed(seed);
            let wake = world.wake_position();
            let cx = wake.x.div_euclid(CHUNK_SIZE) * CHUNK_SIZE;
            let cy = wake.y.div_euclid(CHUNK_SIZE) * CHUNK_SIZE;
            assert_eq!(block.origin(), Position::new(cx - 9, cy - 19));

            for ly in 0..BLOCK_HEIGHT {
                for lx in 0..BLOCK_WIDTH {
                    let wp =
                        Position::new(block.origin().x + lx as i32, block.origin().y + ly as i32);
                    let info = block.tile_render_info(wp, 0).expect("in-bounds F0");
                    let world_tile = world.tile_at(wp).expect("in county bounds");
                    let expected_road = lx == 1 || lx == 17 || lx == 33 || ly == 11 || ly == 27;
                    assert_eq!(
                        info.surface == Surface::Road,
                        expected_road,
                        "local ({lx},{ly}) road mismatch"
                    );
                    assert_eq!(
                        world_tile.ground == Ground::Road,
                        expected_road,
                        "world ({},{}) road alignment mismatch (x%16={}, y%16={})",
                        wp.x,
                        wp.y,
                        wp.x.rem_euclid(CHUNK_SIZE),
                        wp.y.rem_euclid(CHUNK_SIZE),
                    );
                }
            }

            let starter = block.starter_house();
            assert_eq!(starter.x, block.origin().x + 5);
            assert_eq!(starter.y, block.origin().y + 16);
            assert_eq!(starter.width, 9);
            assert_eq!(starter.height, 8);
            assert_eq!(
                starter.door,
                Position::new(block.origin().x + 9, block.origin().y + 23)
            );
            assert_eq!(
                block.player_spawn(),
                Tile3D::new(block.origin().x + 9, block.origin().y + 25, 0)
            );
            for &(lx, ly) in &STREETLIGHT_POSITIONS {
                let tile = block.local_to_world(lx, ly, 0);
                assert_eq!(
                    block.tile_kind(tile),
                    TileKind::Streetlight,
                    "expected Streetlight at local ({lx},{ly})"
                );
            }
            assert_eq!(
                block
                    .light_sources()
                    .iter()
                    .filter(|l| l.kind == LightKind::Streetlight)
                    .count(),
                7
            );
            assert_eq!(
                block
                    .light_sources()
                    .iter()
                    .filter(|l| l.kind == LightKind::Porch)
                    .count(),
                5
            );
            let (min, max, floors) = block.bounds();
            assert_eq!(min, block.origin());
            assert_eq!(
                max,
                Position::new(
                    block.origin().x + BLOCK_WIDTH as i32 - 1,
                    block.origin().y + BLOCK_HEIGHT as i32 - 1
                )
            );
            assert_eq!(floors, NUM_FLOORS as u8);
            assert_eq!(block.buildings().len(), 5);
            assert_eq!(block.buildings()[0].style, BuildingStyle::BirchSage);
            assert_eq!(block.buildings()[1].style, BuildingStyle::ColonialBrick);
            assert_eq!(block.buildings()[2].style, BuildingStyle::BlueClapboard);

            // House 3 has BrickMasonry corner pillars and WoodSiding exterior walls.
            let h3_corner = block.local_to_world(6, 2, 0);
            let h3_wall = block.local_to_world(7, 2, 0);
            assert_eq!(
                block.tile_render_info(h3_corner.pos(), 0).unwrap().material,
                Material::BrickMasonry
            );
            assert_eq!(
                block.tile_render_info(h3_wall.pos(), 0).unwrap().material,
                Material::WoodSiding
            );
            assert!(!block.is_indoor(block.player_spawn()));
            assert!(block.is_indoor(block.local_to_world(7, 20, 0)));
        }
    }

    #[test]
    fn stairs_windows_and_doors_are_structurally_valid() {
        for seed in [42, 7, 99] {
            let (_, mut block) = block_for_seed(seed);
            let mut stairs_up_count = 0usize;
            let mut stairs_down_count = 0usize;
            let mut f0_windows = 0usize;
            let mut f1_windows = 0usize;

            for fl in 0..NUM_FLOORS as u8 {
                for ly in 0..BLOCK_HEIGHT {
                    for lx in 0..BLOCK_WIDTH {
                        let tile = block.local_to_world(lx, ly, fl);
                        let kind = block.tile_kind(tile);
                        match kind {
                            TileKind::StairsUp => {
                                assert_eq!(fl, 0);
                                stairs_up_count += 1;
                                let info = block.tile_render_info(tile.pos(), fl).unwrap();
                                if matches!(
                                    info.stair_segment,
                                    StairSegment::Single | StairSegment::Lower
                                ) {
                                    let (paired, dir) = block
                                        .stair_link(tile)
                                        .expect("StairsUp Lower/Single must link to StairsDown");
                                    assert_eq!(paired.floor, 1);
                                    let landing_f0 = Tile3D::new(
                                        tile.x + info.stair_dir.0 as i32,
                                        tile.y + info.stair_dir.1 as i32,
                                        0,
                                    );
                                    let landing_f1 = Tile3D::new(
                                        paired.x + dir.0 as i32,
                                        paired.y + dir.1 as i32,
                                        1,
                                    );
                                    assert!(
                                        block.is_walkable(landing_f0, false),
                                        "F0 stair landing blocked"
                                    );
                                    assert!(
                                        block.is_walkable(landing_f1, false),
                                        "F1 stair landing blocked"
                                    );
                                }
                            }
                            TileKind::StairsDown => {
                                assert_eq!(fl, 1);
                                stairs_down_count += 1;
                                let info = block.tile_render_info(tile.pos(), fl).unwrap();
                                if matches!(
                                    info.stair_segment,
                                    StairSegment::Single | StairSegment::Upper
                                ) {
                                    let (paired, _) = block
                                        .stair_link(tile)
                                        .expect("StairsDown Upper/Single must link to StairsUp");
                                    assert_eq!(paired.floor, 0);
                                }
                            }
                            TileKind::Door { .. } => {
                                let info = block.tile_render_info(tile.pos(), fl).unwrap();
                                let (a, b) = match info.orientation {
                                    WallOrientation::AlongX => (
                                        Tile3D::new(tile.x, tile.y - 1, fl),
                                        Tile3D::new(tile.x, tile.y + 1, fl),
                                    ),
                                    WallOrientation::AlongY => (
                                        Tile3D::new(tile.x - 1, tile.y, fl),
                                        Tile3D::new(tile.x + 1, tile.y, fl),
                                    ),
                                    WallOrientation::Corner => {
                                        panic!("door at local ({lx},{ly}) F{fl} cannot be a corner")
                                    }
                                };
                                assert!(
                                    block.is_walkable(a, false),
                                    "door at local ({lx},{ly}) F{fl} blocked on side A ({},{})",
                                    a.x - block.origin().x,
                                    a.y - block.origin().y
                                );
                                assert!(
                                    block.is_walkable(b, false),
                                    "door at local ({lx},{ly}) F{fl} blocked on side B ({},{})",
                                    b.x - block.origin().x,
                                    b.y - block.origin().y
                                );
                            }
                            TileKind::GarageDoor { .. } => {
                                let open = matches!(
                                    block.tile_kind(tile),
                                    TileKind::GarageDoor { open: true, .. }
                                );
                                block.toggle_door(tile);
                                assert_eq!(
                                    matches!(
                                        block.tile_kind(tile),
                                        TileKind::GarageDoor { open: true, .. }
                                    ),
                                    !open
                                );
                            }
                            TileKind::Window => {
                                let info = block.tile_render_info(tile.pos(), fl).unwrap();
                                let (a, b) = match info.orientation {
                                    WallOrientation::AlongX => (
                                        Tile3D::new(tile.x, tile.y - 1, fl),
                                        Tile3D::new(tile.x, tile.y + 1, fl),
                                    ),
                                    WallOrientation::AlongY => (
                                        Tile3D::new(tile.x - 1, tile.y, fl),
                                        Tile3D::new(tile.x + 1, tile.y, fl),
                                    ),
                                    WallOrientation::Corner => {
                                        panic!(
                                            "window at local ({lx},{ly}) F{fl} cannot be a corner"
                                        )
                                    }
                                };
                                if fl == 0 {
                                    f0_windows += 1;
                                    assert!(
                                        block.is_walkable(a, false),
                                        "F0 window ({lx},{ly}) blocked on side A"
                                    );
                                    assert!(
                                        block.is_walkable(b, false),
                                        "F0 window ({lx},{ly}) blocked on side B"
                                    );
                                } else {
                                    f1_windows += 1;
                                    let (inside, outside_f0) = if block.has_floor(a) {
                                        (a, Tile3D::new(b.x, b.y, 0))
                                    } else {
                                        (b, Tile3D::new(a.x, a.y, 0))
                                    };
                                    assert!(
                                        block.is_walkable(inside, false),
                                        "F1 window ({lx},{ly}) interior blocked"
                                    );
                                    assert!(
                                        block.is_walkable(outside_f0, false),
                                        "F1 window ({lx},{ly}) F0 drop tile blocked"
                                    );
                                    // Shattering F1 window must yield the exact F0 drop tile.
                                    let res = block
                                        .damage_tile(tile, DamageKind::Axe)
                                        .expect("shatter F1 window");
                                    assert!(res.destroyed);
                                    assert_eq!(block.window_drop_target(tile), Some(outside_f0));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            assert_eq!(stairs_up_count, 8);
            assert_eq!(stairs_down_count, 8);
            assert!(f0_windows >= 15);
            assert!(f1_windows >= 15);
        }
    }

    #[test]
    fn all_caches_and_monster_spawns_are_reachable_across_seeds() {
        for (seed, edited) in [(42, false), (7, false), (99, false), (42, true)] {
            let world = World::birch_street(seed);
            let block = if edited {
                let content = BirchContent::parse(
                    include_str!("../../../../content/story/scenarios/birch/edited-block.json"),
                    EXTERIOR_MAP,
                    include_str!("../../../../content/story/scenarios/birch/roster.json"),
                    include_str!("../../../../content/story/scenarios/birch/objective.json"),
                )
                .unwrap();
                ResidentialBlock::from_content(&world, seed, &content)
            } else {
                ResidentialBlock::new(&world, seed)
            };
            let spawn = block.player_spawn();
            assert!(block.is_walkable(spawn, false));
            assert_eq!(block.caches().len(), 9);
            assert_eq!(block.monster_spawns().len(), 12);

            let mut visited: HashSet<Tile3D> = HashSet::from([spawn]);
            let mut queue: VecDeque<Tile3D> = VecDeque::from([spawn]);
            const DIRS: [(i32, i32); 4] = [(0, -1), (1, 0), (0, 1), (-1, 0)];

            while let Some(cur) = queue.pop_front() {
                for (dx, dy) in DIRS {
                    let next = Tile3D::new(cur.x + dx, cur.y + dy, cur.floor);
                    if visited.contains(&next) {
                        continue;
                    }
                    let passable = block.is_walkable(next, false)
                        || matches!(block.obstruction(next), TileObstruction::DoorClosed);
                    if passable && block.has_floor(next) && !block.has_supply_crate(next) {
                        visited.insert(next);
                        queue.push_back(next);
                    }
                }
                if let Some((paired, _)) = block.stair_link(cur) {
                    if visited.insert(paired) {
                        queue.push_back(paired);
                    }
                }
            }

            let mut cache_positions = HashSet::new();
            for cache in block.caches() {
                assert!(
                    cache_positions.insert(cache.pos),
                    "duplicate cache pos {:?}",
                    cache.pos
                );
                assert_ne!(cache.pos, spawn);
                assert!(
                    block.is_walkable(cache.pos, false),
                    "seed {seed}: cache {} at {:?} is not walkable",
                    cache.id,
                    cache.pos
                );
                assert!(
                    DIRS.iter().any(|&(dx, dy)| visited.contains(&Tile3D::new(
                        cache.pos.x + dx,
                        cache.pos.y + dy,
                        cache.pos.floor
                    ))),
                    "seed {seed}: cache {} at {:?} has no reachable approach",
                    cache.id,
                    cache.pos
                );
            }

            let mut spawn_positions = HashSet::new();
            for (idx, m) in block.monster_spawns().iter().enumerate() {
                assert!(
                    spawn_positions.insert(m.pos),
                    "duplicate monster spawn pos {:?}",
                    m.pos
                );
                assert_ne!(m.pos, spawn);
                assert!(!cache_positions.contains(&m.pos));
                assert!(
                    block.is_walkable(m.pos, false),
                    "seed {seed}: monster spawn {idx} at {:?} is not walkable",
                    m.pos
                );
                assert!(
                    visited.contains(&m.pos),
                    "seed {seed}: monster spawn {idx} at {:?} is unreachable from spawn",
                    m.pos
                );
            }
        }
    }

    #[test]
    fn material_durability_matches_table_and_streetlight_darkens_corner() {
        let (_, mut block) = block_for_seed(42);

        // 1 axe hit shatters a window -> BrokenWindow (sound 8.5)
        let window = block.local_to_world(7, 23, 0);
        assert_eq!(block.tile_kind(window), TileKind::Window);
        let res = block.damage_tile(window, DamageKind::Axe).unwrap();
        assert!(res.damaged && res.destroyed);
        assert_eq!(res.material, Material::Glass);
        assert_eq!(res.new_kind, TileKind::BrokenWindow);
        assert!((res.sound_radius - 8.5).abs() < 0.01);

        // 3 axe hits break a door -> Rubble (sound 7.5)
        let door = block.local_to_world(11, 16, 0);
        assert!(matches!(block.tile_kind(door), TileKind::Door { .. }));
        assert!(!block.damage_tile(door, DamageKind::Axe).unwrap().destroyed);
        assert!(!block.damage_tile(door, DamageKind::Axe).unwrap().destroyed);
        let door_break = block.damage_tile(door, DamageKind::Axe).unwrap();
        assert!(door_break.destroyed);
        assert_eq!(door_break.new_kind, TileKind::Rubble);
        assert!((door_break.sound_radius - 7.5).abs() < 0.01);

        // 2 axe hits break a streetlight -> BrokenStreetlight and darken corner
        let lamp = block.local_to_world(16, 26, 0);
        let corner = block.local_to_world(16, 25, 0);
        let light_before = block.effective_light_u8(corner);
        assert!(!block.damage_tile(lamp, DamageKind::Axe).unwrap().destroyed);
        let lamp_break = block.damage_tile(lamp, DamageKind::Axe).unwrap();
        assert!(lamp_break.destroyed);
        assert!(lamp_break.light_changed);
        assert_eq!(lamp_break.new_kind, TileKind::BrokenStreetlight);
        assert!((lamp_break.sound_radius - 9.5).abs() < 0.01);
        let light_after = block.effective_light_u8(corner);
        assert!(
            light_after < light_before,
            "expected corner light to drop ({light_before} -> {light_after})"
        );
        assert!((block.light_level(corner) - light_after as f32 / 255.0).abs() < 1e-5);
        assert!(
            block
                .light_sources()
                .iter()
                .any(|l| l.kind == LightKind::Streetlight && !l.active)
        );

        // Streetlight (6,10) bleeds 0.55x light into House 3 F1 south window (8,9,1).
        let h3_lamp = block.local_to_world(6, 10, 0);
        let h3_f1_win = block.local_to_world(8, 9, 1);
        let f1_win_before = block.effective_light_u8(h3_f1_win);
        block.damage_tile(h3_lamp, DamageKind::Bullet);
        let h3_lamp_break = block.damage_tile(h3_lamp, DamageKind::Bullet).unwrap();
        assert!(h3_lamp_break.destroyed && h3_lamp_break.light_changed);
        let f1_win_after = block.effective_light_u8(h3_f1_win);
        assert!(
            f1_win_after < f1_win_before,
            "expected F1 window bleed light to drop ({f1_win_before} -> {f1_win_after})"
        );

        // Check full durability table values for props & interior walls.
        assert_eq!(
            tile_spec(TileKind::Prop(PropKind::Mailbox), Material::None).1,
            25
        );
        assert_eq!(
            tile_spec(TileKind::Prop(PropKind::Fence), Material::None).1,
            40
        );
        assert_eq!(
            tile_spec(TileKind::Prop(PropKind::Crate), Material::None).1,
            50
        );
        assert_eq!(
            tile_spec(TileKind::Prop(PropKind::Sofa), Material::None).1,
            75
        );
        assert_eq!(
            tile_spec(TileKind::Prop(PropKind::Shed), Material::None).1,
            80
        );
        assert_eq!(
            tile_spec(TileKind::Prop(PropKind::BirchTree), Material::None).1,
            120
        );
        assert_eq!(
            tile_spec(TileKind::InteriorWall, Material::None),
            (Material::Drywall, 1000)
        );
        assert_eq!(damage_against(Material::Drywall, DamageKind::Axe), 2);
        assert_eq!(
            damage_against(Material::Drywall, DamageKind::RocketBlast),
            1200
        );
        assert_eq!(
            damage_against(Material::Glass, DamageKind::ShotgunPellet),
            15
        );
        assert_eq!(
            damage_against(Material::WoodDoor, DamageKind::ShotgunPellet),
            12
        );
        assert_eq!(
            damage_against(Material::WoodSiding, DamageKind::RocketSplash),
            380
        );
        assert_eq!(
            damage_against(Material::Glass, DamageKind::CausticBurst),
            25
        );
        assert_eq!(
            damage_against(Material::Glass, DamageKind::MonsterMelee),
            15
        );

        // 999 axe hits on an exterior wall leave 1 HP; 1000th breaches to Rubble!
        let ext_wall = block.local_to_world(6, 23, 0);
        assert_eq!(block.tile_kind(ext_wall), TileKind::ExteriorWall);
        for _ in 0..999 {
            let hit = block.damage_tile(ext_wall, DamageKind::Axe).unwrap();
            assert!(!hit.destroyed);
        }
        assert_eq!(block.tile_render_info(ext_wall.pos(), 0).unwrap().hp, 1);
        let breach = block.damage_tile(ext_wall, DamageKind::Axe).unwrap();
        assert!(breach.destroyed);
        assert_eq!(breach.new_kind, TileKind::Rubble);
        assert!((breach.sound_radius - 14.0).abs() < 0.01);
    }

    #[test]
    fn rocket_breach_and_structural_overhang_collapse() {
        let (_, mut block) = block_for_seed(42);

        // 1 rocket blast breaches House 1 NW corner pillar (5,16) and wall (6,16) -> F1 collapse!
        let wall_a = block.local_to_world(6, 16, 0);
        let pillar = block.local_to_world(5, 16, 0);

        let r1 = block.damage_tile(wall_a, DamageKind::RocketBlast).unwrap();
        assert!(r1.destroyed);
        assert_eq!(r1.new_kind, TileKind::Rubble);

        let r2 = block.damage_tile(pillar, DamageKind::RocketBlast).unwrap();
        assert!(r2.destroyed);
        assert!(
            r2.collapsed_cells > 0,
            "destroying contiguous F0 supports must collapse F1 overhang"
        );

        let collapsed = block.take_collapsed_tiles();
        assert!(!collapsed.is_empty());
        assert!(block.take_collapsed_tiles().is_empty());

        for tile_f0 in &collapsed {
            assert_eq!(tile_f0.floor, 0);
            let tile_f1 = Tile3D::new(tile_f0.x, tile_f0.y, 1);
            let f1_info = block.tile_render_info(tile_f1.pos(), 1).unwrap();
            assert_eq!(f1_info.surface, Surface::Air);
            assert_eq!(f1_info.kind, TileKind::Empty);
            assert!(!block.has_floor(tile_f1));
        }

        // Verify StairsDown can never collapse even if all adjacent F0 supports are demolished.
        let stairs_f1 = block.local_to_world(12, 21, 1);
        for (lx, ly) in [(13, 20), (13, 21), (13, 22), (13, 23), (12, 23)] {
            let t = block.local_to_world(lx, ly, 0);
            let _ = block.damage_tile(t, DamageKind::RocketBlast);
        }
        assert_eq!(block.tile_kind(stairs_f1), TileKind::StairsDown);
        assert!(block.has_floor(stairs_f1));
    }

    #[test]
    fn door_toggle_and_room_reveal_visibility() {
        let (_, mut block) = block_for_seed(42);
        let kitchen_door = block.local_to_world(9, 18, 0);
        let kitchen_tile = block.local_to_world(7, 17, 0);
        let viewer_hall = block.local_to_world(10, 18, 0).center();

        // From the Hallway with the Kitchen door closed, Kitchen stays Hidden.
        block.update_visibility(viewer_hall, 0);
        assert_eq!(
            block
                .tile_render_info(kitchen_tile.pos(), 0)
                .unwrap()
                .visibility,
            TileVisibility::Hidden
        );

        // Toggle door open -> bumps terrain_version and reveals the full Kitchen room!
        let v_before = block.terrain_version();
        assert_eq!(block.toggle_door(kitchen_door), Some(true));
        assert!(block.terrain_version() > v_before);
        block.update_visibility(viewer_hall, 0);
        assert_eq!(
            block
                .tile_render_info(kitchen_tile.pos(), 0)
                .unwrap()
                .visibility,
            TileVisibility::Visible
        );

        // Toggle door closed -> Kitchen downgrades to Explored, no longer Visible!
        assert_eq!(block.toggle_door(kitchen_door), Some(false));
        block.update_visibility(viewer_hall, 0);
        assert_eq!(
            block
                .tile_render_info(kitchen_tile.pos(), 0)
                .unwrap()
                .visibility,
            TileVisibility::Explored
        );

        // Peeking through Kitchen west window from outside reveals the room!
        let outside_window = block.local_to_world(4, 18, 0).center();
        block.update_visibility(outside_window, 0);
        assert_eq!(
            block
                .tile_render_info(kitchen_tile.pos(), 0)
                .unwrap()
                .visibility,
            TileVisibility::Visible
        );

        // Standing on F1 near an F1 window sights F0 exterior tiles below!
        let f1_viewer = block.local_to_world(7, 22, 1).center();
        let f0_front_yard = block.local_to_world(7, 25, 0);
        block.update_visibility(f1_viewer, 1);
        assert_eq!(
            block
                .tile_render_info(f0_front_yard.pos(), 0)
                .unwrap()
                .visibility,
            TileVisibility::Visible
        );
    }

    #[test]
    fn window_vault_flashes_caches_and_doorway_assist() {
        let (_, mut block) = block_for_seed(42);

        // Window vaulting works once shattered.
        let win = block.local_to_world(7, 23, 0);
        let outside = block.local_to_world(7, 24, 0);
        let inside = block.local_to_world(7, 22, 0);
        assert_eq!(block.window_vault_target(outside, win), None);
        block.damage_tile(win, DamageKind::Axe);
        assert_eq!(block.window_vault_target(outside, win), Some(inside));
        assert_eq!(block.window_vault_target(inside, win), Some(outside));

        // Dynamic flashes brighten nearby tiles and expire after TTL ticks.
        let sample = block.local_to_world(10, 21, 0);
        let base_light = block.effective_light_u8(sample);
        block.register_dynamic_flash(sample.center().extend(0.0), 0, 4.0, 120, 2);
        assert!(block.effective_light_u8(sample) > base_light);
        block.tick_flashes();
        assert!(block.effective_light_u8(sample) > base_light);
        block.tick_flashes();
        assert_eq!(block.effective_light_u8(sample), base_light);

        // Cache can be taken only once and reports nearby correctly.
        let c0 = block.caches()[0].pos;
        let views = block.cache_views(c0.center(), 0, 1.0);
        assert!(views[0].nearby);
        assert_eq!(block.take_cache(0).unwrap().weapon, Some(Weapon::Axe));
        assert_eq!(block.take_cache(0), None);
        assert!(!block.cache_views(c0.center(), 0, 1.0)[0].nearby);

        // Doorway assist gently nudges an off-center player into House 1's open front door (9,23).
        let door_pos = block.local_to_world(9, 23, 0).center();
        let mut pos = Vec2::new(door_pos.x + 0.30, door_pos.y + 0.85);
        for _ in 0..20 {
            block.move_body(&mut pos, 0, Vec2::new(0.0, -0.06), 0.23, false, true);
        }
        assert!(
            pos.y < door_pos.y,
            "expected doorway assist to guide player through open front door, got y={} (door y={})",
            pos.y,
            door_pos.y
        );
    }

    #[test]
    fn birch_tree_does_not_block_2d_los() {
        assert!(!is_los_opaque_kind(TileKind::Prop(PropKind::BirchTree)));
        assert!(is_los_opaque_kind(TileKind::ExteriorWall));
        assert!(is_los_opaque_kind(TileKind::Door {
            open: false,
            exterior: true,
        }));
        assert!(!is_los_opaque_kind(TileKind::Door {
            open: true,
            exterior: true,
        }));
    }
}
