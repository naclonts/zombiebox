//! Smooth, fixed-step multi-level residential action runtime (`60 Hz`).
//! The legacy 20 Hz tile-command `Game` in `lib.rs` remains unchanged.

use std::collections::{HashMap, HashSet};

mod actors;
pub mod ai;
pub mod audio;
pub mod block;
pub mod county;
mod county_forts;
mod elements;
pub mod fort;
pub mod groups;
mod mech;
mod objectives;
mod precipitation;
pub mod prop_catalog;
pub mod props;
pub mod readables;
mod robot;
pub mod siege;
mod thermal;
pub mod types;
pub mod vehicles;
pub mod weapons;
mod weather;

pub use actors::ActorId;
pub use ai::{MonsterSpec, monster_spec};
pub use block::VISIBILITY_RANGE;
pub use elements::{
    ELEMENT_MAX_ACTIVE_CELLS, ELEMENT_MAX_VALUE, ElementSample, FLAME_HEAT_PULSE, MIN_GLOW_HEAT,
    MIN_REACTIVE_HEAT, ROCKET_HEAT_PULSE, ThermalProfile, heat_cooling_step,
};
pub use fort::{
    CardinalSide, FORT_CACHE_ID_BASE, FORT_SIZE, FortBlueprint, FortCacheSpec, FortGate,
    FortLayout, FortPostRole, FortPostSpec, KEEP_OFFSET, KEEP_SIZE,
};
pub use precipitation::RainTrial;
pub use prop_catalog::{PropCover, PropDef, PropId};
pub use props::{CellAttachment, PropAnchor, PropFacing, PropSpan, PropState, PropView};
pub use mech::{MechView, MechWeapon};
pub use readables::{ReadableId, readable_text};
pub use robot::{RobotBehavior, RobotCommand, RobotMode, RobotView};
pub use siege::{
    FORT_DEFENSE_WAVES, MAX_CONCURRENT_SIEGE_MONSTERS, SiegeController, SiegePhase, WaveSpec,
};
pub use types::*;
pub use vehicles::{
    ControlMode, MotorcycleCrashKind, MotorcycleInput, MotorcyclePhase, MotorcycleView, MountedHud,
    RideInput, VehicleId, VehicleView,
};
pub use weapons::{
    Inventory, Projectile, ReloadMode, WEAPON_MUZZLE_HEIGHT, WeaponSpec, weapon_spec,
};
pub use weather::{
    AtmosphericBlend, CountyDate, EnvironmentLighting, EnvironmentView, WeatherKind, Wind,
    sample_county_environment,
};

use crate::spatial::{
    Aabb3, BodyShape, Collider, FLOOR_H, MotionState, MoveParams, QueryFilter, Ray3, SupportId,
    SurfaceQuad, TerrainSample, resolve_actor_support, resolve_tile_support,
    select_grounded_support, semantic_floor_for_body, support_normal_at,
};
use crate::world::scavengers::{SiteKey, SitePlan};
use crate::{CHUNK_SIZE, District, House, Position, World};
use ai::{AiSystem, Monster, damage_monster, propagate_noise};
pub(crate) use block::BirchContent;
use block::{ResidentialBlock, SupplyCache};
use crate::spatial::kinematics::{BodyObstacle, move_kinematic_avoiding_bodies};
use county::{CountyStage, DefenderSpec, DefenseConfig};
use groups::RegionKey;
use objectives::Objective;
#[cfg(test)]
use objectives::ObjectiveDef;
use robot::{ROBOT_MAX_HEALTH, ROBOT_SHAPE, Robot};
use vehicles::{MotorcycleTuning, VehicleContactBody, Vehicles, step_motorcycle};
use weapons::{
    compute_player_aim_3d, direct_player_aim_3d, is_rocket_danger_close_3d, player_weapon_range,
};

pub const PLAYER_MAX_SPEED: f32 = 5.2;
pub const PLAYER_QUIET_STICK_THRESHOLD: f32 = 0.52;
pub const PLAYER_DEADZONE: f32 = 0.08;
pub const AIM_DEADZONE: f32 = 0.15;
pub const PLAYER_RADIUS: f32 = 0.23;
pub const PLAYER_HEIGHT: f32 = 1.05;
/// Eye height above the player's feet for first-person/fog-of-war sight checks.
pub const PLAYER_EYE_HEIGHT: f32 = 0.92;
pub const PLAYER_SHAPE: BodyShape = BodyShape::new(PLAYER_RADIUS, PLAYER_HEIGHT);
pub const PLAYER_HURT_IFRAMES: u8 = 24;
pub(crate) const SCAVENGER_HEAL_HP_THRESHOLD: u8 = 3;
const FOOTSTEP_INTERVAL_TICKS: u8 = 18;
const KNOCKBACK_DECAY: f32 = 0.82;
/// Quake's `sv_friction`: exponential grounded velocity decay rate, per second.
const PLAYER_GROUND_FRICTION: f32 = 4.0;
/// Quake's `sv_stopspeed`: at or below this speed friction becomes a constant
/// deceleration so the survivor settles instead of coasting forever.
const PLAYER_STOP_SPEED: f32 = 2.0;
/// Quake's `sv_accelerate`, scaled to `PLAYER_GROUND_SPEED` (6.5 units/s).
const PLAYER_GROUND_ACCEL: f32 = 10.0;
const PLAYER_GROUND_SPEED: f32 = 6.5;
/// Airborne wishes are capped like Quake's 30 units/s air wish speed, giving
/// limited air control instead of full ground acceleration.
const PLAYER_AIR_SPEED_CAP: f32 = 0.9;
const PLAYER_JUMP_VELOCITY: f32 = 5.2;
const PLAYER_GRAVITY: f32 = 16.0;
const WINDOW_VAULT_SPEED_MULT: f32 = 0.60;
const DROP_RECOVERY_TICKS: u8 = 10;
const DROP_RECOVERY_SPEED_MULT: f32 = 0.42;
const STAIR_COOLDOWN_TICKS: u8 = 20;
const INTERACT_CACHE_RADIUS: f32 = 0.95;
const INTERACT_FEATURE_RADIUS: f32 = 1.12;
const DUSK_LEVEL: f32 = 0.72;

#[derive(Clone, Copy, Debug)]
enum InteractAction {
    Search(CacheId, Tile3D),
    SearchProp(u64, Tile3D),
    Read(ReadableId, u64, Tile3D),
    ToggleDoor(Tile3D, bool), // bool = true if currently closed (so prompt is OpenDoor)
    DropWindow(Tile3D, Tile3D),
    ClimbWindow(Tile3D, Tile3D),
    Mount(VehicleId, Tile3D),
    Dismount(VehicleId, Tile3D),
    RightBike(VehicleId, Tile3D),
    ToggleSprinkler(Tile3D, bool),
    Talk(county_forts::CountyFortKey, groups::GroupMemberId, Tile3D),
}

impl InteractAction {
    const fn prompt(self) -> InteractPrompt {
        match self {
            Self::Search(..) | Self::SearchProp(..) => InteractPrompt::Search,
            Self::Read(..) => InteractPrompt::Read,
            Self::ToggleDoor(_, true) => InteractPrompt::OpenDoor,
            Self::ToggleDoor(_, false) => InteractPrompt::CloseDoor,
            Self::DropWindow(..) => InteractPrompt::DropWindow,
            Self::ClimbWindow(..) => InteractPrompt::ClimbWindow,
            Self::Mount(..) => InteractPrompt::Mount,
            Self::Dismount(..) => InteractPrompt::Dismount,
            Self::RightBike(..) => InteractPrompt::RightBike,
            Self::ToggleSprinkler(_, true) => InteractPrompt::SprinklerOff,
            Self::ToggleSprinkler(_, false) => InteractPrompt::SprinklerOn,
            Self::Talk(..) => InteractPrompt::Talk,
        }
    }

    const fn tile(self) -> Tile3D {
        match self {
            Self::Search(_, t)
            | Self::SearchProp(_, t)
            | Self::Read(_, _, t)
            | Self::ToggleDoor(t, _)
            | Self::DropWindow(t, _)
            | Self::ClimbWindow(t, _)
            | Self::Mount(_, t)
            | Self::Dismount(_, t)
            | Self::RightBike(_, t) => t,
            Self::ToggleSprinkler(t, _) | Self::Talk(_, _, t) => t,
        }
    }
}

enum Stage {
    Residential(Box<ResidentialBlock>),
    County(Box<CountyStage>),
}

impl Stage {
    const fn mode(&self) -> ActionMode {
        match self {
            Self::Residential(_) => ActionMode::BirchStreet,
            Self::County(_) => ActionMode::County,
        }
    }

    const fn is_county(&self) -> bool {
        matches!(self, Self::County(_))
    }

    pub const fn window_max_floors(&self) -> u8 {
        match self {
            Self::Residential(_) => NUM_FLOORS as u8,
            Self::County(c) => c.window_max_floors(),
        }
    }

    pub fn county_chunk_allocated_floors(&self, cx: i32, cy: i32) -> Option<usize> {
        match self {
            Self::Residential(_) => None,
            Self::County(c) => c.chunk_allocated_floors(cx, cy),
        }
    }

    pub fn stamp_custom_building(
        &mut self,
        world: &World,
        info: BuildingInfo,
        cells: &[CustomCellSpec],
        viewer_pos: Vec2,
        viewer_floor: Floor,
    ) -> BuildingId {
        match self {
            Self::Residential(_) => {
                panic!("stamp_custom_building is not supported in Residential mode")
            }
            Self::County(c) => {
                c.stamp_custom_building(world, info, cells, viewer_pos, viewer_floor)
            }
        }
    }

    fn residential(&self) -> Option<&ResidentialBlock> {
        match self {
            Self::Residential(b) => Some(b),
            Self::County(_) => None,
        }
    }

    #[cfg(test)]
    fn residential_mut(&mut self) -> Option<&mut ResidentialBlock> {
        match self {
            Self::Residential(b) => Some(b),
            Self::County(_) => None,
        }
    }

    fn circle_walkable(
        &self,
        center: Vec2,
        floor: Floor,
        radius: f32,
        can_vault_window: bool,
    ) -> bool {
        match self {
            Self::Residential(b) => b.circle_walkable(center, floor, radius, can_vault_window),
            Self::County(c) => c.circle_walkable(center, floor, radius, can_vault_window),
        }
    }

    fn tile_kind(&self, tile: Tile3D) -> TileKind {
        match self {
            Self::Residential(b) => b.tile_kind(tile),
            Self::County(c) => c.tile_kind(tile),
        }
    }

    fn tile_visibility(&self, tile: Tile3D) -> Option<TileVisibility> {
        match self {
            Self::Residential(b) => b.tile_visibility(tile),
            Self::County(c) => c.tile_visibility(tile),
        }
    }

    fn is_indoor(&self, tile: Tile3D) -> bool {
        match self {
            Self::Residential(b) => b.is_indoor(tile),
            Self::County(c) => c.is_indoor(tile),
        }
    }

    fn tile_render_info(&self, pos: Position, floor: Floor) -> Option<TileRenderInfo> {
        match self {
            Self::Residential(b) => b.tile_render_info(pos, floor),
            Self::County(c) => c.tile_render_info(pos, floor),
        }
    }

    fn buildings(&self) -> &[BuildingInfo] {
        match self {
            Self::Residential(b) => b.buildings(),
            Self::County(c) => c.buildings(),
        }
    }

    fn caches(&self) -> &[SupplyCache] {
        match self {
            Self::Residential(b) => b.caches(),
            Self::County(c) => c.caches(),
        }
    }

    fn has_supply_crate(&self, tile: Tile3D) -> bool {
        match self {
            Self::Residential(stage) => stage.has_supply_crate(tile),
            Self::County(stage) => stage.has_supply_crate(tile),
        }
    }

    fn take_cache(&mut self, id: CacheId) -> Option<CacheLoot> {
        match self {
            Self::Residential(b) => b.take_cache(id),
            Self::County(c) => c.take_cache(id),
        }
    }

    fn cache_views(
        &self,
        player_pos: Vec2,
        player_floor: Floor,
        interact_radius: f32,
    ) -> Vec<CacheView> {
        match self {
            Self::Residential(b) => b.cache_views(player_pos, player_floor, interact_radius),
            Self::County(c) => c.cache_views(player_pos, player_floor, interact_radius),
        }
    }

    fn light_sources(&self) -> Vec<LightSourceView> {
        match self {
            Self::Residential(b) => b.light_sources(),
            Self::County(c) => c.light_sources(),
        }
    }

    fn update_visibility(&mut self, viewer: Vec2, floor: Floor) {
        match self {
            Self::Residential(b) => b.update_visibility(viewer, floor),
            Self::County(c) => c.update_visibility(viewer, floor),
        }
    }

    fn tick_flashes(&mut self) {
        match self {
            Self::Residential(b) => b.tick_flashes(),
            Self::County(c) => c.tick_flashes(),
        }
    }

    fn dynamic_flashes(&self) -> Vec<DynamicFlashView> {
        match self {
            Self::Residential(b) => b.dynamic_flashes(),
            Self::County(c) => c.dynamic_flashes(),
        }
    }

    fn take_collapsed_tiles(&mut self) -> Vec<Tile3D> {
        match self {
            Self::Residential(b) => b.take_collapsed_tiles(),
            Self::County(c) => c.take_collapsed_tiles(),
        }
    }

    fn spatial_cell(&self, tile: Tile3D) -> Option<SpatialCell> {
        match self {
            Self::Residential(b) => b.spatial_cell(tile),
            Self::County(c) => c.spatial_cell(tile),
        }
    }

    fn building_by_id(&self, id: BuildingId) -> Option<&BuildingInfo> {
        match self {
            Self::Residential(b) => b.building_by_id(id),
            Self::County(c) => c.building_by_id(id),
        }
    }

    fn playable_bounds(&self) -> (Position, Position) {
        match self {
            Self::Residential(b) => b.playable_bounds(),
            Self::County(c) => c.playable_bounds(),
        }
    }

    fn floors_at(&self, pos: Position) -> Floor {
        match self {
            Self::Residential(_) => NUM_FLOORS as Floor,
            Self::County(county) => {
                crate::spatial::action_adapter::SpatialStageSource::floors_at(county.as_ref(), pos)
            }
        }
    }
}

impl CombatWorld for Stage {
    fn bounds(&self) -> (Position, Position, u8) {
        match self {
            Self::Residential(b) => b.bounds(),
            Self::County(c) => c.bounds(),
        }
    }

    fn terrain_version(&self) -> u64 {
        match self {
            Self::Residential(b) => b.terrain_version(),
            Self::County(c) => c.terrain_version(),
        }
    }

    fn obstruction(&self, tile: Tile3D) -> TileObstruction {
        match self {
            Self::Residential(b) => b.obstruction(tile),
            Self::County(c) => c.obstruction(tile),
        }
    }

    fn has_floor(&self, tile: Tile3D) -> bool {
        match self {
            Self::Residential(b) => b.has_floor(tile),
            Self::County(c) => c.has_floor(tile),
        }
    }

    fn is_walkable(&self, tile: Tile3D, can_vault_window: bool) -> bool {
        match self {
            Self::Residential(b) => b.is_walkable(tile, can_vault_window),
            Self::County(c) => c.is_walkable(tile, can_vault_window),
        }
    }

    fn building_id(&self, tile: Tile3D) -> BuildingId {
        match self {
            Self::Residential(b) => b.building_id(tile),
            Self::County(c) => c.building_id(tile),
        }
    }

    fn stair_link(&self, tile: Tile3D) -> Option<(Tile3D, (i8, i8))> {
        match self {
            Self::Residential(b) => b.stair_link(tile),
            Self::County(c) => c.stair_link(tile),
        }
    }

    fn stair_links(&self, tile: Tile3D) -> ([Option<(Tile3D, (i8, i8))>; 2], usize) {
        match self {
            Self::Residential(b) => b.stair_links(tile),
            Self::County(c) => c.stair_links(tile),
        }
    }

    fn window_drop_target(&self, tile: Tile3D) -> Option<Tile3D> {
        match self {
            Self::Residential(b) => b.window_drop_target(tile),
            Self::County(c) => c.window_drop_target(tile),
        }
    }

    fn window_vault_target(&self, from: Tile3D, window: Tile3D) -> Option<Tile3D> {
        match self {
            Self::Residential(b) => b.window_vault_target(from, window),
            Self::County(c) => c.window_vault_target(from, window),
        }
    }

    fn light_level(&self, tile: Tile3D) -> f32 {
        match self {
            Self::Residential(b) => b.light_level(tile),
            Self::County(c) => c.light_level(tile),
        }
    }

    fn damage_tile(&mut self, tile: Tile3D, kind: DamageKind) -> Option<TileDamageResult> {
        match self {
            Self::Residential(b) => b.damage_tile(tile, kind),
            Self::County(c) => c.damage_tile(tile, kind),
        }
    }

    fn toggle_door(&mut self, tile: Tile3D) -> Option<bool> {
        match self {
            Self::Residential(b) => b.toggle_door(tile),
            Self::County(c) => c.toggle_door(tile),
        }
    }

    fn register_dynamic_flash(
        &mut self,
        pos: Vec3,
        floor: Floor,
        radius: f32,
        intensity: u8,
        ttl_ticks: u8,
    ) {
        match self {
            Self::Residential(b) => {
                b.register_dynamic_flash(pos, floor, radius, intensity, ttl_ticks)
            }
            Self::County(c) => c.register_dynamic_flash(pos, floor, radius, intensity, ttl_ticks),
        }
    }
}

impl SpatialWorld for Stage {
    fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
        match self {
            Self::Residential(b) => b.terrain_at(xy),
            Self::County(c) => c.terrain_at(xy),
        }
    }

    fn supports_at(&self, xy: Vec2, out: &mut Vec<crate::spatial::SupportSurface>) {
        match self {
            Self::Residential(b) => b.supports_at(xy, out),
            Self::County(c) => c.supports_at(xy, out),
        }
    }

    fn colliders_in(&self, bounds: Aabb3, out: &mut Vec<Collider>) {
        match self {
            Self::Residential(b) => b.colliders_in(bounds, out),
            Self::County(c) => c.colliders_in(bounds, out),
        }
    }

    fn surface_quads_in(&self, min_tile: Position, max_tile: Position, out: &mut Vec<SurfaceQuad>) {
        match self {
            Self::Residential(b) => b.surface_quads_in(min_tile, max_tile, out),
            Self::County(c) => c.surface_quads_in(min_tile, max_tile, out),
        }
    }
}

struct ActiveBlast {
    id: u32,
    kind: BlastKind,
    position: Vec3,
    floor: Floor,
    radius: f32,
    age_ticks: u8,
    total_ticks: u8,
}

fn fixture_half_extents(anchor: &PropAnchor, def: PropDef) -> Vec2 {
    if matches!(anchor.facing, PropFacing::East | PropFacing::West) {
        Vec2::new(def.collision_max.y, def.collision_max.x)
    } else {
        def.collision_max.xy()
    }
}

fn fixture_chunk(p: Position) -> (i32, i32) {
    (p.x.div_euclid(CHUNK_SIZE), p.y.div_euclid(CHUNK_SIZE))
}

#[derive(Default)]
struct PropIndex {
    uids: HashSet<u64>,
    by_tile: HashMap<Tile3D, usize>,
    by_chunk: HashMap<(i32, i32), Vec<usize>>,
}

impl PropIndex {
    fn new(anchors: &[PropAnchor], register_tiles: bool) -> Self {
        let mut index = Self::default();
        for (slot, anchor) in anchors.iter().enumerate() {
            index.insert(slot, anchor, register_tiles);
        }
        index
    }

    fn insert(&mut self, slot: usize, anchor: &PropAnchor, register_tiles: bool) {
        self.uids.insert(anchor.anchor_uid);
        if register_tiles {
            for tile in anchor.span.covered_tiles(anchor.tile) {
                self.by_tile.insert(tile, slot);
            }
        }

        // Register both the occupied cells and the collision extents. An
        // offset fixture can overhang a chunk or even sit outside its cells.
        self.insert_chunks(
            slot,
            anchor.tile.pos(),
            Position::new(
                anchor.tile.x + i32::from(anchor.span.width) - 1,
                anchor.tile.y + i32::from(anchor.span.height) - 1,
            ),
        );
        let pivot = anchor.pivot(0.0).xy();
        let extent = fixture_half_extents(anchor, anchor.id.def());
        self.insert_chunks(
            slot,
            Tile3D::from_vec2(pivot - extent, 0).pos(),
            Tile3D::from_vec2(pivot + extent, 0).pos(),
        );
    }

    fn insert_chunks(&mut self, slot: usize, min: Position, max: Position) {
        let (x0, y0) = fixture_chunk(min);
        let (x1, y1) = fixture_chunk(max);
        for cy in y0..=y1 {
            for cx in x0..=x1 {
                let occupants = self.by_chunk.entry((cx, cy)).or_default();
                if occupants.last() != Some(&slot) {
                    occupants.push(slot);
                }
            }
        }
    }

    fn for_each(&self, min: Position, max: Position, mut visit: impl FnMut(usize)) {
        let (x0, y0) = fixture_chunk(min);
        let (x1, y1) = fixture_chunk(max);
        if (x0, y0) == (x1, y1) {
            if let Some(slots) = self.by_chunk.get(&(x0, y0)) {
                slots.iter().copied().for_each(visit);
            }
            return;
        }
        let mut slots = Vec::new();
        let chunk_count = (i64::from(x1) - i64::from(x0) + 1) * (i64::from(y1) - i64::from(y0) + 1);
        if chunk_count > self.by_chunk.len() as i64 {
            // Broad rays can cover much more space than contains fixtures.
            for (&(cx, cy), occupants) in &self.by_chunk {
                if (x0..=x1).contains(&cx) && (y0..=y1).contains(&cy) {
                    slots.extend_from_slice(occupants);
                }
            }
        } else {
            for cy in y0..=y1 {
                for cx in x0..=x1 {
                    if let Some(occupants) = self.by_chunk.get(&(cx, cy)) {
                        slots.extend_from_slice(occupants);
                    }
                }
            }
        }
        // Keep placement order, including overlapping fixtures at the same distance.
        slots.sort_unstable();
        slots.dedup();
        slots.into_iter().for_each(&mut visit);
    }
}

#[derive(Clone, Copy)]
struct FixtureColliders<'a> {
    anchors: &'a [PropAnchor],
    index: &'a PropIndex,
    hp: &'a HashMap<u64, u16>,
}

impl FixtureColliders<'_> {
    fn for_each_active(self, min: Position, max: Position, mut visit: impl FnMut(&PropAnchor)) {
        self.index.for_each(min, max, |slot| {
            let anchor = &self.anchors[slot];
            if self.hp.get(&anchor.anchor_uid) != Some(&0) {
                visit(anchor);
            }
        });
    }

    fn append(self, world: &dyn SpatialWorld, bounds: Aabb3, out: &mut Vec<Collider>) {
        let min = Tile3D::from_vec2(bounds.min.xy(), 0).pos();
        let max = Tile3D::from_vec2(bounds.max.xy(), 0).pos();
        self.for_each_active(min, max, |anchor| {
            let def = anchor.id.def();
            let extent = fixture_half_extents(anchor, def);
            let pivot = anchor.pivot(0.0).xy();
            if pivot.x + extent.x < bounds.min.x
                || pivot.x - extent.x > bounds.max.x
                || pivot.y + extent.y < bounds.min.y
                || pivot.y - extent.y > bounds.max.y
            {
                return;
            }
            let pivot = anchor.pivot(resolve_tile_support(world, anchor.tile).0);
            let collider = Collider {
                bounds: Aabb3::new(
                    (pivot.xy() - extent).extend(pivot.z + def.collision_min.z),
                    (pivot.xy() + extent).extend(pivot.z + def.collision_max.z),
                ),
                kind: crate::spatial::ColliderKind::Prop {
                    tile: anchor.tile,
                    prop: None,
                },
                material: def.material,
            };
            if collider.bounds.intersects(bounds) {
                out.push(collider);
            }
        });
    }
}

/// Combat-facing view that overlays sparse fixture props on the generated stage.
struct StageWithProps<'a> {
    stage: &'a mut Stage,
    anchors: &'a [PropAnchor],
    index: &'a PropIndex,
    hp: &'a mut std::collections::HashMap<u64, u16>,
    terrain_version: &'a mut u64,
}

impl SpatialWorld for StageWithProps<'_> {
    fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
        self.stage.terrain_at(xy)
    }
    fn supports_at(&self, xy: Vec2, out: &mut Vec<crate::spatial::SupportSurface>) {
        self.stage.supports_at(xy, out)
    }
    fn colliders_in(&self, bounds: Aabb3, out: &mut Vec<Collider>) {
        self.stage.colliders_in(bounds, out);
        FixtureColliders {
            anchors: self.anchors,
            index: self.index,
            hp: self.hp,
        }
        .append(self.stage, bounds, out);
    }

    fn surface_quads_in(&self, min: Position, max: Position, out: &mut Vec<SurfaceQuad>) {
        self.stage.surface_quads_in(min, max, out)
    }
}

impl CombatWorld for StageWithProps<'_> {
    fn bounds(&self) -> (Position, Position, u8) {
        self.stage.bounds()
    }
    fn terrain_version(&self) -> u64 {
        self.stage
            .terrain_version()
            .wrapping_add(*self.terrain_version)
    }
    fn obstruction(&self, tile: Tile3D) -> TileObstruction {
        if let Some(&slot) = self.index.by_tile.get(&tile)
            && let a = &self.anchors[slot]
            && self.hp.get(&a.anchor_uid) != Some(&0)
        {
            return match a.id.def().cover {
                PropCover::None => TileObstruction::Open,
                PropCover::Low => TileObstruction::LowProp(a.id.def().material),
                PropCover::HighBlocker => TileObstruction::Wall(a.id.def().material),
            };
        }
        self.stage.obstruction(tile)
    }
    fn has_floor(&self, tile: Tile3D) -> bool {
        self.stage.has_floor(tile)
    }
    fn is_walkable(&self, tile: Tile3D, v: bool) -> bool {
        if let Some(&slot) = self.index.by_tile.get(&tile)
            && let a = &self.anchors[slot]
            && self.hp.get(&a.anchor_uid) != Some(&0)
            && !matches!(a.id.def().cover, PropCover::None)
        {
            return false;
        }
        !self.stage.has_supply_crate(tile) && self.stage.is_walkable(tile, v)
    }
    fn building_id(&self, tile: Tile3D) -> BuildingId {
        self.stage.building_id(tile)
    }
    fn stair_link(&self, tile: Tile3D) -> Option<(Tile3D, (i8, i8))> {
        self.stage.stair_link(tile)
    }
    fn stair_links(&self, tile: Tile3D) -> ([Option<(Tile3D, (i8, i8))>; 2], usize) {
        self.stage.stair_links(tile)
    }
    fn window_drop_target(&self, tile: Tile3D) -> Option<Tile3D> {
        self.stage.window_drop_target(tile)
    }
    fn window_vault_target(&self, a: Tile3D, b: Tile3D) -> Option<Tile3D> {
        self.stage.window_vault_target(a, b)
    }
    fn light_level(&self, tile: Tile3D) -> f32 {
        self.stage.light_level(tile)
    }
    fn damage_tile(&mut self, tile: Tile3D, kind: DamageKind) -> Option<TileDamageResult> {
        let Some(&slot) = self.index.by_tile.get(&tile) else {
            return self.stage.damage_tile(tile, kind);
        };
        let a = &self.anchors[slot];
        let d = a.id.def();
        let hp = self.hp.entry(a.anchor_uid).or_insert(d.durability);
        if *hp == 0 {
            return None;
        }
        let amount = block::damage_against(d.material, kind);
        if amount == 0 {
            return None;
        }
        *hp = hp.saturating_sub(amount);
        *self.terrain_version = self.terrain_version.wrapping_add(1);
        Some(TileDamageResult {
            damaged: true,
            destroyed: *hp == 0,
            material: d.material,
            old_kind: TileKind::Prop(PropKind::Crate),
            new_kind: if *hp == 0 {
                TileKind::Rubble
            } else {
                TileKind::Prop(PropKind::Crate)
            },
            sound_radius: 7.5,
            light_changed: false,
            collapsed_cells: 0,
        })
    }
    fn toggle_door(&mut self, tile: Tile3D) -> Option<bool> {
        self.stage.toggle_door(tile)
    }
    fn register_dynamic_flash(&mut self, pos: Vec3, floor: Floor, r: f32, i: u8, ttl: u8) {
        self.stage.register_dynamic_flash(pos, floor, r, i, ttl)
    }
}

fn readable_fixtures(spawn: Tile3D, county: bool) -> Vec<(ReadableId, PropAnchor)> {
    [
        (
            if county {
                ReadableId::CountyDirectory
            } else {
                ReadableId::BirchDirectory
            },
            spawn.y - 1,
        ),
        (ReadableId::MaintenanceNote, spawn.y - 2),
        (ReadableId::SurvivorJournal, spawn.y - 3),
    ]
    .into_iter()
    .enumerate()
    .map(|(slot, (id, y))| {
        (
            id,
            PropAnchor {
                anchor_uid: 0x5244_0000_0000_0000 | slot as u64,
                tile: Tile3D::new(spawn.x, y, spawn.floor),
                id: match id {
                    ReadableId::BirchDirectory => PropId::Sign,
                    ReadableId::CountyDirectory => PropId::Sign,
                    ReadableId::MaintenanceNote => PropId::Note,
                    ReadableId::SurvivorJournal => PropId::Journal,
                    ReadableId::CraftsmanNote => PropId::Note,
                    ReadableId::GroceryNotice => PropId::Note,
                    ReadableId::FuelPrices => PropId::FuelPylon,
                    ReadableId::RoadDowntownLeft
                    | ReadableId::RoadDowntownStraight
                    | ReadableId::RoadDowntownRight
                    | ReadableId::RoadHospitalLeft
                    | ReadableId::RoadHospitalStraight
                    | ReadableId::RoadHospitalRight
                    | ReadableId::RoadLakeLeft
                    | ReadableId::RoadLakeStraight
                    | ReadableId::RoadLakeRight => PropId::Sign,
                },
                span: PropSpan::new(1, 1),
                attachment: CellAttachment::WallMount,
                facing: PropFacing::South,
                offset: Vec3::new(0.0, 0.0, 1.1),
            },
        )
    })
    .collect()
}

pub struct ActionGame {
    seed: u64,
    world: World,
    stage: Stage,
    tick: u64,
    elements: elements::ElementField,
    player: Pose,
    player_body: BodyState,
    fall_peak_z: Option<f32>,
    player_knockback: Vec2,
    health: u8,
    max_health: u8,
    hurt_iframes: u8,
    footstep_timer: u8,
    drop_recovery_ticks: u8,
    stair_cooldown: u8,
    quiet_walking: bool,
    aim_explicit: bool,
    view_pitch: f32,
    view_direct: bool,
    view_aim_origin_offset: Vec2,
    inventory: Inventory,
    monsters: Vec<Monster>,
    mechs: mech::MechPatrols,
    zombies_total: usize,
    next_monster_id: u64,
    projectiles: Vec<Projectile>,
    next_proj_id: u32,
    active_blasts: Vec<ActiveBlast>,
    next_blast_id: u32,
    vehicles: Vehicles,
    ai: AiSystem,
    robot: Robot,
    robot_enabled: bool,
    events: Vec<ActionEvent>,
    noises: Vec<NoiseEvent>,
    outcome: ActionOutcome,
    prop_anchors: Vec<PropAnchor>,
    prop_opened: std::collections::HashSet<u64>,
    prop_hp: std::collections::HashMap<u64, u16>,
    prop_index: PropIndex,
    prop_revision: u64,
    blueprint_prop_cursor: usize,
    blueprint_readable_cursor: usize,
    pending_blueprint_props: Vec<PropAnchor>,
    pending_blueprint_readables: Vec<(ReadableId, PropAnchor)>,
    readable_fixtures: Vec<(ReadableId, PropAnchor)>,
    readable_id: ReadableId,
    read_open: bool,
    objective: Option<Objective>,
    fort_layout: Option<FortLayout>,
    siege: Option<SiegeController>,
    county_forts: county_forts::CountyForts,
    rain_trial: bool,
    sprinkler_active: bool,
    sprinkler_route: Vec<Tile3D>,
}

