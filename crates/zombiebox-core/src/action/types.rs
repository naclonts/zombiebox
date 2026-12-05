//! Shared 2.5D types, world trait, input/HUD contracts, and gameplay events for `ActionGame`.

pub use crate::spatial::{BodyState, SpatialWorld, Vec2, Vec3};
use crate::{District, Position};

use super::PropId;
use super::vehicles::{MotorcycleCrashKind, MountedHud, RideInput, VehicleId};

pub const ACTION_TICKS_PER_SECOND: u32 = 60;
pub const DT: f32 = 1.0 / ACTION_TICKS_PER_SECOND as f32;
pub const BLOCK_WIDTH: usize = 36;
pub const BLOCK_HEIGHT: usize = 32;
pub const NUM_FLOORS: usize = 2; // Birch Street
pub const MAX_COUNTY_FLOORS: usize = 8;
pub const COUNTY_FLOORS: usize = MAX_COUNTY_FLOORS; // Procedural County (0=1F .. 7=8F)
pub const PLAYER_MAX_HEALTH: u8 = 6;

pub type Floor = u8; // 0 = ground (1F), 1 = 2F, 2 = 3F
pub type BuildingId = u16;
pub type CacheId = u64;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BuildingUid(pub u64);

impl BuildingUid {
    /// Packs signed 24-bit world tile coords `(wx, wy)` and 15-bit `sub_slot` into a non-zero `u64`.
    #[inline]
    pub const fn from_coords(wx: i32, wy: i32, sub_slot: u16) -> Self {
        assert!(sub_slot < (1 << 15), "building slot is out of range");
        let ux = biased_coord(wx);
        let uy = biased_coord(wy);
        Self((ux << 40) | (uy << 16) | ((sub_slot as u64) << 1) | 1)
    }
}

const fn biased_coord(coord: i32) -> u64 {
    const BIAS: i32 = 1 << 23;
    assert!(coord >= -BIAS && coord < BIAS, "coordinate is out of range");
    (coord + BIAS) as u64
}