fn fort_defender_specs(layout: &FortLayout) -> Vec<DefenderSpec> {
    layout
        .defender_posts
        .iter()
        .enumerate()
        .map(|(slot, post)| {
            let initial_loot = match slot {
                // F0 North & South Gate: Shotgun (4/16) + Pistol (8/24) + Axe + 1 medkit
                0 | 1 => vec![
                    CacheLoot {
                        weapon: Some(Weapon::Shotgun),
                        shotgun_ammo: 20,
                        medkits: 1,
                        ..CacheLoot::default()
                    },
                    CacheLoot {
                        weapon: Some(Weapon::Pistol),
                        pistol_ammo: 32,
                        ..CacheLoot::default()
                    },
                    CacheLoot {
                        weapon: Some(Weapon::Axe),
                        ..CacheLoot::default()
                    },
                ],
                // F0 Courtyard Flex: Assault Rifle (24/72) + Axe + 1 medkit
                2 => vec![
                    CacheLoot {
                        weapon: Some(Weapon::AssaultRifle),
                        rifle_ammo: 96,
                        medkits: 1,
                        ..CacheLoot::default()
                    },
                    CacheLoot {
                        weapon: Some(Weapon::Axe),
                        ..CacheLoot::default()
                    },
                ],
                // F1 North & East Overlook: Assault Rifle (24/72) + Pistol (8/24) + Axe + 1 medkit
                3 | 4 => vec![
                    CacheLoot {
                        weapon: Some(Weapon::AssaultRifle),
                        rifle_ammo: 96,
                        medkits: 1,
                        ..CacheLoot::default()
                    },
                    CacheLoot {
                        weapon: Some(Weapon::Pistol),
                        pistol_ammo: 32,
                        ..CacheLoot::default()
                    },
                    CacheLoot {
                        weapon: Some(Weapon::Axe),
                        ..CacheLoot::default()
                    },
                ],
                // F1 South/West Overlook (and any extra slot): Pistol (8/40) + Shotgun (4/16) + Axe + 1 medkit
                _ => vec![
                    CacheLoot {
                        weapon: Some(Weapon::Pistol),
                        pistol_ammo: 48,
                        medkits: 1,
                        ..CacheLoot::default()
                    },
                    CacheLoot {
                        weapon: Some(Weapon::Shotgun),
                        shotgun_ammo: 20,
                        ..CacheLoot::default()
                    },
                    CacheLoot {
                        weapon: Some(Weapon::Axe),
                        ..CacheLoot::default()
                    },
                ],
            };
            DefenderSpec {
                post: post.tile,
                facing: post.facing,
                floor_role: post.floor_role,
                initial_loot,
            }
        })
        .collect()
}

impl ActionGame {
    /// Sample transient heat and surface wetness at an absolute world tile.
    pub fn element_sample(&self, tile: Tile3D) -> ElementSample {
        self.elements.sample(tile)
    }

    /// Deposit heat; returns false when a new tile is rejected at capacity.
    pub fn deposit_heat(&mut self, tile: Tile3D, amount: u16) -> bool {
        self.elements
            .deposit(tile, amount, elements::ElementKind::Heat)
    }

    /// Deposit water; returns false when a new tile is rejected at capacity.
    pub fn deposit_water(&mut self, tile: Tile3D, amount: u16) -> bool {
        self.elements
            .deposit(tile, amount, elements::ElementKind::Water)
    }

    pub fn new(seed: u64) -> Self {
        Self::county(seed)
    }

    pub fn county(seed: u64) -> Self {
        Self::county_with_world(World::new(seed))
    }

    pub fn county_with_world(world: World) -> Self {
        Self::county_with_population(world, true)
    }

    fn county_with_population(world: World, population: bool) -> Self {
        let seed = world.seed();
        let (mut county, spawn, mut monsters) = CountyStage::new(&world, seed);
        let player = Pose {
            position: spawn.center(),
            facing: Vec2::new(0.0, -1.0),
            floor: spawn.floor,
        };
        let (pz, psup, _) = resolve_tile_support(&county, spawn);
        let player_body = BodyState::from_pose_2d(player.position, player.facing, pz, psup);
        county.update_visibility(player.position, player.floor);

        let vehicle_spawns = crate::world::motorcycle_spawns(&world, spawn.pos(), |spawn| {
            let pos = spawn.tile;
            if county.contains_world_tile(pos) {
                if !county.circle_walkable(Vec2::new(pos.x as f32, pos.y as f32), 0, 0.55, false) {
                    return false;
                }
                if county
                    .caches()
                    .iter()
                    .any(|c| c.pos.floor == 0 && c.pos.pos().distance(pos) <= 1)
                {
                    return false;
                }
            }
            true
        });
        let vehicles = Vehicles::from_spawns(seed, &vehicle_spawns, |tile| {
            let (z, support, _) = resolve_tile_support(&county, Tile3D::from_pos(tile, 0));
            (z, support)
        });
        let mechs = if population {
            let reserved: Vec<_> = vehicle_spawns.iter().map(|vehicle| vehicle.tile).collect();
            county.install_road_packs(&world, spawn.pos(), &reserved, &mut monsters);
            county.install_scavengers(&world, spawn.pos());
            mech::MechPatrols::generate(&world, spawn.pos(), &reserved, county.road_pack_routes())
        } else {
            mech::MechPatrols::default()
        };
        let zombies_total = county.total_monsters_spawned();

        let stage = Stage::County(Box::new(county));
        let robot = Self::spawn_robot(&stage, player, player_body);
        let readable = readable_fixtures(spawn, true);
        let prop_anchors: Vec<_> = readable.iter().map(|(_, anchor)| *anchor).collect();
        let prop_index = PropIndex::new(&prop_anchors, false);
        let mut game = Self {
            seed,
            world,
            stage,
            tick: 0,
            elements: Default::default(),
            player,
            player_body,
            fall_peak_z: None,
            player_knockback: Vec2::ZERO,
            health: PLAYER_MAX_HEALTH,
            max_health: PLAYER_MAX_HEALTH,
            hurt_iframes: 0,
            footstep_timer: 0,
            drop_recovery_ticks: 0,
            stair_cooldown: 0,
            quiet_walking: false,
            aim_explicit: false,
            view_pitch: 0.0,
            view_direct: false,
            view_aim_origin_offset: Vec2::new(0.0, PLAYER_EYE_HEIGHT),
            inventory: Inventory::for_new_run(),
            monsters,
            mechs,
            zombies_total,
            next_monster_id: 1u64 << 63,
            projectiles: Vec::new(),
            next_proj_id: 1,
            active_blasts: Vec::new(),
            next_blast_id: 1,
            vehicles,
            ai: AiSystem::new(),
            robot,
            robot_enabled: true,
            events: Vec::new(),
            noises: Vec::new(),
            outcome: ActionOutcome::Playing,
            prop_anchors,
            prop_opened: Default::default(),
            prop_hp: Default::default(),
            prop_index,
            prop_revision: 0,
            blueprint_prop_cursor: 0,
            blueprint_readable_cursor: 0,
            pending_blueprint_props: Vec::new(),
            pending_blueprint_readables: Vec::new(),
            readable_fixtures: readable,
            readable_id: ReadableId::CountyDirectory,
            read_open: false,
            objective: None,
            fort_layout: None,
            siege: None,
            county_forts: Default::default(),
            rain_trial: false,
            sprinkler_active: false,
            sprinkler_route: Vec::new(),
        };
        game.sync_county_forts(spawn.pos());
        game.sync_county_blueprint_props();
        game.sync_county_blueprint_readables();
        game
    }

    /// Launch the Fort Defense scenario on a seed-driven procedural county.
    pub fn fort_defense(seed: u64) -> Result<Self, &'static str> {
        Self::fort_defense_with_world(World::new(seed))
    }

    /// Launch the Fort Defense scenario using a prebuilt county `World`.
    pub fn fort_defense_with_world(world: World) -> Result<Self, &'static str> {
        let seed = world.seed();
        let (mut county, wake_spawn, mut monsters) = CountyStage::new_with_options(&world, seed, true);
        let (origin, foundation_z) = fort::find_fort_site(&world, &county, wake_spawn.pos())?;
        let fort_center = Position::new(origin.x + fort::FORT_SIZE / 2, origin.y + fort::FORT_SIZE / 2);
        county.sync_active_window(&world, fort_center, &mut monsters);
        monsters.clear();

        let initial_player_spawn = Tile3D::new(origin.x + 9, origin.y + 10, 0);
        let layout = fort::stamp_fort(
            &mut county,
            &world,
            origin,
            foundation_z,
            initial_player_spawn.center(),
            initial_player_spawn.floor,
        );

        let defender_specs = fort_defender_specs(&layout);
        let fort_region = RegionKey::from_chunk(
            layout.center.x.div_euclid(CHUNK_SIZE),
            layout.center.y.div_euclid(CHUNK_SIZE),
        );
        let fort_home = SitePlan::custom(
            SiteKey::Legacy(BuildingUid::from_coords(layout.origin.x, layout.origin.y, 0)),
            layout.keep_doors[0],
            layout.defender_posts.iter().map(|p| p.tile).collect(),
        );
        let defense_config = DefenseConfig {
            fort_min: layout.bounds.0,
            fort_max: layout.bounds.1,
            gates: layout.gates.each_ref().map(|gate| gate.door),
            posts: layout
                .defender_posts
                .iter()
                .map(|p| (p.tile, p.facing, p.floor_role))
                .collect(),
            resupply_caches: layout.shared_resupply_cache_ids(),
            breather_active: true,
            rallying: false,
            active_threats: Vec::new(),
        };
        county.install_fort_defenders(
            fort_region,
            fort_home,
            &defender_specs,
            defense_config,
            false,
        );

        let player = Pose {
            position: layout.player_spawn.center(),
            facing: Vec2::new(0.0, -1.0),
            floor: layout.player_spawn.floor,
        };
        let (pz, psup, _) = resolve_tile_support(&county, layout.player_spawn);
        let player_body = BodyState::from_pose_2d(player.position, player.facing, pz, psup);
        county.update_visibility(player.position, player.floor);

        let mut inventory = Inventory::for_new_run();
        if option_env!("ZOMBIEBOX_DEBUG_LOADOUT") != Some("1") {
            inventory.owned_mask |= Weapon::Axe.bit() | Weapon::Pistol.bit();
            let pistol_slot = Weapon::Pistol.slot();
            inventory.mag[pistol_slot] = weapon_spec(Weapon::Pistol).mag_capacity;
            inventory.reserve[pistol_slot] = 24;
            inventory.equipped = Some(Weapon::Pistol);
            inventory.medkits = 3;
        } else {
            inventory.medkits = inventory.medkits.max(3);
        }

        let siege = SiegeController::fort_defense(seed, &layout, &county);
        let gas_tanks = layout.gas_tanks();
        let stage = Stage::County(Box::new(county));
        let robot = Robot::disabled(player, player_body);
        let mut game = Self {
            seed,
            world,
            stage,
            tick: 0,
            elements: Default::default(),
            player,
            player_body,
            fall_peak_z: None,
            player_knockback: Vec2::ZERO,
            health: PLAYER_MAX_HEALTH,
            max_health: PLAYER_MAX_HEALTH,
            hurt_iframes: 0,
            footstep_timer: 0,
            drop_recovery_ticks: 0,
            stair_cooldown: 0,
            quiet_walking: false,
            aim_explicit: false,
            view_pitch: 0.0,
            view_direct: false,
            view_aim_origin_offset: Vec2::new(0.0, PLAYER_EYE_HEIGHT),
            inventory,
            monsters: Vec::new(),
            mechs: mech::MechPatrols::default(),
            zombies_total: siege.active_wave_total(),
            next_monster_id: 1u64 << 63,
            projectiles: Vec::new(),
            next_proj_id: 1,
            active_blasts: Vec::new(),
            next_blast_id: 1,
            vehicles: Vehicles::default(),
            ai: AiSystem::new(),
            robot,
            robot_enabled: false,
            events: Vec::new(),
            noises: Vec::new(),
            outcome: ActionOutcome::Playing,
            prop_anchors: Vec::new(),
            prop_opened: Default::default(),
            prop_hp: Default::default(),
            prop_index: Default::default(),
            prop_revision: 0,
            blueprint_prop_cursor: 0,
            blueprint_readable_cursor: 0,
            pending_blueprint_props: Vec::new(),
            pending_blueprint_readables: Vec::new(),
            readable_fixtures: Vec::new(),
            readable_id: ReadableId::CountyDirectory,
            read_open: false,
            objective: None,
            fort_layout: Some(layout),
            siege: Some(siege),
            county_forts: Default::default(),
            rain_trial: false,
            sprinkler_active: false,
            sprinkler_route: Vec::new(),
        };
        for tank in gas_tanks {
            if !game.add_prop_fixture(tank) {
                return Err("Fort Defense gas tank overlaps an obstruction");
            }
        }
        game.sync_county_blueprint_props();
        game.sync_county_blueprint_readables();
        game.ensure_fort_motorcycle(&game.fort_layout.clone().expect("fort_layout set"));
        Ok(game)
    }

    pub fn residential(seed: u64) -> Self {
        Self::authored_birch(seed, &BirchContent::bundled()).expect("valid bundled Birch scenario")
    }

    #[cfg(test)]
    fn residential_with_objective(seed: u64, definition: &ObjectiveDef) -> Self {
        let mut content = BirchContent::bundled();
        content.objective = Some(definition.clone());
        Self::authored_birch(seed, &content).expect("valid Birch objective")
    }

    pub(crate) fn authored_birch(seed: u64, content: &BirchContent) -> Result<Self, String> {
        let world = World::birch_street(seed);
        let mut block = ResidentialBlock::from_content(&world, seed, content);
        let spawn = block.player_spawn();
        let player = Pose {
            position: spawn.center(),
            facing: Vec2::new(0.0, -1.0),
            floor: spawn.floor,
        };
        let (pz, psup, _) = resolve_tile_support(&block, spawn);
        let player_body = BodyState::from_pose_2d(player.position, player.facing, pz, psup);

        // Authored member IDs occupy the u16 range.
        let next_monster_id = 1 + u16::MAX as u64;
        let monsters: Vec<Monster> = block
            .monster_spawns()
            .iter()
            .map(|sp| Monster::new_in_world(sp.id, sp.kind, sp.variant, sp.pos, &block))
            .collect();
        let zombies_total = monsters.len();

        block.update_visibility(player.position, player.floor);

        let origin = block.origin();
        let sprinkler_route: Vec<_> = content
            .sprinkler_tiles
            .iter()
            .map(|[x, y]| Tile3D::new(origin.x + *x as i32, origin.y + *y as i32, 0))
            .collect();

        let stage = Stage::Residential(Box::new(block));
        let robot = Self::spawn_robot(&stage, player, player_body);
        let mut readable = readable_fixtures(spawn, false);
        let mut prop_anchors: Vec<_> = readable.iter().map(|(_, anchor)| *anchor).collect();
        let origin = match &stage {
            Stage::Residential(block) => block.origin(),
            _ => unreachable!(),
        };
        let station_at = |x, y| Tile3D::new(origin.x + x, origin.y + y, 0);
        let fuel_pylon = PropAnchor {
            anchor_uid: 0x4655_454c_0000_0003,
            tile: station_at(content.pylon[0] as i32, content.pylon[1] as i32),
            id: PropId::FuelPylon,
            span: PropSpan::new(1, 1),
            attachment: CellAttachment::Floor,
            facing: PropFacing::North,
            offset: Vec3::ZERO,
        };
        let directory = readable
            .iter()
            .find(|(id, _)| *id == ReadableId::BirchDirectory)
            .expect("Birch directory at spawn")
            .1;
        let objective = content
            .objective
            .as_ref()
            .ok_or("missing objective")?
            .bind(
                &[
                    ("starter.directory", directory),
                    ("station.price_sign", fuel_pylon),
                ],
                &content.group_export,
                &monsters,
            )?;
        readable.push((ReadableId::FuelPrices, fuel_pylon));
        prop_anchors.push(fuel_pylon);
        // The catalog meshes sit on the existing Birch Street roadside station pad.
        for (index, [x, y]) in content.pumps.iter().enumerate() {
            prop_anchors.push(PropAnchor {
                anchor_uid: 0x4655_454c_0000_0001 + index as u64,
                tile: station_at(*x as i32, *y as i32),
                id: PropId::FuelPump,
                span: PropSpan::new(1, 1),
                attachment: CellAttachment::Floor,
                facing: PropFacing::North,
                offset: Vec3::ZERO,
            });
        }
        prop_anchors.push(PropAnchor {
            anchor_uid: 0x5350_5249_4e4b_0001,
            tile: station_at(content.panel[0] as i32, content.panel[1] as i32),
            id: PropId::Sign,
            span: PropSpan::new(1, 1),
            attachment: CellAttachment::WallMount,
            facing: PropFacing::West,
            offset: Vec3::ZERO,
        });
        let prop_index = PropIndex::new(&prop_anchors, true);
        Ok(Self {
            seed,
            world,
            stage,
            tick: 0,
            elements: Default::default(),
            player,
            player_body,
            fall_peak_z: None,
            player_knockback: Vec2::ZERO,
            health: PLAYER_MAX_HEALTH,
            max_health: PLAYER_MAX_HEALTH,
            hurt_iframes: 0,
            footstep_timer: 0,
            drop_recovery_ticks: 0,
            stair_cooldown: 0,
            quiet_walking: false,
            aim_explicit: false,
            view_pitch: 0.0,
            view_direct: false,
            view_aim_origin_offset: Vec2::new(0.0, PLAYER_EYE_HEIGHT),
            inventory: Inventory::for_new_run(),
            monsters,
            mechs: mech::MechPatrols::default(),
            zombies_total,
            next_monster_id,
            projectiles: Vec::new(),
            next_proj_id: 1,
            active_blasts: Vec::new(),
            next_blast_id: 1,
            vehicles: Vehicles::default(),
            ai: AiSystem::new(),
            robot,
            robot_enabled: true,
            events: Vec::new(),
            noises: Vec::new(),
            outcome: ActionOutcome::Playing,
            prop_anchors,
            prop_opened: Default::default(),
            prop_hp: Default::default(),
            prop_index,
            prop_revision: 0,
            blueprint_prop_cursor: 0,
            blueprint_readable_cursor: 0,
            pending_blueprint_props: Vec::new(),
            pending_blueprint_readables: Vec::new(),
            readable_fixtures: readable,
            readable_id: ReadableId::BirchDirectory,
            read_open: false,
            objective: Some(objective),
            fort_layout: None,
            siege: None,
            county_forts: Default::default(),
            rain_trial: false,
            sprinkler_active: false,
            sprinkler_route,
        })
    }

    fn spawn_robot(stage: &Stage, player: Pose, player_body: BodyState) -> Robot {
        let spawn = Tile3D::from_vec2(player.position, player.floor);
        for (dx, dy) in [
            (2, 0),
            (-2, 0),
            (0, 2),
            (0, -2),
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
        ] {
            let tile = Tile3D::new(spawn.x + dx, spawn.y + dy, spawn.floor);
            if !stage.is_walkable(tile, false)
                || !stage.circle_walkable(tile.center(), tile.floor, ROBOT_SHAPE.radius, false)
            {
                continue;
            }
            let (z, support, _) = resolve_tile_support(stage, tile);
            let foot = tile.center().extend(z);
            if (z - player_body.position.z).abs() > 0.7
                || !ai::line_of_sight(
                    stage,
                    player_body.position + Vec3::Z * 0.5,
                    foot + Vec3::Z * 0.5,
                )
            {
                continue;
            }
            let pose = Pose {
                position: tile.center(),
                ..player
            };
            return Robot::new(
                pose,
                BodyState::from_pose_2d(pose.position, pose.facing, z, support),
            );
        }
        Robot::new(player, player_body)
    }

    pub fn robot(&self) -> RobotView {
        self.robot.view()
    }

    /// Compact HUD status used by both action clients.
    pub fn robot_status(&self) -> [u8; 4] {
        let view = self.robot();
        [
            view.health,
            view.mode as u8,
            view.behavior as u8,
            u8::from(view.active)
                | (u8::from(view.scout_complete) << 1)
                | (u8::from(view.last_reported_threat.is_some()) << 2),
        ]
    }

    pub fn command_robot(&mut self, command: RobotCommand) -> bool {
        let robot = self.robot();
        if !self.robot_enabled || self.outcome != ActionOutcome::Playing || robot.health == 0 {
            return false;
        }
        let on_foot = self.control_mode() == ControlMode::OnFoot;
        let combat = StageWithProps {
            stage: &mut self.stage,
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &mut self.prop_hp,
            terrain_version: &mut self.prop_revision,
        };
        match command {
            RobotCommand::Repair => {
                if !robot.active
                    || !on_foot
                    || self.inventory.medkits == 0
                    || robot.health >= ROBOT_MAX_HEALTH
                    || robot.pose.floor != self.player.floor
                    || robot.pose.position.distance(self.player.position) > 2.4
                    || !ai::line_of_sight(
                        &combat,
                        self.player_body.position + Vec3::Z * 0.5,
                        robot.pose.position.extend(robot.base_z + 0.5),
                    )
                {
                    return false;
                }
                self.inventory.medkits -= 1;
            }
            RobotCommand::Scout(tile) => {
                if !combat.is_walkable(tile, false) {
                    return false;
                }
            }
            _ => {}
        }
        self.robot.command(command);
        true
    }

    /// Select a walkable rally point along the survivor's current aim.
    pub fn command_robot_scout(&mut self) -> bool {
        for distance in (2..=8).rev() {
            let position = self.player.position + self.player.facing * distance as f32;
            let tile = Tile3D::from_vec2(position, self.player.floor);
            if self.command_robot(RobotCommand::Scout(tile)) {
                return true;
            }
        }
        false
    }

    fn sync_robot_region(&mut self) {
        if !self.robot_enabled {
            self.robot.set_active(false);
            return;
        }
        let view = self.robot();
        let tile = Tile3D::from_vec2(view.pose.position, view.pose.floor);
        let active = match &self.stage {
            Stage::County(county) => county.contains_world_tile(tile.pos()),
            Stage::Residential(_) => true,
        };
        self.robot.set_active(active);
    }

    pub fn is_fort_defense(&self) -> bool {
        self.fort_layout.is_some()
    }

    pub fn fort_layout(&self) -> Option<&FortLayout> {
        self.fort_layout.as_ref()
    }

    pub fn siege(&self) -> Option<&SiegeController> {
        self.siege.as_ref().or_else(|| self.county_siege())
    }

    /// Living and total fort defender counts (`(alive, total)`).
    pub fn fort_defender_counts(&self) -> (u8, u8) {
        if let Some(counts) = self.county_defender_counts() {
            return counts;
        }
        match &self.stage {
            Stage::County(county) => county.fort_defender_counts(),
            Stage::Residential(_) => (0, 0),
        }
    }

    /// Current siege / wave-defense HUD snapshot (`None` outside siege scenarios).
    pub fn siege_hud(&self) -> Option<SiegeHud> {
        let siege = self.siege()?;
        let (defenders_alive, defenders_total) = self.fort_defender_counts();
        Some(siege.hud(defenders_alive, defenders_total))
    }

    /// Compact 6-byte siege HUD status shared by `ZBF9` and `zb_action_siege_status`:
    /// `[wave, total_waves, breather_secs, defenders_alive, defenders_total, flags]`.
    pub fn siege_status(&self) -> [u8; 6] {
        let mut flags = 0;
        if self.county_fort_mech_offer() || self.siege().is_some_and(SiegeController::is_mech_siege)
        {
            flags |= 0x08; // bit 3: mech defense
        }
        let Some(hud) = self.siege_hud() else {
            return [0, 0, 0, 0, 0, flags];
        };
        flags |= 0x02; // bit 1: siege scenario active
        if hud.active_wave {
            flags |= 0x01; // bit 0: active wave
        }
        if self.outcome == ActionOutcome::Won {
            flags |= 0x04; // bit 2: victory
        }
        [
            hud.wave,
            hud.total_waves,
            hud.breather_secs,
            hud.defenders_alive,
            hud.defenders_total,
            flags,
        ]
    }

    pub fn mode(&self) -> ActionMode {
        self.stage.mode()
    }

    pub const fn window_max_floors(&self) -> u8 {
        self.stage.window_max_floors()
    }

    pub fn county_chunk_allocated_floors(&self, cx: i32, cy: i32) -> Option<usize> {
        self.stage.county_chunk_allocated_floors(cx, cy)
    }

    pub fn stamp_custom_building(
        &mut self,
        info: BuildingInfo,
        cells: &[CustomCellSpec],
    ) -> BuildingId {
        self.stage.stamp_custom_building(
            &self.world,
            info,
            cells,
            self.player.position,
            self.player.floor,
        )
    }

    pub fn is_county(&self) -> bool {
        self.stage.is_county()
    }

    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// Authoritative control mode from the latest fixed tick.
    pub fn control_mode(&self) -> ControlMode {
        match self.vehicles.mounted() {
            Some(_) => ControlMode::Motorcycle,
            None => ControlMode::OnFoot,
        }
    }

    /// Vehicle currently occupied by the player, if any.
    pub fn mounted_vehicle(&self) -> Option<VehicleId> {
        self.vehicles.mounted()
    }

    /// True while a crash has temporarily removed full on-foot control.
    pub fn is_recovering_from_vehicle_crash(&self) -> bool {
        self.vehicles
            .iter()
            .any(|(_, v)| v.motorcycle().is_some_and(|b| b.recovery_ticks > 0))
    }

    /// Read-only vehicle views filtered to the active streaming bounds.
    pub fn vehicle_views(&self) -> impl Iterator<Item = (VehicleId, VehicleView)> + '_ {
        let (min, max, _) = self.stage.bounds();
        self.vehicles.iter().filter_map(move |(id, state)| {
            let p = state.position();
            (p.x >= min.x as f32 - 0.5
                && p.x <= max.x as f32 + 0.5
                && p.y >= min.y as f32 - 0.5
                && p.y <= max.y as f32 + 0.5)
                .then(|| (id, state.view(&self.stage)))
        })
    }

    pub fn player_tile(&self) -> Tile3D {
        Tile3D::from_vec2(self.player.position, self.player.floor)
    }

    pub fn current_district(&self) -> District {
        if !self.is_county() {
            return District::Residential;
        }
        self.world
            .district_at(self.player_tile().pos())
            .unwrap_or(District::Farm)
    }

    pub fn district_code(&self) -> u8 {
        if !self.is_county() {
            return 0;
        }
        match self.current_district() {
            District::Residential => 1,
            District::City => 2,
            District::Hospital => 3,
            District::Police => 4,
            District::MilitaryBase => 5,
            District::Farm => 6,
            District::Woods => 7,
        }
    }

    /// Set the start location of a fresh run selected on the atlas.
    pub fn deploy(&mut self, target: Tile3D) -> Option<Tile3D> {
        if self.tick != 0 {
            return None;
        }
        let destination = self.teleport(target)?;
        if self.robot_enabled {
            self.robot = Self::spawn_robot(&self.stage, self.player, self.player_body);
        }
        Some(destination)
    }

    pub fn teleport(&mut self, target: Tile3D) -> Option<Tile3D> {
        if self.mode() != ActionMode::County
            || self.outcome != ActionOutcome::Playing
            || self.control_mode() != ControlMode::OnFoot
            || self.is_recovering_from_vehicle_crash()
        {
            return None;
        }
        if self.world.contains_tile(target.pos()) {
            self.sync_county_forts(target.pos());
        }
        let Stage::County(county) = &mut self.stage else {
            return None;
        };
        let dest = county.find_teleport_destination(&self.world, target);
        let Some(dest) = dest else {
            self.sync_county_blueprint_props();
            self.sync_county_blueprint_readables();
            return None;
        };

        county.sync_active_window(&self.world, dest.pos(), &mut self.monsters);
        let (dz, dsup, _) = resolve_tile_support(county.as_ref(), dest);
        self.player.position = dest.center();
        self.player.floor = dest.floor;
        self.player_body =
            BodyState::from_pose_2d(self.player.position, self.player.facing, dz, dsup);
        self.fall_peak_z = None;
        self.player_knockback = Vec2::ZERO;
        self.drop_recovery_ticks = 0;
        self.stair_cooldown = STAIR_COOLDOWN_TICKS;
        county.update_visibility(self.player.position, self.player.floor);
        self.sync_county_blueprint_props();
        self.sync_county_blueprint_readables();
        self.sync_robot_region();
        self.finish_fort_dialogue();
        self.sync_county_forts(dest.pos());
        self.sync_county_siege_presence();
        Some(dest)
    }

    pub fn step(&mut self, input: ActionInput) {
        self.step_impl(input, true);
    }

    /// Run a fixed tick without enabling motorcycle interaction candidates.
    pub fn step_without_vehicle_interactions(&mut self, input: ActionInput) {
        self.step_impl(input, false);
    }

    fn step_impl(&mut self, input: ActionInput, vehicle_interactions: bool) {
        self.events.clear();
        self.noises.clear();
        if self.read_open && !input.interact {
            self.read_open = false;
        }
        if self.outcome != ActionOutcome::Playing {
            return;
        }
        self.tick += 1;
        if self.tick % 6 == 0 {
            let stage = &self.stage;
            self.elements
                .relax(|tile| stage.spatial_cell(tile).is_some());
            if self.sprinkler_active {
                for tile in self.sprinkler_route.clone() {
                    self.deposit_water(tile, 96);
                }
            }
            if let Some((dose, cap)) = self.rain_parameters() {
                let center = Tile3D::from_vec2(self.player.position, self.player.floor);
                let phase = (self.tick / 6) as i32;
                for dy in -6..=6 {
                    for dx in -6..=6 {
                        if dx * dx + dy * dy > 36 || (dx * 31 + dy * 17 + phase).rem_euclid(3) != 0
                        {
                            continue;
                        }
                        let tile = Tile3D::new(center.x + dx, center.y + dy, center.floor);
                        let wet = self.element_sample(tile).wetness;
                        if wet < cap {
                            self.deposit_rain(tile, (cap - wet).min(dose));
                        }
                    }
                }
            }
        }
        let start_mode = self.control_mode();

        // 1. Tick timers, active blasts & dynamic light flashes.
        for b in &mut self.active_blasts {
            b.age_ticks = b.age_ticks.saturating_add(1);
        }
        self.active_blasts.retain(|b| b.age_ticks < b.total_ticks);
        self.stage.tick_flashes();
        self.inventory.tick_timers(&mut self.events);
        self.hurt_iframes = self.hurt_iframes.saturating_sub(1);
        self.drop_recovery_ticks = self.drop_recovery_ticks.saturating_sub(1);
        self.stair_cooldown = self.stair_cooldown.saturating_sub(1);
        self.footstep_timer = self.footstep_timer.saturating_sub(1);

        // 2. On-foot weapon switching, quick-heal, and manual reload. These
        // actions are unavailable while seated.
        if start_mode == ControlMode::OnFoot {
            if let Some(weapon) = input.select_weapon {
                self.inventory.select_weapon(weapon, &mut self.events);
            } else if input.cycle_weapon {
                self.inventory.cycle_weapon(&mut self.events);
            }
            if input.use_medkit {
                self.inventory.try_use_medkit_3d(
                    &mut self.health,
                    self.max_health,
                    self.player_body.position,
                    self.player.floor,
                    &mut self.events,
                    &mut self.noises,
                );
            }
            if input.reload {
                self.inventory.try_start_reload(&mut self.events);
            }
        }

        if start_mode == ControlMode::OnFoot {
            self.view_direct = input.look.is_some();
            if let Some(look) = input.look {
                self.view_aim_origin_offset = look
                    .aim_origin_offset
                    .filter(|offset| offset.x.is_finite() && offset.y.is_finite())
                    .unwrap_or(Vec2::new(0.0, PLAYER_EYE_HEIGHT));
                let (min_pitch, max_pitch) = look
                    .pitch_limits
                    .filter(|(lo, hi)| lo.is_finite() && hi.is_finite() && lo <= hi)
                    .unwrap_or((-1.35, 1.35));
                let delta = look.delta + look.stick * (2.5 * DT);
                if delta.x.is_finite() && delta.y.is_finite() {
                    self.player_body.heading += delta.x;
                    self.view_pitch = (self.view_pitch + delta.y).clamp(min_pitch, max_pitch);
                    self.player.facing = Vec2::new(
                        self.player_body.heading.cos(),
                        self.player_body.heading.sin(),
                    );
                    self.aim_explicit = true;
                }
            }
        }
        // 3. Route movement by the authoritative mode at the start of the tick.
        let ridden_vehicle = self.vehicles.mounted();
        if start_mode == ControlMode::Motorcycle {
            self.step_mounted_movement(input.ride);
        } else {
            self.step_player_movement(input);
        }
        self.step_unmounted_vehicles(ridden_vehicle);
        let focus = self.player_tile().pos();
        if let Stage::County(county) = &mut self.stage {
            let version = county.terrain_version();
            county.sync_active_window(&self.world, focus, &mut self.monsters);
            county.step_distant_road_packs();
            if version != county.terrain_version() {
                self.sync_county_blueprint_props();
                self.sync_county_blueprint_readables();
            }
        }

        self.sync_county_forts(focus);
        self.sync_county_siege_presence();
        self.sync_robot_region();

        // 4. On-foot aim / facing update (right-stick retains facing on release).
        // Vehicle heading is authoritative while mounted; carried look input is ignored.
        if start_mode == ControlMode::OnFoot {
            let aim_raw = input.aim.filter(|aim| {
                let len_sq = aim.length_squared();
                len_sq.is_finite() && len_sq > AIM_DEADZONE * AIM_DEADZONE
            });
            if input.look.is_some() {
                // Look input already applied before movement.
            } else if let Some(aim) = aim_raw {
                let aim = aim.normalized();
                self.player.facing = aim;
                self.player_body.heading = aim.y.atan2(aim.x);
                self.aim_explicit = true;
            } else if !self.aim_explicit {
                let move_len_sq = input.movement.length_squared();
                if move_len_sq.is_finite() && move_len_sq > PLAYER_DEADZONE * PLAYER_DEADZONE {
                    let mv = input.movement.normalized();
                    self.player.facing = mv;
                    self.player_body.heading = mv.y.atan2(mv.x);
                }
            }
        }

        // 5. Contextual interaction. Mounted ticks accept only dismount; on-foot
        // ticks keep the existing cache/door/window/stair priority and then bikes.
        self.clear_stale_fort_offer();
        if input.interact {
            self.resolve_interact(vehicle_interactions);
        }
        self.hail_from_county_fort();

        let mech_bodies: Vec<_> = self.mechs.targets(&self.stage).map(actors::CombatTarget::movement_obstacle).collect();
        if let Stage::County(county) = &mut self.stage {
            let scavenger_hazards = self
                .elements
                .heated_tiles(elements::MIN_REACTIVE_HEAT)
                .into_iter()
                .map(|(tile, _)| tile)
                .collect();
            let scavenger_bodies: Vec<_> = [Some(BodyObstacle {
                foot: self.player_body.position,
                shape: PLAYER_SHAPE,
            }), actors::CombatTarget::robot(&self.robot).map(actors::CombatTarget::movement_obstacle)]
                .into_iter()
                .flatten()
                .chain(self.monsters.iter().filter(|monster| monster.is_alive()).map(|monster| BodyObstacle {
                    foot: monster.resolved_body(county.as_ref()).position,
                    ..monster.movement_obstacle()
                }))
                .chain(mech_bodies)
                .collect();
            let fixtures = FixtureColliders {
                anchors: &self.prop_anchors,
                index: &self.prop_index,
                hp: &self.prop_hp,
            };
            let (doors, close_requests) = county.step_scavengers_with_bodies(
                &self.world, focus, self.tick, &scavenger_hazards, &scavenger_bodies, &self.monsters, Some(fixtures),
            );
            for at in doors {
                let (z, _, _) = resolve_tile_support(county.as_ref(), at);
                self.events.push(ActionEvent::ScavengerDoorToggled { at, pos: at.center().extend(z), opened: true });
                self.noises.push(NoiseEvent { origin: at.center(), origin_z: z, floor: at.floor, radius: 3.0, priority: 2, kind: NoiseKind::DoorToggle });
            }
            for at in close_requests {
                let group = self.door_group_tiles(at);
                let blocked = group.iter().any(|tile| {
                    self.actor_overlaps_tile(self.player.position, self.player.floor, PLAYER_RADIUS, *tile)
                        || self.monsters.iter().any(|m| m.is_alive() && self.actor_overlaps_tile(m.pos, m.floor, m.radius(), *tile))
                        || self.robot.view().active && self.actor_overlaps_tile(self.robot.view().pose.position, self.robot.view().pose.floor, PLAYER_RADIUS, *tile)
                        || match &self.stage {
                            Stage::County(county) => county.local_scavengers(self.player.position).iter().any(|person| person.pose.floor == tile.floor && person.pose.position.distance(tile.center()) < 2.0),
                            _ => false,
                        }
                });
                if blocked || !matches!(self.stage.tile_kind(at), TileKind::Door { open: true, .. } | TileKind::GarageDoor { open: true, .. }) { continue; }
                for part in group { self.stage.toggle_door(part); }
                let (z, _, _) = resolve_tile_support(&self.stage, at);
                self.events.push(ActionEvent::ScavengerDoorToggled { at, pos: at.center().extend(z), opened: false });
                self.noises.push(NoiseEvent { origin: at.center(), origin_z: z, floor: at.floor, radius: 3.0, priority: 2, kind: NoiseKind::DoorToggle });
            }
        }

        let ev_combat_start = self.events.len();
        self.step_mechs();
        self.step_scavenger_combat();

        let mut projectile_humans: Vec<_> = match &self.stage {
            Stage::County(county) => county.local_scavengers(self.player.position).into_iter().map(|person| {
                actors::CombatTarget::scavenger(person.id, person.pose, person.pose.position.extend(person.base_z))
            }).collect(),
            _ => Vec::new(),
        };
        projectile_humans.extend(self.mechs.targets(&self.stage));
        // 6. Firing / melee swing. A mode change in this tick suppresses carried fire.
        if start_mode == ControlMode::OnFoot
            && self.control_mode() == ControlMode::OnFoot
            && input.fire
        {
            let direct_aim = self.direct_aim();
            let mut combat = StageWithProps {
                stage: &mut self.stage,
                anchors: &self.prop_anchors,
                index: &self.prop_index,
                hp: &mut self.prop_hp,
                terrain_version: &mut self.prop_revision,
            };
            weapons::player_fire_with_humans(
                &mut combat,
                &mut self.inventory,
                self.player,
                self.player_body,
                direct_aim,
                &mut self.monsters,
                &mut self.projectiles,
                &mut self.next_proj_id,
                self.seed,
                self.tick,
                &mut self.events,
                &mut self.noises,
                &projectile_humans,
            );
        }

        // 7. Advance active rockets and shooter bolts on every path.
        let mut combat = StageWithProps {
            stage: &mut self.stage,
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &mut self.prop_hp,
            terrain_version: &mut self.prop_revision,
        };
        let mut blast_impulse = Vec3::ZERO;
        weapons::step_projectiles_with_humans(
            &mut combat,
            &mut self.projectiles,
            self.player,
            self.player_body,
            PLAYER_RADIUS,
            &mut self.health,
            &mut self.hurt_iframes,
            &mut self.player_knockback,
            &mut blast_impulse,
            &mut self.monsters,
            &mut self.events,
            &mut self.noises,
            self.robot_enabled.then_some(&mut self.robot),
            &projectile_humans,
        );
        self.player_body.velocity += blast_impulse;
        if blast_impulse.z > 0.0 && self.player_body.motion.is_grounded() {
            self.player_body.motion = MotionState::Airborne;
        }

        // 8. Resolve any structural overhang collapses caused by breaching.
        self.process_collapses();

        // 9. Propagate player/combat noises to monsters.
        let combat = StageWithProps {
            stage: &mut self.stage,
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &mut self.prop_hp,
            terrain_version: &mut self.prop_revision,
        };
        propagate_noise(&combat, &mut self.monsters, &self.noises, &mut self.events);

        self.ai.human_targets = match &self.stage {
            Stage::County(county) => county.local_scavengers(self.player.position).into_iter().map(|person| {
                actors::CombatTarget::scavenger(person.id, person.pose, person.pose.position.extend(person.base_z))
            }).collect(),
            _ => Vec::new(),
        };
        self.ai.human_targets.extend(self.mechs.targets(&self.stage));
        let npc_damage_start = ev_combat_start;
        // 10. Advance sight/sound-reactive AI, 3D pathfinding, and monster attacks.
        let mut combat = StageWithProps {
            stage: &mut self.stage,
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &mut self.prop_hp,
            terrain_version: &mut self.prop_revision,
        };
        if self.robot_enabled
            && let Some(intent) = self.robot.step_with_bodies(
                &combat,
                &mut self.ai.pathfinder,
                self.player,
                self.player_body,
                &self.monsters,
                &self.noises,
                self.seed,
                self.tick,
                &self.ai.human_targets,
            )
            && let Some(target) = self
                .monsters
                .iter_mut()
                .find(|monster| monster.id == intent.target)
        {
            damage_monster(
                target,
                intent.damage,
                intent.impulse,
                6,
                false,
                &mut self.events,
            );
        }
        self.ai.step_monsters_3d(
            &mut combat,
            &mut self.monsters,
            self.player,
            self.player_body,
            PLAYER_RADIUS,
            self.quiet_walking,
            &mut self.health,
            &mut self.hurt_iframes,
            &mut self.player_knockback,
            &mut self.projectiles,
            &mut self.next_proj_id,
            self.seed,
            self.tick,
            &mut self.events,
            &mut self.noises,
            self.robot_enabled.then_some(&mut self.robot),
        );

        // Any collapses from monster/bloater destruction.
        self.process_collapses();

        // Record any newly detonated blasts for 3D renderers.
        for ev in &self.events[ev_combat_start..] {
            match *ev {
                ActionEvent::RocketBlast { at, floor, radius }
                | ActionEvent::FuelPumpBlast { at, floor, radius }
                | ActionEvent::MechBlast { at, floor, radius, .. } => {
                    self.elements.deposit(
                        Tile3D::from_vec2(at.xy(), floor),
                        ROCKET_HEAT_PULSE,
                        elements::ElementKind::Heat,
                    );
                    let id = self.next_blast_id;
                    self.next_blast_id = self.next_blast_id.wrapping_add(1);
                    self.active_blasts.push(ActiveBlast {
                        id,
                        kind: BlastKind::Rocket,
                        position: at,
                        floor,
                        radius,
                        age_ticks: 0,
                        total_ticks: 23,
                    });
                }
                ActionEvent::BloaterBurst {
                    at, floor, radius, ..
                } => {
                    let id = self.next_blast_id;
                    self.next_blast_id = self.next_blast_id.wrapping_add(1);
                    self.active_blasts.push(ActiveBlast {
                        id,
                        kind: BlastKind::BloaterCaustic,
                        position: at,
                        floor,
                        radius,
                        age_ticks: 0,
                        total_ticks: 20,
                    });
                }
                _ => {}
            }
        }

        let flame_pulses: Vec<_> = self.events[ev_combat_start..]
            .iter()
            .filter_map(|event| {
                match *event {
                    ActionEvent::Flame { from, to, floor } => Some((from, to, floor, None)),
                    ActionEvent::ScavengerFlame { from, to, floor, emitter, .. } => Some((from, to, floor, Some(emitter))),
                    ActionEvent::MechShot { weapon: MechWeapon::Flamethrower, from, to, floor, .. } => Some((from, to, floor, Some(from))),
                    _ => None,
                }
            })
            .collect();
        for (from, to, floor, emitter) in flame_pulses {
            if let Some(emitter) = emitter {
                self.apply_flame_from_caster(from, to, floor, emitter, floor);
            } else {
                self.apply_elemental_flame(from, to, floor);
            }
        }
        self.step_elemental_targets();
        self.step_elemental_releases();
        self.process_collapses();

        // Apply each committed hit and area blast once to stable human identities.
        let mut human_damage = Vec::new();
        for event in &self.events[npc_damage_start..] {
            match *event {
                ActionEvent::ScavengerHurt { id, damage } => human_damage.push((id, damage)),
                ActionEvent::RocketBlast { at, radius, .. } | ActionEvent::FuelPumpBlast { at, radius, .. }
                | ActionEvent::MechBlast { at, radius, .. }
                | ActionEvent::BloaterBurst { at, radius, .. } => {
                    let core = if matches!(event, ActionEvent::BloaterBurst { .. }) { ai::BLOATER_BURST_CORE_RADIUS } else { weapons::ROCKET_SELF_CORE_RADIUS };
                    for person in &projectile_humans {
                        let z = at.z.clamp(person.foot.z + 0.15, person.foot.z + PLAYER_SHAPE.height - 0.15);
                        let point = person.foot.with_z(z);
                        let distance = at.distance(point);
                        if distance <= radius && !weapons::is_blast_occluded_3d(&self.stage, at, point) {
                            if let ActorId::Scavenger(id) = person.id {
                                human_damage.push((id, if distance <= core { 2 } else { 1 }));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Stage::County(county) = &mut self.stage {
            for (id, damage) in human_damage { county.damage_scavenger(id, damage); }
        }

        self.apply_mech_damage(npc_damage_start, &projectile_humans);

        // 11. Compact dead (non-swelling) monsters, step active siege, and check outcome.
        if let Stage::County(county) = &mut self.stage {
            county.record_road_pack_losses(&self.monsters);
            for monster in self
                .monsters
                .iter()
                .filter(|monster| !monster.is_alive() && !monster.is_swelling())
            {
                county.drop_infected_ammo(self.seed, monster, |tile| {
                    self.prop_index.by_tile.get(&tile).is_some_and(|&slot| {
                        self.prop_hp.get(&self.prop_anchors[slot].anchor_uid) != Some(&0)
                    })
                });
            }
        }
        self.monsters.retain(|m| m.is_alive() || m.is_swelling());

        if self.health > 0 {
            self.step_siege();
            self.step_county_siege();
        }

        let objective_complete = self.objective.as_mut().is_some_and(|objective| {
            objective.settled(self.player, &self.monsters, |uid| {
                self.prop_hp.get(&uid) == Some(&0)
            })
        });
        let siege_victory = self.siege.as_ref().is_some_and(SiegeController::is_victory);

        if self.health == 0 {
            self.outcome = ActionOutcome::Dead;
            self.events.push(ActionEvent::Died);
        } else if objective_complete || siege_victory {
            self.outcome = ActionOutcome::Won;
            self.events.push(ActionEvent::Won);
        }

        // 12. Update room-based LOS visibility.
        self.stage
            .update_visibility(self.player.position, self.player.floor);
    }

    fn step_siege(&mut self) {
        let (Some(siege), Some(layout), Stage::County(county)) =
            (&mut self.siege, &self.fort_layout, &mut self.stage)
        else {
            return;
        };
        siege.step(
            layout,
            county,
            &mut self.monsters,
            &mut self.mechs,
            self.player,
            self.tick,
        );
    }

    fn step_scavenger_combat(&mut self) {
        let people = match &self.stage {
            Stage::County(county) => county.local_scavengers(self.player.position),
            _ => return,
        };
        const MAX_COMBAT_CANDIDATES: usize = 12;
        const AXE_MAX_DZ: f32 = 0.78;
        const FLAME_MAX_DZ: f32 = 0.90;
        const WEAPON_PRIORITY: [Weapon; Weapon::COUNT] = [
            Weapon::AssaultRifle,
            Weapon::Pistol,
            Weapon::Shotgun,
            Weapon::Flamethrower,
            Weapon::RocketLauncher,
            Weapon::Axe,
        ];
        const FIREARM_RELOAD_ORDER: [Weapon; 5] = [
            Weapon::AssaultRifle,
            Weapon::Pistol,
            Weapon::Shotgun,
            Weapon::Flamethrower,
            Weapon::RocketLauncher,
        ];
        let max_scan_range =
            weapon_spec(Weapon::RocketLauncher).range + weapons::UPPER_WINDOW_EXTRA_RANGE + 0.6;
        let max_scan_range_sq = max_scan_range * max_scan_range;

        let mech_targets: Vec<_> = self.mechs.targets(&self.stage).collect();
        for person in &people {
            let mut inventory = person.inventory.clone();
            let mut hp = person.hp;
            let mut local_events = Vec::new();
            inventory.tick_timers(&mut local_events);
            if hp <= SCAVENGER_HEAL_HP_THRESHOLD {
                inventory.try_use_medkit_3d(
                    &mut hp,
                    6,
                    person.pose.position.extend(person.base_z),
                    person.pose.floor,
                    &mut local_events,
                    &mut self.noises,
                );
            }
            weapons::append_scavenger_events(
                person.id,
                person.pose.position.extend(person.base_z),
                local_events,
                &mut self.events,
            );

            let mut neutrals = Vec::with_capacity(people.len() + 2);
            neutrals.push(actors::CombatTarget::player(
                self.player,
                self.player_body.position,
                PLAYER_SHAPE.radius,
            ));
            neutrals.extend(
                people
                    .iter()
                    .filter(|other| other.id != person.id)
                    .map(|other| {
                        actors::CombatTarget::scavenger(
                            other.id,
                            other.pose,
                            other.pose.position.extend(other.base_z),
                        )
                    }),
            );
            if let Some(robot) = actors::CombatTarget::robot(&self.robot) {
                neutrals.push(robot);
            }

            let person_foot3 = person.pose.position.extend(person.base_z);
            let scan_origin = person_foot3.with_z(person.base_z + WEAPON_MUZZLE_HEIGHT);
            let mut candidates: Vec<_> = self.monsters.iter()
                .filter(|monster| monster.is_targetable())
                .map(actors::CombatTarget::infected)
                .chain(mech_targets.iter().copied())
                .filter_map(|target| {
                    let point = target.foot + Vec3::Z * (target.shape.height * 0.5);
                    let distance = (point - scan_origin).length_squared();
                    (distance <= max_scan_range_sq).then_some((distance, target, point))
                }).collect();
            candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
            candidates.truncate(MAX_COMBAT_CANDIDATES);

            let mut chosen: Option<(Option<Weapon>, Vec2, f32, Vec3)> = None;
            for &(_, target, target_point) in &candidates {
                let downward_from_upper =
                    person.pose.floor > 0 && target_point.z < person.base_z - 0.30;
                let muzzle_height = if downward_from_upper {
                    weapons::UPPER_LEDGE_MUZZLE_HEIGHT
                } else {
                    WEAPON_MUZZLE_HEIGHT
                };
                let muzzle = person_foot3.with_z(person.base_z + muzzle_height);
                let aim = target_point - muzzle;
                let dist3 = aim.length();
                if dist3 <= 0.01 {
                    continue;
                }
                let aim_dir3 = aim * (1.0 / dist3);
                let horiz = target.pose.position - person.pose.position;
                let direction = if horiz.length_squared() > 1e-6 {
                    horiz.normalized()
                } else {
                    person.pose.facing.normalized()
                };
                let dz_feet = if matches!(target.id, ActorId::Mech(_)) {
                    let nearest = person.base_z.clamp(target.foot.z, target.foot.z + target.shape.height);
                    (person.base_z - nearest).abs()
                } else {
                    (target.foot.z - person.base_z).abs()
                };
                let check_dist = (dist3 - target.shape.radius - 0.04).max(0.02);

                // Predict against the same supported 3D bodies used by shot resolution.
                if weapons::human_segment_hit(&neutrals, muzzle, target_point, 0.0).is_some() {
                    continue;
                }

                let mut los_clear: Option<bool> = None;
                let mut default_clear: Option<bool> = None;
                let check_los = |cache: &mut Option<bool>| -> bool {
                    *cache.get_or_insert_with(|| {
                        self.stage
                            .raycast_filtered(
                                Ray3::new(muzzle, aim_dir3),
                                check_dist,
                                QueryFilter::LINE_OF_SIGHT,
                            )
                            .is_none()
                    })
                };
                let check_default = |cache: &mut Option<bool>| -> bool {
                    *cache.get_or_insert_with(|| {
                        self.stage
                            .raycast(Ray3::new(muzzle, aim_dir3), check_dist)
                            .is_none()
                    })
                };

                let mut picked_weapon: Option<Weapon> = None;
                for w in WEAPON_PRIORITY {
                    if !inventory.has_weapon(w) {
                        continue;
                    }
                    if w != Weapon::Axe
                        && inventory.mag[w.slot()] == 0
                        && inventory.reserve[w.slot()] == 0
                    {
                        continue;
                    }
                    let spec = weapon_spec(w);
                    let extra_range = if downward_from_upper
                        && matches!(
                            w,
                            Weapon::Pistol
                                | Weapon::Shotgun
                                | Weapon::AssaultRifle
                                | Weapon::RocketLauncher
                        ) {
                        weapons::UPPER_WINDOW_EXTRA_RANGE
                    } else {
                        0.0
                    };
                    let mech_melee_reach = if w == Weapon::Axe && matches!(target.id, ActorId::Mech(_)) {
                        target.shape.radius
                    } else {
                        0.0
                    };
                    if dist3 > spec.range + extra_range + mech_melee_reach {
                        continue;
                    }
                    match w {
                        Weapon::Axe => {
                            if dz_feet > AXE_MAX_DZ || !check_default(&mut default_clear) {
                                continue;
                            }
                        }
                        Weapon::Flamethrower => {
                            if dz_feet > FLAME_MAX_DZ {
                                continue;
                            }
                            // The stream heats an area beyond the chosen infected, so also
                            // check its full reach and width before committing fuel.
                            let end = muzzle + aim_dir3 * spec.range;
                            if weapons::human_segment_hit(&neutrals, muzzle, end, 0.8).is_some()
                                || !check_default(&mut default_clear)
                            {
                                continue;
                            }
                        }
                        Weapon::RocketLauncher => {
                            let blast = weapons::ROCKET_BLAST_RADIUS + 1.0;
                            let danger_close = person_foot3.distance(target_point) < blast
                                || neutrals.iter().any(|other| {
                                    let closest_z = target_point
                                        .z
                                        .clamp(other.foot.z, other.foot.z + other.shape.height);
                                    let closest = other.foot.xy().extend(closest_z);
                                    closest.distance(target_point) < blast + other.shape.radius
                                });
                            if danger_close || !check_default(&mut default_clear) {
                                continue;
                            }
                        }
                        Weapon::Pistol | Weapon::Shotgun | Weapon::AssaultRifle => {
                            if !check_los(&mut los_clear) {
                                continue;
                            }
                        }
                    }
                    picked_weapon = Some(w);
                    break;
                }

                if let Some(w) = picked_weapon {
                    chosen = Some((Some(w), direction, muzzle_height, aim_dir3));
                    break;
                }

                if dist3 <= weapons::UNARMED_SHOVE_RANGE
                    && dz_feet <= AXE_MAX_DZ
                    && check_default(&mut default_clear)
                {
                    let no_usable_weapon = !WEAPON_PRIORITY.iter().any(|&w| {
                        inventory.has_weapon(w)
                            && (w == Weapon::Axe
                                || inventory.mag[w.slot()] > 0
                                || inventory.reserve[w.slot()] > 0)
                    });
                    if no_usable_weapon {
                        chosen = Some((None, direction, muzzle_height, aim_dir3));
                        break;
                    }
                }
            }

            if let Some((weapon_opt, direction, muzzle_height, aim_dir3)) = chosen
                && let Stage::County(county) = &mut self.stage
                && county.turn_scavenger_to_aim(person.id, self.tick, direction)
            {
                if let Some(w) = weapon_opt {
                    inventory.select_weapon(w, &mut Vec::new());
                } else {
                    inventory.equipped = None;
                    inventory.reload = None;
                }
                let pose = Pose {
                    facing: direction,
                    ..person.pose
                };
                let (_, support, _) =
                    resolve_actor_support(&self.stage, pose.position, pose.floor);
                let body =
                    BodyState::from_pose_2d(pose.position, direction, person.base_z, support);
                let mut combat = StageWithProps {
                    stage: &mut self.stage,
                    anchors: &self.prop_anchors,
                    index: &self.prop_index,
                    hp: &mut self.prop_hp,
                    terrain_version: &mut self.prop_revision,
                };
                neutrals.extend(&mech_targets);
                let cooldown_before = inventory.fire_cooldown;
                weapons::scavenger_fire_3d(
                    person.id,
                    &mut combat,
                    &mut inventory,
                    pose,
                    body,
                    muzzle_height,
                    aim_dir3,
                    &neutrals,
                    &mut self.monsters,
                    &mut self.projectiles,
                    &mut self.next_proj_id,
                    self.seed,
                    self.tick,
                    &mut self.events,
                    &mut self.noises,
                );
                if cooldown_before == 0 && inventory.fire_cooldown > 0 {
                    if let Stage::County(county) = &mut self.stage {
                        county.mark_scavenger_firing(person.id, self.tick);
                        if inventory.equipped == Some(Weapon::Flamethrower) {
                            county.mark_scavenger_flame(person.id, self.tick);
                        }
                    }
                }
            } else if chosen.is_none() {
                if inventory.equipped.is_some_and(|w| {
                    w != Weapon::Axe
                        && inventory.mag[w.slot()] == 0
                        && inventory.reserve[w.slot()] == 0
                }) {
                    if inventory.has_weapon(Weapon::Axe) {
                        inventory.select_weapon(Weapon::Axe, &mut Vec::new());
                    } else {
                        inventory.equipped = None;
                        inventory.reload = None;
                    }
                }
                // Top off any partially spent firearm with reserve ammo during lulls.
                if inventory.reload.is_none() {
                    let mut reload_events = Vec::new();
                    if inventory.can_reload() {
                        inventory.try_start_reload(&mut reload_events);
                    } else if let Some(w) = FIREARM_RELOAD_ORDER.into_iter().find(|&w| {
                        inventory.has_weapon(w)
                            && inventory.mag[w.slot()] < weapon_spec(w).mag_capacity
                            && inventory.reserve[w.slot()] > 0
                    }) {
                        inventory.select_weapon(w, &mut Vec::new());
                        inventory.try_start_reload(&mut reload_events);
                    }
                    weapons::append_scavenger_events(
                        person.id,
                        person_foot3,
                        reload_events,
                        &mut self.events,
                    );
                }
            }
            if let Stage::County(county) = &mut self.stage {
                county.with_scavenger_state(person.id, |health, held| {
                    *health = hp;
                    *held = inventory;
                });
            }
        }
    }

    fn vehicle_contact_bodies(&self) -> Vec<VehicleContactBody> {
        self.monsters
            .iter()
            .filter(|m| m.alive && m.floor == 0)
            .map(|m| {
                let spec = m.spec();
                VehicleContactBody {
                    id: m.id.0 as u64,
                    bounds: Aabb3::from_center_half_extents(
                        m.body.position + Vec3::new(0.0, 0.0, spec.height * 0.5),
                        Vec3::new(spec.radius, spec.radius, spec.height * 0.5),
                    ),
                }
            })
            .collect()
    }

    fn step_mounted_movement(&mut self, ride: Option<RideInput>) {
        let Some(id) = self.vehicles.mounted() else {
            return;
        };
        let input = match ride {
            Some(RideInput::Motorcycle(input)) => Some(input),
            None => Some(MotorcycleInput::default()),
        };
        let tuning = MotorcycleTuning::default();
        let contacts = self.vehicle_contact_bodies();
        let (body, step, phase, condition) = {
            let stage = &self.stage;
            let Some(bike) = self.vehicles.motorcycle_mut(id) else {
                return;
            };
            let step = step_motorcycle(bike, input, stage, &contacts, &tuning);
            (bike.body, step, bike.phase, bike.condition)
        };
        if let Some(kind) = step.wipeout {
            self.events.push(ActionEvent::VehicleCrash {
                id,
                at: body.position,
                kind: kind.into(),
            });
            self.vehicles.set_mounted(None);
            if kind == vehicles::MotorcycleWipeout::HighSpeedEjection {
                self.events.push(ActionEvent::VehicleSkidStarted {
                    id,
                    at: body.position,
                    velocity: body.velocity,
                });
                let landing_speed = step.landing_impact.map_or(0.0, |(speed, _)| speed);
                let damage = if step.pre_impact_speed.max(landing_speed) > 16.0 {
                    2
                } else {
                    1
                };
                self.health = self.health.saturating_sub(damage);
                self.hurt_iframes = 24;
                self.events.push(ActionEvent::PlayerHurt {
                    at: body.position,
                    floor: 0,
                    damage,
                    remaining_hp: self.health,
                    from: body.position - body.velocity * 0.04,
                });
                self.drop_recovery_ticks = 45;
                self.player_knockback = if step.impact && body.velocity.xy().length() < 2.0 {
                    -body.facing_xy() * step.pre_impact_speed * 0.25
                } else {
                    body.velocity.xy() * 0.55
                };
            } else {
                self.drop_recovery_ticks = 24;
                self.player_knockback = body.velocity.xy() * 0.1;
            }
        }
        if phase == MotorcyclePhase::Skidding && condition == 0 {
            self.vehicles.set_mounted(None);
        }
        let mut target = None;
        if let Some(target_id) = step.contact_target {
            if let Some(monster) = self
                .monsters
                .iter_mut()
                .find(|m| m.id.0 as u64 == target_id)
            {
                let damage = (step.pre_impact_speed / 3.0).round().clamp(1.0, 5.0) as u8;
                let dir = body.velocity.xy().normalized();
                let _ = damage_monster(monster, damage, dir * 5.0, 16, false, &mut self.events);
                target = Some(monster.id);
            }
        }
        if step.impact {
            if target.is_none() {
                self.apply_vehicle_terrain_damage(body, step.pre_impact_speed);
            }
            let damage = (step.pre_impact_speed * 0.7).round().clamp(1.0, 18.0) as u8;
            self.events.push(ActionEvent::VehicleImpact {
                id,
                at: body.position,
                target,
                speed: step.pre_impact_speed,
                damage,
            });
        }
        self.emit_motorcycle_landing(id, body.position, step.landing_impact);
        self.player.position = body.position.xy();
        self.player.floor = 0;
        self.player.facing = body.facing_xy();
        self.player_body = body;
        self.quiet_walking = false;
        if step.wipeout.is_none() {
            self.player_knockback = Vec2::ZERO;
        }
        self.aim_explicit = false;
    }

    fn apply_vehicle_terrain_damage(&mut self, body: BodyState, speed: f32) {
        let direction = if body.velocity.xy().length_squared() > 0.04 {
            body.velocity.xy().normalized()
        } else {
            body.facing_xy()
        };
        let tile = Tile3D::from_vec2(body.position.xy() + direction * 0.70, 0);
        let Some(result) = self.damage_tile(tile, DamageKind::VehicleImpact) else {
            return;
        };
        if !result.damaged {
            return;
        }
        let hit_pos = tile.center().extend(body.position.z + 0.45);
        self.events.push(ActionEvent::MaterialHit {
            at: tile,
            hit_pos,
            hit_normal: (-direction).extend(0.0),
            material: result.material,
            destroyed: result.destroyed,
            light_changed: result.light_changed,
        });
        if result.sound_radius > 0.0 {
            self.noises.push(NoiseEvent {
                origin: tile.center(),
                origin_z: body.position.z,
                floor: 0,
                radius: result.sound_radius.max(speed * 0.6),
                priority: 2,
                kind: NoiseKind::PropBreak,
            });
        }
    }

    fn emit_motorcycle_landing(&mut self, id: VehicleId, at: Vec3, impact: Option<(f32, u8)>) {
        if let Some((speed, damage)) = impact {
            self.events.push(ActionEvent::VehicleImpact {
                id,
                at,
                target: None,
                speed,
                damage,
            });
        }
    }

    fn step_unmounted_vehicles(&mut self, ridden_vehicle: Option<VehicleId>) {
        let ids: Vec<_> = self
            .vehicles
            .iter()
            .filter_map(|(id, v)| {
                (Some(id) != ridden_vehicle
                    && Some(id) != self.vehicles.mounted()
                    && v.motorcycle().is_some_and(|b| {
                        !b.is_stopped() || !b.body.motion.is_grounded() || b.recovery_ticks > 0
                    }))
                .then_some(id)
            })
            .collect();
        let tuning = MotorcycleTuning::default();
        for id in ids {
            let contacts = self.vehicle_contact_bodies();
            let (step, body) = {
                let Some(bike) = self.vehicles.motorcycle_mut(id) else {
                    continue;
                };
                let step = step_motorcycle(bike, None, &self.stage, &contacts, &tuning);
                (step, bike.body)
            };
            self.emit_motorcycle_landing(id, body.position, step.landing_impact);
            if step.impact {
                let mut target = None;
                if let Some(target_id) = step.contact_target
                    && let Some(monster) = self
                        .monsters
                        .iter_mut()
                        .find(|m| m.id.0 as u64 == target_id)
                {
                    let damage = (step.pre_impact_speed / 3.0).round().clamp(1.0, 5.0) as u8;
                    let dir = body.velocity.xy().normalized();
                    let _ = damage_monster(monster, damage, dir * 5.0, 16, false, &mut self.events);
                    target = Some(monster.id);
                }
                if target.is_none() {
                    self.apply_vehicle_terrain_damage(body, step.pre_impact_speed);
                }
                let damage = if target.is_some() {
                    (step.pre_impact_speed * 0.45).round().clamp(1.0, 14.0) as u8
                } else {
                    (step.pre_impact_speed * 0.7).round().clamp(1.0, 18.0) as u8
                };
                self.events.push(ActionEvent::VehicleImpact {
                    id,
                    at: body.position,
                    target,
                    speed: step.pre_impact_speed,
                    damage,
                });
            }
        }
    }

    fn sync_mounted_pose(&mut self, id: VehicleId) {
        let Some(body) = self.vehicles.motorcycle(id).map(|bike| bike.body) else {
            return;
        };
        self.player.position = body.position.xy();
        self.player.floor = 0;
        self.player.facing = body.facing_xy();
        self.player_body = body;
    }

    fn mount_candidate(&self) -> Option<VehicleId> {
        if self.control_mode() != ControlMode::OnFoot
            || self.player.floor != 0
            || self.is_recovering_from_vehicle_crash()
        {
            return None;
        }
        let eye = self.player_eye_position();
        let mut best: Option<(f32, VehicleId)> = None;
        for (id, state) in self.vehicles.iter() {
            let Some(bike) = state.motorcycle() else {
                continue;
            };
            if !bike.is_operable()
                || !bike.body.motion.is_grounded()
                || !matches!(
                    bike.phase,
                    MotorcyclePhase::Parked | MotorcyclePhase::Rolling | MotorcyclePhase::Skidding
                )
            {
                continue;
            }
            let d = bike.body.position.xy().distance(self.player.position);
            if d > 1.35 || (bike.body.position.z - self.player_body.position.z).abs() > 0.75 {
                continue;
            }
            let seat = bike.body.position.with_z(bike.body.position.z + 0.55);
            if let Some((ray, dist)) = Ray3::from_points(eye, seat)
                && dist > 0.1
                && self
                    .spatial()
                    .raycast_filtered(ray, dist - 0.08, QueryFilter::LINE_OF_SIGHT)
                    .is_some()
            {
                continue;
            }
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, id));
            }
        }
        best.map(|(_, id)| id)
    }

    fn dismount_candidate(&self) -> Option<VehicleId> {
        if self.control_mode() != ControlMode::Motorcycle {
            return None;
        }
        let id = self.vehicles.mounted()?;
        let bike = self.vehicles.motorcycle(id)?;
        if !bike.body.motion.is_grounded() {
            return None;
        }
        self.dismount_spot(id).map(|_| id)
    }

    fn right_bike_candidate(&self) -> Option<VehicleId> {
        if self.control_mode() != ControlMode::OnFoot || self.player.floor != 0 {
            return None;
        }
        let mut best: Option<(f32, VehicleId)> = None;
        for (id, state) in self.vehicles.iter() {
            let Some(bike) = state.motorcycle() else {
                continue;
            };
            if bike.phase != MotorcyclePhase::Tipped
                || !bike.is_operable()
                || !bike.body.motion.is_grounded()
            {
                continue;
            }
            if bike.recovery_ticks > 0 {
                continue;
            }
            let d = bike.body.position.xy().distance(self.player.position);
            if d <= 1.35 && (bike.body.position.z - self.player_body.position.z).abs() <= 0.75 {
                if best.is_none_or(|(bd, _)| d < bd) {
                    best = Some((d, id));
                }
            }
        }
        best.map(|(_, id)| id)
    }

    fn dismount_spot(&self, id: VehicleId) -> Option<(Vec2, f32, crate::spatial::SupportId)> {
        let bike = self.vehicles.motorcycle(id)?;
        let center = bike.body.position.xy();
        let forward = bike.body.facing_xy();
        let right = Vec2::new(-forward.y, forward.x);
        for offset in [right, -right, -forward] {
            let spot = center + offset * 0.9;
            if !self.stage.circle_walkable(spot, 0, PLAYER_RADIUS, false) {
                continue;
            }
            let (z, support, surface) = resolve_actor_support(&self.stage, spot, 0);
            if surface == Surface::Water {
                continue;
            }
            if (z - bike.body.position.z).abs() > 0.45 {
                continue;
            }
            return Some((spot, z, support));
        }
        None
    }

    fn try_mount(&mut self, id: VehicleId) {
        if self.control_mode() != ControlMode::OnFoot || self.mount_candidate() != Some(id) {
            return;
        }
        if self.vehicles.motorcycle(id).is_none() {
            return;
        }
        self.vehicles.set_mounted(Some(id));
        if let Some(bike) = self.vehicles.motorcycle_mut(id) {
            bike.begin_ride();
        }
        self.sync_mounted_pose(id);
        self.fall_peak_z = None;
        self.player_knockback = Vec2::ZERO;
        self.drop_recovery_ticks = 0;
        self.aim_explicit = false;
        self.quiet_walking = false;
    }

    fn try_dismount(&mut self, id: VehicleId) {
        if self.dismount_candidate() != Some(id) {
            return;
        }
        let Some((spot, z, support)) = self.dismount_spot(id) else {
            return;
        };
        let moving = self
            .vehicles
            .motorcycle(id)
            .is_some_and(|bike| !bike.is_stopped());
        let facing = self.player.facing;
        self.vehicles.set_mounted(None);
        if let Some(bike) = self.vehicles.motorcycle_mut(id) {
            if moving {
                bike.release_rider();
            } else {
                bike.set_parked();
            }
        }
        self.player.position = spot;
        self.player.floor = 0;
        self.player_body = BodyState::from_pose_2d(spot, facing, z, support);
        self.fall_peak_z = None;
        self.player_knockback = Vec2::ZERO;
        self.drop_recovery_ticks = 0;
        self.aim_explicit = false;
    }

    fn try_right_bike(&mut self, id: VehicleId) {
        if self.right_bike_candidate() != Some(id) {
            return;
        }
        if let Some(bike) = self.vehicles.motorcycle_mut(id) {
            bike.phase = MotorcyclePhase::Parked;
            bike.body.velocity = Vec3::ZERO;
            bike.body.pitch = 0.0;
            bike.body.roll = 0.0;
            bike.steer_angle = 0.0;
            bike.rider_lean = 0.0;
        }
    }

    fn sync_player_if_overridden(&mut self) {
        let xy_changed =
            (self.player.position - self.player_body.position.xy()).length_squared() > 1e-7;
        let semantic_fl = semantic_floor_for_body(&self.stage, self.player_body, self.player.floor);
        let floor_changed =
            self.player_body.motion.is_grounded() && self.player.floor != semantic_fl;
        if xy_changed || floor_changed {
            let mut sups = Vec::with_capacity(4);
            self.stage.supports_at(self.player.position, &mut sups);
            let gz = self
                .stage
                .terrain_at(self.player.position)
                .map_or(0.0, |t| t.z);
            let desired_z = gz + self.player.floor as f32 * FLOOR_H;
            let (z, sup) = if let Some(s) =
                select_grounded_support(&sups, desired_z, None, 0.22, 0.30, 0.85, true)
                && (self.player.floor == 0 || s.floor == self.player.floor)
            {
                (s.z, s.id)
            } else {
                let tile = Tile3D::from_vec2(self.player.position, self.player.floor);
                let (rz, rsup, _) = resolve_tile_support(&self.stage, tile);
                (rz, rsup)
            };
            self.player_body =
                BodyState::from_pose_2d(self.player.position, self.player.facing, z, sup);
            self.fall_peak_z = None;
        } else if self.player.facing.length_squared() > 1e-6 {
            self.player_body.heading = self.player.facing.y.atan2(self.player.facing.x);
        }
    }

    fn compute_fall_damage(drop_h: f32) -> (u8, u8) {
        // Fall damage is disabled for now; keep landing recovery stagger on tall drops.
        let rec = if drop_h <= FLOOR_H * 1.35 {
            if drop_h >= 0.90 {
                DROP_RECOVERY_TICKS
            } else {
                0
            }
        } else if drop_h <= FLOOR_H * 2.45 {
            16
        } else if drop_h <= FLOOR_H * 3.60 {
            22
        } else {
            26
        };
        (0, rec)
    }

    fn step_player_movement(&mut self, input: ActionInput) {
        self.sync_player_if_overridden();

        // In look modes stick coordinates are screen-local (up is negative Y).
        // Rotate after this tick's look has been applied.
        let movement = if input.look.is_some() {
            let forward = self.player.facing;
            let right = Vec2::new(-forward.y, forward.x);
            right * input.movement.x - forward * input.movement.y
        } else {
            input.movement
        };
        let raw_len = movement.length();
        let mut mag = if raw_len <= PLAYER_DEADZONE {
            0.0
        } else {
            raw_len.min(1.0)
        };
        if input.quiet_walk && mag > 0.48 {
            mag = 0.48;
        }
        let dir = if raw_len > PLAYER_DEADZONE {
            movement * (1.0 / raw_len)
        } else {
            Vec2::ZERO
        };

        self.quiet_walking = mag <= PLAYER_QUIET_STICK_THRESHOLD;

        let cur_tile = Tile3D::from_vec2(self.player.position, self.player.floor);
        let mut speed_mult = self.inventory.move_speed_mult();
        if self.stage.obstruction(cur_tile) == TileObstruction::BrokenWindow {
            speed_mult *= WINDOW_VAULT_SPEED_MULT;
        }
        if self.drop_recovery_ticks > 0 {
            speed_mult *= DROP_RECOVERY_SPEED_MULT;
        }

        // Hill slope effect on outdoor terrain walking and mild 3D ramp speed projection on stairs.
        if mag > 0.0 {
            match self.player_body.motion {
                MotionState::Grounded(SupportId::Terrain) => {
                    let normal = self
                        .stage
                        .terrain_at(self.player.position)
                        .map_or(Vec3::Z, |t| t.normal);
                    let slope_grade = -dir.dot(Vec2::new(normal.x, normal.y)) / normal.z.max(0.1);
                    let slope_mult = if slope_grade > 0.0 {
                        1.0 - (slope_grade * 0.65).clamp(0.0, 0.25)
                    } else {
                        1.0 + ((-slope_grade) * 0.30).clamp(0.0, 0.10)
                    };
                    speed_mult *= slope_mult;
                }
                MotionState::Grounded(SupportId::Stair(stair_tile)) => {
                    let mut supports = Vec::with_capacity(4);
                    self.spatial().supports_at(self.player.position, &mut supports);
                    if let Some(s) = supports.iter().find(|s| s.id == SupportId::Stair(stair_tile)) {
                        speed_mult *= s.normal.z.clamp(0.75, 1.0);
                    }
                }
                _ => {}
            }
        }

        let grounded = self.player_body.motion.is_grounded();
        if grounded && input.jump {
            self.player_body.motion = MotionState::Airborne;
            self.player_body.velocity.z = PLAYER_JUMP_VELOCITY;
        }
        let mut velocity = self.player_body.velocity.xy();
        if grounded && !input.jump {
            velocity = apply_ground_friction(velocity);
        }
        let wish_speed = mag * PLAYER_GROUND_SPEED * speed_mult;
        let cap = if grounded && !input.jump {
            wish_speed
        } else {
            wish_speed.min(PLAYER_AIR_SPEED_CAP)
        };
        let add = (cap - velocity.dot(dir)).max(0.0);
        velocity += dir * add.min(PLAYER_GROUND_ACCEL * wish_speed * DT);
        let horiz_vel = velocity + self.player_knockback * (1.0 / DT);
        let params = MoveParams {
            can_vault_broken_windows: self.player.floor == 0,
            avoid_water: true,
            doorway_assist: true,
            gravity: PLAYER_GRAVITY,
            ..MoveParams::default()
        };

        let prev_pos = self.player_body.position;
        let prev_motion = self.player_body.motion;
        let prev_floor = self.player.floor;
        let prev_tile = Tile3D::from_vec2(prev_pos.xy(), prev_floor);

        let (landed_impact_speed, ground_surface) = if horiz_vel.length_squared() > 1e-8
            || !self.player_body.motion.is_grounded()
            || !self.stage.has_floor(prev_tile)
        {
            let obstacles = self.nearby_bodies(self.player.position);
            let move_res = move_kinematic_avoiding_bodies(
                &self.spatial(),
                PLAYER_SHAPE,
                self.player_body,
                horiz_vel,
                DT,
                &params,
                &obstacles,
            );
            self.player_body = move_res.state;
            self.player.position = self.player_body.position.xy();
            (
                move_res.landed_impact_speed,
                resolve_actor_support(
                    &self.stage,
                    self.player.position,
                    semantic_floor_for_body(&self.stage, self.player_body, prev_floor),
                )
                .2,
            )
        } else {
            let (_, _, surf) = resolve_actor_support(&self.stage, self.player.position, prev_floor);
            (0.0_f32, surf)
        };

        self.player_knockback *= KNOCKBACK_DECAY;
        if self.player_knockback.length_squared() < 1e-6 {
            self.player_knockback = Vec2::ZERO;
        }

        // 7. Airborne peak tracking, landing & fall injury curve.
        if !self.player_body.motion.is_grounded() {
            let cur_max = prev_pos.z.max(self.player_body.position.z);
            self.fall_peak_z = Some(self.fall_peak_z.map_or(cur_max, |p| p.max(cur_max)));
        } else if !prev_motion.is_grounded() {
            let peak_z = self.fall_peak_z.take().unwrap_or(prev_pos.z);
            let drop_h = (peak_z - self.player_body.position.z).max(0.0);
            let landed_floor = semantic_floor_for_body(&self.stage, self.player_body, prev_floor);
            if landed_floor != prev_floor {
                self.player.floor = landed_floor;
                self.events.push(ActionEvent::FloorChanged {
                    from_floor: prev_floor,
                    to_floor: landed_floor,
                    at: Tile3D::from_vec2(self.player.position, landed_floor),
                    pos: self.player_body.position,
                    via: FloorTransition::WindowDrop,
                });
            }
            let (dmg, rec) = Self::compute_fall_damage(drop_h);
            if rec > 0 {
                self.drop_recovery_ticks = self.drop_recovery_ticks.max(rec);
            }
            let mut applied_dmg = 0u8;
            if dmg > 0 && self.hurt_iframes == 0 && self.health > 0 {
                self.health = self.health.saturating_sub(dmg);
                self.hurt_iframes = PLAYER_HURT_IFRAMES;
                applied_dmg = dmg;
                self.events.push(ActionEvent::PlayerHurt {
                    at: self.player_body.position,
                    floor: self.player.floor,
                    damage: dmg,
                    remaining_hp: self.health,
                    from: self.player_body.position,
                });
            }
            if landed_impact_speed > 1.5 {
                self.events.push(ActionEvent::ActorLanded {
                    at: self.player_body.position,
                    floor: self.player.floor,
                    impact_speed: landed_impact_speed,
                    damage: applied_dmg,
                });
                if drop_h >= 0.90 {
                    self.noises.push(NoiseEvent {
                        origin: self.player.position,
                        origin_z: self.player_body.position.z,
                        floor: self.player.floor,
                        radius: 6.0,
                        priority: 2,
                        kind: NoiseKind::WindowDrop,
                    });
                }
            }
        }

        // 8. Walk-through window vault event & footsteps.
        if self.player.floor == 0 {
            let cur_t = Tile3D::from_vec2(self.player.position, 0);
            if self.stage.tile_kind(cur_t) == TileKind::BrokenWindow && prev_tile != cur_t {
                self.events.push(ActionEvent::WindowClimbed {
                    at: cur_t,
                    from: prev_pos,
                    to: self.player_body.position,
                });
                self.noises.push(NoiseEvent {
                    origin: cur_t.center(),
                    origin_z: self.player_body.position.z,
                    floor: 0,
                    radius: 2.8,
                    priority: 1,
                    kind: NoiseKind::WindowVault,
                });
            }
        }

        if self.player_body.motion.is_grounded()
            && mag > 0.12
            && (self.player_body.position.xy() - prev_pos.xy()).length_squared() > 1e-6
            && self.footstep_timer == 0
        {
            self.footstep_timer = if self.quiet_walking {
                24
            } else {
                FOOTSTEP_INTERVAL_TICKS
            };
            self.events.push(ActionEvent::Footstep {
                at: self.player_body.position,
                floor: self.player.floor,
                surface: ground_surface,
                quiet: self.quiet_walking,
            });
            if !self.quiet_walking {
                let radius = 2.2
                    + 1.2
                        * ((mag - PLAYER_QUIET_STICK_THRESHOLD)
                            / (1.0 - PLAYER_QUIET_STICK_THRESHOLD));
                self.noises.push(NoiseEvent {
                    origin: self.player.position,
                    origin_z: self.player_body.position.z,
                    floor: self.player.floor,
                    radius,
                    priority: 1,
                    kind: NoiseKind::Footstep,
                });
            }
        }

        // 9. Keep the logical floor in sync with the body. Debounce only the
        // notification, so a quick reversal cannot resnap the body to a floor.
        if self.player_body.motion.is_grounded() {
            let new_fl = semantic_floor_for_body(&self.stage, self.player_body, self.player.floor);
            if new_fl != self.player.floor {
                let from_floor = self.player.floor;
                self.player.floor = new_fl;
                let on_stair = matches!(
                    self.player_body.motion,
                    MotionState::Grounded(SupportId::Stair(_))
                );
                if !on_stair || self.stair_cooldown == 0 {
                    self.stair_cooldown = STAIR_COOLDOWN_TICKS;
                    self.events.push(ActionEvent::FloorChanged {
                        from_floor,
                        to_floor: new_fl,
                        at: Tile3D::from_vec2(self.player.position, new_fl),
                        pos: self.player_body.position,
                        via: FloorTransition::Stairs,
                    });
                }
            }
        }
    }

    fn compute_interact_action(&self, vehicle_interactions: bool) -> Option<InteractAction> {
        if self.control_mode() == ControlMode::Motorcycle {
            if !vehicle_interactions {
                return None;
            }
            let id = self.dismount_candidate()?;
            let tile = self
                .vehicles
                .motorcycle(id)
                .map(|bike| Tile3D::from_vec2(bike.body.position.xy(), 0))?;
            return Some(InteractAction::Dismount(id, tile));
        }

        let p = self.player.position;
        let floor = self.player.floor;
        let facing = self.player.facing.normalized();

        if self.mode() == ActionMode::BirchStreet {
            if let Some(panel) = self
                .prop_anchors
                .iter()
                .find(|a| a.anchor_uid == 0x5350_5249_4e4b_0001)
            {
                let switch = Tile3D::new(panel.tile.x - 1, panel.tile.y, 0);
                if floor == 0 && p.distance(switch.center()) <= INTERACT_FEATURE_RADIUS {
                    return Some(InteractAction::ToggleSprinkler(
                        switch,
                        self.sprinkler_active,
                    ));
                }
            }
        }

        // Check proximity before sampling the terrain beneath a readable.
        for (id, anchor) in &self.readable_fixtures {
            if anchor.tile.floor != floor || self.prop_hp.get(&anchor.anchor_uid) == Some(&0) {
                continue;
            }
            let read_delta = anchor.tile.center() - p;
            let read_dist = read_delta.length();
            if read_dist > INTERACT_FEATURE_RADIUS
                || read_dist <= 0.05
                || read_delta.normalized().dot(facing) < 0.20
            {
                continue;
            }
            let front = match anchor.facing {
                PropFacing::North => Vec2::new(0.0, -1.0),
                PropFacing::East => Vec2::new(1.0, 0.0),
                PropFacing::South => Vec2::new(0.0, 1.0),
                PropFacing::West => Vec2::new(-1.0, 0.0),
            };
            if facing.dot(front) > -0.20 {
                continue;
            }
            let (support_z, _, _) = resolve_tile_support(&self.stage, anchor.tile);
            // The readable's own collider sits on its pivot, so sight lines aim
            // at its front face. The 0.04 m ray margin then ignores that face.
            let def = anchor.id.def();
            let depth = if matches!(anchor.facing, PropFacing::East | PropFacing::West) {
                def.collision_max.x
            } else {
                def.collision_max.y
            };
            let sight = anchor.pivot(support_z) + Vec3::new(front.x * depth, front.y * depth, 0.0);
            if self.has_line_of_sight_to_point(sight) {
                return Some(InteractAction::Read(*id, anchor.anchor_uid, anchor.tile));
            }
        }

        // Priority 1: Unopened supply cache within reach.
        let mut best_cache: Option<(f32, CacheId, Tile3D)> = None;
        for c in self.stage.caches() {
            if c.opened || c.pos.floor != floor {
                continue;
            }
            let d = p.distance(c.pos.center());
            if d <= INTERACT_CACHE_RADIUS && best_cache.is_none_or(|(bd, _, _)| d < bd) {
                best_cache = Some((d, c.id, c.pos));
            }
        }
        if let Stage::County(county) = &self.stage {
            for drop in county.ammo_drops().filter(|drop| drop.pos.floor == floor) {
                let d = p.distance(drop.pos.center());
                if d > INTERACT_CACHE_RADIUS || best_cache.is_some_and(|(bd, _, _)| d >= bd) {
                    continue;
                }
                let (z, _, _) = resolve_tile_support(county.as_ref(), drop.pos);
                let pickup = drop.pos.center().extend(z + 0.14);
                if let Some((ray, dist)) = Ray3::from_points(self.player_eye_position(), pickup)
                    && self
                        .spatial()
                        .raycast(ray, (dist - 0.04).max(0.0))
                        .is_some()
                {
                    continue;
                }
                best_cache = Some((d, drop.id, drop.pos));
            }
        }
        if let Some((_, id, pos)) = best_cache {
            return Some(InteractAction::Search(id, pos));
        }

        if let Some(prop) = self.searchable_prop() {
            return Some(InteractAction::SearchProp(
                prop.anchor_uid,
                prop.anchor.tile,
            ));
        }

        let center_tile = Tile3D::from_vec2(p, floor);

        // Priority 2: Door (preferring facing half-space).
        let mut best_door: Option<(f32, Tile3D, bool)> = None;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let t = Tile3D::new(center_tile.x + dx, center_tile.y + dy, floor);
                if let TileKind::Door { open, .. } | TileKind::GarageDoor { open, .. } =
                    self.stage.tile_kind(t)
                {
                    let d = p.distance(t.center());
                    if d <= INTERACT_FEATURE_RADIUS {
                        let dir_bias = if d > 0.05 {
                            ((t.center() - p) * (1.0 / d)).dot(facing) * 0.25
                        } else {
                            0.0
                        };
                        let score = d - dir_bias;
                        if best_door.is_none_or(|(bs, _, _)| score < bs) {
                            best_door = Some((score, t, !open));
                        }
                    }
                }
            }
        }
        if let Some((_, t, is_closed)) = best_door {
            return Some(InteractAction::ToggleDoor(t, is_closed));
        }

        // Priority 3: Upper-floor broken window / collapsed exterior edge -> Drop down.
        if floor >= 1 {
            let mut best_drop: Option<(f32, Tile3D, Tile3D)> = None;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let t = Tile3D::new(center_tile.x + dx, center_tile.y + dy, floor);
                    let d = p.distance(t.center());
                    if d <= INTERACT_FEATURE_RADIUS
                        && let Some(landing) = self.stage.window_drop_target(t)
                        && best_drop.is_none_or(|(bd, _, _)| d < bd)
                    {
                        best_drop = Some((d, t, landing));
                    }
                }
            }
            if let Some((_, win, landing)) = best_drop {
                return Some(InteractAction::DropWindow(win, landing));
            }
        }

        // Priority 4: Floor 0 broken window -> Vault across.
        if floor == 0 {
            let mut best_vault: Option<(f32, Tile3D, Tile3D)> = None;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let t = Tile3D::new(center_tile.x + dx, center_tile.y + dy, 0);
                    let d = p.distance(t.center());
                    if d <= 1.05
                        && self.stage.tile_kind(t) == TileKind::BrokenWindow
                        && let Some(dest) = self.stage.window_vault_target(center_tile, t)
                        && best_vault.is_none_or(|(bd, _, _)| d < bd)
                    {
                        best_vault = Some((d, t, dest));
                    }
                }
            }
            if let Some((_, win, dest)) = best_vault {
                return Some(InteractAction::ClimbWindow(win, dest));
            }
        }

        if let Some((region, speaker, tile)) = self.county_talk_candidate(2.0, false) {
            return Some(InteractAction::Talk(region, speaker, tile));
        }

        // Vehicles are considered only after the on-foot prompts have no candidate.
        if vehicle_interactions && let Some(id) = self.right_bike_candidate() {
            let tile = self
                .vehicles
                .motorcycle(id)
                .map(|bike| Tile3D::from_vec2(bike.body.position.xy(), 0))?;
            return Some(InteractAction::RightBike(id, tile));
        }
        if vehicle_interactions && let Some(id) = self.mount_candidate() {
            let tile = self
                .vehicles
                .motorcycle(id)
                .map(|bike| Tile3D::from_vec2(bike.body.position.xy(), 0))?;
            return Some(InteractAction::Mount(id, tile));
        }

        None
    }

    fn searchable_prop(&self) -> Option<PropView> {
        let eye = self.player_eye_position();
        self.prop_views()
            .into_iter()
            .filter_map(|prop| {
                if prop.floor != self.player.floor
                    || prop.visibility == TileVisibility::Hidden
                    || prop.state == PropState::Opened
                    || prop.id.def().loot.is_none()
                {
                    return None;
                }
                let extent = prop.id.def().collision_max;
                let (width, depth) = match prop.facing {
                    PropFacing::North | PropFacing::South => (extent.x, extent.y),
                    PropFacing::East | PropFacing::West => (extent.y, extent.x),
                };
                let local = eye - prop.world_pivot;
                let face = prop.world_pivot
                    + Vec3::new(
                        local.x.clamp(-width, width),
                        local.y.clamp(-depth, depth),
                        local.z.clamp(0.0, extent.z),
                    );
                let dist = (face - eye).length();
                if dist > INTERACT_FEATURE_RADIUS || !self.has_line_of_sight_from(eye, face) {
                    return None;
                }
                Some((dist, prop))
            })
            .min_by(|(a, lhs), (b, rhs)| a.total_cmp(b).then(lhs.anchor_uid.cmp(&rhs.anchor_uid)))
            .map(|(_, prop)| prop)
    }

    fn resolve_interact(&mut self, vehicle_interactions: bool) {
        let Some(action) = self.compute_interact_action(vehicle_interactions) else {
            return;
        };
        match action {
            InteractAction::Talk(region, speaker, _) => self.open_fort_dialogue(region, speaker),
            InteractAction::Search(id, at) => {
                if let Some(loot) = self.stage.take_cache(id) {
                    let (lz, _, _) = resolve_tile_support(&self.stage, at);
                    self.inventory.collect_loot(loot, &mut self.events);
                    self.events.push(ActionEvent::Looted {
                        at,
                        pos: at.center().extend(lz),
                        loot,
                    });
                }
            }
            InteractAction::Read(id, uid, _) => {
                self.read_open = true;
                self.readable_id = id;
                if let Some(objective) = &mut self.objective {
                    objective.read(uid);
                }
            }
            InteractAction::SearchProp(uid, at) => {
                let Some(prop) = self
                    .prop_views()
                    .into_iter()
                    .find(|prop| prop.anchor_uid == uid)
                else {
                    return;
                };
                if let Some(loot) = prop.id.def().loot
                    && self.prop_opened.insert(uid)
                {
                    self.inventory.collect_loot(loot, &mut self.events);
                    self.events.push(ActionEvent::Looted {
                        at,
                        pos: prop.world_pivot,
                        loot,
                    });
                }
            }
            InteractAction::ToggleDoor(tile, will_open) => {
                if !will_open {
                    // Refuse closing a door while player or any living monster overlaps its tile.
                    for occupied_tile in self.door_group_tiles(tile) {
                        if self.actor_overlaps_tile(
                            self.player.position,
                            self.player.floor,
                            PLAYER_RADIUS,
                            occupied_tile,
                        ) || self.monsters.iter().any(|m| {
                            m.is_alive()
                                && self.actor_overlaps_tile(
                                    m.pos,
                                    m.floor,
                                    m.radius(),
                                    occupied_tile,
                                )
                        }) || match &self.stage {
                            Stage::County(county) => county.local_scavengers(self.player.position).iter().any(|person| {
                                self.actor_overlaps_tile(person.pose.position, person.pose.floor, PLAYER_RADIUS, occupied_tile)
                            }),
                            _ => false,
                        } {
                            return;
                        }
                    }
                }
                let group = self.door_group_tiles(tile);
                let opened = self.stage.toggle_door(tile);
                if let Some(opened) = opened {
                    for part in group.into_iter().filter(|part| *part != tile) {
                        self.stage.toggle_door(part);
                    }
                    let (dz, _, _) = resolve_tile_support(&self.stage, tile);
                    self.events.push(ActionEvent::DoorToggled {
                        at: tile,
                        pos: tile.center().extend(dz),
                        opened,
                    });
                    self.noises.push(NoiseEvent {
                        origin: tile.center(),
                        origin_z: dz,
                        floor: tile.floor,
                        radius: 3.0,
                        priority: 2,
                        kind: NoiseKind::DoorToggle,
                    });
                }
            }
            InteractAction::DropWindow(_win, landing) => {
                let from_floor = self.player.floor;
                let prev_pos = self.player_body.position;
                let (landing_z, landing_sup, _) = resolve_tile_support(&self.stage, landing);
                if self.landing_is_occupied(landing.center().extend(landing_z), landing) {
                    return;
                }
                self.player.floor = landing.floor;
                self.player.position = landing.center();
                self.drop_recovery_ticks = DROP_RECOVERY_TICKS;
                self.stair_cooldown = 12;

                if from_floor.saturating_sub(landing.floor) >= 2 {
                    self.player_body = BodyState::airborne(
                        landing
                            .center()
                            .extend((prev_pos.z - 0.35).max(landing_z + 0.1)),
                        Vec3::new(0.0, 0.0, -2.0),
                        self.player_body.heading,
                    );
                    self.fall_peak_z = Some(prev_pos.z);
                } else {
                    self.player_body = BodyState::from_pose_2d(
                        landing.center(),
                        self.player.facing,
                        landing_z,
                        landing_sup,
                    );
                    self.fall_peak_z = None;
                    self.events.push(ActionEvent::ActorLanded {
                        at: self.player_body.position,
                        floor: landing.floor,
                        impact_speed: 4.5,
                        damage: 0,
                    });
                }

                self.events.push(ActionEvent::FloorChanged {
                    from_floor,
                    to_floor: landing.floor,
                    at: landing,
                    pos: landing.center().extend(landing_z),
                    via: FloorTransition::WindowDrop,
                });
                self.noises.push(NoiseEvent {
                    origin: landing.center(),
                    origin_z: landing_z,
                    floor: landing.floor,
                    radius: 6.0,
                    priority: 2,
                    kind: NoiseKind::WindowDrop,
                });
            }
            InteractAction::ClimbWindow(win, dest) => {
                if self
                    .stage
                    .circle_walkable(dest.center(), dest.floor, PLAYER_RADIUS, true)
                {
                    let prev_pos = self.player_body.position;
                    let (dest_z, dest_sup, _) = resolve_tile_support(&self.stage, dest);
                    if self.landing_is_occupied(dest.center().extend(dest_z), dest) {
                        return;
                    }
                    self.player.position = dest.center();
                    self.player_body = BodyState::from_pose_2d(
                        dest.center(),
                        self.player.facing,
                        dest_z,
                        dest_sup,
                    );
                    self.events.push(ActionEvent::WindowClimbed {
                        at: win,
                        from: prev_pos,
                        to: self.player_body.position,
                    });
                    self.noises.push(NoiseEvent {
                        origin: win.center(),
                        origin_z: dest_z,
                        floor: win.floor,
                        radius: 2.8,
                        priority: 1,
                        kind: NoiseKind::WindowVault,
                    });
                }
            }
            InteractAction::Mount(id, _) => self.try_mount(id),
            InteractAction::Dismount(id, _) => self.try_dismount(id),
            InteractAction::RightBike(id, _) => self.try_right_bike(id),
            InteractAction::ToggleSprinkler(_, _) => {
                self.toggle_sprinkler();
            }
        }
    }

    fn actor_overlaps_tile(&self, center: Vec2, floor: Floor, radius: f32, tile: Tile3D) -> bool {
        if floor != tile.floor {
            return false;
        }
        let nx = center.x.clamp(tile.x as f32 - 0.5, tile.x as f32 + 0.5);
        let ny = center.y.clamp(tile.y as f32 - 0.5, tile.y as f32 + 0.5);
        let dx = center.x - nx;
        let dy = center.y - ny;
        dx * dx + dy * dy < radius * radius
    }

    fn door_group_tiles(&self, tile: Tile3D) -> Vec<Tile3D> {
        if !matches!(self.stage.tile_kind(tile), TileKind::GarageDoor { .. }) {
            return vec![tile];
        }
        let center = [tile]
            .into_iter()
            .chain([
                Tile3D::new(tile.x - 1, tile.y, tile.floor),
                Tile3D::new(tile.x + 1, tile.y, tile.floor),
                Tile3D::new(tile.x, tile.y - 1, tile.floor),
                Tile3D::new(tile.x, tile.y + 1, tile.floor),
            ])
            .find(|candidate| {
                matches!(
                    self.stage.tile_kind(*candidate),
                    TileKind::GarageDoor { segment: 1, .. }
                )
            });
        let Some(center) = center else {
            return vec![tile];
        };
        for (dx, dy) in [(1, 0), (0, 1)] {
            let group: Vec<_> = (-1..=1)
                .map(|offset| {
                    Tile3D::new(center.x + dx * offset, center.y + dy * offset, center.floor)
                })
                .collect();
            if group
                .iter()
                .all(|part| matches!(self.stage.tile_kind(*part), TileKind::GarageDoor { .. }))
            {
                return group;
            }
        }
        vec![tile]
    }

    fn process_collapses(&mut self) {
        let collapsed = self.stage.take_collapsed_tiles();
        if collapsed.is_empty() {
            return;
        }
        for c in collapsed {
            let center = c.center();
            let (c_z, _, _) = resolve_tile_support(&self.stage, c);
            let c_pos = center.extend(c_z);
            self.events
                .push(ActionEvent::StructuralCollapse { at: c, pos: c_pos });
            self.noises.push(NoiseEvent {
                origin: center,
                origin_z: c_z,
                floor: c.floor,
                radius: 16.0,
                priority: 4,
                kind: NoiseKind::Collapse,
            });

            // Player caught above or under collapsed overhang.
            if self.player.position.distance(center) <= 0.72 {
                let mut fell = false;
                if self.player.floor > c.floor
                    && !self
                        .stage
                        .has_floor(Tile3D::from_vec2(self.player.position, self.player.floor))
                {
                    let from_floor = self.player.floor;
                    self.player_body.motion = MotionState::Airborne;
                    self.fall_peak_z = Some(self.player_body.position.z);
                    self.player.floor = c.floor;
                    fell = true;
                    self.events.push(ActionEvent::FloorChanged {
                        from_floor,
                        to_floor: c.floor,
                        at: c,
                        pos: self.player_body.position,
                        via: FloorTransition::Collapse,
                    });
                }
                if (fell || self.player.floor == c.floor)
                    && self.hurt_iframes == 0
                    && self.health > 0
                {
                    self.health = self.health.saturating_sub(1);
                    self.hurt_iframes = PLAYER_HURT_IFRAMES;
                    self.events.push(ActionEvent::PlayerHurt {
                        at: self.player_body.position,
                        floor: self.player.floor,
                        damage: 1,
                        remaining_hp: self.health,
                        from: c_pos,
                    });
                }
            }

            if let Stage::County(county) = &self.stage {
                for person in county.local_scavengers(self.player.position) {
                    if person.pose.position.distance(center) <= 0.72
                        && (person.pose.floor == c.floor || (person.pose.floor > c.floor
                            && !self.stage.has_floor(Tile3D::from_vec2(person.pose.position, person.pose.floor)))) {
                        self.events.push(ActionEvent::ScavengerHurt { id: person.id, damage: 1 });
                    }
                }
            }

            // Monsters caught above or under collapse.
            for m in &mut self.monsters {
                if !m.is_alive() {
                    continue;
                }
                if m.pos.distance(center) <= 0.85 {
                    let mut fell = false;
                    if m.floor > c.floor && !self.stage.has_floor(Tile3D::from_vec2(m.pos, m.floor))
                    {
                        m.body.motion = MotionState::Airborne;
                        m.floor = c.floor;
                        m.invalidate_path();
                        fell = true;
                    }
                    if fell || m.floor == c.floor {
                        let _ = damage_monster(m, 2, Vec2::ZERO, 12, false, &mut self.events);
                    }
                }
            }
        }
    }

    // --- Public Query & Render API ---

    pub fn player_pose(&self) -> Pose {
        self.player
    }

    pub fn player_body(&self) -> BodyState {
        self.player_body
    }

    pub(crate) fn has_supply_crate(&self, tile: Tile3D) -> bool {
        self.stage.has_supply_crate(tile)
    }

    fn nearby_bodies(&self, origin: Vec2) -> Vec<BodyObstacle> {
        let within_reach = |position| (origin - position).length_squared() <= 16.0;
        let mut bodies: Vec<_> = self.monsters.iter()
            .filter(|monster| monster.is_alive() && within_reach(monster.pos))
            .map(|monster| BodyObstacle {
                foot: monster.resolved_body(&self.stage).position,
                ..monster.movement_obstacle()
            })
            .collect();
        if let Some(robot) = actors::CombatTarget::robot(&self.robot) {
            bodies.push(robot.movement_obstacle());
        }
        bodies.extend(self.mechs.targets(&self.stage)
            .filter(|target| within_reach(target.pose.position))
            .map(actors::CombatTarget::movement_obstacle));
        if let Stage::County(county) = &self.stage {
            bodies.extend(
                county.local_scavenger_poses().into_iter()
                    .filter(|pose| within_reach(pose.position))
                    .map(|pose| BodyObstacle {
                        foot: pose.position.extend(resolve_actor_support(county.as_ref(), pose.position, pose.floor).0),
                        shape: PLAYER_SHAPE,
                    }),
            );
        }
        bodies
    }

    fn landing_is_occupied(&self, foot: Vec3, tile: Tile3D) -> bool {
        self.stage.has_supply_crate(tile)
            || self.nearby_bodies(foot.xy()).iter().any(|body| body.overlaps(foot, PLAYER_SHAPE))
    }

    pub fn blasts(&self) -> Vec<BlastView> {
        self.active_blasts
            .iter()
            .map(|b| BlastView {
                id: b.id,
                kind: b.kind,
                position: b.position,
                floor: b.floor,
                radius: b.radius,
                progress: (b.age_ticks as f32 / b.total_ticks.max(1) as f32).clamp(0.0, 1.0),
            })
            .collect()
    }

    pub fn dynamic_flashes(&self) -> Vec<DynamicFlashView> {
        self.stage.dynamic_flashes()
    }

    fn direct_aim(&self) -> Option<weapons::DirectAim> {
        self.view_direct.then_some(weapons::DirectAim {
            pitch: self.view_pitch,
            origin_offset: self.view_aim_origin_offset,
        })
    }

    pub fn view_angles(&self) -> (f32, f32) {
        (self.player_body.heading, self.view_pitch)
    }

    pub fn player_render_state(&self) -> PlayerRenderState {
        let interact = self.compute_interact_action(true);
        let p_tile = Tile3D::from_vec2(self.player.position, self.player.floor);
        let range = player_weapon_range(self.inventory.equipped.unwrap_or(Weapon::Axe));
        let direct_aim = self.direct_aim();
        let (muzzle_pos, aim_dir) = if let Some(direct) = direct_aim {
            direct_player_aim_3d(
                &self.stage,
                self.player_body,
                self.player.facing,
                direct,
                range,
                &self.monsters,
            )
        } else {
            compute_player_aim_3d(
                &self.stage,
                self.player_body,
                self.player.floor,
                self.player.facing,
                range,
                &self.monsters,
            )
        };
        let ground_normal = if self.player_body.motion.is_grounded() {
            support_normal_at(
                &self.stage,
                self.player_body.position.xy(),
                self.player_body.motion.support(),
                self.player.floor,
            )
        } else {
            Vec3::Z
        };
        PlayerRenderState {
            pose: self.player,
            elevation: self.player_body.position.z,
            body: self.player_body,
            ground_normal,
            aim_dir,
            muzzle_pos,
            equipped: self.inventory.equipped,
            ammo_in_equipped: self.inventory.equipped_ammo_total(),
            health: self.health,
            max_health: self.max_health,
            indoors: self.stage.is_indoor(p_tile),
            quiet_walking: self.quiet_walking,
            near_interact_tile: interact.map(InteractAction::tile),
            interact_prompt: interact.map_or(InteractPrompt::None, InteractAction::prompt),
            rocket_danger_close: self.inventory.equipped == Some(Weapon::RocketLauncher)
                && is_rocket_danger_close_3d(
                    &self.stage,
                    self.player,
                    self.player_body,
                    &self.monsters,
                    direct_aim,
                ),
        }
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    pub fn spatial(&self) -> crate::spatial::ActionSpatialView<'_> {
        crate::spatial::ActionSpatialView::new(self)
    }

    /// Upward support normal at an `(xy, floor)` point (`+z` up).
    /// Terrain and bridge decks tilt; floors, stairs, and empty space return `Vec3::Z`.
    pub fn ground_normal_at(&self, xy: Vec2, floor: Floor) -> Vec3 {
        support_normal_at(&self.stage, xy, None, floor)
    }

    pub fn toggle_door(&mut self, tile: Tile3D) -> Option<bool> {
        self.stage.toggle_door(tile)
    }

    pub fn damage_tile(&mut self, tile: Tile3D, kind: DamageKind) -> Option<TileDamageResult> {
        match self.prop_anchor_at(tile) {
            Some(anchor) => self.damage_prop_anchor(anchor, kind),
            None => self.stage.damage_tile(tile, kind),
        }
    }

    fn damage_prop_anchor(
        &mut self,
        anchor: PropAnchor,
        kind: DamageKind,
    ) -> Option<TileDamageResult> {
        let def = anchor.id.def();
        let hp = self
            .prop_hp
            .entry(anchor.anchor_uid)
            .or_insert(def.durability);
        if *hp == 0 {
            return None;
        }
        let dmg = block::damage_against(def.material, kind);
        if dmg == 0 {
            return None;
        }
        *hp = hp.saturating_sub(dmg);
        self.prop_revision = self.prop_revision.wrapping_add(1);
        Some(TileDamageResult {
            damaged: true,
            destroyed: *hp == 0,
            material: def.material,
            old_kind: TileKind::Prop(crate::action::types::PropKind::Crate),
            new_kind: if *hp == 0 {
                TileKind::Rubble
            } else {
                TileKind::Prop(crate::action::types::PropKind::Crate)
            },
            sound_radius: if *hp == 0 { 7.5 } else { 3.5 },
            light_changed: false,
            collapsed_cells: 0,
        })
    }

    pub const fn prop_revision(&self) -> u64 {
        self.prop_revision
    }

    pub(crate) fn spatial_cell(&self, tile: Tile3D) -> Option<SpatialCell> {
        self.stage.spatial_cell(tile)
    }

    pub(crate) fn blueprint_stair_landing(&self, tile: Tile3D) -> Option<(i8, i8)> {
        match &self.stage {
            Stage::County(stage) => stage.blueprint_stair_landing(tile),
            Stage::Residential(_) => None,
        }
    }

    pub(crate) fn building_by_id(&self, id: BuildingId) -> Option<&BuildingInfo> {
        self.stage.building_by_id(id)
    }

    pub(crate) fn playable_bounds(&self) -> (Position, Position) {
        self.stage.playable_bounds()
    }

    pub(crate) fn floors_at(&self, pos: Position) -> Floor {
        self.stage.floors_at(pos)
    }

    pub fn block(&self) -> Option<&ResidentialBlock> {
        self.stage.residential()
    }

    pub fn house(&self) -> Option<House> {
        self.stage
            .residential()
            .map(ResidentialBlock::starter_house)
    }

    pub fn buildings(&self) -> &[BuildingInfo] {
        self.stage.buildings()
    }

    pub fn block_bounds(&self) -> Option<(Position, Position)> {
        let (min, max, _) = self.stage.bounds();
        Some((min, max))
    }

    pub fn tile_render_info(&self, pos: Position, floor: Floor) -> Option<TileRenderInfo> {
        self.stage.tile_render_info(pos, floor)
    }

    /// Read room discovery without sampling tile lighting or wall geometry.
    pub fn tile_visibility(&self, tile: Tile3D) -> Option<TileVisibility> {
        match &self.stage {
            Stage::Residential(block) => block.tile_visibility(tile),
            Stage::County(county) => county.tile_visibility(tile),
        }
    }

    /// Read a square room-visibility grid ordered by floor, row, and column.
    /// Unmaterialized cells and floors are represented as hidden.
    pub fn tile_visibility_grid(
        &self,
        origin: Position,
        side: usize,
        floor_count: Floor,
    ) -> Vec<TileVisibility> {
        let mut cells = vec![TileVisibility::Hidden; side * side * usize::from(floor_count)];
        match &self.stage {
            Stage::County(county) => {
                county.copy_tile_visibility_grid(origin, side, floor_count, &mut cells);
            }
            Stage::Residential(block) => {
                for (index, cell) in cells.iter_mut().enumerate() {
                    let x = origin.x + (index % side) as i32;
                    let y = origin.y + (index / side % side) as i32;
                    let floor = (index / (side * side)) as Floor;
                    *cell = block
                        .tile_visibility(Tile3D::new(x, y, floor))
                        .unwrap_or(TileVisibility::Hidden);
                }
            }
        }
        cells
    }

    pub const fn tick_count(&self) -> u64 {
        self.tick
    }

    pub fn light_sources(&self) -> Vec<LightSourceView> {
        self.stage.light_sources()
    }

    pub fn caches(&self) -> Vec<CacheView> {
        self.stage.cache_views(
            self.player.position,
            self.player.floor,
            INTERACT_CACHE_RADIUS,
        )
    }

    /// Snapshot of persistent prop anchors in the active stage. Visibility is read from
    /// the anchor tile, so a multi-cell prop remains seam-safe and room-shroud-safe.
    pub fn prop_views(&self) -> Vec<PropView> {
        let (min, max, _) = self.stage.bounds();
        let fixtures = FixtureColliders {
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &self.prop_hp,
        };
        let mut views = Vec::new();
        fixtures.for_each_active(min, max, |anchor| {
            let Some(visibility) = self.stage.tile_visibility(anchor.tile) else {
                return;
            };
            let (z, _, _) = resolve_tile_support(&self.stage, anchor.tile);
            views.push(PropView {
                id: anchor.id,
                anchor: *anchor,
                world_pivot: anchor.pivot(z),
                floor: anchor.tile.floor,
                facing: anchor.facing,
                state: if self.prop_opened.contains(&anchor.anchor_uid) {
                    PropState::Opened
                } else {
                    PropState::Closed
                },
                anchor_uid: anchor.anchor_uid,
                visibility,
            });
        });
        views
    }

    /// Ingest persistent blueprint props from the county stage. Re-running this
    /// after streaming is idempotent, so revisiting a parcel cannot duplicate a
    /// prop instance.
    fn sync_county_blueprint_props(&mut self) {
        let Stage::County(county) = &self.stage else {
            return;
        };
        let anchors = county.blueprint_prop_anchors();
        self.pending_blueprint_props
            .extend_from_slice(&anchors[self.blueprint_prop_cursor..]);
        self.blueprint_prop_cursor = anchors.len();
        let mut pending = std::mem::take(&mut self.pending_blueprint_props);
        pending.retain(|&anchor| {
            if self.prop_index.uids.contains(&anchor.anchor_uid) {
                return false;
            }
            // Retry incomplete anchors after streaming, without delaying other parcels.
            !self.add_prop_fixture(anchor)
        });
        self.pending_blueprint_props = pending;
    }

    /// Ingest readable signs/notes authored inside blueprint structures. This
    /// runs after the prop sync so the readable's wall/floor anchor already
    /// exists in the shared prop registry.
    fn sync_county_blueprint_readables(&mut self) {
        let Stage::County(county) = &self.stage else {
            return;
        };
        let readables = county.blueprint_readables();
        self.pending_blueprint_readables
            .extend_from_slice(&readables[self.blueprint_readable_cursor..]);
        self.blueprint_readable_cursor = readables.len();
        let mut pending = std::mem::take(&mut self.pending_blueprint_readables);
        pending.retain(|&(id, anchor)| {
            if !self.prop_index.uids.contains(&anchor.anchor_uid) {
                return true;
            }
            if !self
                .readable_fixtures
                .iter()
                .any(|(_, existing)| existing.anchor_uid == anchor.anchor_uid)
            {
                self.readable_fixtures.push((id, anchor));
            }
            false
        });
        self.pending_blueprint_readables = pending;
    }

    /// Persistent prop anchors in stable placement order.
    pub fn prop_anchors(&self) -> &[PropAnchor] {
        &self.prop_anchors
    }

    /// Adds a deliberately placed prop fixture to the snapshot registry.
    pub fn add_prop_fixture(&mut self, anchor: PropAnchor) -> bool {
        if self.prop_index.uids.contains(&anchor.anchor_uid) {
            return false;
        }
        let def = anchor.id.def();
        let rotated = matches!(anchor.facing, PropFacing::East | PropFacing::West);
        let expected = if rotated {
            PropSpan::new(def.span.height, def.span.width)
        } else {
            def.span
        };
        if anchor.span != expected {
            return false;
        }
        if anchor
            .span
            .covered_tiles(anchor.tile)
            .any(|t| self.prop_index.by_tile.contains_key(&t))
        {
            let same_layer = anchor.span.covered_tiles(anchor.tile).any(|t| {
                self.prop_anchor_at(t)
                    .is_some_and(|a| a.attachment == anchor.attachment)
            });
            if same_layer {
                return false;
            }
        }
        let covered = anchor.span.covered_tiles(anchor.tile).collect::<Vec<_>>();
        if anchor.attachment == CellAttachment::WallMount {
            if !covered.iter().any(|tile| {
                matches!(
                    self.stage.tile_kind(*tile),
                    TileKind::ExteriorWall
                        | TileKind::InteriorWall
                        | TileKind::Window
                        | TileKind::Pillar
                )
            }) {
                return false;
            }
        } else if covered.iter().any(|t| {
            !self.stage.is_walkable(*t, false)
                || matches!(
                    self.stage.tile_kind(*t),
                    TileKind::Door { .. }
                        | TileKind::GarageDoor { .. }
                        | TileKind::StairsUp
                        | TileKind::StairsDown
                        | TileKind::StairsBoth
                )
        }) {
            return false;
        }
        self.prop_index
            .insert(self.prop_anchors.len(), &anchor, true);
        self.prop_anchors.push(anchor);
        self.prop_revision = self.prop_revision.wrapping_add(1);
        true
    }

    /// Returns the sparse anchor owning a covered tile, including anchors that cross
    /// chunk boundaries. The registry intentionally contains fixtures only.
    pub fn prop_anchor_at(&self, tile: Tile3D) -> Option<PropAnchor> {
        Some(self.prop_anchors[*self.prop_index.by_tile.get(&tile)?])
    }

    pub(crate) fn prop_colliders_in(&self, bounds: Aabb3, out: &mut Vec<Collider>) {
        FixtureColliders {
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &self.prop_hp,
        }
        .append(&self.stage, bounds, out);
    }

    pub fn has_cache_at(&self, p: Position) -> bool {
        self.stage.caches().iter().any(|c| {
            !c.opened && c.pos.x == p.x && c.pos.y == p.y && c.pos.floor == self.player.floor
        })
    }

    pub fn near_loot(&self) -> bool {
        matches!(
            self.compute_interact_action(true),
            Some(InteractAction::Search(..) | InteractAction::SearchProp(..))
        )
    }

    /// Starter pistol cache position inside House 1 (or starter Residential house in County mode).
    pub fn cache_position(&self) -> Position {
        if self.is_county() {
            return self
                .stage
                .caches()
                .iter()
                .find(|c| c.loot.weapon == Some(Weapon::Pistol))
                .or_else(|| self.stage.caches().get(1))
                .map_or_else(|| self.player_tile().pos(), |c| c.pos.pos());
        }
        self.stage
            .caches()
            .get(1)
            .map_or_else(|| self.player_tile().pos(), |c| c.pos.pos())
    }

    pub fn monster_views(&self) -> Vec<MonsterView> {
        self.monsters
            .iter()
            .filter(|m| m.is_alive() || m.is_swelling())
            .map(|m| m.to_view(&self.stage))
            .collect()
    }

    /// Debug atlas snapshot of retained, living scavengers and their bases.
    pub fn scavenger_atlas_json(&self) -> String {
        match &self.stage {
            Stage::County(county) => county.scavenger_atlas_json(),
            _ => String::from("{\"members\":[],\"homes\":[]}"),
        }
    }

    pub fn survivor_views(&self) -> Vec<SurvivorView> {
        match &self.stage {
            Stage::County(county) => county.scavenger_views(),
            Stage::Residential(_) => Vec::new(),
        }
    }

    pub fn zombie_poses(&self) -> Vec<Pose> {
        self.monsters
            .iter()
            .filter(|m| m.is_alive())
            .map(|m| Pose {
                position: m.pos,
                facing: m.facing,
                floor: m.floor,
            })
            .collect()
    }

    pub fn projectiles(&self) -> Vec<ProjectileView> {
        let eye = self.player_eye_position();
        self.projectiles
            .iter()
            .map(|p| p.to_view(self.has_line_of_sight_from(eye, p.position)))
            .collect()
    }

    /// Authoritative player eye point (`+z` up), used by 3D visibility policies.
    #[must_use]
    pub fn player_eye_position(&self) -> Vec3 {
        self.player_body
            .position
            .with_z(self.player_body.position.z + PLAYER_EYE_HEIGHT)
    }

    /// Geometric 3D line of sight from the player's eye to `point`.
    ///
    /// This is intentionally independent of floor-tile fog-of-war state. Used to keep
    /// transient gameplay actors (projectiles) secret only when solid geometry blocks
    /// them, rather than whenever the tile underneath them is not currently visible.
    #[must_use]
    pub fn has_line_of_sight_to_point(&self, point: Vec3) -> bool {
        self.has_line_of_sight_from(self.player_eye_position(), point)
    }

    fn has_line_of_sight_from(&self, from: Vec3, to: Vec3) -> bool {
        let Some((ray, dist)) = Ray3::from_points(from, to) else {
            return true;
        };
        if dist <= 0.08 {
            return true;
        }
        self.spatial()
            .raycast_filtered(ray, dist - 0.04, QueryFilter::LINE_OF_SIGHT)
            .is_none()
    }

    pub fn dusk_level(&self) -> f32 {
        DUSK_LEVEL
    }

    pub fn events(&self) -> &[ActionEvent] {
        &self.events
    }

    pub fn outcome(&self) -> ActionOutcome {
        self.outcome
    }

    pub fn inventory(&self) -> &Inventory {
        &self.inventory
    }

    pub fn hud(&self) -> ActionHud {
        let interact = self.compute_interact_action(true);
        let interact_prompt = interact.map_or(InteractPrompt::None, InteractAction::prompt);
        let equipped = self.inventory.equipped;
        let (active_mag, active_mag_cap, active_reserve) = match equipped {
            Some(w) => {
                let s = w.slot();
                (
                    self.inventory.mag[s],
                    weapon_spec(w).mag_capacity,
                    self.inventory.reserve[s],
                )
            }
            None => (0, 0, 0),
        };
        let (caches_total, caches_found) = if let Some(layout) = &self.fort_layout {
            let total = layout.caches.len().min(u8::MAX as usize) as u8;
            let stage_caches = self.stage.caches();
            let found = layout
                .caches
                .iter()
                .filter(|spec| {
                    stage_caches
                        .iter()
                        .find(|c| c.id == spec.id)
                        .is_some_and(|c| c.opened)
                })
                .count()
                .min(u8::MAX as usize) as u8;
            (total, found)
        } else {
            let total = self.stage.caches().len().min(u8::MAX as usize) as u8;
            let found = self
                .stage
                .caches()
                .iter()
                .filter(|c| c.opened)
                .count()
                .min(u8::MAX as usize) as u8;
            (total, found)
        };
        let siege = self.siege_hud();
        let objective_kind = match self.outcome {
            ActionOutcome::Won => ObjectiveKind::Won,
            ActionOutcome::Dead => ObjectiveKind::Dead,
            ActionOutcome::Playing => match &self.objective {
                Some(objective) => objective.hud(),
                None => match self.siege() {
                    Some(controller) => controller.objective_kind(),
                    None if self.is_fort_defense() => ObjectiveKind::FortBreather,
                    None if self.inventory.owned_mask == 0 => ObjectiveKind::Scavenge,
                    None => ObjectiveKind::Explore,
                },
            },
        };
        let alive_monsters = self
            .monsters
            .iter()
            .filter(|m| m.is_alive() || m.is_swelling())
            .count();
        let zombie_count = match self.siege() {
            Some(controller) => {
                let live_attackers = if self.is_fort_defense() {
                    alive_monsters
                } else if controller.is_mech_siege() {
                    self.mechs.siege_threats().count()
                } else {
                    controller.live_members(&self.monsters)
                };
                controller.remaining_wave_threats(live_attackers)
            }
            None => self.monsters.iter().filter(|m| m.is_alive()).count(),
        };
        let p_tile = Tile3D::from_vec2(self.player.position, self.player.floor);

        ActionHud {
            tick: self.tick,
            health: self.health,
            max_health: self.max_health,
            floor: self.player.floor,
            ammo: self.inventory.equipped_ammo_total(),
            armed: self.inventory.owned_mask != 0,
            equipped,
            owned_weapons_mask: self.inventory.owned_mask,
            active_mag,
            active_mag_cap,
            active_reserve,
            pistol_mag: self.inventory.mag[Weapon::Pistol.slot()],
            pistol_reserve: self.inventory.reserve[Weapon::Pistol.slot()],
            shotgun_mag: self.inventory.mag[Weapon::Shotgun.slot()],
            shotgun_reserve: self.inventory.reserve[Weapon::Shotgun.slot()],
            rocket_mag: self.inventory.mag[Weapon::RocketLauncher.slot()],
            rocket_reserve: self.inventory.reserve[Weapon::RocketLauncher.slot()],
            flamethrower_mag: self.inventory.mag[Weapon::Flamethrower.slot()],
            flamethrower_reserve: self.inventory.reserve[Weapon::Flamethrower.slot()],
            rifle_mag: self.inventory.mag[Weapon::AssaultRifle.slot()],
            rifle_reserve: self.inventory.reserve[Weapon::AssaultRifle.slot()],
            reloading: self.inventory.reload.is_some(),
            can_reload: self.inventory.can_reload(),
            reload_progress: self.inventory.reload_progress_pct(),
            medkits: self.inventory.medkits,
            can_heal: self.inventory.can_heal(self.health, self.max_health),
            zombie_count,
            zombies_total: self
                .siege()
                .map_or(self.zombies_total, SiegeController::active_wave_total),
            caches_found,
            caches_total,
            interact_prompt,
            read_open: self.read_open,
            read_id: if self.read_open {
                self.readable_id as u8
            } else {
                0
            },
            objective_kind,
            rocket_danger_close: equipped == Some(Weapon::RocketLauncher)
                && is_rocket_danger_close_3d(
                    &self.stage,
                    self.player,
                    self.player_body,
                    &self.monsters,
                    self.direct_aim(),
                ),
            indoors: self.stage.is_indoor(p_tile),
            outcome: self.outcome,
            player_pos: p_tile.pos(),
            district: self.current_district(),
            mounted: self.vehicles.mounted_hud(),
            siege,
        }
    }

    /// Spawn additional varied infected on walkable street/yard tiles for performance benchmarking.
    pub fn spawn_stress_monsters(&mut self, target_total: usize) {
        let (min, max, _) = self.stage.bounds();
        let kinds = [
            MonsterKind::Shambler,
            MonsterKind::Brisk,
            MonsterKind::Bloater,
            MonsterKind::Shooter,
        ];
        let mut cursor = 0u64;
        while self.monsters.len() < target_total && cursor < 20_000 {
            cursor += 1;
            let h = mix64(self.seed ^ cursor.wrapping_mul(0x517c_c1b7_2722_0a95));
            let x = min.x + (h % (max.x - min.x + 1) as u64) as i32;
            let y = min.y + ((h >> 16) % (max.y - min.y + 1) as u64) as i32;
            let tile = Tile3D::new(x, y, 0);
            if !self.stage.is_walkable(tile, false) {
                continue;
            }
            if tile.center().distance(self.player.position) < 2.2 {
                continue;
            }
            let kind = kinds[(cursor as usize) % kinds.len()];
            let id = match &mut self.stage {
                Stage::Residential(_) => {
                    let id = MonsterId(self.next_monster_id);
                    self.next_monster_id += 1;
                    id
                }
                Stage::County(county) => county.alloc_monster_id(),
            };
            self.monsters.push(Monster::new_in_world(
                id,
                kind,
                (cursor % 3) as u8,
                tile,
                &self.stage,
            ));
        }
        self.zombies_total = self.monsters.len().max(self.zombies_total);
    }
}