/// Packs signed 24-bit chunk coordinates and a 15-bit local slot into the low 63 bits.
/// Bit 63 (`1 << 63`) is reserved for runtime/dynamic spawns.
#[inline]
pub const fn pack_chunk_slot_id(cx: i32, cy: i32, slot: u16) -> u64 {
    assert!(slot < (1 << 15), "chunk slot is out of range");
    (biased_coord(cx) << 39) | (biased_coord(cy) << 15) | slot as u64
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub struct MonsterId(pub u64);

impl MonsterId {
    #[inline]
    pub const fn from_chunk_slot(cx: i32, cy: i32, slot: u16) -> Self {
        Self(pack_chunk_slot_id(cx, cy, slot))
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum DoorAxis {
    #[default]
    AlongX,
    AlongY,
}

impl DoorAxis {
    pub const fn to_wall_orientation(self) -> WallOrientation {
        match self {
            Self::AlongX => WallOrientation::AlongX,
            Self::AlongY => WallOrientation::AlongY,
        }
    }
    pub const fn tangent(self) -> (i32, i32) {
        match self {
            Self::AlongX => (1, 0),
            Self::AlongY => (0, 1),
        }
    }
    pub const fn normal(self) -> (i32, i32) {
        match self {
            Self::AlongX => (0, 1),
            Self::AlongY => (1, 0),
        }
    }
}

pub const MAX_BUILDING_WINGS: usize = 8;
const SECONDARY_WING_SLOT_START: u16 = ((u16::MAX as usize + 1) / MAX_BUILDING_WINGS) as u16;
pub(super) const MAX_COMPACT_BUILDING_ID: BuildingId = SECONDARY_WING_SLOT_START - 1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WingRect {
    pub min_x: i32,
    pub min_y: i32,
    pub max_x: i32,
    pub max_y: i32,
    pub floors: u8,
}

impl WingRect {
    pub const fn new(min_x: i32, min_y: i32, max_x: i32, max_y: i32, floors: u8) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
            floors,
        }
    }
    pub const fn contains_xy(self, pos: Position) -> bool {
        pos.x >= self.min_x && pos.x <= self.max_x && pos.y >= self.min_y && pos.y <= self.max_y
    }
    pub fn contains_point_margin(self, xy: Vec2, margin: f32) -> bool {
        xy.x >= self.min_x as f32 - margin
            && xy.x <= self.max_x as f32 + margin
            && xy.y >= self.min_y as f32 - margin
            && xy.y <= self.max_y as f32 + margin
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum StairSegment {
    /// Legacy single-tile full-story flight (fallback when only 1 tile is available).
    #[default]
    Single = 0,
    /// Lower ramp tile of a multi-tile flight (`z_low -> z_low + 0.5 * FLOOR_H`).
    Lower = 1,
    /// Flat corner landing tile of a 3-tile L-landing flight (`z_low + 0.5 * FLOOR_H`).
    Landing = 2,
    /// Upper ramp tile of a multi-tile flight (`z_low + 0.5 * FLOOR_H -> z_low + FLOOR_H`).
    Upper = 3,
}

impl StairSegment {
    /// Normalized vertical elevation span `(start_frac, end_frac)` over `[0.0, 1.0] * FLOOR_H`.
    #[inline]
    pub const fn elevation_span(self) -> (f32, f32) {
        match self {
            Self::Single => (0.0, 1.0),
            Self::Lower => (0.0, 0.5),
            Self::Landing => (0.5, 0.5),
            Self::Upper => (0.5, 1.0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CustomCellSpec {
    pub pos: Position,
    pub floor: Floor,
    pub surface: Surface,
    pub kind: TileKind,
    pub material: Material,
    pub indoor: bool,
    pub load_bearing: bool,
    pub door_axis: Option<DoorAxis>,
    pub stair_dir: (i8, i8),
    pub stair_segment: StairSegment,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum ActionMode {
    BirchStreet = 0,
    #[default]
    County = 1,
}

/// Deterministic SplitMix64 hash for seeded variation and AI patrol rolls.
#[inline]
pub const fn mix64(mut n: u64) -> u64 {
    n = n.wrapping_add(0x9e37_79b9_7f4a_7c15);
    n = (n ^ (n >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    n = (n ^ (n >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    n ^ (n >> 31)
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Ord, PartialOrd)]
pub struct Tile3D {
    pub x: i32,
    pub y: i32,
    pub floor: Floor,
}

impl Tile3D {
    pub const fn new(x: i32, y: i32, floor: Floor) -> Self {
        Self { x, y, floor }
    }

    pub const fn from_pos(pos: Position, floor: Floor) -> Self {
        Self {
            x: pos.x,
            y: pos.y,
            floor,
        }
    }

    pub fn from_vec2(pos: Vec2, floor: Floor) -> Self {
        Self::new(pos.x.round() as i32, pos.y.round() as i32, floor)
    }

    pub const fn pos(self) -> Position {
        Position::new(self.x, self.y)
    }

    pub fn center(self) -> Vec2 {
        Vec2::new(self.x as f32, self.y as f32)
    }

    pub fn manhattan_2d(self, other: Self) -> u32 {
        self.x.abs_diff(other.x) + self.y.abs_diff(other.y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub position: Vec2,
    pub facing: Vec2,
    pub floor: Floor,
}

/// Lightweight county survivor presentation/state view. Survivors are kept
/// outside the infected roster so HUD threat counts and infected AI remain
/// unchanged while hosts can render the existing human rig.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SurvivorActivity {
    Holding,
    Traveling,
    Searching,
    Resting,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurvivorView {
    pub id: u64,
    pub pose: Pose,
    pub hp: u8,
    pub max_hp: u8,
    pub variant: u8,
    /// Absolute support elevation used by the 3D actor renderer.
    pub base_z: f32,
    pub firing: bool,
    pub speed: f32,
    pub equipped: Option<Weapon>,
    pub group_tint: u8,
    pub activity: SurvivorActivity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Surface {
    Air,
    Grass,
    Forest,
    Field,
    Trail,
    Road,
    Sidewalk,
    Driveway,
    Gravel,
    Bridge,
    Water,
    Mountain,
    Porch,
    WoodFloor,
    KitchenTile,
    Carpet,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MaterialCategory {
    None,
    Glass,
    Wood,
    Stone,
    Metal,
    Flesh,
    Caustic,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Material {
    None,
    Glass,
    WoodLight,
    WoodDoor,
    Drywall,
    WoodSiding,
    BrickMasonry,
    MetalPole,
    TreeWood,
    Flesh,
    Caustic,
}

impl Material {
    pub const fn category(self) -> MaterialCategory {
        match self {
            Self::None => MaterialCategory::None,
            Self::Glass => MaterialCategory::Glass,
            Self::WoodLight | Self::WoodDoor | Self::TreeWood => MaterialCategory::Wood,
            Self::Drywall | Self::WoodSiding | Self::BrickMasonry => MaterialCategory::Stone,
            Self::MetalPole => MaterialCategory::Metal,
            Self::Flesh => MaterialCategory::Flesh,
            Self::Caustic => MaterialCategory::Caustic,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PropKind {
    Table,
    Sofa,
    Counter,
    Bed,
    Crate,
    Fence,
    Mailbox,
    Bench,
    Shed,
    BirchTree,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TileKind {
    Empty,
    ExteriorWall,
    InteriorWall,
    Pillar,
    Window,
    BrokenWindow,
    Door {
        open: bool,
        exterior: bool,
    },
    /// One segment of a three-cell garage opening. Segment 1 is the center.
    GarageDoor {
        open: bool,
        segment: u8,
    },
    StairsUp,
    StairsDown,
    StairsBoth,
    Streetlight,
    BrokenStreetlight,
    Prop(PropKind),
    Rubble,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuildingStyle {
    BirchSage,
    BlueClapboard,
    ColonialBrick,
    WarmPutty,
    DowntownStorefront,
    DowntownOffice,
    DowntownApartments,
    HospitalClinical,
    PolicePrecinct,
    ArmyBarracks,
    WoodlandCabin,
    RuralBarn,
    RanchSage,
}

impl BuildingStyle {
    pub const fn has_pitched_roof(self) -> bool {
        self.roof_peak_rise() > 0.0
    }

    const fn roof_peak_rise(self) -> f32 {
        match self {
            Self::RanchSage => 0.48,
            Self::BirchSage
            | Self::BlueClapboard
            | Self::ColonialBrick
            | Self::WarmPutty
            | Self::WoodlandCabin
            | Self::RuralBarn => 0.95,
            _ => 0.0,
        }
    }

    /// Height above the eaves for the shared roof profile, using tile
    /// centers on the exterior walls as the start of the slope.
    pub fn roof_rise_at(self, wing: WingRect, x: f32, y: f32) -> f32 {
        let (left, right) = (wing.min_x as f32, wing.max_x as f32);
        let (near, far) = (wing.min_y as f32, wing.max_y as f32);
        let dx = ((x - left).min(right - x) / ((right - left) * 0.5).max(1.0)).clamp(0.0, 1.0);
        let dy = ((y - near).min(far - y) / ((far - near) * 0.5).max(1.0)).clamp(0.0, 1.0);
        self.roof_peak_rise() * dx.min(dy)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BuildingInfo {
    pub id: BuildingId,
    pub uid: BuildingUid,
    pub name: &'static str,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub floors: u8,
    pub style: BuildingStyle,
    pub front_door: Position,
    pub foundation_z: f32,
    pub wings: [WingRect; MAX_BUILDING_WINGS],
    pub wing_count: u8,
}

impl BuildingInfo {
    pub const fn single_wing_array(
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        floors: u8,
    ) -> ([WingRect; MAX_BUILDING_WINGS], u8) {
        let mut wings = [WingRect {
            min_x: 0,
            min_y: 0,
            max_x: 0,
            max_y: 0,
            floors: 0,
        }; MAX_BUILDING_WINGS];
        wings[0] = WingRect::new(x, y, x + width - 1, y + height - 1, floors);
        (wings, 1)
    }

    pub fn from_wings_slice(
        slice: &[WingRect],
        fallback: WingRect,
    ) -> ([WingRect; MAX_BUILDING_WINGS], u8) {
        let mut wings = [WingRect {
            min_x: 0,
            min_y: 0,
            max_x: 0,
            max_y: 0,
            floors: 0,
        }; MAX_BUILDING_WINGS];
        let count = slice.len().min(MAX_BUILDING_WINGS);
        if count == 0 {
            wings[0] = fallback;
            (wings, 1)
        } else {
            let mut i = 0;
            while i < count {
                wings[i] = slice[i];
                i += 1;
            }
            (wings, count as u8)
        }
    }

    pub fn effective_wing_count(&self) -> usize {
        if self.wing_count == 0 {
            1
        } else {
            (self.wing_count as usize).min(MAX_BUILDING_WINGS)
        }
    }

    pub fn wing_at(&self, index: usize) -> WingRect {
        if self.wing_count == 0 {
            WingRect::new(
                self.x,
                self.y,
                self.x + self.width - 1,
                self.y + self.height - 1,
                self.floors,
            )
        } else {
            self.wings[index.min(MAX_BUILDING_WINGS - 1)]
        }
    }

    pub fn wing_index_at(&self, pos: Position, floor: Floor) -> usize {
        (0..self.effective_wing_count())
            .find(|&i| {
                let wing = self.wing_at(i);
                wing.contains_xy(pos) && floor < wing.floors
            })
            .unwrap_or(0)
    }

    pub const fn cutaway_slot(&self, wing_index: usize) -> u16 {
        if self.id == 0 || wing_index == 0 {
            self.id
        } else {
            assert!(self.id <= MAX_COMPACT_BUILDING_ID && wing_index < MAX_BUILDING_WINGS);
            SECONDARY_WING_SLOT_START
                + (self.id - 1) * (MAX_BUILDING_WINGS - 1) as u16
                + (wing_index - 1) as u16
        }
    }

    pub fn cutaway_slot_at(&self, pos: Position, floor: Floor) -> u16 {
        self.cutaway_slot(self.wing_index_at(pos, floor))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TileVisibility {
    Hidden,
    Explored,
    Visible,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WallOrientation {
    AlongX,
    AlongY,
    Corner,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SpatialCell {
    pub surface: Surface,
    pub kind: TileKind,
    pub material: Material,
    pub building_id: BuildingId,
    pub orientation: WallOrientation,
    pub stair_dir: (i8, i8),
    pub stair_segment: StairSegment,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TileRenderInfo {
    pub surface: Surface,
    pub kind: TileKind,
    pub material: Material,
    pub hp: u16,
    pub max_hp: u16,
    pub building_id: BuildingId,
    pub indoor: bool,
    pub light: u8,
    pub visibility: TileVisibility,
    pub orientation: WallOrientation,
    pub stair_dir: (i8, i8),
    pub stair_segment: StairSegment,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LightKind {
    Streetlight,
    Porch,
    Cache,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightSourceView {
    pub pos: Vec2,
    /// Exact 3D emitter bulb position (`+1.65` streetlight, `+1.10` porch, `+0.35` cache above surface `z`).
    pub position: Vec3,
    pub floor: Floor,
    pub radius: f32,
    pub intensity: u8,
    pub active: bool,
    pub kind: LightKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DynamicFlashView {
    pub position: Vec3,
    pub floor: Floor,
    pub radius: f32,
    pub intensity: u8,
    pub ttl_ticks: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlastKind {
    Rocket,
    GasTank,
    FuelPump,
    MechWreck,
    BloaterCaustic,
}

impl BlastKind {
    pub const fn duration_ticks(self) -> u8 {
        match self {
            Self::Rocket => 81,
            Self::GasTank => 96,
            Self::FuelPump => 120,
            Self::MechWreck => 135,
            Self::BloaterCaustic => 69,
        }
    }

    pub const fn duration_seconds(self) -> f32 {
        self.duration_ticks() as f32 * DT
    }
}

/// Short-lived active explosion volume exposed via `ActionGame::blasts()` for snapshot/single-frame rendering.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlastView {
    pub id: u32,
    pub kind: BlastKind,
    pub position: Vec3,
    pub floor: Floor,
    pub radius: f32,
    /// Normalized blast lifecycle in `0.0..=1.0` (`0.0` at detonation -> `1.0` at expiry).
    pub progress: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TileObstruction {
    Open,
    BrokenWindow,
    IntactWindow,
    DoorClosed,
    LowProp(Material),
    Wall(Material),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DamageKind {
    Axe,
    Bullet,
    ShotgunPellet,
    RocketBlast,
    RocketSplash,
    MonsterMelee,
    CausticBurst,
    VehicleImpact,
    Thermal,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileDamageResult {
    pub damaged: bool,
    pub destroyed: bool,
    pub material: Material,
    pub old_kind: TileKind,
    pub new_kind: TileKind,
    pub sound_radius: f32,
    pub light_changed: bool,
    pub collapsed_cells: u8,
}

/// Environment interface shared between `block.rs`, `county.rs`, `weapons.rs`, and `ai.rs`.
pub trait CombatWorld: SpatialWorld {
    /// Inclusive world XY bounds and number of floors.
    fn bounds(&self) -> (Position, Position, u8);
    /// Monotonic counter incremented whenever doors, windows, props, walls, or lights change.
    fn terrain_version(&self) -> u64;
    fn obstruction(&self, tile: Tile3D) -> TileObstruction;
    /// True if solid flooring or ground exists at `tile`.
    fn has_floor(&self, tile: Tile3D) -> bool;
    /// True if an actor can walk onto `tile`.
    fn is_walkable(&self, tile: Tile3D, can_vault_window: bool) -> bool;
    /// Reserved obstacle tiles may be approached as interaction goals.
    fn has_supply_crate(&self, _tile: Tile3D) -> bool {
        false
    }
    /// Building ID (`0` = outdoors, `1..` = buildings).
    fn building_id(&self, tile: Tile3D) -> BuildingId;
    /// If `tile` is a stair tile, returns `(paired_tile_on_other_floor, landing_dir)`.
    fn stair_link(&self, tile: Tile3D) -> Option<(Tile3D, (i8, i8))>;
    /// If `tile` is a stair tile (including 3-floor `StairsBoth`), returns up to 2 links.
    #[allow(clippy::type_complexity)]
    fn stair_links(&self, tile: Tile3D) -> ([Option<(Tile3D, (i8, i8))>; 2], usize) {
        match self.stair_link(tile) {
            Some(link) => ([Some(link), None], 1),
            None => ([None, None], 0),
        }
    }
    /// If `tile` is a broken F1 window or collapsed F1 exterior edge, returns F0 landing tile.
    fn window_drop_target(&self, tile: Tile3D) -> Option<Tile3D>;
    /// The wall tangent at a window, shared with its collision geometry.
    fn window_orientation(&self, _tile: Tile3D) -> Option<WallOrientation> {
        None
    }
    /// If `window` is a broken F0 window, returns the clear tile on the opposite side from `from`.
    fn window_vault_target(&self, from: Tile3D, window: Tile3D) -> Option<Tile3D>;
    /// Effective normalized light level at `tile` in `0.0..=1.0` (used for AI sight range).
    fn light_level(&self, tile: Tile3D) -> f32;
    /// Apply structural/prop damage to `tile`.
    fn damage_tile(&mut self, tile: Tile3D, kind: DamageKind) -> Option<TileDamageResult>;
    /// Open or close a door at `tile`; returns `Some(now_open)`.
    fn toggle_door(&mut self, tile: Tile3D) -> Option<bool>;
    /// Add a short-lived flash light (muzzle flash, rocket blast) without dirtying static light.
    fn register_dynamic_flash(
        &mut self,
        pos: Vec3,
        floor: Floor,
        radius: f32,
        intensity: u8,
        ttl_ticks: u8,
    );
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum Weapon {
    Axe = 0,
    Pistol = 1,
    Shotgun = 2,
    RocketLauncher = 3,
    Flamethrower = 4,
    AssaultRifle = 5,
}

impl Weapon {
    pub const COUNT: usize = 6;
    pub const ALL: [Self; Self::COUNT] = [
        Self::Axe,
        Self::Pistol,
        Self::Shotgun,
        Self::RocketLauncher,
        Self::Flamethrower,
        Self::AssaultRifle,
    ];

    pub const fn slot(self) -> usize {
        self as usize
    }

    pub const fn bit(self) -> u8 {
        1u8 << (self as u8)
    }

    pub const fn from_slot(slot: u8) -> Option<Self> {
        match slot {
            0 => Some(Self::Axe),
            1 => Some(Self::Pistol),
            2 => Some(Self::Shotgun),
            3 => Some(Self::RocketLauncher),
            4 => Some(Self::Flamethrower),
            5 => Some(Self::AssaultRifle),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheKind {
    Weapon,
    Ammo,
    Medkit,
    Mixed,
    DroppedAmmo,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CacheLoot {
    pub weapon: Option<Weapon>,
    pub pistol_ammo: u16,
    pub shotgun_ammo: u16,
    pub rockets: u16,
    pub flame_fuel: u16,
    pub rifle_ammo: u16,
    pub medkits: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CacheView {
    pub id: CacheId,
    pub pos: Tile3D,
    /// Exact 3D ground/floor support position `(pos.x as f32, pos.y as f32, support_z)`.
    pub world_pos: Vec3,
    pub kind: CacheKind,
    pub loot: CacheLoot,
    pub opened: bool,
    pub nearby: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum InteractPrompt {
    #[default]
    None = 0,
    Search = 1,
    OpenDoor = 2,
    CloseDoor = 3,
    ClimbWindow = 4,
    DropWindow = 5,
    // Discriminants 6 and 7 (`StairsUp` / `StairsDown`) are unused since stairs are walk-only;
    // keep discriminants `8..=14` unchanged for C FFI ABI compatibility.
    #[deprecated(note = "Stairs are traversed by walking; kept only to preserve FFI discriminants")]
    StairsUp = 6,
    #[deprecated(note = "Stairs are traversed by walking; kept only to preserve FFI discriminants")]
    StairsDown = 7,
    Mount = 8,
    Dismount = 9,
    RightBike = 10,
    Read = 11,
    SprinklerOn = 12,
    SprinklerOff = 13,
    Talk = 14,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum FortDialogue {
    #[default]
    None = 0,
    Offer = 1,
    Thanks = 2,
    Lost = 3,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum ObjectiveKind {
    #[default]
    Scavenge = 0,
    ClearBlock = 1,
    Won = 2,
    Dead = 3,
    Explore = 4,
    ReadDirectory = 5,
    ReachStation = 6,
    DefendFort = 7,
    FortBreather = 8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SiegeHud {
    pub wave: u8,
    pub total_waves: u8,
    pub breather_secs: u8,
    pub defenders_alive: u8,
    pub defenders_total: u8,
    pub active_wave: bool,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ProjectileId(pub u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectileKind {
    Rocket,
    ShooterBolt,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectileView {
    pub id: ProjectileId,
    pub kind: ProjectileKind,
    /// Authoritative 3D center position (`+z` up).
    pub position: Vec3,
    /// Authoritative 3D velocity vector (`+z` up).
    pub velocity: Vec3,
    pub radius: f32,
    /// Horizontal XY projection (`== position.xy()`).
    pub pos: Vec2,
    /// Horizontal unit direction (`== velocity.xy().normalized()`).
    pub dir: Vec2,
    pub floor: Floor,
    /// World-space Z coordinate (`== position.z`).
    pub z: f32,
    /// Gameplay fog-of-war gate: clear 3D line of sight from the player's eye.
    ///
    /// This deliberately ignores floor-tile visibility: a projectile in open air above
    /// a shrouded/explored tile can still be visible. Callers that render projectiles
    /// should rely on GPU depth testing for world occlusion and use this only to keep
    /// genuinely unseen volumes (for example rooms hidden behind solid walls) secret.
    pub visible_to_player: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize)]
#[repr(u8)]
#[serde(rename_all = "lowercase")]
pub enum MonsterKind {
    Shambler = 0,
    Brisk = 1,
    Bloater = 2,
    Shooter = 3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum AwarenessIcon {
    Unaware = 0,
    Investigating = 1,
    Alert = 2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonsterView {
    pub id: MonsterId,
    pub kind: MonsterKind,
    pub variant: u8,
    /// Horizontal foot position (`== body.position.xy()`).
    pub pos: Vec2,
    pub facing: Vec2,
    pub floor: Floor,
    /// Authoritative 3D kinematic body state (`position` is foot contact in `+z` up world space).
    pub body: BodyState,
    /// Upward ground normal at the foot contact (simulation `+z` up).
    /// `Vec3::Z` on flat ground, floors, stairs, or while airborne.
    pub ground_normal: Vec3,
    /// Authoritative world-space foot elevation (`== body.position.z`).
    pub elevation: f32,
    /// World-space eye position (`+z` up).
    pub eye_pos: Vec3,
    pub hp: u8,
    pub max_hp: u8,
    pub awareness: AwarenessIcon,
    pub telegraph_progress: Option<f32>,
    pub telegraph_dir: Vec2,
    pub telegraph_target: Option<(Vec2, Floor)>,
    /// World-space 3D Shooter aim origin, unit 3D direction, and world-clipped 3D laser endpoint.
    pub telegraph_origin: Vec3,
    pub telegraph_dir3: Vec3,
    pub telegraph_target3: Option<Vec3>,
    pub hitstun: bool,
    pub swelling: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoiseKind {
    Footstep,
    WindowVault,
    WindowDrop,
    DoorToggle,
    AxeSwing,
    GlassShatter,
    PropBreak,
    PistolShot,
    ShotgunBlast,
    RocketLaunch,
    RocketBlast,
    BloaterBurst,
    ShooterShot,
    MedkitUse,
    Collapse,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NoiseEvent {
    pub origin: Vec2,
    pub origin_z: f32,
    pub floor: Floor,
    pub radius: f32,
    pub priority: u8,
    pub kind: NoiseKind,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LookInput {
    pub delta: Vec2,
    pub stick: Vec2,
    /// Optional `(right_offset, height_z)` of the screen-center crosshair ray origin relative
    /// to player feet in player-local horizontal-right & world-up coordinates.
    /// `None` defaults to `(0.0, PLAYER_EYE_HEIGHT)`.
    pub aim_origin_offset: Option<Vec2>,
    /// Optional `(min_pitch, max_pitch)` in simulation radians (`+` = up, `-` = down)
    /// synchronized with the active camera's pitch limits (`None` defaults to `(-1.35, 1.35)`).
    pub pitch_limits: Option<(f32, f32)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionInput {
    /// Directional movement, with analog magnitude preserved up to one (`<= 0.52` is quiet walk).
    pub movement: Vec2,
    pub jump: bool,
    pub look: Option<LookInput>,
    /// Aim direction. A zero vector or `None` preserves the prior aim direction.
    pub aim: Option<Vec2>,
    pub fire: bool,
    pub interact: bool,
    pub select_weapon: Option<Weapon>,
    pub cycle_weapon: bool,
    pub reload: bool,
    pub use_medkit: bool,
    pub quiet_walk: bool,
    /// Vehicle controls. Accepted only when the tick starts in the matching mode.
    pub ride: Option<RideInput>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionOutcome {
    Playing,
    Dead,
    Won,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FloorTransition {
    Stairs,
    WindowDrop,
    Collapse,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ScavengerCueKind {
    Swing,
    ReloadStart,
    ReloadFinish,
    Heal,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ActionEvent {
    VehicleCrash {
        id: VehicleId,
        at: Vec3,
        kind: MotorcycleCrashKind,
    },
    VehicleSkidStarted {
        id: VehicleId,
        at: Vec3,
        velocity: Vec3,
    },
    VehicleImpact {
        id: VehicleId,
        at: Vec3,
        target: Option<MonsterId>,
        speed: f32,
        damage: u8,
    },
    // Weapons & projectiles
    UnarmedShove {
        from: Vec3,
        floor: Floor,
        facing: Vec2,
    },
    AxeSwing {
        from: Vec3,
        floor: Floor,
        facing: Vec2,
        hit_flesh: bool,
        hit_solid: bool,
    },
    ShotFired {
        weapon: Weapon,
        from: Vec3,
        muzzle: Vec3,
        floor: Floor,
        facing: Vec2,
        dir: Vec3,
    },
    ScavengerCue {
        id: super::groups::GroupMemberId,
        at: Vec3,
        kind: ScavengerCueKind,
    },
    MechHurt {
        id: u64,
        damage: u8,
        source: Option<MonsterId>,
    },
    MechShot {
        id: u64,
        weapon: super::MechWeapon,
        from: Vec3,
        to: Vec3,
        floor: Floor,
    },
    MechBlast {
        id: u64,
        at: Vec3,
        floor: Floor,
        radius: f32,
    },
    /// Destruction of a mech. The burst is cosmetic.
    MechDestroyed {
        at: Vec3,
        floor: Floor,
    },
    ScavengerHurt {
        id: super::groups::GroupMemberId,
        damage: u8,
    },
    ScavengerShot {
        id: super::groups::GroupMemberId,
        weapon: Weapon,
        muzzle: Vec3,
        floor: Floor,
    },
    SurvivorShot {
        muzzle: Vec3,
        floor: Floor,
    },
    BulletTrace {
        weapon: Weapon,
        from: Vec3,
        to: Vec3,
        hit_normal: Vec3,
        hit_material: MaterialCategory,
    },
    ProjectileLaunched {
        id: ProjectileId,
        kind: ProjectileKind,
        from: Vec3,
        floor: Floor,
        dir: Vec2,
        velocity: Vec3,
    },
    /// A single fuel pulse, ending at the first solid world contact.
    Flame {
        from: Vec3,
        to: Vec3,
        floor: Floor,
    },
    /// A scavenger flame pulse with its emitter footprint for safe heat deposition.
    ScavengerFlame {
        id: super::groups::GroupMemberId,
        from: Vec3,
        to: Vec3,
        floor: Floor,
        emitter: Vec3,
    },
    RocketBlast {
        at: Vec3,
        floor: Floor,
        radius: f32,
    },
    /// Destruction of an explosive fuel fixture, including a pump or a gas tank.
    FuelPumpBlast {
        fixture: PropId,
        at: Vec3,
        floor: Floor,
        radius: f32,
    },
    DryFire {
        weapon: Weapon,
    },

    // Environment, movement & destruction
    MaterialHit {
        at: Tile3D,
        hit_pos: Vec3,
        hit_normal: Vec3,
        material: Material,
        destroyed: bool,
        light_changed: bool,
    },
    ElectricShock {
        at: Tile3D,
        pos: Vec3,
    },
    ThermalReaction {
        at: Tile3D,
        pos: Vec3,
        melted: bool,
    },
    StructuralCollapse {
        at: Tile3D,
        pos: Vec3,
    },
    DoorToggled {
        at: Tile3D,
        pos: Vec3,
        opened: bool,
    },
    ScavengerDoorToggled {
        at: Tile3D,
        pos: Vec3,
        opened: bool,
    },
    WindowClimbed {
        at: Tile3D,
        from: Vec3,
        to: Vec3,
    },
    Footstep {
        at: Vec3,
        floor: Floor,
        surface: Surface,
        quiet: bool,
    },
    ActorLanded {
        at: Vec3,
        floor: Floor,
        impact_speed: f32,
        damage: u8,
    },

    // Inventory, reload & healing
    WeaponSwitched {
        weapon: Option<Weapon>,
    },
    ReloadStarted {
        weapon: Weapon,
        duration_ticks: u16,
    },
    ReloadCompleted {
        weapon: Weapon,
        loaded: u8,
    },
    Looted {
        at: Tile3D,
        pos: Vec3,
        loot: CacheLoot,
    },
    Healed {
        at: Vec3,
        floor: Floor,
        amount: u8,
        new_health: u8,
    },

    // Monster AI & combat
    MonsterAlerted {
        id: MonsterId,
        kind: MonsterKind,
        at: Vec3,
        floor: Floor,
        by_sight: bool,
    },
    MonsterTelegraph {
        id: MonsterId,
        kind: MonsterKind,
        at: Vec3,
        floor: Floor,
        dir: Vec2,
        dir3: Vec3,
        duration_ticks: u16,
    },
    MonsterHit {
        id: MonsterId,
        kind: MonsterKind,
        at: Vec3,
        hit_pos: Vec3,
        floor: Floor,
        damage: u8,
        remaining_hp: u8,
        knockback_dir: Vec2,
    },
    MonsterDown {
        id: MonsterId,
        kind: MonsterKind,
        at: Vec3,
        floor: Floor,
        facing: Vec2,
        overkill: bool,
    },
    BloaterSwell {
        id: MonsterId,
        at: Vec3,
        floor: Floor,
        fuse_ticks: u16,
    },
    BloaterBurst {
        id: MonsterId,
        at: Vec3,
        floor: Floor,
        radius: f32,
    },

    // Player & run state
    PlayerHurt {
        at: Vec3,
        floor: Floor,
        damage: u8,
        remaining_hp: u8,
        from: Vec3,
    },
    FloorChanged {
        from_floor: Floor,
        to_floor: Floor,
        at: Tile3D,
        pos: Vec3,
        via: FloorTransition,
    },
    Died,
    Won,
}

impl ActionEvent {
    /// Presentation kind, origin, floor, and reference radius of a detonation.
    pub fn blast_visual(&self) -> Option<(BlastKind, Vec3, Floor, f32)> {
        Some(match *self {
            Self::RocketBlast { at, floor, radius }
            | Self::MechBlast {
                at, floor, radius, ..
            } => (BlastKind::Rocket, at, floor, radius),
            Self::FuelPumpBlast {
                fixture,
                at,
                floor,
                radius,
            } => {
                let kind = if fixture == PropId::GasTank {
                    BlastKind::GasTank
                } else {
                    BlastKind::FuelPump
                };
                (kind, at, floor, radius)
            }
            Self::MechDestroyed { at, floor } => (BlastKind::MechWreck, at, floor, 3.5),
            Self::BloaterBurst {
                at, floor, radius, ..
            } => (BlastKind::BloaterCaustic, at, floor, radius),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActionHud {
    pub tick: u64,
    pub health: u8,
    pub max_health: u8,
    pub floor: Floor,
    /// Convenience total ammo for equipped firearm (kept for v1 FFI compatibility).
    pub ammo: u16,
    /// True once player holds any weapon.
    pub armed: bool,
    pub equipped: Option<Weapon>,
    pub owned_weapons_mask: u8,
    pub active_mag: u8,
    pub active_mag_cap: u8,
    pub active_reserve: u16,
    pub pistol_mag: u8,
    pub pistol_reserve: u16,
    pub shotgun_mag: u8,
    pub shotgun_reserve: u16,
    pub rocket_mag: u8,
    pub rocket_reserve: u16,
    pub flamethrower_mag: u8,
    pub flamethrower_reserve: u16,
    pub rifle_mag: u8,
    pub rifle_reserve: u16,
    pub reloading: bool,
    pub can_reload: bool,
    pub reload_progress: u8, // 0..=100
    pub medkits: u8,
    pub can_heal: bool,
    pub zombie_count: usize,
    pub zombies_total: usize,
    pub caches_found: u8,
    pub caches_total: u8,
    pub interact_prompt: InteractPrompt,
    pub read_open: bool,
    pub read_id: u8,
    pub objective_kind: ObjectiveKind,
    pub rocket_danger_close: bool,
    pub indoors: bool,
    pub outcome: ActionOutcome,
    pub player_pos: Position,
    pub district: District,
    /// Mounted-vehicle HUD values (`None` while on foot).
    pub mounted: Option<MountedHud>,
    /// Siege / wave-defense HUD state (`None` outside siege scenarios).
    pub siege: Option<SiegeHud>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerRenderState {
    /// Legacy 2D pose (`position == body.position.xy()`, `floor == semantic floor`).
    pub pose: Pose,
    /// Authoritative 3D kinematic body state (`position` is foot contact in `+z` up world space).
    pub body: BodyState,
    /// Upward ground normal at the foot contact (simulation `+z` up).
    /// `Vec3::Z` on flat ground, floors, stairs, or while airborne.
    pub ground_normal: Vec3,
    /// Authoritative world-space foot elevation (`== body.position.z`).
    pub elevation: f32,
    /// Unit 3D aim direction vector in `+z` up simulation space.
    pub aim_dir: Vec3,
    /// World-space firearm muzzle / melee origin (`+z` up).
    pub muzzle_pos: Vec3,
    pub equipped: Option<Weapon>,
    pub ammo_in_equipped: u16,
    pub health: u8,
    pub max_health: u8,
    pub indoors: bool,
    pub quiet_walking: bool,
    pub near_interact_tile: Option<Tile3D>,
    pub interact_prompt: InteractPrompt,
    pub rocket_danger_close: bool,
}