/// Quake's `PM_Friction`: above `PLAYER_STOP_SPEED` the velocity decays
/// exponentially at `PLAYER_GROUND_FRICTION` per second (the drop scales with
/// the current speed); at or below it a constant deceleration of
/// `PLAYER_STOP_SPEED * PLAYER_GROUND_FRICTION` brings the survivor to a clean
/// stop without reversing direction.
fn apply_ground_friction(velocity: Vec2) -> Vec2 {
    let speed = velocity.length();
    if speed <= 1e-4 {
        return Vec2::ZERO;
    }
    let control = speed.max(PLAYER_STOP_SPEED);
    let newspeed = (speed - control * PLAYER_GROUND_FRICTION * DT).max(0.0);
    velocity * (newspeed / speed)
}

#[cfg(test)]
mod tests {
    use crate::Ground;
    #[test]
    fn ground_friction_decays_exponentially_then_stops_linearly() {
        // Above stop speed the remaining fraction is constant per tick.
        let fast = Vec2::new(6.5, 0.0);
        let slowed = apply_ground_friction(fast);
        assert!((slowed.length() - 6.5 * (1.0 - PLAYER_GROUND_FRICTION * DT)).abs() < 1e-5);
        let again = apply_ground_friction(slowed);
        assert!(
            (again.length() - slowed.length() * (1.0 - PLAYER_GROUND_FRICTION * DT)).abs() < 1e-5
        );
        // Directions are preserved and deceleration never reverses the velocity.
        let diagonal = Vec2::new(1.0, -1.0);
        let dir = diagonal.normalized();
        let slowed_diag = apply_ground_friction(diagonal);
        assert!((slowed_diag.normalized() - dir).length() < 1e-5);

        // Below stop speed friction is a constant deceleration.
        let slow = Vec2::new(1.0, 0.0);
        assert!(
            (apply_ground_friction(slow).length()
                - (1.0 - PLAYER_STOP_SPEED * PLAYER_GROUND_FRICTION * DT))
                .abs()
                < 1e-5
        );

        // A full stop is reached and stays stopped.
        let mut v = Vec2::new(6.5, 0.0);
        let mut ticks = 0;
        while v.length() > 0.0 && ticks < 240 {
            v = apply_ground_friction(v);
            ticks += 1;
        }
        assert_eq!(v, Vec2::ZERO);
        assert!(
            ticks < 120,
            "friction should stop a runner in under 2s, took {ticks}"
        );
    }

    #[test]
    fn nearby_rocket_launches_player_once() {
        let mut game = ActionGame::residential(42);
        game.monsters.clear();
        let p = game.player_body.position;
        game.projectiles.push(Projectile {
            id: ProjectileId(900),
            kind: ProjectileKind::Rocket,
            owner: ActorId::Player,
            position: p + Vec3::new(0.4, 0.0, 0.15),
            velocity: Vec3::new(0.0, 0.0, -20.0),
            floor: game.player.floor,
            radius: 0.12,
            remaining_range: 10.0,
        });
        game.step(ActionInput::default());
        assert!(
            game.events
                .iter()
                .any(|event| matches!(event, ActionEvent::RocketBlast { .. }))
        );
        let initial = game.player_body.velocity;
        assert!(
            initial.z > 0.0 && !game.player_body.motion.is_grounded(),
            "{initial:?}"
        );
        game.step(ActionInput::default());
        assert!(
            game.player_body.velocity.z < initial.z,
            "gravity should act without another blast impulse"
        );
    }

    #[test]
    fn quake_jump_preserves_momentum_and_look_applies_before_shot() {
        let mut game = super::ActionGame::residential(42);
        game.monsters.clear();
        game.robot_enabled = false;
        // Use the open east-west street so a solid cache or companion cannot
        // stop the run-up to the jump.
        let (min, _) = game.block_bounds().unwrap();
        game.player.position = super::Tile3D::new(min.x + 7, min.y + 27, 0).center();
        game.inventory.equipped = Some(super::Weapon::Pistol);
        game.inventory.mag[super::Weapon::Pistol.slot()] = 5;
        for _ in 0..15 {
            game.step(super::ActionInput {
                movement: crate::Vec2::new(1.0, 0.0),
                ..Default::default()
            });
        }
        let speed = game.player_body.velocity.xy().length();
        assert!(speed > 2.0);
        game.step(super::ActionInput {
            jump: true,
            look: Some(super::LookInput {
                delta: crate::Vec2::new(0.3, 0.4),
                ..Default::default()
            }),
            fire: true,
            ..Default::default()
        });
        assert!(!game.player_body.motion.is_grounded());
        assert!(game.player_body.velocity.z > 0.0);
        assert!(game.player_body.velocity.xy().length() > speed * 0.9);
        assert!((game.view_angles().1 - 0.4).abs() < 0.001);
        let dir = game
            .events
            .iter()
            .find_map(|e| match e {
                super::ActionEvent::ShotFired { dir, .. } => Some(*dir),
                _ => None,
            })
            .expect("shot fired");
        assert!((dir.z - 0.4_f32.sin()).abs() < 0.05);
    }

    #[test]
    fn ots_chase_aim_converges_onto_monster_under_offset_crosshair() {
        let mut game = super::ActionGame::residential(42);
        game.monsters.clear();
        game.robot_enabled = false;
        let (min, _) = game.block_bounds().unwrap();
        let start_tile = super::Tile3D::new(min.x + 8, min.y + 27, 0);
        let (pz, psup, _) = crate::spatial::resolve_tile_support(&game.stage, start_tile);
        game.player.position = start_tile.center();
        game.player.facing = Vec2::new(1.0, 0.0);
        game.player_body = BodyState::from_pose_2d(game.player.position, game.player.facing, pz, psup);
        game.inventory.equipped = Some(Weapon::Pistol);
        game.inventory.mag[Weapon::Pistol.slot()] = 8;

        // Place a Shambler 5m ahead and 0.44m to the player's RIGHT (+y when facing East):
        // directly under the OTS right-shoulder crosshair, outside the body-center line of fire.
        let mut zombie = Monster::new_in_world(
            MonsterId(777),
            MonsterKind::Shambler,
            0,
            super::Tile3D::new(min.x + 13, min.y + 27, 0),
            &game.stage,
        );
        zombie.pos = game.player.position + Vec2::new(5.0, 0.44);
        zombie.body.position.x = zombie.pos.x;
        zombie.body.position.y = zombie.pos.y;
        game.monsters.push(zombie);

        let ots_look = super::LookInput {
            aim_origin_offset: Some(Vec2::new(0.44, 0.94)),
            pitch_limits: Some((-1.25, 1.15)),
            ..Default::default()
        };

        // First tick with look only: player_render_state().aim_dir must converge toward the zombie.
        game.step(super::ActionInput {
            look: Some(ots_look),
            ..Default::default()
        });
        let render_aim = game.player_render_state().aim_dir;
        assert!(
            render_aim.y > 0.05,
            "expected OTS render aim to converge rightward onto zombie, got {render_aim:?}"
        );

        // Next tick fires: the converged shot from the muzzle hits the zombie under the crosshair.
        game.step(super::ActionInput {
            look: Some(ots_look),
            fire: true,
            ..Default::default()
        });
        let hit_target = game.events.iter().any(|ev| {
            matches!(ev, ActionEvent::MonsterHit { id, .. } if *id == MonsterId(777))
        });
        assert!(hit_target, "expected OTS converged pistol shot to hit zombie under crosshair");
    }

    #[test]
    fn ots_chase_pitch_limits_sync_and_close_range_guard_prevents_backward_bend() {
        let mut game = super::ActionGame::residential(42);
        game.monsters.clear();
        game.robot_enabled = false;
        let (min, _) = game.block_bounds().unwrap();
        let start_tile = super::Tile3D::new(min.x + 8, min.y + 27, 0);
        let (pz, psup, _) = crate::spatial::resolve_tile_support(&game.stage, start_tile);
        game.player.position = start_tile.center();
        game.player.facing = Vec2::new(1.0, 0.0);
        game.player_body = BodyState::from_pose_2d(game.player.position, game.player.facing, pz, psup);
        game.inventory.equipped = Some(Weapon::Pistol);
        game.inventory.mag[Weapon::Pistol.slot()] = 8;

        // Synced Chase pitch limits prevent view_pitch dead-zone drift above +1.15 or below -1.25.
        game.step(super::ActionInput {
            look: Some(super::LookInput {
                delta: Vec2::new(0.0, 2.0),
                aim_origin_offset: Some(Vec2::new(0.44, 0.94)),
                pitch_limits: Some((-1.25, 1.15)),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!((game.view_angles().1 - 1.15).abs() < 1e-5);
        game.step(super::ActionInput {
            look: Some(super::LookInput {
                delta: Vec2::new(0.0, -4.0),
                aim_origin_offset: Some(Vec2::new(0.44, 0.94)),
                pitch_limits: Some((-1.25, 1.15)),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!((game.view_angles().1 - (-1.25)).abs() < 1e-5);

        // Reset pitch level and place a monster right beside the right shoulder (0.05m ahead):
        // close-range guard must keep the shot aimed forward instead of bending sideways/backward.
        game.view_pitch = 0.0;
        let mut close_zombie = Monster::new_in_world(
            MonsterId(888),
            MonsterKind::Shambler,
            0,
            start_tile,
            &game.stage,
        );
        close_zombie.pos = game.player.position + Vec2::new(0.05, 0.44);
        close_zombie.body.position.x = close_zombie.pos.x;
        close_zombie.body.position.y = close_zombie.pos.y;
        game.monsters.push(close_zombie);

        game.step(super::ActionInput {
            look: Some(super::LookInput {
                aim_origin_offset: Some(Vec2::new(0.44, 0.94)),
                pitch_limits: Some((-1.25, 1.15)),
                ..Default::default()
            }),
            ..Default::default()
        });
        let aim_dir = game.player_render_state().aim_dir;
        assert!(
            aim_dir.x > 0.99 && aim_dir.y.abs() < 0.05,
            "close-range guard should keep shot forward along aim_dir, got {aim_dir:?}"
        );
    }

    use super::*;
    use crate::WORLD_SIZE;

    #[test]
    fn expanding_county_walks_past_edge_and_keeps_encounter_edits_on_revisit() {
        let world = World::new(42);
        let mut game = ActionGame::county_with_world(world.clone());

        // Route around terrain and sites while crossing the authored county edge.
        let starts: Vec<_> = (0..WORLD_SIZE)
            .map(|y| Position::new(WORLD_SIZE - 8, y))
            .filter(|&p| world.walkable_at(p, 0))
            .collect();
        let mut queue: std::collections::VecDeque<_> = starts.iter().copied().collect();
        let mut previous: std::collections::HashMap<_, _> =
            starts.iter().map(|&p| (p, p)).collect();
        let goal = loop {
            let p = queue.pop_front().expect("walkable route into expansion");
            if p.x >= WORLD_SIZE + 12 {
                break p;
            }
            for (dx, dy) in [(1, 0), (0, 1), (-1, 0), (0, -1)] {
                let next = Position::new(p.x + dx, p.y + dy);
                if next.x < WORLD_SIZE - 16
                    || next.x > WORLD_SIZE + 24
                    || next.y < -64
                    || next.y >= WORLD_SIZE + 64
                    || previous.contains_key(&next)
                    || !world.walkable_at(next, 0)
                {
                    continue;
                }
                previous.insert(next, p);
                queue.push_back(next);
            }
        };
        let mut route = vec![goal];
        while previous[route.last().unwrap()] != *route.last().unwrap() {
            route.push(previous[route.last().unwrap()]);
        }
        route.reverse();
        let path_start = route[0];
        let start = game
            .teleport(Tile3D::from_pos(path_start, 0))
            .expect("eastbound edge route is reachable");
        assert!(start.x < WORLD_SIZE);
        game.monsters.clear();
        let mut waypoint = 1;
        for _ in 0..24_000 {
            let target = route[waypoint.min(route.len() - 1)];
            let delta = Vec2::new(
                target.x as f32 - game.player_pose().position.x,
                target.y as f32 - game.player_pose().position.y,
            );
            if delta.length() < 0.3 && waypoint + 1 < route.len() {
                waypoint += 1;
            } else {
                game.step(ActionInput {
                    movement: delta.normalized(),
                    ..ActionInput::default()
                });
                if game.player_pose().position.x > WORLD_SIZE as f32 {
                    break;
                }
            }
        }
        assert!(
            game.player_pose().position.x > WORLD_SIZE as f32,
            "input-driven travel should cross the original county edge"
        );
        let expanded_chunk = game.player_tile().x.div_euclid(crate::CHUNK_SIZE);
        assert!(expanded_chunk >= crate::CHUNKS_PER_SIDE);
        let before = game.block_bounds().expect("active county window");

        // Find a generated encounter close by, open its cache, then leave and
        // revisit after its chunk has been outside the active simulation window.
        let cy = game.player_tile().y.div_euclid(crate::CHUNK_SIZE);
        let encounter = (expanded_chunk - 2..=expanded_chunk + 2)
            .flat_map(|cx| (cy - 3..=cy + 3).map(move |cy| (cx, cy)))
            .find_map(|(cx, cy)| {
                world
                    .expansion_sites(cx, cy)
                    .loot
                    .first()
                    .copied()
                    .map(|site| (cx, cy, site))
            })
            .expect("an encounter lies near the crossed edge");
        let (cx, cy, loot_site) = encounter;
        let cache_tile = Tile3D::from_pos(loot_site.position, loot_site.floor);
        assert!(
            game.teleport(cache_tile).is_some(),
            "encounter cache reachable"
        );
        let cache_id = {
            let Stage::County(county) = &game.stage else {
                unreachable!()
            };
            county
                .caches()
                .iter()
                .find(|cache| cache.pos.pos() == loot_site.position)
                .expect("generated cache materialized")
                .id
        };
        game.player.position = cache_tile.center();
        game.events.clear();
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert!(
            game.events
                .iter()
                .any(|event| matches!(event, ActionEvent::Looted { at, .. }
            if at.pos() == loot_site.position)),
            "normal interact action consumes the cache"
        );
        let far = Tile3D::new(
            (cx + 20) * crate::CHUNK_SIZE + 8,
            (cy + 20) * crate::CHUNK_SIZE + 8,
            0,
        );
        assert!(game.teleport(far).is_some(), "far teleport succeeds");
        let (min, max) = game.block_bounds().expect("far active bounds");
        assert!(
            loot_site.position.x < min.x
                || loot_site.position.x > max.x
                || loot_site.position.y < min.y
                || loot_site.position.y > max.y
        );
        assert!(
            game.teleport(Tile3D::from_pos(loot_site.position, loot_site.floor))
                .is_some(),
            "encounter revisit succeeds"
        );
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        assert!(
            county
                .caches()
                .iter()
                .find(|cache| cache.id == cache_id)
                .unwrap()
                .opened
        );
        assert_ne!(
            before,
            game.block_bounds().expect("revisited active window")
        );
    }

    /// A far corner whose streaming window omits `pos`. The expanded view
    /// distance means the world's central band is part of every possible
    /// window, so positions inside it cannot be streamed out.
    fn far_corner_excluding(pos: Position) -> Option<Tile3D> {
        let always_loaded_start =
            (crate::CHUNKS_PER_SIDE - 1 - 2 * super::county::ACTIVE_CHUNK_RADIUS)
                * crate::CHUNK_SIZE;
        let always_loaded_end = super::county::WINDOW_SIZE - 1;
        let (x, x_outside) = if pos.x < always_loaded_start {
            (WORLD_SIZE - 2, true)
        } else if pos.x > always_loaded_end {
            (1, true)
        } else {
            (pos.x, false)
        };
        let (y, y_outside) = if pos.y < always_loaded_start {
            (WORLD_SIZE - 2, true)
        } else if pos.y > always_loaded_end {
            (1, true)
        } else {
            (pos.y, false)
        };
        (x_outside || y_outside).then_some(Tile3D::new(x, y, 0))
    }

    #[test]
    fn bulk_visibility_matches_point_queries_across_chunk_and_window_edges() {
        const SIDE: usize = 193;
        let mut game = ActionGame::county(42);
        for target in [Tile3D::new(257, 285, 0), Tile3D::new(-184, -154, 0)] {
            let deployed = game.teleport(target).expect("seed 42 deployment");
            // Offset the sample partly outside the active window to exercise
            // clipped edges along with all the resident chunk seams.
            let origin = Position::new(deployed.x - 172, deployed.y - 147);
            let floors = game.window_max_floors() + 1;
            let bulk = game.tile_visibility_grid(origin, SIDE, floors);
            for (index, visibility) in bulk.into_iter().enumerate() {
                let x = origin.x + (index % SIDE) as i32;
                let y = origin.y + (index / SIDE % SIDE) as i32;
                let floor = (index / (SIDE * SIDE)) as Floor;
                let tile = Tile3D::new(x, y, floor);
                let expected = game.tile_visibility(tile).unwrap_or(TileVisibility::Hidden);
                assert_eq!(visibility, expected, "{tile:?}");
            }
        }
    }

    /// The chunk lookup and horizontal reject must include every fixture whose
    /// resolved collider overlaps the query.
    #[test]
    fn prop_collider_index_never_drops_an_overlapping_fixture() {
        let game = ActionGame::county(42);
        assert!(!game.prop_anchors.is_empty(), "county has fixture props");
        for anchor in &game.prop_anchors {
            let def = anchor.id.def();
            let (sx, sy) = if matches!(anchor.facing, PropFacing::East | PropFacing::West) {
                (def.collision_max.y, def.collision_max.x)
            } else {
                (def.collision_max.x, def.collision_max.y)
            };
            let pivot = anchor.pivot(resolve_tile_support(&game.stage, anchor.tile).0);
            let collider = Aabb3::new(
                Vec3::new(pivot.x - sx, pivot.y - sy, pivot.z + def.collision_min.z),
                Vec3::new(pivot.x + sx, pivot.y + sy, pivot.z + def.collision_max.z),
            );
            for dx in -4..=4 {
                for dy in -4..=4 {
                    let center = Vec3::new(pivot.x + dx as f32, pivot.y + dy as f32, pivot.z);
                    let query = Aabb3::new(center - Vec3::splat(0.25), center + Vec3::splat(0.25));
                    if query.intersects(collider) {
                        let mut hits = Vec::new();
                        game.prop_colliders_in(query, &mut hits);
                        assert_eq!(
                            hits.iter().filter(|hit| hit.bounds == collider).count(),
                            1,
                            "fixture {:?} at ({dx}, {dy}) was missed or duplicated",
                            anchor.id
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn assault_rifle_held_fire_release_and_reload() {
        let mut game = ActionGame::residential(42);
        game.monsters.clear();
        let mut events = Vec::new();
        game.inventory = Inventory::new();
        game.inventory.collect_loot(
            CacheLoot {
                weapon: Some(Weapon::AssaultRifle),
                rifle_ammo: 48,
                ..CacheLoot::default()
            },
            &mut events,
        );
        let slot = Weapon::AssaultRifle.slot();
        assert_eq!(
            (game.inventory.mag[slot], game.inventory.reserve[slot]),
            (24, 24)
        );
        let mut shot_ticks = Vec::new();
        for tick in 0..25 {
            game.step(ActionInput {
                fire: true,
                ..ActionInput::default()
            });
            if game.events().iter().any(|event| {
                matches!(
                    event,
                    ActionEvent::ShotFired {
                        weapon: Weapon::AssaultRifle,
                        ..
                    }
                )
            }) {
                shot_ticks.push(tick);
            }
        }
        assert_eq!(shot_ticks, [0, 8, 16, 24]);
        assert_eq!(game.inventory.mag[slot], 20);
        for _ in 0..16 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.inventory.mag[slot], 20);
        game.step(ActionInput {
            reload: true,
            ..ActionInput::default()
        });
        for _ in 0..65 {
            game.step(ActionInput::default());
        }
        assert_eq!(
            (game.inventory.mag[slot], game.inventory.reserve[slot]),
            (24, 20)
        );
        assert_eq!(game.inventory.mag[Weapon::Pistol.slot()], 0);
    }

    #[test]
    fn new_runs_respect_debug_loadout_flag() {
        for game in [ActionGame::county(42), ActionGame::residential(42)] {
            let inventory = game.inventory();
            assert_eq!(inventory.medkits, 3);
            if option_env!("ZOMBIEBOX_DEBUG_LOADOUT") != Some("1") {
                let mut expected = Inventory::new();
                expected.medkits = 3;
                assert_eq!(*inventory, expected);
                continue;
            }

            assert_eq!(inventory.equipped, Some(Weapon::Axe));
            for weapon in Weapon::ALL {
                assert!(inventory.has_weapon(weapon));
                let slot = weapon.slot();
                let loaded = inventory.mag[slot];
                assert_eq!(loaded, weapons::weapon_spec(weapon).mag_capacity);
                let expected = match weapon {
                    Weapon::Axe => 0,
                    Weapon::Flamethrower => 100,
                    Weapon::AssaultRifle => 48,
                    _ => 20,
                };
                assert_eq!(u16::from(loaded) + inventory.reserve[slot], expected);
            }

            let mut inventory = inventory.clone();
            let mut events = Vec::new();
            assert!(inventory.select_weapon(Weapon::RocketLauncher, &mut events));
            inventory.collect_loot(
                CacheLoot {
                    rockets: 1,
                    ..CacheLoot::default()
                },
                &mut events,
            );
            assert_eq!(inventory.equipped_ammo_total(), 20);
        }
    }

    #[test]
    fn robot_deploys_near_player_and_preserves_state_across_a_county_revisit() {
        let mut game = ActionGame::county(42);
        let start = game.player_tile();
        let far = Tile3D::new(if start.x < 256 { 420 } else { 90 }, 250, 0);
        game.deploy(far).expect("fresh deployment");
        let robot = game.robot();
        assert!(robot.active && robot.health == ROBOT_MAX_HEALTH);
        assert!(robot.pose.position.distance(game.player.position) <= 2.0);
        assert!(game.command_robot(RobotCommand::Stay));
        game.robot.hurt(1, Vec2::ZERO);

        let deployment = game.player_tile();
        game.teleport(start).expect("leave the robot's chunk");
        assert!(!game.robot().active);
        assert_eq!(game.robot().pose, robot.pose);
        game.step(ActionInput::default());
        assert_eq!(game.robot().pose, robot.pose);
        game.teleport(deployment)
            .expect("return to the robot's chunk");
        assert!(game.robot().active);
        assert_eq!(game.robot().mode, RobotMode::Stay);
        assert_eq!(game.robot().health, ROBOT_MAX_HEALTH - 1);
        assert_eq!(game.robot().pose, robot.pose);
        assert!(game.deploy(start).is_none());
    }

    #[test]
    fn offensive_robot_winds_up_and_hits_an_infected_through_the_action_loop() {
        let mut game = ActionGame::residential(42);
        let robot = game.robot();
        let away_from_player = (robot.pose.position - game.player.position).normalized();
        let target_position = robot.pose.position + away_from_player * 0.72;
        let tile = Tile3D::from_vec2(target_position, robot.pose.floor);
        assert!(game.stage.is_walkable(tile, false));
        let id = MonsterId(1000);
        let mut infected = Monster::new_in_world(id, MonsterKind::Shambler, 0, tile, &game.stage);
        infected.pos = target_position;
        infected.hitstun_ticks = 90;
        game.monsters = vec![infected];
        assert!(game.command_robot(RobotCommand::Offensive));

        let mut windup = false;
        for _ in 0..60 {
            game.step(ActionInput::default());
            windup |= game.robot().behavior == RobotBehavior::Attack;
            if game.events().iter().any(|event| {
                matches!(event, ActionEvent::MonsterHit { id: target, .. } if *target == id)
            }) {
                assert!(windup);
                return;
            }
        }
        panic!("the robot did not land its melee attack");
    }

    #[test]
    fn shooter_bolt_hits_the_robot_before_the_survivor_and_repair_consumes_one_medkit() {
        let mut game = ActionGame::residential(42);
        let robot = game.robot();
        let toward_player = (game.player.position - robot.pose.position).normalized();
        assert!(toward_player.length_squared() > 0.5);
        let from = (robot.pose.position - toward_player * (ROBOT_SHAPE.radius + 0.16))
            .extend(robot.base_z + ROBOT_SHAPE.height * 0.5);
        game.projectiles.push(Projectile {
            id: ProjectileId(1),
            kind: ProjectileKind::ShooterBolt,
            owner: ActorId::Infected(MonsterId(1000)),
            position: from,
            velocity: toward_player.extend(0.0) * 180.0,
            floor: robot.pose.floor,
            radius: 0.03,
            remaining_range: 4.0,
        });
        let health = game.health;
        game.step(ActionInput::default());
        assert!(game.projectiles.is_empty());
        assert_eq!(game.robot().health, robot.health - 1);
        assert_eq!(game.health, health);

        game.inventory.medkits = 1;
        assert!(game.command_robot(RobotCommand::Repair));
        assert_eq!(game.inventory.medkits, 0);
        assert_eq!(game.robot().health, robot.health);
        assert!(!game.command_robot(RobotCommand::Repair));
    }

    #[test]
    fn motorcycle_crosses_the_seed_2_split_bank_bridge() {
        let world = World::new(2);
        let plan = world.town_plan().expect("seed 2 town plan");
        assert_eq!(plan.morphology, crate::TownMorphology::SplitBank);
        let (road, span) = plan
            .roads
            .iter()
            .find_map(|road| road.bridge.map(|span| (road, span)))
            .expect("split-bank bridge");
        let start = Tile3D::from_pos(road.centerline[span.first_sample - 4], 0);
        let exit = Tile3D::from_pos(road.centerline[span.last_sample + 4], 0);
        let direction = (exit.center() - start.center()).normalized();

        let mut game = ActionGame::county_with_world(world);
        assert_eq!(game.teleport(start), Some(start));
        game.monsters.clear();
        let bike_id = vehicles::vehicle_id(2, 0);
        let bike = game
            .vehicles
            .motorcycle_mut(bike_id)
            .expect("starter motorcycle");
        bike.body = game.player_body;
        bike.body.heading = direction.y.atan2(direction.x);
        game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        assert_eq!(game.mounted_vehicle(), Some(bike_id));

        let mut rode_deck = false;
        for _ in 0..600 {
            game.step(ActionInput {
                ride: Some(RideInput::Motorcycle(MotorcycleInput {
                    throttle: 0.55,
                    ..Default::default()
                })),
                ..Default::default()
            });
            let body = game.vehicles.motorcycle(bike_id).unwrap().body;
            rode_deck |= matches!(
                body.motion,
                MotionState::Grounded(crate::SupportId::Bridge(_))
            );
            if (body.position.xy() - exit.center()).dot(direction) >= 0.0 {
                break;
            }
        }
        assert!(rode_deck, "motorcycle used the bridge deck");
        assert_eq!(game.mounted_vehicle(), Some(bike_id));
        assert_eq!(game.hud().mounted.unwrap().condition_pct, 100);
        assert!(
            game.player.position.distance(exit.center()) < 0.8,
            "motorcycle reached the dry exit at {exit:?}, player {:?}",
            game.player.position
        );
    }

    #[test]
    fn disabled_motorcycle_skid_remains_in_registry_across_streaming_revisit() {
        let mut game = ActionGame::county(42);
        let (id, spawn, away) = game
            .vehicles
            .iter()
            .find_map(|(id, state)| {
                let bike = state.motorcycle()?;
                let spawn = Tile3D::from_vec2(bike.body.position.xy(), 0);
                far_corner_excluding(spawn.pos()).map(|away| (id, spawn, away))
            })
            .expect("a bike outside the always-loaded window");
        assert!(game.teleport(spawn).is_some());
        let bike = game.vehicles.motorcycle_mut(id).unwrap();
        bike.condition = 0;
        bike.phase = MotorcyclePhase::Skidding;
        bike.body.velocity = bike.body.facing_xy().extend(0.0) * 6.0;
        bike.recovery_ticks = 0;
        game.step(ActionInput::default());
        let moved = game.vehicles.motorcycle(id).unwrap().body.position;
        assert!(
            moved.xy().distance(spawn.center()) > 0.02,
            "disabled bike should finish its skid"
        );
        assert_eq!(game.vehicles.motorcycle(id).unwrap().condition, 0);
        assert!(game.teleport(away).is_some());
        assert!(game.vehicle_views().all(|(view_id, _)| view_id != id));
        assert!(game.teleport(spawn).is_some());
        let restored = game
            .vehicle_views()
            .find(|(view_id, _)| *view_id == id)
            .expect("bike restored by live position")
            .1;
        assert!(
            matches!(restored, VehicleView::Motorcycle(bike) if bike.condition == 0 && bike.phase == MotorcyclePhase::Skidding)
        );
    }

    #[test]
    fn an_operative_skidding_motorcycle_can_be_remounted() {
        let mut game = ActionGame::county(42);
        let (id, spawn) = game
            .vehicles
            .iter()
            .find_map(|(id, state)| {
                state
                    .motorcycle()
                    .map(|bike| (id, Tile3D::from_vec2(bike.body.position.xy(), 0)))
            })
            .expect("seeded bike");
        assert!(game.teleport(spawn).is_some());
        let bike = game.vehicles.motorcycle_mut(id).unwrap();
        bike.body.velocity = bike.body.facing_xy().extend(0.0) * 3.0;
        bike.phase = MotorcyclePhase::Skidding;
        bike.recovery_ticks = 0;

        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });

        assert_eq!(game.control_mode(), ControlMode::Motorcycle);
        assert_eq!(game.mounted_vehicle(), Some(id));
        let bike = game.vehicles.motorcycle(id).unwrap();
        assert_eq!(bike.phase, MotorcyclePhase::Rolling);
        assert!(
            bike.speed() > 2.5,
            "remount should keep the skid's momentum: {}",
            bike.speed()
        );
    }

    #[test]
    fn mounted_bike_disables_and_releases_rider_when_contact_uses_last_condition() {
        let mut game = ActionGame::county(42);
        let (id, state) = game.vehicles.iter().next().expect("seeded bike");
        let bike = state.motorcycle().unwrap();
        let bike_pos = bike.body.position;
        let forward = bike.body.facing_xy();
        let target_pos = bike_pos + forward.extend(0.0) * 0.25 + Vec3::new(0.0, 0.0, 0.8);
        let monster = game
            .monsters
            .iter_mut()
            .find(|m| m.alive && m.floor == 0)
            .expect("active infected");
        monster.body.position = target_pos - Vec3::new(0.0, 0.0, 0.8);
        monster.pos = target_pos.xy();
        let bike = game.vehicles.motorcycle_mut(id).unwrap();
        bike.condition = 1;
        bike.body.velocity = forward.extend(0.0) * 2.0;
        bike.phase = MotorcyclePhase::Rolling;
        game.vehicles.set_mounted(Some(id));
        game.sync_mounted_pose(id);

        game.step(ActionInput {
            ride: Some(RideInput::Motorcycle(MotorcycleInput::default())),
            ..ActionInput::default()
        });

        assert_eq!(game.vehicles.motorcycle(id).unwrap().condition, 0);
        assert_eq!(game.control_mode(), ControlMode::OnFoot);
        assert!(
            game.events()
                .iter()
                .any(|e| matches!(e, ActionEvent::VehicleCrash { id: got, .. } if *got == id))
        );
    }

    #[test]
    fn riderless_skid_hits_and_damages_an_infected() {
        let mut game = ActionGame::county(42);
        let (id, state) = game.vehicles.iter().next().expect("seeded bike");
        let pos = state.body().position;
        let forward = state.body().facing_xy();
        let target_pos = pos + forward.extend(0.0) * 0.25 + Vec3::new(0.0, 0.0, 0.8);
        let monster = game
            .monsters
            .iter_mut()
            .find(|m| m.alive && m.floor == 0)
            .expect("active infected");
        monster.body.position = target_pos - Vec3::new(0.0, 0.0, 0.8);
        monster.pos = target_pos.xy();
        let monster_id = monster.id;
        let monster_hp = monster.hp;
        let bike = game.vehicles.motorcycle_mut(id).unwrap();
        bike.phase = MotorcyclePhase::Skidding;
        bike.body.velocity = forward.extend(0.0) * 2.0;

        game.step(ActionInput::default());

        assert!(
            game.monsters
                .iter()
                .find(|m| m.id == monster_id)
                .unwrap()
                .hp
                < monster_hp
        );
        assert!(game.events().iter().any(|e| matches!(e, ActionEvent::VehicleImpact { id: got, target: Some(target), .. } if *got == id && *target == monster_id)));
    }

    #[test]
    fn projectile_views_use_3d_los_not_floor_visibility() {
        let mut game = ActionGame::residential(42);
        let house = game.house().unwrap();
        let south_y = house.y + house.height - 1;
        let wall_x = (house.x..house.x + house.width)
            .find(|x| game.stage.tile_kind(Tile3D::new(*x, south_y, 0)) == TileKind::ExteriorWall)
            .expect("starter house should have a solid south wall");
        let outside = Vec2::new(wall_x as f32, south_y as f32 + 1.0);
        let (z, support, _) = resolve_actor_support(&game.stage, outside, 0);
        game.player.position = outside;
        game.player.floor = 0;
        game.player_body = BodyState::from_pose_2d(outside, Vec2::new(0.0, -1.0), z, support);

        let eye = game.player_eye_position();
        let behind_wall = Vec3::new(wall_x as f32, south_y as f32 - 0.6, eye.z);
        assert!(
            !game.has_line_of_sight_to_point(behind_wall),
            "a solid exterior wall must occlude the point behind it"
        );
        let open_air = eye.with_z(eye.z + 5.0);
        assert!(
            game.has_line_of_sight_to_point(open_air),
            "open air above the player must be visible"
        );

        let base = Projectile {
            id: ProjectileId(1),
            kind: ProjectileKind::ShooterBolt,
            owner: ActorId::Infected(MonsterId(0)),
            position: behind_wall,
            velocity: Vec3::new(1.0, 0.0, 0.0),
            floor: 0,
            radius: 0.1,
            remaining_range: 10.0,
        };
        game.projectiles.clear();
        game.projectiles.push(base);
        game.projectiles.push(Projectile {
            id: ProjectileId(2),
            position: open_air,
            ..base
        });

        let views = game.projectiles();
        assert!(
            !views[0].visible_to_player,
            "projectile behind a solid wall stays secret"
        );
        assert!(
            views[1].visible_to_player,
            "projectile in open 3D space is visible regardless of its floor tile"
        );
    }

    #[test]
    fn brisk_analog_movement_respects_quiet_walk_and_walls() {
        let mut game = ActionGame::residential(42);
        let start = game.player_pose().position;
        game.step(ActionInput {
            movement: Vec2::new(1.0, 1.0),
            ..ActionInput::default()
        });
        let moved = game.player_pose().position;
        assert!(moved.x > start.x && moved.y > start.y);
        assert!((moved.distance(start) - 10.0 * 6.5 * DT * DT).abs() < 0.001);
        assert!(!game.player_render_state().quiet_walking);

        // Slow analog tilt enters quiet walk (zero footstep noise).
        game.step(ActionInput {
            movement: Vec2::new(0.4, 0.0),
            ..ActionInput::default()
        });
        assert!(game.player_render_state().quiet_walking);

        // Moving north into Starter House exterior wall stops cleanly.
        let h = game.house().unwrap();
        game.player.position = Vec2::new((h.x + 1) as f32, (h.y + h.height) as f32);
        for _ in 0..30 {
            game.step(ActionInput {
                movement: Vec2::new(0.0, -1.0),
                ..ActionInput::default()
            });
        }
        assert!(game.player.position.y > (h.y + h.height - 1) as f32 + PLAYER_RADIUS);
    }

    #[test]
    fn starter_axe_shatters_window_and_pistol_kills_infected() {
        let mut game = ActionGame::residential(42);
        assert_eq!(game.hud().health, PLAYER_MAX_HEALTH);
        assert_eq!(game.hud().zombie_count, 12);
        assert!(!game.hud().armed);

        // Collect starter Axe on front stoop (cache 0).
        let axe_pos = game.stage.caches()[0].pos;
        game.player.position = axe_pos.center();
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert_eq!(game.hud().equipped, Some(Weapon::Axe));
        assert!(game.hud().armed);

        // Aim north at Starter House south window and shatter it in 1 axe swing!
        let h = game.house().unwrap();
        let win_tile = Tile3D::new(h.x + 2, h.y + h.height - 1, 0);
        assert_eq!(game.stage.tile_kind(win_tile), TileKind::Window);
        game.player.position = Vec2::new(win_tile.x as f32, win_tile.y as f32 + 0.9);
        game.player.facing = Vec2::new(0.0, -1.0);
        game.step(ActionInput {
            fire: true,
            ..ActionInput::default()
        });
        assert_eq!(game.stage.tile_kind(win_tile), TileKind::BrokenWindow);

        // Collect Pistol cache inside Starter House, switch to Pistol, kill the last monster and continue the rendezvous.
        let pistol_pos = game.stage.caches()[1].pos;
        game.player.position = pistol_pos.center();
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        game.step(ActionInput {
            select_weapon: Some(Weapon::Pistol),
            ..ActionInput::default()
        });
        assert_eq!(game.hud().equipped, Some(Weapon::Pistol));
        assert_eq!(game.hud().active_mag, 8);
        assert_eq!(game.hud().active_reserve, 4);

        game.monsters.truncate(1);
        game.monsters[0] = Monster::new(
            MonsterId(99),
            MonsterKind::Shambler,
            0,
            Tile3D::new(pistol_pos.x + 2, pistol_pos.y, 0),
        );
        game.player.facing = Vec2::new(1.0, 0.0);
        // Clear fire cooldown before firing.
        for _ in 0..30 {
            game.step(ActionInput::default());
        }
        game.monsters[0].pos = game.player.position + Vec2::new(2.0, 0.0);
        game.step(ActionInput {
            fire: true,
            ..ActionInput::default()
        });
        assert_eq!(game.hud().zombie_count, 0);
        assert_eq!(game.outcome(), ActionOutcome::Playing);
        assert!(!game.events().contains(&ActionEvent::Won));
    }

    #[test]
    fn readable_spawn_fixture_requires_facing_and_opens_authoritative_text() {
        let mut game = ActionGame::residential(42);
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Read);
        let sign = game.readable_fixtures[0].1.tile;
        game.player.position = Vec2::new(sign.x as f32, sign.y as f32 + 0.72);
        game.player.facing = Vec2::new(0.0, -1.0);
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Read);
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        let hud = game.hud();
        assert!(hud.read_open);
        assert_eq!(hud.read_id, ReadableId::BirchDirectory as u8);
        game.player.facing = Vec2::new(0.0, 1.0);
        assert_ne!(game.hud().interact_prompt, InteractPrompt::Read);
    }

    #[test]
    fn birch_rendezvous_only_accepts_the_bound_directory() {
        let mut game = ActionGame::residential(42);
        let mut duplicate = game.readable_fixtures[0];
        duplicate.1.anchor_uid += 800;
        game.readable_fixtures.insert(0, duplicate);
        game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        assert_eq!(game.hud().read_id, ReadableId::BirchDirectory as u8);
        assert_eq!(game.hud().objective_kind, ObjectiveKind::ReadDirectory);
    }

    #[test]
    fn legacy_birch_clear_waits_for_bound_swelling_bloater() {
        let def =
            serde_json::from_str(include_str!("../../tests/fixtures/clear_block.json")).unwrap();
        for lethal in [false, true] {
            let mut game = ActionGame::residential_with_objective(42, &def);
            assert_eq!(game.hud().objective_kind, ObjectiveKind::ClearBlock);
            game.monsters.retain(|m| m.kind == MonsterKind::Bloater);
            game.monsters.truncate(1);
            game.monsters[0].state = ai::AwarenessState::DyingSwell { fuse_ticks: 2 };
            game.step(ActionInput::default());
            assert_eq!(game.outcome(), ActionOutcome::Playing);
            if lethal {
                game.health = 0;
            }
            game.step(ActionInput::default());
            assert_eq!(
                game.outcome(),
                if lethal {
                    ActionOutcome::Dead
                } else {
                    ActionOutcome::Won
                }
            );
        }
    }

    #[test]
    fn birch_rendezvous_requires_the_clue_and_a_ground_floor_arrival() {
        let mut game = ActionGame::residential(42);
        let destination = game
            .readable_fixtures
            .iter()
            .find(|(id, _)| *id == ReadableId::FuelPrices)
            .unwrap()
            .1
            .tile;
        let spawn = game.player.position;
        game.player.position = destination.center() + Vec2::new(0.0, 1.0);
        game.step(ActionInput::default());
        assert_eq!(game.hud().objective_kind, ObjectiveKind::ReadDirectory);

        game.player.position = spawn;
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert_eq!(game.hud().read_id, ReadableId::BirchDirectory as u8);
        assert_eq!(game.hud().objective_kind, ObjectiveKind::ReachStation);

        game.player.position = destination.center() + Vec2::new(0.0, 1.0);
        game.step(ActionInput::default());
        assert_eq!(game.outcome(), ActionOutcome::Won);
        assert!(game.hud().zombie_count > 0);
        assert_eq!(
            game.events()
                .iter()
                .filter(|e| **e == ActionEvent::Won)
                .count(),
            1
        );
        game.step(ActionInput::default());
        assert!(!game.events().contains(&ActionEvent::Won));
        assert_eq!(
            ActionGame::residential(42).hud().objective_kind,
            ObjectiveKind::ReadDirectory
        );
    }

    #[test]
    fn birch_rendezvous_survives_destroyed_signs_and_prioritizes_player_death() {
        for lethal in [false, true] {
            let mut game = ActionGame::residential(42);
            let directory = game
                .readable_fixtures
                .iter()
                .find(|(id, _)| *id == ReadableId::BirchDirectory)
                .unwrap()
                .1;
            game.prop_hp.insert(directory.anchor_uid, 0);
            let (_, pylon) = game
                .readable_fixtures
                .iter()
                .find(|(id, _)| *id == ReadableId::FuelPrices)
                .unwrap();
            let destination = pylon.tile;
            game.prop_hp.insert(pylon.anchor_uid, 0);
            game.step(ActionInput::default());
            assert_eq!(game.hud().objective_kind, ObjectiveKind::ReachStation);
            game.player.position = destination.center();
            if lethal {
                game.health = 0;
            }
            game.step(ActionInput::default());
            let expected = if lethal {
                ActionOutcome::Dead
            } else {
                ActionOutcome::Won
            };
            assert_eq!(game.outcome(), expected);
            assert_eq!(game.events().contains(&ActionEvent::Won), !lethal);
        }
    }

    #[test]
    fn craftsman_fridge_searches_without_chunk_rebuild_and_persists() {
        let mut game = ActionGame::county_with_population(World::new(42), false);
        let structure = game
            .world
            .fixture_plan()
            .expect("Craftsman fixture")
            .structures[0]
            .clone();
        let fridge = structure
            .props_world()
            .into_iter()
            .find(|prop| prop.id == PropId::Fridge)
            .expect("Craftsman fridge");
        let approach = match fridge.facing {
            PropFacing::North => Tile3D::new(fridge.tile.x, fridge.tile.y - 1, 0),
            PropFacing::South => Tile3D::new(
                fridge.tile.x,
                fridge.tile.y + i32::from(fridge.span.height),
                0,
            ),
            PropFacing::East => Tile3D::new(
                fridge.tile.x + i32::from(fridge.span.width),
                fridge.tile.y,
                0,
            ),
            PropFacing::West => Tile3D::new(fridge.tile.x - 1, fridge.tile.y, 0),
        };
        game.teleport(approach).expect("fridge approach streams");
        // Stand just outside the fridge collider, as a walking player would.
        let pivot = fridge.to_anchor().pivot(0.0);
        let front = match fridge.facing {
            PropFacing::North => Vec2::new(0.0, -1.0),
            PropFacing::East => Vec2::new(1.0, 0.0),
            PropFacing::South => Vec2::new(0.0, 1.0),
            PropFacing::West => Vec2::new(-1.0, 0.0),
        };
        game.player.position = Vec2::new(pivot.x + front.x * 0.9, pivot.y + front.y * 0.9);
        let terrain_before = game.stage.terrain_version();
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert!(
            game.prop_opened.contains(&fridge.anchor_uid),
            "the supported fridge container should open"
        );
        assert!(
            game.prop_views().iter().any(|view| {
                view.anchor_uid == fridge.anchor_uid && view.state == PropState::Opened
            }),
            "the opened prototype is exposed to the renderer"
        );
        assert_eq!(
            game.stage.terrain_version(),
            terrain_before,
            "container state must not rebuild static chunks"
        );

        let wake = game.world.wake_position();
        game.teleport(Tile3D::from_pos(wake, 0))
            .expect("teleport away from the Craftsman");
        game.teleport(approach)
            .expect("teleport back to the Craftsman");
        assert_eq!(
            game.prop_anchors()
                .iter()
                .filter(|anchor| anchor.anchor_uid == fridge.anchor_uid)
                .count(),
            1,
            "revisiting must not duplicate the fridge anchor"
        );
        assert!(game.prop_opened.contains(&fridge.anchor_uid));
    }

    #[test]
    fn craftsman_note_is_readable_and_wall_breach_persists() {
        let mut game = ActionGame::county(42);
        let structure = game.world.fixture_plan().unwrap().structures[0].clone();
        game.teleport(Tile3D::from_pos(structure.front_door, 0))
            .expect("Craftsman approach streams");
        let (readable, anchor) = *game
            .readable_fixtures
            .iter()
            .find(|(id, _)| *id == ReadableId::CraftsmanNote)
            .expect("Craftsman note is synced from the blueprint");
        let front = match anchor.facing {
            PropFacing::North => Vec2::new(0.0, -1.0),
            PropFacing::East => Vec2::new(1.0, 0.0),
            PropFacing::South => Vec2::new(0.0, 1.0),
            PropFacing::West => Vec2::new(-1.0, 0.0),
        };
        let approach = Tile3D::new(
            anchor.tile.x + front.x as i32,
            anchor.tile.y + front.y as i32,
            0,
        );
        game.teleport(approach).expect("note approach streams");
        game.player.facing = -front;
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Read);
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        let hud = game.hud();
        assert!(hud.read_open);
        assert_eq!(hud.read_id, readable as u8);

        // The reference Craftsman sits inside the band that the expanded view
        // distance always keeps materialized. Breach a streamable structure
        // instead so the revisit actually crosses an unloaded window.
        let (wall, inside, away) = game
            .world
            .fixture_plans()
            .into_iter()
            .flat_map(|plan| plan.structures.iter())
            .find_map(|structure| {
                structure
                    .blueprint
                    .cells
                    .iter()
                    .find_map(|(wall_local, cell)| {
                        if wall_local.floor != 0 || cell.kind != crate::BlueprintKind::ExteriorWall
                        {
                            return None;
                        }
                        let inside_local = [(1, 0), (-1, 0), (0, 1), (0, -1)]
                            .into_iter()
                            .find_map(|(du, dv)| {
                                let local =
                                    crate::LocalCell::new(wall_local.u + du, wall_local.v + dv, 0);
                                structure
                                    .blueprint
                                    .cells
                                    .iter()
                                    .find(|(candidate, _)| **candidate == local)
                                    .filter(|(_, cell)| {
                                        matches!(cell.kind, crate::BlueprintKind::Floor)
                                    })
                                    .map(|_| local)
                            })?;
                        let wall =
                            Tile3D::from_pos(structure.transform.local_to_world(*wall_local), 0);
                        let inside =
                            Tile3D::from_pos(structure.transform.local_to_world(inside_local), 0);
                        let away = far_corner_excluding(wall.pos())?;
                        Some((wall, inside, away))
                    })
            })
            .expect("a streamable exterior wall");
        game.teleport(inside).expect("interior approach streams");
        let result = game
            .damage_tile(wall, DamageKind::RocketBlast)
            .expect("wall takes rocket damage");
        assert!(result.destroyed);
        assert_eq!(game.stage.tile_kind(wall), TileKind::Rubble);
        game.teleport(away).expect("teleport away from the breach");
        let (min, max, _) = game.stage.bounds();
        assert!(
            wall.x < min.x || wall.x > max.x || wall.y < min.y || wall.y > max.y,
            "the breached wall should leave the active window"
        );
        game.teleport(inside).expect("teleport back to the breach");
        assert_eq!(
            game.stage.tile_kind(wall),
            TileKind::Rubble,
            "breached walls stay breached on revisit"
        );
    }

    #[test]
    fn roadside_direction_sign_reads_and_survives_streaming_revisit() {
        let mut game = ActionGame::county(42);
        let (readable, anchor) = *game
            .readable_fixtures
            .iter()
            .filter(|(id, _)| {
                matches!(
                    id,
                    ReadableId::RoadDowntownLeft
                        | ReadableId::RoadDowntownStraight
                        | ReadableId::RoadDowntownRight
                        | ReadableId::RoadHospitalLeft
                        | ReadableId::RoadHospitalStraight
                        | ReadableId::RoadHospitalRight
                        | ReadableId::RoadLakeLeft
                        | ReadableId::RoadLakeStraight
                        | ReadableId::RoadLakeRight
                )
            })
            .min_by_key(|(_, anchor)| anchor.tile.pos().distance(game.world.wake_position()))
            .expect("roadside sign readable streamed");
        let front = match anchor.facing {
            PropFacing::North => Vec2::new(0.0, -1.0),
            PropFacing::East => Vec2::new(1.0, 0.0),
            PropFacing::South => Vec2::new(0.0, 1.0),
            PropFacing::West => Vec2::new(-1.0, 0.0),
        };
        let approach = Tile3D::new(
            anchor.tile.x + front.x as i32,
            anchor.tile.y + front.y as i32,
            0,
        );
        game.teleport(approach).expect("sign approach streams");
        game.player.facing = -front;
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Read);
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert!(game.hud().read_open);
        assert_eq!(game.hud().read_id, readable as u8);

        let uid = anchor.anchor_uid;
        game.teleport(Tile3D::new(400, 400, 0))
            .expect("stream away from sign");
        game.teleport(approach)
            .expect("sign approach streams again");
        assert_eq!(
            game.prop_anchors()
                .iter()
                .filter(|a| a.anchor_uid == uid)
                .count(),
            1
        );
        assert_eq!(
            game.readable_fixtures
                .iter()
                .filter(|(_, a)| a.anchor_uid == uid)
                .count(),
            1
        );
        game.player.facing = -front;
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Read);
    }

    #[test]
    fn reference_street_player_can_walk_from_spawn_to_all_three_entries() {
        use std::collections::{HashMap, VecDeque};

        for seed in [42, u64::MAX] {
            let world = World::new(seed);
            let plans: Vec<_> = world
                .fixture_plans()
                .into_iter()
                .filter(|plan| {
                    let family = plan.structures[0].archetype;
                    ["craftsman_", "ranch_", "colonial_"]
                        .iter()
                        .any(|prefix| family.starts_with(prefix))
                })
                .collect();
            assert_eq!(plans.len(), 3);
            let spawn = ActionGame::county_with_world(world.clone())
                .player_tile()
                .pos();
            let mut previous = HashMap::from([(spawn, spawn)]);
            let mut queue = VecDeque::from([spawn]);
            while let Some(pos) = queue.pop_front() {
                for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                    let next = Position::new(pos.x + dx, pos.y + dy);
                    // The starter county is 512x512; the expanding world has roads
                    // out to +/-2^18 tiles, so an unbounded BFS never terminates.
                    if !(0..crate::WORLD_SIZE).contains(&next.x)
                        || !(0..crate::WORLD_SIZE).contains(&next.y)
                    {
                        continue;
                    }
                    if let std::collections::hash_map::Entry::Vacant(entry) = previous.entry(next)
                        && world
                            .tile_at(next)
                            .is_some_and(|tile| tile.ground.is_road() && tile.walkable())
                    {
                        entry.insert(pos);
                        queue.push_back(next);
                    }
                }
            }
            for plan in plans {
                let access = plan.frontage.access;
                let (dx, dy) = plan.frontage.side.inward();
                let mut pos = Position::new(access.x - dx, access.y - dy);
                let mut route = Vec::new();
                while pos != spawn {
                    route.push(pos);
                    pos = *previous.get(&pos).expect("street connects to spawn");
                }
                route.reverse();
                route.push(access);
                let name = plan.structures[0].name;
                let door = plan.structures[0].front_door;
                for &(mut start, end) in &plan.outdoor.paths {
                    assert_eq!(route.last(), Some(&start));
                    assert!(start.x == end.x || start.y == end.y);
                    while start != end {
                        start.x += (end.x - start.x).signum();
                        start.y += (end.y - start.y).signum();
                        route.push(start);
                    }
                }
                assert_eq!(route.last(), Some(&door));
                route.push(Position::new(door.x + dx, door.y + dy));

                let mut game = ActionGame::county_with_world(world.clone());
                game.monsters.clear();
                for pos in route {
                    let destination = Tile3D::from_pos(pos, 0).center();
                    let mut opened = false;
                    for _ in 0..90 {
                        let delta = destination - game.player.position;
                        if delta.length() < 0.22 {
                            break;
                        }
                        let interact = pos == door && !opened && delta.length() < 0.9
                            && game.hud().interact_prompt == InteractPrompt::OpenDoor;
                        opened |= interact;
                        game.step(ActionInput {
                            interact,
                            movement: if interact {
                                Vec2::ZERO
                            } else {
                                delta.normalized()
                            },
                            ..ActionInput::default()
                        });
                    }
                    assert!(
                        game.player.position.distance(destination) < 0.22,
                        "seed {seed} path to {name} blocked at {pos:?}, player {:?}",
                        game.player.position
                    );
                }
            }
        }
    }

    #[test]
    fn gas_station_motorcycle_drives_in_and_reverses_out() {
        for default_county in [false, true] {
            let world = if default_county {
                World::new(42)
            } else {
                World::with_fixture(42, crate::CountyFixture::GasStationLot)
            };
            let plans = world.fixture_plans();
            let plan = plans
                .iter()
                .find(|p| p.structures.iter().any(|s| s.archetype == "gas_canopy"))
                .unwrap();
            let transform = plan.structures[1].transform;
            let start_tile =
                Tile3D::from_pos(transform.local_to_world(crate::LocalCell::new(8, -6, 0)), 0);
            assert!(world.tile_at(start_tile.pos()).unwrap().ground.walkable());
            let pump = transform.local_to_world(crate::LocalCell::new(5, 3, 0));
            let (ix, iy) = transform.inward();
            let inward = Vec2::new(ix as f32, iy as f32);
            let mut game = ActionGame::county_with_world(world);
            assert_eq!(game.teleport(start_tile), Some(start_tile));
            game.monsters.clear();
            if default_county {
                let id = game
                    .vehicles
                    .iter()
                    .find_map(|(id, state)| state.motorcycle().map(|_| id))
                    .unwrap();
                let z = game.world.elevation_at(start_tile.center()).unwrap();
                let bike = game.vehicles.motorcycle_mut(id).unwrap();
                bike.body.position = start_tile.center().extend(z);
                bike.body.heading = inward.y.atan2(inward.x);
            }
            game.step(ActionInput {
                interact: true,
                ..Default::default()
            });
            assert_eq!(game.control_mode(), ControlMode::Motorcycle);
            let initial = game.player.position;
            let input = |throttle, brake| ActionInput {
                ride: Some(RideInput::Motorcycle(MotorcycleInput {
                    throttle,
                    brake,
                    steer: 0.0,
                    lean: 0.0,
                })),
                ..Default::default()
            };
            for _ in 0..170 {
                game.step(input(0.45, 0.0));
            }
            let inside = game.player.position;
            assert!(
                inside.distance(initial) > 8.5,
                "drive in {initial:?} → {inside:?}"
            );
            assert!((inside - Tile3D::from_pos(pump, 0).center()).dot(inward) > 0.0);
            for _ in 0..90 {
                if game.hud().mounted.unwrap().speed_mph_x10 == 0 {
                    break;
                }
                game.step(input(0.0, 1.0));
            }
            for _ in 0..1100 {
                game.step(input(0.0, 1.0));
                if game.player.position.distance(initial) < 0.3 {
                    break;
                }
            }
            let exit = game.player.position;
            eprintln!("gas motorcycle start {initial:?}, inside {inside:?}, exit {exit:?}");
            assert!(
                exit.distance(initial) < 0.3,
                "reverse out {inside:?} → {exit:?}"
            );
            assert_eq!(game.control_mode(), ControlMode::Motorcycle);
            assert_eq!(game.hud().mounted.unwrap().condition_pct, 100);
        }
    }

    #[test]
    fn gas_mart_public_wc_and_till_are_reachable() {
        let world = World::with_fixture(42, crate::CountyFixture::GasStationLot);
        let plan = world.fixture_plan().unwrap();
        let access = Tile3D::from_pos(plan.frontage.access, 0);
        let transform = plan.structures[0].transform;
        let till_uid = plan.structures[0]
            .props_world()
            .into_iter()
            .find(|p| p.id == PropId::CheckoutTill)
            .unwrap()
            .anchor_uid;
        let tile =
            |u, v| Tile3D::from_pos(transform.local_to_world(crate::LocalCell::new(u, v, 0)), 0);
        let mut game = ActionGame::county_with_world(world);
        assert_eq!(game.teleport(access), Some(access));
        game.monsters.clear();
        let walk = |game: &mut ActionGame, u, v| {
            let target = tile(u, v).center();
            for _ in 0..480 {
                let delta = target - game.player.position;
                if delta.length() < 0.12 {
                    return;
                }
                game.step(ActionInput {
                    movement: delta * 0.6,
                    ..Default::default()
                });
            }
            panic!(
                "gas route blocked at ({u},{v}), target {target:?}, player {:?}",
                game.player.position
            );
        };
        for (u, v) in [(18, -12), (18, -1), (10, -1)] {
            walk(&mut game, u, v);
        }
        assert_eq!(game.hud().interact_prompt, InteractPrompt::OpenDoor);
        game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        for (u, v) in [(10, 1), (8, 2)] {
            walk(&mut game, u, v);
        }
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Search);
        game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        assert!(game.prop_opened.contains(&till_uid));
        for (u, v) in [(9, 4), (3, 4), (3, 5)] {
            walk(&mut game, u, v);
        }
        assert_eq!(game.hud().interact_prompt, InteractPrompt::OpenDoor);
        game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        walk(&mut game, 3, 7);
    }

    #[test]
    fn grocery_public_and_service_routes_are_walkable_in_live_action() {
        for default_county in [false, true] {
            let world = if default_county {
                World::new(42)
            } else {
                World::with_fixture(42, crate::CountyFixture::GroceryLot)
            };
            let plans = world.fixture_plans();
            let plan = plans
                .iter()
                .find(|p| {
                    p.structures
                        .iter()
                        .any(|s| s.archetype == "grocery_open_span")
                })
                .expect("grocery parcel");
            let access = Tile3D::from_pos(plan.frontage.access, 0);
            let transform = plan.structures[0].transform;
            let tile = |u, v| {
                Tile3D::from_pos(transform.local_to_world(crate::LocalCell::new(u, v, 0)), 0)
            };
            let mut game = ActionGame::county_with_population(world, false);

            let walk = |game: &mut ActionGame, u, v| {
                let target = tile(u, v).center();
                for _ in 0..480 {
                    let delta = target - game.player.position;
                    if delta.length() < 0.08 {
                        return;
                    }
                    game.step(ActionInput {
                        movement: delta.normalized(),
                        ..ActionInput::default()
                    });
                }
                panic!(
                    "grocery route blocked at local ({u}, {v}) / {target:?}, player {:?} {:?}",
                    game.player.position,
                    game.outcome()
                );
            };
            let open = |game: &mut ActionGame, u, v| {
                assert_eq!(
                    game.hud().interact_prompt,
                    InteractPrompt::OpenDoor,
                    "grocery door at local ({u}, {v}), player {:?}",
                    game.player.position
                );
                game.step(ActionInput {
                    interact: true,
                    ..ActionInput::default()
                });
                assert!(matches!(
                    game.stage.tile_kind(tile(u, v)),
                    TileKind::Door { open: true, .. }
                ));
            };

            assert_eq!(game.teleport(access), Some(access));
            game.monsters.clear();
            walk(&mut game, 2, -2);
            walk(&mut game, 10, -2);
            walk(&mut game, 10, -1);
            open(&mut game, 10, 0);
            for (u, v) in [(10, 2), (9, 4), (9, 10), (3, 10), (3, 15)] {
                walk(&mut game, u, v);
            }
            open(&mut game, 3, 16);
            walk(&mut game, 3, 17);

            let apron = tile(17, -2);
            assert_eq!(game.teleport(apron), Some(apron));
            game.monsters.clear();
            for (u, v) in [(21, -2), (21, 23), (14, 23), (14, 22)] {
                walk(&mut game, u, v);
            }
            open(&mut game, 14, 21);
            walk(&mut game, 14, 20);
        }
    }

    #[test]
    fn ranch_garage_connection_is_walkable_in_live_action() {
        use crate::world::RoomKind;
        use crate::world::blueprint::SpaceId;

        let world = World::new(42);
        let structure = world
            .fixture_plans()
            .into_iter()
            .flat_map(|p| &p.structures)
            .find(|s| s.archetype.starts_with("ranch_l_wing"))
            .expect("reference street ranch");
        let room_id = |kind| {
            SpaceId::Room(
                structure
                    .blueprint
                    .rooms
                    .iter()
                    .find(|room| room.kind == kind)
                    .expect("ranch room")
                    .id,
            )
        };
        let garage = room_id(RoomKind::Garage);
        let utility = room_id(RoomKind::Storage);
        let kitchen = room_id(RoomKind::Kitchen);
        let mut crossings = Vec::new();
        for (from, to) in [(kitchen, utility), (utility, garage)] {
            let door = structure
                .blueprint
                .doors
                .iter()
                .find(|door| {
                    door.kind == crate::DoorKind::Interior
                        && (door.connects == (from, to) || door.connects == (to, from))
                })
                .expect("interior door along the garage to kitchen route");
            let (du, dv) = door.tangent.normal();
            let adjacent =
                |sign| crate::LocalCell::new(door.cell.u + du * sign, door.cell.v + dv * sign, 0);
            let sign = [-1, 1]
                .into_iter()
                .find(|&sign| {
                    structure
                        .blueprint
                        .cell(adjacent(sign))
                        .and_then(|cell| cell.room)
                        .map(SpaceId::Room)
                        == Some(to)
                })
                .expect("door opens onto the destination room");
            let transform = structure.transform;
            crossings.push((
                transform.local_to_world(adjacent(-sign)),
                transform.local_to_world(door.cell),
                transform.local_to_world(adjacent(sign)),
                to == garage,
            ));
        }

        let mut game = ActionGame::county_with_world(world);
        for (start, door, target, enters_garage) in crossings {
            let start_tile = Tile3D::from_pos(start, 0);
            let door_tile = Tile3D::from_pos(door, 0);
            let target_tile = Tile3D::from_pos(target, 0);
            assert_eq!(game.teleport(start_tile), Some(start_tile));
            game.monsters.clear();
            game.step(ActionInput {
                interact: true,
                ..ActionInput::default()
            });
            assert!(matches!(
                game.stage.tile_kind(door_tile),
                TileKind::Door { open: true, .. }
            ));
            for _ in 0..120 {
                let delta = target_tile.center() - game.player.position;
                if delta.length() < 0.22 {
                    break;
                }
                game.step(ActionInput {
                    movement: delta.normalized(),
                    ..ActionInput::default()
                });
            }
            assert!(
                game.player.position.distance(target_tile.center()) < 0.22,
                "interior crossing from {start:?} to {target:?} blocked"
            );
            if enters_garage {
                let info = game
                    .stage
                    .building_by_id(game.stage.building_id(target_tile))
                    .unwrap();
                assert_ne!(
                    info.cutaway_slot_at(start, 0),
                    info.cutaway_slot_at(target, 0)
                );
            }
        }
    }

    #[test]
    fn ranch_garage_door_interacts_as_one_opening_and_stays_open_on_revisit() {
        let world = World::new(42);
        let ranch = world
            .fixture_plans()
            .into_iter()
            .flat_map(|plan| &plan.structures)
            .find(|structure| structure.archetype.starts_with("ranch_l_wing"))
            .expect("reference street ranch");
        let mut parts: Vec<_> = ranch
            .blueprint
            .cells
            .iter()
            .filter_map(|(&local, cell)| match cell.kind {
                crate::BlueprintKind::GarageDoor { segment } => Some((segment, local)),
                _ => None,
            })
            .collect();
        parts.sort_unstable();
        assert_eq!(parts.len(), 3);
        let world_tile = |local: crate::LocalCell| {
            Tile3D::from_pos(ranch.transform.local_to_world(local), local.floor)
        };
        let door_tiles: Vec<_> = parts.iter().map(|&(_, local)| world_tile(local)).collect();
        let approaches: Vec<_> = parts
            .iter()
            .map(|&(_, local)| world_tile(crate::LocalCell::new(local.u, local.v - 1, local.floor)))
            .collect();
        let hospital = world
            .sites()
            .unwrap()
            .buildings
            .iter()
            .find(|building| building.kind == crate::BuildingKind::Hospital)
            .expect("county hospital")
            .entry;

        let mut game = ActionGame::county_with_world(world);
        let interact = ActionInput {
            interact: true,
            ..ActionInput::default()
        };
        let assert_open = |game: &ActionGame, expected| {
            for &tile in &door_tiles {
                assert!(
                    matches!(game.stage.tile_kind(tile), TileKind::GarageDoor { open, .. } if open == expected),
                    "garage segment at {tile:?} did not have open={expected}"
                );
            }
        };
        assert_eq!(game.teleport(approaches[0]), Some(approaches[0]));
        game.monsters.clear();
        assert_open(&game, false);
        assert_eq!(game.hud().interact_prompt, InteractPrompt::OpenDoor);
        game.step(interact);
        assert_open(&game, true);

        assert!(game.teleport(Tile3D::from_pos(hospital, 0)).is_some());
        assert_eq!(game.teleport(approaches[2]), Some(approaches[2]));
        game.monsters.clear();
        assert_open(&game, true);
        assert_eq!(game.hud().interact_prompt, InteractPrompt::CloseDoor);
        game.monsters.push(Monster::new(
            MonsterId(99),
            MonsterKind::Shambler,
            0,
            door_tiles[0],
        ));
        game.step(interact);
        assert_open(&game, true);
        game.monsters.clear();
        game.step(interact);
        assert_open(&game, false);
    }

    #[test]
    fn player_stops_at_solid_cache_and_living_body() {
        let mut game = ActionGame::fort_defense(42).expect("Fort Defense");
        let cache = game.fort_layout().unwrap().caches[0];
        let approach = Tile3D::new(cache.tile.x - 3, cache.tile.y, 0);
        assert_eq!(game.teleport(approach), Some(approach));
        let east = ActionInput { movement: Vec2::new(1.0, 0.0), ..ActionInput::default() };
        let west = ActionInput { movement: -east.movement, ..ActionInput::default() };
        for _ in 0..60 {
            game.step_player_movement(east);
        }
        let dist = game.player.position.distance(cache.tile.center());
        assert!((0.61..0.675).contains(&dist), "player stops at crate lip: {dist}");
        assert_eq!(game.hud().interact_prompt, InteractPrompt::Search);
        game.resolve_interact(false);
        assert!(game.caches().iter().any(|c| c.id == cache.id && c.opened));
        game.step_player_movement(east);
        assert!(game.player.position.distance(cache.tile.center()) >= 0.61);

        // Approach the round body head-on from the center of the aisle.
        let body_approach = Tile3D::new(approach.x + 2, approach.y, 0);
        assert_eq!(game.teleport(body_approach), Some(body_approach));
        let occupied = approach;
        game.monsters.push(Monster::new_in_world(
            MonsterId(44),
            MonsterKind::Shambler,
            0,
            occupied,
            &game.stage,
        ));
        for _ in 0..100 {
            game.step_player_movement(west);
        }
        let separation = PLAYER_RADIUS + game.monsters[0].radius();
        let stop_x = game.player.position.x;
        assert!((occupied.x as f32 + separation - stop_x).abs() < 0.02, "occupied={occupied:?}, body={:?}", game.player_body);
        game.monsters.clear();
        for _ in 0..20 {
            game.step_player_movement(west);
        }
        assert!(game.player.position.x < occupied.x as f32);
    }

    #[test]
    fn reference_street_parked_car_leaves_dwelling_entries_clear() {
        use crate::spatial::collision::sweep_circle_rect_2d;
        let world = World::with_fixture(42, crate::CountyFixture::ResidentialStreet);
        let doors: Vec<_> = world
            .fixture_plans()
            .iter()
            .flat_map(|p| &p.structures)
            .filter(|s| {
                ["craftsman_", "ranch_", "colonial_"]
                    .iter()
                    .any(|prefix| s.archetype.starts_with(prefix))
            })
            .flat_map(|structure| {
                structure
                    .blueprint
                    .doors
                    .iter()
                    .filter(|d| d.kind == crate::DoorKind::Exterior)
                    .map(|d| {
                        (
                            structure.transform.local_to_world(d.cell),
                            structure.door_axis_at(d.cell).unwrap(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(doors.len(), 3);
        let mut game = ActionGame::county_with_world(world);
        for (pos, axis) in doors {
            game.teleport(Tile3D::from_pos(pos, 0))
                .expect("stream entrance");
            let cars: Vec<_> = game
                .prop_anchors
                .iter()
                .filter(|a| a.id == PropId::Car)
                .collect();
            assert!(
                !cars.is_empty(),
                "reference street must materialize a parked car"
            );
            let center = Tile3D::from_pos(pos, 0).center();
            let base = resolve_tile_support(&game.stage, Tile3D::from_pos(pos, 0)).0;
            let mut colliders = Vec::new();
            game.prop_colliders_in(
                Aabb3::new(
                    center.extend(base - 0.1) - Vec3::new(2.0, 2.0, 0.0),
                    center.extend(base + PLAYER_HEIGHT) + Vec3::new(2.0, 2.0, 0.1),
                ),
                &mut colliders,
            );
            let normal = axis.normal();
            let dir = Vec2::new(normal.0 as f32, normal.1 as f32);
            for sign in [-1.0, 1.0] {
                assert!(
                    colliders.iter().all(|c| sweep_circle_rect_2d(
                        center - dir * (sign * 0.8),
                        dir * (sign * 1.6),
                        PLAYER_RADIUS,
                        c.bounds.min.xy(),
                        c.bounds.max.xy()
                    )
                    .is_none()),
                    "prop blocks entrance at {pos:?}"
                );
            }
        }
    }

    pub(super) fn walk_stair_waypoint(
        game: &mut ActionGame,
        destination: Vec2,
    ) -> Vec<ActionEvent> {
        let mut events = Vec::new();
        for _ in 0..120 {
            let delta = destination - game.player.position;
            if delta.length() < 0.10 {
                return events;
            }
            game.step(ActionInput {
                movement: delta.normalized() * 0.55,
                ..Default::default()
            });
            events.extend(game.events().iter().cloned());
        }
        panic!("cannot walk to {destination:?}: {:?}", game.player_body);
    }

    #[test]
    fn support_fixture_stairs_transition_in_both_directions() {
        let world = World::with_fixture(42, crate::CountyFixture::SupportLot);
        let structure = &world.fixture_plan().expect("support fixture").structures[0];
        let stairs = structure.blueprint.stairs[0];
        let lower = Tile3D::from_pos(structure.transform.local_to_world(stairs.lower_landing), 0);
        let upper = Tile3D::from_pos(structure.transform.local_to_world(stairs.upper_landing), 1);
        let mut game = ActionGame::county_with_world(world);
        assert_eq!(game.teleport(lower), Some(lower));
        for _ in 0..40 {
            game.step(ActionInput::default());
        }
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert_eq!(game.player_pose().floor, 0);
        for arrival in [upper, lower] {
            let events = walk_stair_waypoint(&mut game, arrival.center());
            assert_eq!(game.player_pose().floor, arrival.floor);
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(
                        event,
                        ActionEvent::FloorChanged { to_floor, via: FloorTransition::Stairs, .. }
                            if *to_floor == arrival.floor
                    ))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn colonial_approach_and_two_way_stairs_work_in_live_action() {
        for seed in [42, u64::MAX] {
            let world = World::with_fixture(seed, crate::CountyFixture::ColonialLot);
            let plan = world.fixture_plan().expect("Colonial review lot");
            assert_eq!(plan.zone, crate::world::blueprint::ZoneKind::Residential);
            let structure = &plan.structures[0];
            let access = plan.frontage.access;
            let front_door = structure.front_door;
            let paths = plan.outdoor.paths.clone();
            let (dx, dy) = plan.frontage.side.inward();
            let inside = Position::new(front_door.x + dx, front_door.y + dy);
            let stairs = structure.blueprint.stairs[0];
            let lower =
                Tile3D::from_pos(structure.transform.local_to_world(stairs.lower_landing), 0);
            let upper =
                Tile3D::from_pos(structure.transform.local_to_world(stairs.upper_landing), 1);
            let route_to_stairs = {
                use crate::world::blueprint::BlueprintKind;
                use std::collections::{HashMap, HashSet, VecDeque};
                let blueprint = &structure.blueprint;
                let hall_id = blueprint.cell(stairs.lower_landing).unwrap().room.unwrap();
                let hall: HashSet<_> = blueprint
                    .cells
                    .iter()
                    .filter(|(local, cell)| {
                        local.floor == 0
                            && cell.room == Some(hall_id)
                            && cell.kind == BlueprintKind::Floor
                    })
                    .map(|(&local, _)| structure.transform.local_to_world(local))
                    .collect();
                assert!(hall.contains(&inside));
                let mut pending = VecDeque::from([inside]);
                let mut previous = HashMap::from([(inside, inside)]);
                while let Some(pos) = pending.pop_front() {
                    if pos == lower.pos() {
                        break;
                    }
                    for (dx, dy) in [(1, 0), (0, 1), (-1, 0), (0, -1)] {
                        let next = Position::new(pos.x + dx, pos.y + dy);
                        if hall.contains(&next)
                            && let std::collections::hash_map::Entry::Vacant(entry) =
                                previous.entry(next)
                        {
                            entry.insert(pos);
                            pending.push_back(next);
                        }
                    }
                }
                let mut route = Vec::new();
                let mut pos = lower.pos();
                while pos != inside {
                    route.push(pos);
                    pos = *previous
                        .get(&pos)
                        .expect("stairs reachable through the entry hall");
                }
                route
            };
            let road = Position::new(access.x - dx, access.y - dy);
            assert!(
                world
                    .tile_at(road)
                    .is_some_and(|tile| tile.ground.is_road())
            );
            let mut game = ActionGame::county_with_world(world);
            let start = Tile3D::from_pos(road, 0);
            assert_eq!(game.teleport(start), Some(start));
            game.monsters.clear();
            let walk_to = |game: &mut ActionGame, pos: Position, door: bool| {
                let destination = Tile3D::from_pos(pos, 0).center();
                let mut opened = false;
                for _ in 0..90 {
                    let delta = destination - game.player.position;
                    if delta.length() < 0.19 {
                        break;
                    }
                    let interact = door && !opened && delta.length() < 0.9;
                    opened |= interact;
                    game.step(ActionInput {
                        movement: if interact { Vec2::ZERO } else { delta * 0.6 },
                        interact,
                        ..ActionInput::default()
                    });
                }
                assert!(
                    game.player.position.distance(destination) < 0.19,
                    "seed {seed} cannot reach {pos:?} from {:?}",
                    game.player.position
                );
            };
            walk_to(&mut game, access, false);
            let mut last = access;
            assert!(!paths.is_empty());
            for (start, end) in paths {
                assert_eq!(start, last);
                assert!(start.x == end.x || start.y == end.y);
                let mut pos = start;
                while pos != end {
                    pos.x += (end.x - pos.x).signum();
                    pos.y += (end.y - pos.y).signum();
                    walk_to(&mut game, pos, pos == front_door);
                }
                last = end;
            }
            assert_eq!(last, front_door);
            walk_to(&mut game, inside, false);
            for pos in route_to_stairs.into_iter().rev() {
                walk_to(&mut game, pos, false);
            }
            for arrival in [upper, lower] {
                let events = walk_stair_waypoint(&mut game, arrival.center());
                assert_eq!(game.player_pose().floor, arrival.floor);
                assert!(
                    events.iter().any(|event| matches!(
                        event,
                        ActionEvent::FloorChanged { to_floor, via: FloorTransition::Stairs, .. }
                            if *to_floor == arrival.floor
                    )),
                    "seed {seed} did not announce arrival at {arrival:?}"
                );
            }
        }
    }

    #[test]
    fn stairs_transition_to_floor_1_and_f1_window_drop_returns_to_floor_0() {
        let mut game = ActionGame::residential(42);
        let origin = game.stage.residential().unwrap().origin();
        game.player.position = Tile3D::new(origin.x + 10, origin.y + 22, 0).center();
        let mut transitions = 0;
        for (x, y) in [(12, 22), (12, 20)] {
            let arrival = Tile3D::new(origin.x + x, origin.y + y, 0).center();
            transitions += walk_stair_waypoint(&mut game, arrival)
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        ActionEvent::FloorChanged {
                            from_floor: 0,
                            to_floor: 1,
                            via: FloorTransition::Stairs,
                            ..
                        }
                    )
                })
                .count();
        }
        assert_eq!(game.player_pose().floor, 1);
        assert_eq!(transitions, 1);

        // Staying still does not oscillate back to Floor 0.
        for _ in 0..25 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.player_pose().floor, 1);

        // Shatter a Floor 1 south window and interact to drop safely to Floor 0 exterior.
        let h = game.house().unwrap();
        let f1_win = Tile3D::new(h.x + 2, h.y + h.height - 1, 1);
        assert_eq!(game.stage.tile_kind(f1_win), TileKind::Window);
        let _ = game
            .stage
            .residential_mut()
            .unwrap()
            .damage_tile(f1_win, DamageKind::Axe);
        assert_eq!(game.stage.tile_kind(f1_win), TileKind::BrokenWindow);

        game.player.position = Vec2::new(f1_win.x as f32, (f1_win.y - 1) as f32);
        assert_eq!(game.hud().interact_prompt, InteractPrompt::DropWindow);
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert_eq!(game.player_pose().floor, 0);
        assert_eq!(game.player_pose().position.y.round() as i32, f1_win.y + 1);
        assert!(game.events().iter().any(|e| matches!(
            e,
            ActionEvent::FloorChanged {
                from_floor: 1,
                to_floor: 0,
                via: FloorTransition::WindowDrop,
                ..
            }
        )));
    }

    #[test]
    fn aim_stays_locked_after_right_stick_release_while_moving() {
        let mut game = ActionGame::residential(42);
        game.step(ActionInput {
            aim: Some(Vec2::new(1.0, 0.0)),
            ..ActionInput::default()
        });
        game.step(ActionInput {
            movement: Vec2::new(0.0, 1.0),
            ..ActionInput::default()
        });
        assert_eq!(game.player_pose().facing, Vec2::new(1.0, 0.0));
    }

    #[test]
    fn aim_inside_deadzone_does_not_override_movement_heading() {
        let mut game = ActionGame::residential(42);
        game.step(ActionInput {
            movement: Vec2::new(1.0, 0.0),
            aim: Some(Vec2::new(0.0, AIM_DEADZONE * 0.5)),
            ..ActionInput::default()
        });
        let facing = game.player_pose().facing;
        assert!(
            (facing.x - 1.0).abs() < 1e-5 && facing.y.abs() < 1e-5,
            "tiny aim stick must not override movement heading, got {facing:?}"
        );
    }

    #[test]
    fn movement_inside_deadzone_does_not_change_heading() {
        let mut game = ActionGame::residential(42);
        let start = game.player_pose().facing;
        game.step(ActionInput {
            movement: Vec2::new(PLAYER_DEADZONE * 0.5, 0.0),
            ..ActionInput::default()
        });
        let facing = game.player_pose().facing;
        assert!(
            (facing - start).length() < 1e-5,
            "movement below the deadzone must not rotate the survivor, got {facing:?}"
        );
    }

    #[test]
    fn seed_replay_is_fully_deterministic() {
        let mut a = ActionGame::residential(42);
        let mut b = ActionGame::residential(42);
        for tick in 0..120 {
            let input = ActionInput {
                movement: if tick < 40 {
                    Vec2::new(0.4, -0.9)
                } else {
                    Vec2::new(-0.6, 0.2)
                },
                aim: (tick % 15 == 0).then_some(Vec2::new(1.0, -0.3)),
                interact: tick == 10 || tick == 55,
                fire: tick == 65 || tick == 90,
                ..ActionInput::default()
            };
            a.step(input);
            b.step(input);
            assert_eq!(a.hud(), b.hud());
            assert_eq!(a.player_pose(), b.player_pose());
            assert_eq!(a.zombie_poses(), b.zombie_poses());
        }
    }

    #[test]
    fn county_spawn_streams_chunks_and_does_not_auto_win() {
        let mut game = ActionGame::county(42);
        assert!(game.is_county());
        assert_eq!(game.mode(), ActionMode::County);
        assert_eq!(game.current_district(), District::Residential);
        assert_eq!(game.district_code(), 1);
        assert!(game.house().is_none());

        let spawn_tile = game.player_tile();
        assert!(game.stage.is_walkable(spawn_tile, false));
        assert!(!game.caches().is_empty());
        assert!(
            game.stage
                .caches()
                .iter()
                .any(|c| c.loot.weapon == Some(Weapon::Axe)),
            "starter Axe cache must be spawned"
        );
        assert!(
            game.stage
                .caches()
                .iter()
                .any(|c| c.loot.weapon == Some(Weapon::Pistol) && c.loot.pistol_ammo >= 12),
            "starter house must have Pistol + 12 rounds"
        );
        assert!(
            !game.monsters.is_empty(),
            "county window must contain infected"
        );
        for m in &game.monsters {
            assert!(
                m.pos.distance(game.player_pose().position) >= 4.4,
                "no monster should spawn right on top of wake_position"
            );
        }

        // Clearing local active monsters must NOT end a County run.
        game.monsters.clear();
        game.step(ActionInput::default());
        assert_eq!(game.outcome(), ActionOutcome::Playing);

        // Walking > 32 tiles across chunk seams via step() shifts the active 7x7 window seamlessly.
        let initial_bounds = game.block_bounds().unwrap();
        let mut dir = Vec2::new(1.0, 0.0);
        let mut walked_far = false;
        for step_idx in 0..800 {
            let p = game.player_tile().pos();
            if p.distance(spawn_tile.pos()) >= 34 {
                walked_far = true;
                break;
            }
            // Pick an unobstructed walkable cardinal neighbor moving away from spawn when stuck.
            let ahead = Position::new(
                (game.player_pose().position.x + dir.x * 0.9).round() as i32,
                (game.player_pose().position.y + dir.y * 0.9).round() as i32,
            );
            if !game.stage.is_walkable(Tile3D::from_pos(ahead, 0), false) || step_idx % 45 == 44 {
                let mut best_dir = dir;
                let mut best_score = i32::MIN;
                for (dx, dy) in [(1, 0), (0, 1), (-1, 0), (0, -1)] {
                    let cand = Position::new(p.x + dx, p.y + dy);
                    let cand2 = Position::new(p.x + dx * 2, p.y + dy * 2);
                    if game.stage.is_walkable(Tile3D::from_pos(cand, 0), false)
                        && game.stage.is_walkable(Tile3D::from_pos(cand2, 0), false)
                    {
                        let d_spawn = cand.distance(spawn_tile.pos()) as i32;
                        let road_bonus = if game
                            .world()
                            .tile_at(cand)
                            .is_some_and(|t| t.ground.is_road())
                        {
                            20
                        } else {
                            0
                        };
                        let score = d_spawn + road_bonus;
                        if score > best_score {
                            best_score = score;
                            best_dir = Vec2::new(dx as f32, dy as f32);
                        }
                    }
                }
                dir = best_dir;
            }
            game.step(ActionInput {
                movement: dir,
                ..ActionInput::default()
            });
        }
        assert!(walked_far, "player walked > 32 tiles across chunk seams");
        let after_bounds = game.block_bounds().unwrap();
        assert_ne!(initial_bounds, after_bounds);
    }

    #[test]
    fn county_three_floor_apartment_collapse_works() {
        let mut game = ActionGame::county(42);
        let world = game.world().clone();
        let sites = world.sites().unwrap();

        // Breaching an F0 load-bearing wall in 3F Apartments collapses F1 and F2 overhang onto F0.
        let apt = sites
            .buildings
            .iter()
            .find(|b| b.kind == crate::BuildingKind::Apartments)
            .expect("apartments exists");
        assert!(game.teleport(Tile3D::from_pos(apt.entry, 0)).is_some());
        let corner = Tile3D::new(apt.max.x, apt.max.y, 0);
        let adj_wall = Tile3D::new(apt.max.x - 1, apt.max.y, 0);
        let Stage::County(county) = &mut game.stage else {
            unreachable!();
        };
        let _ = county.damage_tile(adj_wall, DamageKind::RocketBlast);
        let res = county
            .damage_tile(corner, DamageKind::RocketBlast)
            .expect("breach corner pillar");
        assert!(res.collapsed_cells > 0);
        assert!(!county.has_floor(Tile3D::new(apt.max.x, apt.max.y, 1)));
        assert!(!county.has_floor(Tile3D::new(apt.max.x, apt.max.y, 2)));
    }

    #[test]
    fn county_teleport_persists_state_across_3f_apartments_and_hospital() {
        let mut game = ActionGame::county(42);
        let world = game.world().clone();
        let sites = world.sites().unwrap();

        // Find starter Axe cache, collect it, and shatter a nearby window in starter neighborhood.
        let axe_cache = game
            .stage
            .caches()
            .iter()
            .find(|c| c.loot.weapon == Some(Weapon::Axe))
            .copied()
            .expect("starter Axe cache");
        let axe_pos = axe_cache.pos;
        assert!(game.teleport(axe_pos).is_some());
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert_eq!(game.hud().equipped, Some(Weapon::Axe));
        assert_eq!(game.hud().objective_kind, ObjectiveKind::Explore);

        // Use a window on the starter house's street wall. This gives the
        // axe a perpendicular approach on the same foundation.
        let plan = world.fixture_plan().unwrap();
        let house = &plan.structures[0];
        let front = house
            .blueprint
            .doors
            .iter()
            .find(|door| door.kind == crate::DoorKind::Exterior)
            .unwrap()
            .cell
            .v;
        let (win_tile, adj_walk) = house
            .blueprint
            .cells
            .iter()
            .filter(|(tile, cell)| {
                tile.floor == 0 && tile.v == front && cell.kind == crate::BlueprintKind::Window
            })
            .find_map(|(&window, _)| {
                let stand = crate::LocalCell::new(window.u, window.v - 1, 0);
                house
                    .blueprint
                    .cell(stand)
                    .filter(|cell| cell.surface == Surface::Porch && cell.kind.walkable())?;
                Some((
                    Tile3D::from_pos(house.transform.local_to_world(window), 0),
                    Tile3D::from_pos(house.transform.local_to_world(stand), 0),
                ))
            })
            .expect("a front window reachable from the starter porch");
        assert!(game.teleport(adj_walk).is_some());
        game.player.facing = (win_tile.center() - game.player.position).normalized();
        game.step(ActionInput {
            fire: true,
            ..ActionInput::default()
        });
        assert_eq!(game.stage.tile_kind(win_tile), TileKind::BrokenWindow);

        // Teleport to Hospital, then to 3F Apartments and traverse 3F stairs (0 -> 1 -> 2 -> 1 -> 0).
        let hospital = sites
            .buildings
            .iter()
            .find(|b| b.kind == crate::BuildingKind::Hospital)
            .expect("hospital exists");
        assert!(game.teleport(Tile3D::from_pos(hospital.entry, 0)).is_some());
        assert_eq!(game.current_district(), District::Hospital);
        assert_eq!(game.district_code(), 3);

        let apt = sites
            .buildings
            .iter()
            .find(|b| b.kind == crate::BuildingKind::Apartments)
            .expect("3F apartments exists");
        let [first, second] = apt.stairs.as_slice() else {
            panic!("expected two apartment stair flights");
        };
        assert_ne!(first.lower, first.upper);
        assert_ne!(second.lower, second.upper);
        let first_bottom = Tile3D::new(first.lower.x - 1, first.lower.y, 0);
        let first_top = Tile3D::new(first.upper.x + 1, first.upper.y, 1);
        let second_bottom = Tile3D::new(second.lower.x + 1, second.lower.y, 1);
        let second_top = Tile3D::new(second.upper.x - 1, second.upper.y, 2);
        assert_eq!(game.teleport(first_bottom), Some(first_bottom));
        for arrival in [
            first_top,
            second_bottom,
            second_top,
            second_bottom,
            first_top,
            first_bottom,
        ] {
            walk_stair_waypoint(&mut game, arrival.center());
            assert_eq!(game.player_pose().floor, arrival.floor);
        }

        // Teleport back to chunk A and verify Axe, health, opened cache, and broken window persist!
        assert!(game.teleport(adj_walk).is_some());
        assert_eq!(game.hud().equipped, Some(Weapon::Axe));
        assert_eq!(game.hud().health, PLAYER_MAX_HEALTH);
        assert_eq!(game.stage.tile_kind(win_tile), TileKind::BrokenWindow);
        assert!(
            game.stage
                .caches()
                .iter()
                .find(|c| c.id == axe_cache.id)
                .is_some_and(|c| c.opened)
        );
    }

    #[test]
    fn county_teleport_rejects_deep_water_or_mountain_and_snaps_wall_to_walkable() {
        let mut game = ActionGame::county(42);
        let world = game.world().clone();

        // Find a deep water/mountain tile whose r <= 8 neighborhood has NO walkable tiles.
        let impassable_core = (0..WORLD_SIZE)
            .flat_map(|y| (0..WORLD_SIZE).map(move |x| Position::new(x, y)))
            .find(|&p| {
                (-8..=8_i32).all(|dy| {
                    (-8..=8_i32).all(|dx| {
                        let q = Position::new(p.x + dx, p.y + dy);
                        world
                            .tile_at(q)
                            .is_some_and(|t| matches!(t.ground, Ground::River | Ground::Lake))
                    })
                })
            })
            .expect("county has deep water or mountain core");

        let before_pose = game.player_pose();
        let before_bounds = game.block_bounds();
        assert_eq!(game.teleport(Tile3D::from_pos(impassable_core, 0)), None);
        assert_eq!(game.player_pose(), before_pose);
        assert_eq!(game.block_bounds(), before_bounds);

        // Teleporting onto a building wall snaps cleanly to a walkable interior/entry tile.
        let sites = world.sites().unwrap();
        let b = sites
            .buildings
            .iter()
            .find(|b| b.kind != crate::BuildingKind::ArmyBase)
            .expect("non-army building");
        let wall_tile = Tile3D::new(b.min.x, b.min.y, 0);
        let snapped = game
            .teleport(wall_tile)
            .expect("wall teleport snaps to walkable tile");
        assert!(game.stage.is_walkable(snapped, false));
        assert!(
            game.stage
                .circle_walkable(snapped.center(), snapped.floor, PLAYER_RADIUS, false)
        );
    }

    #[test]
    fn fall_injury_curve_handles_one_story_two_story_and_cliff_drops() {
        assert_eq!(ActionGame::compute_fall_damage(0.5), (0, 0));
        assert_eq!(
            ActionGame::compute_fall_damage(FLOOR_H),
            (0, DROP_RECOVERY_TICKS)
        );
        assert_eq!(ActionGame::compute_fall_damage(FLOOR_H * 2.0), (0, 16));
        assert_eq!(ActionGame::compute_fall_damage(FLOOR_H * 3.0), (0, 22));
        assert_eq!(ActionGame::compute_fall_damage(10.0), (0, 26));

        let mut game = ActionGame::residential(42);
        let start_hp = game.hud().health;
        let xy = game.player_body.position.xy();
        game.player_body = BodyState::airborne(
            xy.extend(10.0),
            Vec3::new(0.0, 0.0, -4.0),
            game.player_body.heading,
        );
        game.fall_peak_z = Some(10.0);

        let mut landed_ev = None;
        for _ in 0..120 {
            game.step(ActionInput::default());
            if let Some(ev) = game
                .events()
                .iter()
                .find(|e| matches!(e, ActionEvent::ActorLanded { .. }))
            {
                landed_ev = Some(*ev);
                break;
            }
        }
        let Some(ActionEvent::ActorLanded { damage, .. }) = landed_ev else {
            panic!("expected ActorLanded after high airborne drop");
        };
        assert_eq!(damage, 0);
        assert_eq!(game.hud().health, start_hp);
    }

    #[test]
    fn fixture_prop_collides_and_damage_is_uid_owned_across_span() {
        let mut game = ActionGame::residential(7);
        let tile = Tile3D::from_vec2(game.player.position, game.player.floor);
        let anchor = PropAnchor {
            anchor_uid: 0xfeed,
            tile,
            id: PropId::Sofa,
            span: PropSpan::new(2, 1),
            attachment: CellAttachment::Floor,
            facing: PropFacing::North,
            offset: Vec3::ZERO,
        };
        assert!(game.add_prop_fixture(anchor));
        assert!(
            game.prop_anchor_at(Tile3D::new(tile.x + 1, tile.y, tile.floor))
                .is_some()
        );
        let hp = anchor.id.def().durability;
        let first = game.damage_tile(tile, DamageKind::Axe).unwrap();
        assert!(first.damaged && !first.destroyed);
        let second = game
            .damage_tile(
                Tile3D::new(tile.x + 1, tile.y, tile.floor),
                DamageKind::RocketBlast,
            )
            .unwrap();
        assert!(second.destroyed || hp > 0);
    }

    #[test]
    fn birch_service_panel_uses_interact_prompt_to_toggle_sprinkler() {
        let mut game = ActionGame::residential(42);
        let panel = game
            .prop_anchors
            .iter()
            .find(|anchor| anchor.anchor_uid == 0x5350_5249_4e4b_0001)
            .copied()
            .expect("service panel sign");
        let switch = Tile3D::new(panel.tile.x - 1, panel.tile.y, 0);
        game.player.position = switch.center();
        game.player.floor = 0;
        game.player.facing = Vec2::new(1.0, 0.0);
        game.player_body = BodyState::from_pose_2d(
            game.player.position,
            game.player.facing,
            0.0,
            crate::spatial::SupportId::Terrain,
        );
        assert_eq!(
            game.compute_interact_action(false)
                .map(InteractAction::prompt),
            Some(InteractPrompt::SprinklerOn)
        );
        game.resolve_interact(false);
        assert!(game.sprinkler_active());
        assert_eq!(
            game.compute_interact_action(false)
                .map(InteractAction::prompt),
            Some(InteractPrompt::SprinklerOff)
        );
    }
}
