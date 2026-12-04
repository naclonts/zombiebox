//! Live `O(1)` spatial query adapters for `World` and `ActionGame` (`+z` up).

use super::query::{Collider, ColliderKind, HitSurface, SpatialWorld, SupportSurface, SurfaceQuad};
use super::support::StairGeometry;
use super::{
    Aabb3, BRIDGE_PARAPET_HEIGHT, BRIDGE_SLAB_THICKNESS, BodyState, DOOR_OPENING_HEIGHT, FLOOR_H,
    MotionState, SLAB_THICKNESS, SupportId, TerrainSample, Vec2, Vec3, WALL_HALF_THICKNESS,
    WALL_HEIGHT, WATER_SURFACE_Z, WINDOW_HALF_WIDTH, WINDOW_LINTEL_Z, WINDOW_SILL_HEIGHT,
    floor_elevation,
};
use crate::action::block::is_room_barrier;
use crate::action::types::{CombatWorld, SpatialCell, StairSegment};
use crate::{
    ActionGame, BuildingId, BuildingInfo, BuildingStyle, Floor, Ground, Material, Position,
    PropKind, Surface, Tile3D, TileKind, WallOrientation, World,
};

pub const STAIR_RAILING_THICKNESS: f32 = 0.08;
pub const STAIR_RAILING_HEIGHT: f32 = 0.55;
pub const STAIR_SLAB_TRIM: f32 = 0.28;

/// Compact tile descriptor shared between `spatial::action_adapter` and `zombiebox-render3d`
/// so stair orientations, slab trims, stairwell guardrails, and under-stair enclosures agree 1:1.
#[derive(Clone, Copy, Debug)]
pub struct StairCellInfo {
    pub building_id: BuildingId,
    pub surface: Surface,
    pub kind: TileKind,
    pub stair_dir: (i8, i8),
    pub stair_segment: StairSegment,
}

impl From<SpatialCell> for StairCellInfo {
    #[inline]
    fn from(c: SpatialCell) -> Self {
        Self {
            building_id: c.building_id,
            surface: c.surface,
            kind: c.kind,
            stair_dir: c.stair_dir,
            stair_segment: c.stair_segment,
        }
    }
}

/// Axis-aligned wall/railing segment box around a stair tile in simulation XY / +Z coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StairWallBox {
    pub x0: f32,
    pub x1: f32,
    pub y0: f32,
    pub y1: f32,
    pub z0: f32,
    pub z1: f32,
    pub dir: (i8, i8),
}

#[inline]
const fn ground_to_surface(ground: Ground) -> Surface {
    match ground {
        Ground::Bridge => Surface::Bridge,
        Ground::River | Ground::Lake => Surface::Water,
        Ground::Mountain => Surface::Mountain,
        Ground::Road | Ground::Street => Surface::Road,
        Ground::Trail => Surface::Trail,
        Ground::Pavement => Surface::Sidewalk,
        Ground::Gravel => Surface::Gravel,
        Ground::Forest => Surface::Forest,
        Ground::Field => Surface::Field,
        Ground::Grass => Surface::Grass,
    }
}

#[inline]
const fn building_wall_material(style: BuildingStyle) -> Material {
    match style {
        BuildingStyle::ColonialBrick
        | BuildingStyle::DowntownStorefront
        | BuildingStyle::DowntownOffice
        | BuildingStyle::DowntownApartments
        | BuildingStyle::HospitalClinical
        | BuildingStyle::PolicePrecinct
        | BuildingStyle::ArmyBarracks => Material::BrickMasonry,
        _ => Material::WoodSiding,
    }
}

fn same_building_above<S: SpatialStageSource + ?Sized>(
    src: &S,
    p: Position,
    fl: Floor,
    bid: BuildingId,
    max_floors: Floor,
) -> Option<SpatialCell> {
    if fl + 1 >= max_floors {
        return None;
    }
    // Collapsed floors retain their building ID so the storey below stays open.
    src.spatial_cell(Tile3D::from_pos(p, fl + 1))
        .filter(|above| above.building_id == bid)
}

fn roof_rise_at(b: &BuildingInfo, tx: i32, ty: i32, fl: Floor) -> f32 {
    let w = b.wing_at(b.wing_index_at(Position::new(tx, ty), fl));
    b.style.roof_rise_at(w, tx as f32, ty as f32)
}

#[inline]
fn push_if_intersects(out: &mut Vec<Collider>, query_bounds: Aabb3, c: Collider) {
    if c.bounds.intersects(query_bounds) {
        out.push(c);
    }
}

fn emit_bridge_colliders(world: &World, p: Position, query_bounds: Aabb3, out: &mut Vec<Collider>) {
    let Some(quad) = world.bridge_quad(p) else {
        return;
    };
    let x0 = p.x as f32 - 0.5;
    let x1 = p.x as f32 + 0.5;
    let y0 = p.y as f32 - 0.5;
    let y1 = p.y as f32 + 0.5;
    let quad_min_z = quad[0].min(quad[1]).min(quad[2]).min(quad[3]);

    push_if_intersects(
        out,
        query_bounds,
        Collider {
            bounds: Aabb3::new(
                Vec3::new(x0, y0, quad_min_z - BRIDGE_SLAB_THICKNESS),
                Vec3::new(x1, y1, quad_min_z),
            ),
            kind: ColliderKind::BridgeDeck { tile: p },
            material: Material::BrickMasonry,
        },
    );

    const PARAPET_T: f32 = 0.12;
    let edges = [
        (
            (-1, 0),
            x0,
            x0 + PARAPET_T,
            y0,
            y1,
            quad[0].min(quad[2]),
            quad[0].max(quad[2]),
        ),
        (
            (1, 0),
            x1 - PARAPET_T,
            x1,
            y0,
            y1,
            quad[1].min(quad[3]),
            quad[1].max(quad[3]),
        ),
        (
            (0, -1),
            x0,
            x1,
            y0,
            y0 + PARAPET_T,
            quad[0].min(quad[1]),
            quad[0].max(quad[1]),
        ),
        (
            (0, 1),
            x0,
            x1,
            y1 - PARAPET_T,
            y1,
            quad[2].min(quad[3]),
            quad[2].max(quad[3]),
        ),
    ];

    for ((dx, dy), px0, px1, py0, py1, ez_min, ez_max) in edges {
        let q = Position::new(p.x + dx, p.y + dy);
        if world.tile_at(q).is_none_or(|nt| !nt.ground.is_road()) {
            push_if_intersects(
                out,
                query_bounds,
                Collider {
                    bounds: Aabb3::new(
                        Vec3::new(px0, py0, ez_min),
                        Vec3::new(px1, py1, ez_max + BRIDGE_PARAPET_HEIGHT),
                    ),
                    kind: ColliderKind::BridgeParapet { tile: p },
                    material: Material::BrickMasonry,
                },
            );
        }
    }
}

fn emit_water_hazard(world: &World, p: Position, query_bounds: Aabb3, out: &mut Vec<Collider>) {
    let bed_min_z = world
        .terrain_quad(p)
        .map_or(-2.0, |q| q[0].min(q[1]).min(q[2]).min(q[3]).min(-0.5) - 0.5);
    push_if_intersects(
        out,
        query_bounds,
        Collider {
            bounds: Aabb3::new(
                Vec3::new(p.x as f32 - 0.5, p.y as f32 - 0.5, bed_min_z),
                Vec3::new(p.x as f32 + 0.5, p.y as f32 + 0.5, WATER_SURFACE_Z + 0.50),
            ),
            kind: ColliderKind::WaterHazard { tile: p },
            material: Material::None,
        },
    );
}

fn emit_border_wall(tx: i32, ty: i32, query_bounds: Aabb3, out: &mut Vec<Collider>) {
    push_if_intersects(
        out,
        query_bounds,
        Collider {
            bounds: Aabb3::new(
                Vec3::new(tx as f32 - 0.5, ty as f32 - 0.5, -10.0),
                Vec3::new(tx as f32 + 0.5, ty as f32 + 0.5, 20.0),
            ),
            kind: ColliderKind::Wall {
                tile: Tile3D::new(tx, ty, 0),
            },
            material: Material::BrickMasonry,
        },
    );
}

/// Read-only `SpatialWorld` view over a static [`World`] (terrain, bridges, water).
pub struct WorldSpatialView<'a> {
    world: &'a World,
}

impl<'a> WorldSpatialView<'a> {
    pub(crate) fn new(world: &'a World) -> Self {
        Self { world }
    }
}

impl SpatialWorld for WorldSpatialView<'_> {
    fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
        self.world.terrain_at(xy)
    }

    fn supports_at(&self, xy: Vec2, out: &mut Vec<SupportSurface>) {
        out.clear();
        let Some(terrain) = self.world.terrain_at(xy) else {
            return;
        };
        let tile = self.world.tile_at(terrain.tile);
        let surface = if self
            .world
            .road_layout()
            .is_some_and(|roads| roads.sidewalk_at(terrain.tile).is_some())
        {
            Surface::Sidewalk
        } else {
            tile.map_or(Surface::Grass, |t| ground_to_surface(t.ground))
        };
        let walkable = tile.is_none_or(|t| t.ground.walkable()) && !terrain.is_submerged();
        out.push(SupportSurface {
            id: super::SupportId::Terrain,
            z: terrain.z,
            normal: terrain.normal,
            walkable,
            is_stair: false,
            floor: 0,
            surface,
            water_z: terrain.water_z,
        });

        if let Some(deck) = self.world.bridge_deck_at(xy) {
            out.push(SupportSurface {
                id: super::SupportId::Bridge(terrain.tile),
                z: deck.z,
                normal: deck.normal,
                walkable: true,
                is_stair: false,
                floor: 0,
                surface: Surface::Bridge,
                water_z: None,
            });
        }
    }

    fn colliders_in(&self, bounds: Aabb3, out: &mut Vec<Collider>) {
        out.clear();
        let (min_tile, max_tile) = bounds.tile_bounds();
        for ty in min_tile.y..=max_tile.y {
            for tx in min_tile.x..=max_tile.x {
                if !self.world.contains_tile(Position::new(tx, ty)) {
                    emit_border_wall(tx, ty, bounds, out);
                    continue;
                }
                let p = Position::new(tx, ty);
                emit_bridge_colliders(self.world, p, bounds, out);
                if let Some(t) = self.world.tile_at(p)
                    && matches!(t.ground, Ground::River | Ground::Lake)
                {
                    emit_water_hazard(self.world, p, bounds, out);
                }
            }
        }
    }

    fn surface_quads_in(&self, min_tile: Position, max_tile: Position, out: &mut Vec<SurfaceQuad>) {
        out.clear();
        for ty in min_tile.y..=max_tile.y {
            for tx in min_tile.x..=max_tile.x {
                let p = Position::new(tx, ty);
                let x0 = tx as f32 - 0.5;
                let y0 = ty as f32 - 0.5;
                let x1 = tx as f32 + 0.5;
                let y1 = ty as f32 + 0.5;
                if let Some(corners) = self.world.terrain_quad(p) {
                    out.push(SurfaceQuad {
                        surface: HitSurface::Terrain { tile: p },
                        x0,
                        y0,
                        x1,
                        y1,
                        corners,
                        material: Material::None,
                    });
                }
                if let Some(corners) = self.world.bridge_quad(p) {
                    out.push(SurfaceQuad {
                        surface: HitSurface::BridgeDeck { tile: p },
                        x0,
                        y0,
                        x1,
                        y1,
                        corners,
                        material: Material::BrickMasonry,
                    });
                }
            }
        }
    }
}

/// Shared read-only stage abstraction for the live `SpatialWorld` queries.
pub(crate) trait SpatialStageSource {
    fn world(&self) -> &World;
    fn is_county(&self) -> bool;
    fn floors_at(&self, pos: Position) -> Floor;
    fn playable_bounds(&self) -> (Position, Position);
    fn roof_open_at(&self, _tile: Tile3D) -> bool {
        false
    }

    fn spatial_cell(&self, tile: Tile3D) -> Option<SpatialCell>;
    fn has_supply_crate(&self, tile: Tile3D) -> bool;
    fn building_by_id(&self, id: BuildingId) -> Option<&BuildingInfo>;
    fn authored_stair_landing(&self, _tile: Tile3D) -> Option<(i8, i8)> {
        None
    }
}

/// Resolves `(support_z, support_id, surface)` at `tile.center()` for `tile.floor`.
pub fn resolve_tile_support(world: &dyn SpatialWorld, tile: Tile3D) -> (f32, SupportId, Surface) {
    resolve_actor_support(world, tile.center(), tile.floor)
}

/// Resolves `(support_z, support_id, surface)` at arbitrary `(xy, floor)`.
pub fn resolve_actor_support(
    world: &dyn SpatialWorld,
    xy: Vec2,
    floor: Floor,
) -> (f32, SupportId, Surface) {
    let mut supports = Vec::with_capacity(6);
    world.supports_at(xy, &mut supports);

    if floor == 0 {
        if let Some(s) = supports
            .iter()
            .find(|s| s.walkable && matches!(s.id, SupportId::Bridge(_)))
        {
            return (s.z, s.id, s.surface);
        }
        if let Some(s) = supports.iter().find(|s| s.walkable && s.floor == 0) {
            return (s.z, s.id, s.surface);
        }
        if let Some(s) = supports.iter().find(|s| s.floor == 0) {
            return (s.z, s.id, s.surface);
        }
    } else {
        if let Some(s) = supports.iter().find(|s| s.walkable && s.floor == floor) {
            return (s.z, s.id, s.surface);
        }
        if let Some(s) = supports.iter().find(|s| s.floor == floor) {
            return (s.z, s.id, s.surface);
        }
    }

    let terrain_z = world.terrain_at(xy).map_or(0.0, |t| t.z);
    let tile = Tile3D::from_vec2(xy, floor);
    let id = if floor == 0 {
        SupportId::Terrain
    } else {
        SupportId::Floor(tile)
    };
    (terrain_z + (floor as f32) * FLOOR_H, id, Surface::Grass)
}

/// Returns the upward unit normal of the support surface at `xy`.
///
/// `support` selects the exact support the body is resting on. When `None`, the highest
/// walkable surface on `floor` is used. Non-terrain/non-bridge supports (floors and stairs)
/// return `Vec3::Z` so buildings remain axis-aligned.
pub fn support_normal_at(
    world: &dyn SpatialWorld,
    xy: Vec2,
    support: Option<SupportId>,
    floor: Floor,
) -> Vec3 {
    match support {
        Some(SupportId::Terrain) => {
            return world.terrain_at(xy).map_or(Vec3::Z, |t| t.normal);
        }
        Some(SupportId::Floor(_)) | Some(SupportId::Stair(_)) => return Vec3::Z,
        _ => {}
    }
    let mut supports = Vec::with_capacity(6);
    world.supports_at(xy, &mut supports);
    let chosen = match support {
        Some(id) => supports.iter().find(|s| s.id == id),
        None if floor == 0 => supports
            .iter()
            .filter(|s| s.floor == 0 && s.walkable)
            .max_by(|a, b| a.z.total_cmp(&b.z))
            .or_else(|| supports.iter().find(|s| s.floor == 0)),
        None => supports
            .iter()
            .find(|s| s.floor == floor && s.walkable)
            .or_else(|| supports.iter().find(|s| s.floor == floor)),
    };
    match chosen {
        Some(s) if matches!(s.id, SupportId::Terrain | SupportId::Bridge(_)) => s.normal,
        Some(_) => Vec3::Z,
        None if floor == 0 => world.terrain_at(xy).map_or(Vec3::Z, |t| t.normal),
        None => Vec3::Z,
    }
}

/// Resolves the semantic floor index (`0`, `1`, `2`, ...) for a 3D kinematic body,
/// applying hysteresis (`0.60 * FLOOR_H` up, `0.40 * FLOOR_H` down) on stairs so
/// hovering mid-flight or on an L-landing never flickers floors or cutaways.
pub fn semantic_floor_for_body(
    world: &dyn CombatWorld,
    body: BodyState,
    prev_floor: Floor,
) -> Floor {
    match body.motion {
        MotionState::Grounded(SupportId::Terrain | SupportId::Bridge(_)) => 0,
        MotionState::Grounded(SupportId::Floor(t)) => t.floor,
        MotionState::Grounded(SupportId::Stair(st)) => {
            let mut supports = Vec::with_capacity(6);
            world.supports_at(st.center(), &mut supports);
            let base_z = supports
                .iter()
                .find_map(|s| match s.id {
                    SupportId::Floor(t) if t.floor == 0 => Some(s.z),
                    SupportId::Terrain => Some(s.z),
                    _ => None,
                })
                .unwrap_or_else(|| world.terrain_at(st.center()).map_or(0.0, |t| t.z));
            let z_low = floor_elevation(base_z, st.floor);
            let max_floor = world.bounds().2.saturating_sub(1);
            if prev_floor <= st.floor {
                if body.position.z >= z_low + 0.60 * FLOOR_H {
                    (st.floor + 1).min(max_floor)
                } else {
                    st.floor
                }
            } else if body.position.z <= z_low + 0.40 * FLOOR_H {
                st.floor
            } else {
                (st.floor + 1).min(max_floor)
            }
        }
        MotionState::Airborne => prev_floor,
    }
}

/// Live `O(1)` `SpatialWorld` view reading [`ActionGame`] cells and building geometry directly
/// without triggering lighting rebuilds or cutaway shrouds.
pub struct ActionSpatialView<'a> {
    game: &'a ActionGame,
}

impl<'a> ActionSpatialView<'a> {
    pub(crate) fn new(game: &'a ActionGame) -> Self {
        Self { game }
    }
}

impl SpatialStageSource for ActionGame {
    fn world(&self) -> &World {
        self.world()
    }

    fn is_county(&self) -> bool {
        self.is_county()
    }

    fn floors_at(&self, pos: Position) -> Floor {
        self.floors_at(pos)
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

    fn authored_stair_landing(&self, tile: Tile3D) -> Option<(i8, i8)> {
        self.blueprint_stair_landing(tile)
    }
}

fn clipped_footprint<S: SpatialStageSource + ?Sized>(
    src: &S,
    p: Position,
    fl: Floor,
    bid: BuildingId,
) -> (f32, f32, f32, f32) {
    let same = |nx: i32, ny: i32| -> bool {
        src.spatial_cell(Tile3D::new(nx, ny, fl))
            .is_some_and(|c| c.building_id == bid && c.surface != Surface::Air)
    };
    let rx0 = p.x as f32
        - if same(p.x - 1, p.y) {
            0.5
        } else {
            WALL_HALF_THICKNESS
        };
    let rx1 = p.x as f32
        + if same(p.x + 1, p.y) {
            0.5
        } else {
            WALL_HALF_THICKNESS
        };
    let ry0 = p.y as f32
        - if same(p.x, p.y - 1) {
            0.5
        } else {
            WALL_HALF_THICKNESS
        };
    let ry1 = p.y as f32
        + if same(p.x, p.y + 1) {
            0.5
        } else {
            WALL_HALF_THICKNESS
        };
    (rx0, rx1, ry0, ry1)
}

#[inline]
fn inside_clipped_footprint<S: SpatialStageSource + ?Sized>(
    src: &S,
    p: Position,
    fl: Floor,
    bid: BuildingId,
    xy: Vec2,
) -> bool {
    let (rx0, rx1, ry0, ry1) = clipped_footprint(src, p, fl, bid);
    xy.x >= rx0 && xy.x <= rx1 && xy.y >= ry0 && xy.y <= ry1
}

#[inline]
const fn is_cardinal(d: (i8, i8)) -> bool {
    d.0.abs() + d.1.abs() == 1
}

fn find_neighbor_stair_dir<F>(
    here_bid: BuildingId,
    target_segment: StairSegment,
    neighbor: &F,
) -> Option<(i8, i8)>
where
    F: Fn(i8, i8) -> Option<StairCellInfo>,
{
    for d in [(-1_i8, 0_i8), (1, 0), (0, -1), (0, 1)] {
        if let Some(n) = neighbor(d.0, d.1)
            && n.building_id == here_bid
            && n.surface != Surface::Air
            && matches!(n.kind, TileKind::StairsUp | TileKind::StairsBoth)
            && n.stair_segment == target_segment
        {
            return Some(d);
        }
    }
    None
}

/// Resolves exact `(low_dir, high_dir)` and builds [`StairGeometry`] for any stair segment.
pub fn resolve_stair_geometry_with<FUpper, FSame>(
    tile: Tile3D,
    z_low: f32,
    here: StairCellInfo,
    above: Option<StairCellInfo>,
    authored_high: Option<(i8, i8)>,
    neighbor_upper: FUpper,
    neighbor_same: FSame,
) -> StairGeometry
where
    FUpper: Fn(i8, i8) -> Option<StairCellInfo>,
    FSame: Fn(i8, i8) -> Option<StairCellInfo>,
{
    let open_upper = |d: (i8, i8)| {
        neighbor_upper(d.0, d.1).is_some_and(|u| {
            u.building_id == here.building_id && u.surface != Surface::Air && !is_room_barrier(u.kind)
        })
    };

    match here.stair_segment {
        StairSegment::Single => {
            let low_dir = if is_cardinal(here.stair_dir) {
                here.stair_dir
            } else {
                (-1, 0)
            };
            let opp = (-low_dir.0, -low_dir.1);
            let high_dir = if let Some(h) = authored_high.filter(|&d| is_cardinal(d)) {
                h
            } else if open_upper(opp) {
                opp
            } else {
                let ortho_a = (low_dir.1, -low_dir.0);
                let ortho_b = (-low_dir.1, low_dir.0);
                let (first, second) = if ortho_b.1 < ortho_a.1 {
                    (ortho_b, ortho_a)
                } else {
                    (ortho_a, ortho_b)
                };
                if open_upper(first) {
                    first
                } else if open_upper(second) {
                    second
                } else {
                    opp
                }
            };
            StairGeometry::with_segment(tile, StairSegment::Single, z_low, low_dir, high_dir)
        }
        StairSegment::Lower => {
            let low_dir = if is_cardinal(here.stair_dir) {
                here.stair_dir
            } else if let Some(next) =
                find_neighbor_stair_dir(here.building_id, StairSegment::Landing, &neighbor_same)
                    .or_else(|| {
                        find_neighbor_stair_dir(here.building_id, StairSegment::Upper, &neighbor_same)
                    })
            {
                (-next.0, -next.1)
            } else {
                (-1, 0)
            };
            let high_dir = (-low_dir.0, -low_dir.1);
            StairGeometry::with_segment(tile, StairSegment::Lower, z_low, low_dir, high_dir)
        }
        StairSegment::Landing => {
            let low_dir = find_neighbor_stair_dir(here.building_id, StairSegment::Lower, &neighbor_same)
                .or_else(|| is_cardinal(here.stair_dir).then_some(here.stair_dir))
                .unwrap_or((-1, 0));
            let high_dir = find_neighbor_stair_dir(here.building_id, StairSegment::Upper, &neighbor_same)
                .or_else(|| above.map(|a| a.stair_dir).filter(|&d| is_cardinal(d)))
                .filter(|&d| d != low_dir)
                .unwrap_or((-low_dir.0, -low_dir.1));
            StairGeometry::with_segment(tile, StairSegment::Landing, z_low, low_dir, high_dir)
        }
        StairSegment::Upper => {
            let high_dir = authored_high
                .filter(|&d| is_cardinal(d))
                .or_else(|| above.map(|a| a.stair_dir).filter(|&d| is_cardinal(d)))
                .or_else(|| is_cardinal(here.stair_dir).then_some(here.stair_dir))
                .or_else(|| {
                    find_neighbor_stair_dir(here.building_id, StairSegment::Landing, &neighbor_same)
                        .or_else(|| {
                            find_neighbor_stair_dir(
                                here.building_id,
                                StairSegment::Lower,
                                &neighbor_same,
                            )
                        })
                        .map(|from| (-from.0, -from.1))
                })
                .unwrap_or((1, 0));
            let low_dir = (-high_dir.0, -high_dir.1);
            StairGeometry::with_segment(tile, StairSegment::Upper, z_low, low_dir, high_dir)
        }
    }
}

fn edge_wall_box(fx: f32, fy: f32, d: (i8, i8), setback: f32, thickness: f32, z0: f32, z1: f32) -> StairWallBox {
    let (rx0, rx1, ry0, ry1) = if d.0 < 0 {
        let edge_x = fx - 0.5 - setback;
        (edge_x - thickness, edge_x, fy - 0.5, fy + 0.5)
    } else if d.0 > 0 {
        let edge_x = fx + 0.5 + setback;
        (edge_x, edge_x + thickness, fy - 0.5, fy + 0.5)
    } else if d.1 < 0 {
        let edge_y = fy - 0.5 - setback;
        (fx - 0.5, fx + 0.5, edge_y - thickness, edge_y)
    } else {
        let edge_y = fy + 0.5 + setback;
        (fx - 0.5, fx + 0.5, edge_y, edge_y + thickness)
    };
    StairWallBox {
        x0: rx0,
        x1: rx1,
        y0: ry0,
        y1: ry1,
        z0,
        z1,
        dir: d,
    }
}

/// Computes F+1 stairwell guardrail boxes around `tile` (`tile.floor >= 1`, `StairsDown | StairsBoth`).
/// Shared between physics collision and 3D mesh generation.
#[allow(clippy::too_many_arguments)]
pub fn stairwell_railing_boxes<FBelowSame, FCurSame>(
    tile: Tile3D,
    here: StairCellInfo,
    z_top: f32,
    below: Option<StairCellInfo>,
    below_authored_high: Option<(i8, i8)>,
    below_same_neighbor: FBelowSame,
    cur_same_neighbor: FCurSame,
) -> ([Option<StairWallBox>; 4], usize)
where
    FBelowSame: Fn(i8, i8) -> Option<StairCellInfo>,
    FCurSame: Fn(i8, i8) -> Option<StairCellInfo>,
{
    let mut out = [None; 4];
    let mut count = 0usize;
    if tile.floor == 0 {
        return (out, count);
    }

    let lower_geom = below
        .filter(|b| matches!(b.kind, TileKind::StairsUp | TileKind::StairsBoth))
        .map(|b| {
            resolve_stair_geometry_with(
                Tile3D::new(tile.x, tile.y, tile.floor - 1),
                z_top - FLOOR_H,
                b,
                Some(here),
                below_authored_high,
                &cur_same_neighbor,
                &below_same_neighbor,
            )
        });
    let upper_low_dir = (here.kind == TileKind::StairsBoth).then(|| {
        if is_cardinal(here.stair_dir) {
            here.stair_dir
        } else {
            (-1, 0)
        }
    });

    let fx = tile.x as f32;
    let fy = tile.y as f32;
    for d in [(-1_i8, 0_i8), (1, 0), (0, -1), (0, 1)] {
        if Some(d) == upper_low_dir {
            continue;
        }
        if let Some(geom) = lower_geom {
            let skip = match geom.segment {
                StairSegment::Single => d == geom.high_dir,
                StairSegment::Lower => d == geom.high_dir,
                StairSegment::Landing => d == geom.low_dir || d == geom.high_dir,
                StairSegment::Upper => d == geom.low_dir || d == geom.high_dir,
            };
            if skip {
                continue;
            }
        }
        let Some(n) = cur_same_neighbor(d.0, d.1) else {
            continue;
        };
        if n.building_id != here.building_id
            || n.surface == Surface::Air
            || is_room_barrier(n.kind)
        {
            continue;
        }
        let setback = if lower_geom
            .is_some_and(|g| g.segment == StairSegment::Single && d == g.low_dir)
        {
            STAIR_SLAB_TRIM
        } else {
            0.0
        };
        out[count] = Some(edge_wall_box(
            fx,
            fy,
            d,
            setback,
            STAIR_RAILING_THICKNESS,
            z_top,
            z_top + STAIR_RAILING_HEIGHT,
        ));
        count += 1;
    }

    (out, count)
}

/// Computes F+0 / flight-base under-stair and side enclosure boxes for multi-tile segments
/// (`Lower`, `Landing`, `Upper`) so actors cannot walk under stairs or clip treads from the side.
pub fn stair_enclosure_boxes<FSame>(
    tile: Tile3D,
    here: StairCellInfo,
    z_low: f32,
    geom: StairGeometry,
    cur_same_neighbor: FSame,
) -> ([Option<StairWallBox>; 4], usize)
where
    FSame: Fn(i8, i8) -> Option<StairCellInfo>,
{
    let mut out = [None; 4];
    let mut count = 0usize;
    if geom.segment == StairSegment::Single {
        return (out, count);
    }

    let fx = tile.x as f32;
    let fy = tile.y as f32;
    for d in [(-1_i8, 0_i8), (1, 0), (0, -1), (0, 1)] {
        let open = match geom.segment {
            StairSegment::Single => true,
            StairSegment::Lower => d == geom.low_dir || d == geom.high_dir,
            StairSegment::Landing => d == geom.low_dir || d == geom.high_dir,
            StairSegment::Upper => d == geom.low_dir,
        };
        if open {
            continue;
        }
        let Some(n) = cur_same_neighbor(d.0, d.1) else {
            continue;
        };
        if n.building_id != here.building_id
            || n.surface == Surface::Air
            || matches!(n.kind, TileKind::StairsDown | TileKind::StairsBoth)
        {
            continue;
        }
        // A neighboring room wall may be centered in its tile, leaving room to
        // enter underneath the ramp from its side. Close the stair edge itself.
        // At the upper exit, feet descend before the capsule clears the back wall.
        // Give the wall the same clearance as the trimmed slab, projected onto the ramp.
        let top_h = if geom.segment == StairSegment::Upper && d == geom.high_dir {
            FLOOR_H - STAIR_SLAB_TRIM * (0.5 * FLOOR_H)
        } else {
            FLOOR_H
        };
        out[count] = Some(edge_wall_box(
            fx,
            fy,
            d,
            0.0,
            STAIR_RAILING_THICKNESS,
            z_low,
            z_low + top_h,
        ));
        count += 1;
    }

    (out, count)
}

/// Returns true if the slab on floor `fl >= 1` (`from_stair = p - q`) should trim its edge
/// adjacent to stair tile `q` for `for_visual` (`false` = physics collider, `true` = visual mesh).
pub fn should_trim_stair_slab(
    geom: StairGeometry,
    from_stair: (i8, i8),
    for_visual: bool,
) -> bool {
    match geom.segment {
        StairSegment::Single => from_stair == geom.low_dir || from_stair == geom.high_dir,
        StairSegment::Upper => !for_visual && from_stair == geom.high_dir,
        StairSegment::Lower | StairSegment::Landing => false,
    }
}

fn build_stair_geometry<S: SpatialStageSource + ?Sized>(
    src: &S,
    tile: Tile3D,
    z_low: f32,
    cell: SpatialCell,
) -> StairGeometry {
    let upper_fl = tile.floor + 1;
    let above = src
        .spatial_cell(Tile3D::new(tile.x, tile.y, upper_fl))
        .map(StairCellInfo::from);
    let authored = src.authored_stair_landing(Tile3D::new(tile.x, tile.y, upper_fl));
    resolve_stair_geometry_with(
        tile,
        z_low,
        StairCellInfo::from(cell),
        above,
        authored,
        |dx, dy| {
            src.spatial_cell(Tile3D::new(tile.x + dx as i32, tile.y + dy as i32, upper_fl))
                .map(StairCellInfo::from)
        },
        |dx, dy| {
            src.spatial_cell(Tile3D::new(
                tile.x + dx as i32,
                tile.y + dy as i32,
                tile.floor,
            ))
            .map(StairCellInfo::from)
        },
    )
}

#[allow(clippy::type_complexity)]
fn emit_wall_or_fence_xy<S: SpatialStageSource + ?Sized>(
    src: &S,
    tile: Tile3D,
    cell: SpatialCell,
    half_t: f32,
    is_fence: bool,
) -> ([Option<(f32, f32, f32, f32)>; 2], usize) {
    let fx = tile.x as f32;
    let fy = tile.y as f32;
    match cell.orientation {
        WallOrientation::AlongX => (
            [Some((fx - 0.5, fx + 0.5, fy - half_t, fy + half_t)), None],
            1,
        ),
        WallOrientation::AlongY => (
            [Some((fx - half_t, fx + half_t, fy - 0.5, fy + 0.5)), None],
            1,
        ),
        WallOrientation::Corner => {
            let connects = |dx: i32, dy: i32| -> bool {
                src.spatial_cell(Tile3D::new(tile.x + dx, tile.y + dy, tile.floor))
                    .is_some_and(|n| {
                        if is_fence {
                            n.kind == TileKind::Prop(PropKind::Fence)
                        } else {
                            n.building_id == cell.building_id && is_room_barrier(n.kind)
                        }
                    })
            };
            let w = connects(-1, 0);
            let e = connects(1, 0);
            let n = connects(0, -1);
            let s = connects(0, 1);

            let mut out = [None, None];
            let mut count = 0;
            if w || e {
                let x0 = fx - if w { 0.5 } else { half_t };
                let x1 = fx + if e { 0.5 } else { half_t };
                out[count] = Some((x0, x1, fy - half_t, fy + half_t));
                count += 1;
            }
            if n || s {
                let y0 = fy - if n { 0.5 } else { half_t };
                let y1 = fy + if s { 0.5 } else { half_t };
                out[count] = Some((fx - half_t, fx + half_t, y0, y1));
                count += 1;
            }
            if count == 0 {
                out[0] = Some((fx - 0.12, fx + 0.12, fy - 0.12, fy + 0.12));
                count = 1;
            }
            (out, count)
        }
    }
}

fn emit_tile_floor_colliders<S: SpatialStageSource + ?Sized>(
    src: &S,
    tile: Tile3D,
    cell: SpatialCell,
    z_base: f32,
    b_info: Option<&BuildingInfo>,
    query_bounds: Aabb3,
    out: &mut Vec<Collider>,
) {
    let fx = tile.x as f32;
    let fy = tile.y as f32;

    let has_slab_above = b_info.is_some_and(|b| {
        same_building_above(src, tile.pos(), tile.floor, cell.building_id, b.floors).is_none_or(
            |above| {
                above.surface != Surface::Air
                    && !matches!(above.kind, TileKind::StairsDown | TileKind::StairsBoth)
            },
        )
    });
    let z_wall_top = z_base + if has_slab_above { WALL_HEIGHT } else { FLOOR_H };

    let wall_mat = if !matches!(cell.material, Material::None | Material::Glass) {
        cell.material
    } else {
        b_info.map_or(Material::WoodSiding, |b| building_wall_material(b.style))
    };

    match cell.kind {
        TileKind::ExteriorWall | TileKind::InteriorWall | TileKind::Pillar => {
            let (rects, count) = emit_wall_or_fence_xy(src, tile, cell, WALL_HALF_THICKNESS, false);
            for rect in rects.into_iter().take(count).flatten() {
                push_if_intersects(
                    out,
                    query_bounds,
                    Collider {
                        bounds: Aabb3::new(
                            Vec3::new(rect.0, rect.2, z_base),
                            Vec3::new(rect.1, rect.3, z_wall_top),
                        ),
                        kind: ColliderKind::Wall { tile },
                        material: wall_mat,
                    },
                );
            }
        }
        TileKind::Door { open, .. } | TileKind::GarageDoor { open, .. } => {
            let along_y = cell.orientation == WallOrientation::AlongY;
            let (full_x0, full_x1, full_y0, full_y1) = if along_y {
                (
                    fx - WALL_HALF_THICKNESS,
                    fx + WALL_HALF_THICKNESS,
                    fy - 0.5,
                    fy + 0.5,
                )
            } else {
                (
                    fx - 0.5,
                    fx + 0.5,
                    fy - WALL_HALF_THICKNESS,
                    fy + WALL_HALF_THICKNESS,
                )
            };

            // Upper transom above doorway opening.
            push_if_intersects(
                out,
                query_bounds,
                Collider {
                    bounds: Aabb3::new(
                        Vec3::new(full_x0, full_y0, z_base + DOOR_OPENING_HEIGHT),
                        Vec3::new(full_x1, full_y1, z_wall_top),
                    ),
                    kind: ColliderKind::Wall { tile },
                    material: wall_mat,
                },
            );

            if !open {
                push_if_intersects(
                    out,
                    query_bounds,
                    Collider {
                        bounds: Aabb3::new(
                            Vec3::new(full_x0, full_y0, z_base),
                            Vec3::new(full_x1, full_y1, z_base + DOOR_OPENING_HEIGHT),
                        ),
                        kind: ColliderKind::ClosedDoor { tile },
                        material: Material::WoodDoor,
                    },
                );
            } else if matches!(cell.kind, TileKind::Door { .. }) {
                // Two slim 0.05 jamb posts framing the 0.90-wide open doorway.
                for (a0, a1) in [(-0.5_f32, -0.45_f32), (0.45, 0.5)] {
                    let (jx0, jx1, jy0, jy1) = if along_y {
                        (
                            fx - WALL_HALF_THICKNESS,
                            fx + WALL_HALF_THICKNESS,
                            fy + a0,
                            fy + a1,
                        )
                    } else {
                        (
                            fx + a0,
                            fx + a1,
                            fy - WALL_HALF_THICKNESS,
                            fy + WALL_HALF_THICKNESS,
                        )
                    };
                    push_if_intersects(
                        out,
                        query_bounds,
                        Collider {
                            bounds: Aabb3::new(
                                Vec3::new(jx0, jy0, z_base),
                                Vec3::new(jx1, jy1, z_base + DOOR_OPENING_HEIGHT),
                            ),
                            kind: ColliderKind::Wall { tile },
                            material: wall_mat,
                        },
                    );
                }
            }
        }
        TileKind::Window | TileKind::BrokenWindow => {
            let broken = cell.kind == TileKind::BrokenWindow;
            let along_y = cell.orientation == WallOrientation::AlongY;
            let (full_x0, full_x1, full_y0, full_y1) = if along_y {
                (
                    fx - WALL_HALF_THICKNESS,
                    fx + WALL_HALF_THICKNESS,
                    fy - 0.5,
                    fy + 0.5,
                )
            } else {
                (
                    fx - 0.5,
                    fx + 0.5,
                    fy - WALL_HALF_THICKNESS,
                    fy + WALL_HALF_THICKNESS,
                )
            };

            // Lower sill.
            push_if_intersects(
                out,
                query_bounds,
                Collider {
                    bounds: Aabb3::new(
                        Vec3::new(full_x0, full_y0, z_base),
                        Vec3::new(full_x1, full_y1, z_base + WINDOW_SILL_HEIGHT),
                    ),
                    kind: ColliderKind::WindowSill { tile, broken },
                    material: wall_mat,
                },
            );
            // Upper lintel.
            push_if_intersects(
                out,
                query_bounds,
                Collider {
                    bounds: Aabb3::new(
                        Vec3::new(full_x0, full_y0, z_base + WINDOW_LINTEL_Z),
                        Vec3::new(full_x1, full_y1, z_wall_top),
                    ),
                    kind: ColliderKind::Wall { tile },
                    material: wall_mat,
                },
            );
            for (a0, a1) in [(-0.5, -WINDOW_HALF_WIDTH), (WINDOW_HALF_WIDTH, 0.5)] {
                let (jx0, jx1, jy0, jy1) = if along_y {
                    (
                        fx - WALL_HALF_THICKNESS,
                        fx + WALL_HALF_THICKNESS,
                        fy + a0,
                        fy + a1,
                    )
                } else {
                    (
                        fx + a0,
                        fx + a1,
                        fy - WALL_HALF_THICKNESS,
                        fy + WALL_HALF_THICKNESS,
                    )
                };
                push_if_intersects(
                    out,
                    query_bounds,
                    Collider {
                        bounds: Aabb3::new(
                            Vec3::new(jx0, jy0, z_base + WINDOW_SILL_HEIGHT),
                            Vec3::new(jx1, jy1, z_base + WINDOW_LINTEL_Z),
                        ),
                        kind: ColliderKind::Wall { tile },
                        material: wall_mat,
                    },
                );
            }
            // Intact glass pane inside `[WINDOW_SILL_HEIGHT, WINDOW_LINTEL_Z]`.
            if !broken {
                let (gx0, gx1, gy0, gy1) = if along_y {
                    (
                        fx - 0.02,
                        fx + 0.02,
                        fy - WINDOW_HALF_WIDTH,
                        fy + WINDOW_HALF_WIDTH,
                    )
                } else {
                    (
                        fx - WINDOW_HALF_WIDTH,
                        fx + WINDOW_HALF_WIDTH,
                        fy - 0.02,
                        fy + 0.02,
                    )
                };
                push_if_intersects(
                    out,
                    query_bounds,
                    Collider {
                        bounds: Aabb3::new(
                            Vec3::new(gx0, gy0, z_base + WINDOW_SILL_HEIGHT),
                            Vec3::new(gx1, gy1, z_base + WINDOW_LINTEL_Z),
                        ),
                        kind: ColliderKind::WindowGlass { tile },
                        material: Material::Glass,
                    },
                );
            }
        }
        TileKind::Streetlight => {
            push_if_intersects(
                out,
                query_bounds,
                Collider {
                    bounds: Aabb3::new(
                        Vec3::new(fx - 0.12, fy - 0.12, z_base),
                        Vec3::new(fx + 0.12, fy + 0.12, z_base + 1.75),
                    ),
                    kind: ColliderKind::Prop { tile, prop: None },
                    material: Material::MetalPole,
                },
            );
        }
        TileKind::Prop(PropKind::Fence) => {
            let (rects, count) = emit_wall_or_fence_xy(src, tile, cell, 0.07, true);
            for rect in rects.into_iter().take(count).flatten() {
                push_if_intersects(
                    out,
                    query_bounds,
                    Collider {
                        bounds: Aabb3::new(
                            Vec3::new(rect.0, rect.2, z_base),
                            Vec3::new(rect.1, rect.3, z_base + 0.78),
                        ),
                        kind: ColliderKind::Prop {
                            tile,
                            prop: Some(PropKind::Fence),
                        },
                        material: Material::WoodLight,
                    },
                );
            }
        }
        TileKind::Prop(prop) => {
            let (hx, hy, hz, mat) = match prop {
                PropKind::Shed => (0.46, 0.46, 1.30, Material::WoodLight),
                PropKind::BirchTree => (0.22, 0.22, 2.40, Material::TreeWood),
                PropKind::Counter | PropKind::Crate => (0.38, 0.38, 0.78, Material::WoodLight),
                PropKind::Table | PropKind::Sofa => (0.36, 0.36, 0.72, Material::WoodLight),
                PropKind::Bed | PropKind::Bench => (0.38, 0.32, 0.58, Material::WoodLight),
                PropKind::Mailbox => (0.16, 0.16, 0.75, Material::WoodLight),
                PropKind::Fence => unreachable!(),
            };
            push_if_intersects(
                out,
                query_bounds,
                Collider {
                    bounds: Aabb3::new(
                        Vec3::new(fx - hx, fy - hy, z_base),
                        Vec3::new(fx + hx, fy + hy, z_base + hz),
                    ),
                    kind: ColliderKind::Prop {
                        tile,
                        prop: Some(prop),
                    },
                    material: mat,
                },
            );
        }
        _ => {}
    }
}

fn emit_stairwell_railings<S: SpatialStageSource + ?Sized>(
    src: &S,
    tile: Tile3D,
    cell: SpatialCell,
    z_top: f32,
    query_bounds: Aabb3,
    out: &mut Vec<Collider>,
) {
    if tile.floor == 0 {
        return;
    }
    let below = src
        .spatial_cell(Tile3D::new(tile.x, tile.y, tile.floor - 1))
        .map(StairCellInfo::from);
    let (boxes, count) = stairwell_railing_boxes(
        tile,
        StairCellInfo::from(cell),
        z_top,
        below,
        src.authored_stair_landing(tile),
        |dx, dy| {
            src.spatial_cell(Tile3D::new(
                tile.x + dx as i32,
                tile.y + dy as i32,
                tile.floor - 1,
            ))
            .map(StairCellInfo::from)
        },
        |dx, dy| {
            src.spatial_cell(Tile3D::new(
                tile.x + dx as i32,
                tile.y + dy as i32,
                tile.floor,
            ))
            .map(StairCellInfo::from)
        },
    );
    for b in boxes.into_iter().take(count).flatten() {
        push_if_intersects(
            out,
            query_bounds,
            Collider {
                bounds: Aabb3::new(Vec3::new(b.x0, b.y0, b.z0), Vec3::new(b.x1, b.y1, b.z1)),
                kind: ColliderKind::BuildingSlab {
                    building_id: cell.building_id,
                    floor: tile.floor,
                    is_roof: false,
                },
                material: Material::WoodLight,
            },
        );
    }
}

fn emit_stair_underside_enclosures<S: SpatialStageSource + ?Sized>(
    src: &S,
    tile: Tile3D,
    cell: SpatialCell,
    z_low: f32,
    query_bounds: Aabb3,
    out: &mut Vec<Collider>,
) {
    let geom = build_stair_geometry(src, tile, z_low, cell);
    let (boxes, count) = stair_enclosure_boxes(tile, StairCellInfo::from(cell), z_low, geom, |dx, dy| {
        src.spatial_cell(Tile3D::new(
            tile.x + dx as i32,
            tile.y + dy as i32,
            tile.floor,
        ))
        .map(StairCellInfo::from)
    });
    for b in boxes.into_iter().take(count).flatten() {
        push_if_intersects(
            out,
            query_bounds,
            Collider {
                bounds: Aabb3::new(Vec3::new(b.x0, b.y0, b.z0), Vec3::new(b.x1, b.y1, b.z1)),
                kind: ColliderKind::Wall { tile },
                material: Material::WoodLight,
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn trim_slab_around_stairs<S: SpatialStageSource + ?Sized>(
    src: &S,
    p: Position,
    fl: Floor,
    bid: BuildingId,
    rx0: &mut f32,
    rx1: &mut f32,
    ry0: &mut f32,
    ry1: &mut f32,
) {
    if fl == 0 {
        return;
    }
    for (dx, dy) in [(-1_i32, 0_i32), (1, 0), (0, -1), (0, 1)] {
        let stair_cur = Tile3D::new(p.x + dx, p.y + dy, fl);
        let Some(sc) = src.spatial_cell(stair_cur) else {
            continue;
        };
        if sc.building_id != bid || !matches!(sc.kind, TileKind::StairsDown | TileKind::StairsBoth)
        {
            continue;
        }
        let stair_below = Tile3D::new(p.x + dx, p.y + dy, fl - 1);
        let Some(sb) = src.spatial_cell(stair_below) else {
            continue;
        };
        if sb.building_id != bid || !matches!(sb.kind, TileKind::StairsUp | TileKind::StairsBoth) {
            continue;
        }
        let geom = build_stair_geometry(src, stair_below, 0.0, sb);
        let from_stair = (-dx as i8, -dy as i8);
        if should_trim_stair_slab(geom, from_stair, false) {
            if dx < 0 {
                *rx0 = (*rx0).max(p.x as f32 - 0.5 + STAIR_SLAB_TRIM);
            } else if dx > 0 {
                *rx1 = (*rx1).min(p.x as f32 + 0.5 - STAIR_SLAB_TRIM);
            } else if dy < 0 {
                *ry0 = (*ry0).max(p.y as f32 - 0.5 + STAIR_SLAB_TRIM);
            } else {
                *ry1 = (*ry1).min(p.y as f32 + 0.5 - STAIR_SLAB_TRIM);
            }
        }
    }
}

pub(crate) fn stage_supports_at<S: SpatialStageSource + ?Sized>(
    src: &S,
    xy: Vec2,
    out: &mut Vec<SupportSurface>,
) {
    out.clear();
    let Some(terrain) = src.world().terrain_at(xy) else {
        return;
    };
    let p = terrain.tile;
    let max_floors = src.floors_at(p);
    let f0 = src.spatial_cell(Tile3D::from_pos(p, 0));
    let f0_surface = f0.map_or(Surface::Grass, |c| c.surface);

    if let Some(c0) = f0
        && c0.building_id > 0
        && c0.surface != Surface::Air
    {
        let foundation_z = src
            .building_by_id(c0.building_id)
            .map_or(0.0, |b| b.foundation_z);
        if matches!(c0.kind, TileKind::StairsUp | TileKind::StairsBoth) && max_floors > 1 {
            let stair_tile = Tile3D::from_pos(p, 0);
            let geom = build_stair_geometry(src, stair_tile, foundation_z, c0);
            let (z, normal) = geom.sample(xy);
            out.push(SupportSurface {
                id: super::SupportId::Stair(stair_tile),
                z,
                normal,
                walkable: true,
                is_stair: true,
                floor: 0,
                surface: c0.surface,
                water_z: None,
            });
        }
        if inside_clipped_footprint(src, p, 0, c0.building_id, xy) {
            out.push(SupportSurface {
                id: super::SupportId::Floor(Tile3D::from_pos(p, 0)),
                z: foundation_z,
                normal: Vec3::Z,
                walkable: true,
                is_stair: false,
                floor: 0,
                surface: c0.surface,
                water_z: None,
            });
        } else {
            out.push(SupportSurface {
                id: super::SupportId::Terrain,
                z: terrain.z,
                normal: terrain.normal,
                walkable: f0_surface != Surface::Water && !terrain.is_submerged(),
                is_stair: false,
                floor: 0,
                surface: f0_surface,
                water_z: terrain.water_z,
            });
        }
    } else {
        out.push(SupportSurface {
            id: super::SupportId::Terrain,
            z: terrain.z,
            normal: terrain.normal,
            walkable: f0_surface != Surface::Water && !terrain.is_submerged(),
            is_stair: false,
            floor: 0,
            surface: f0_surface,
            water_z: terrain.water_z,
        });
    }

    if src.is_county()
        && let Some(deck) = src.world().bridge_deck_at(xy)
    {
        out.push(SupportSurface {
            id: super::SupportId::Bridge(p),
            z: deck.z,
            normal: deck.normal,
            walkable: true,
            is_stair: false,
            floor: 0,
            surface: Surface::Bridge,
            water_z: None,
        });
    }

    for fl in 1..max_floors {
        let Some(cell) = src.spatial_cell(Tile3D::from_pos(p, fl)) else {
            continue;
        };
        if cell.surface == Surface::Air || cell.building_id == 0 {
            continue;
        }
        let foundation_z = src
            .building_by_id(cell.building_id)
            .map_or(0.0, |b| b.foundation_z);
        let z_fl = floor_elevation(foundation_z, fl);

        if matches!(cell.kind, TileKind::StairsUp | TileKind::StairsBoth)
            && fl + 1 < max_floors
        {
            let stair_tile = Tile3D::from_pos(p, fl);
            let geom = build_stair_geometry(src, stair_tile, z_fl, cell);
            let (z, normal) = geom.sample(xy);
            out.push(SupportSurface {
                id: super::SupportId::Stair(stair_tile),
                z,
                normal,
                walkable: true,
                is_stair: true,
                floor: fl,
                surface: cell.surface,
                water_z: None,
            });
        } else if !matches!(cell.kind, TileKind::StairsDown | TileKind::StairsBoth)
            && inside_clipped_footprint(src, p, fl, cell.building_id, xy)
        {
            out.push(SupportSurface {
                id: super::SupportId::Floor(Tile3D::from_pos(p, fl)),
                z: z_fl,
                normal: Vec3::Z,
                walkable: true,
                is_stair: false,
                floor: fl,
                surface: cell.surface,
                water_z: None,
            });
        }
    }
}

pub(crate) fn stage_colliders_in<S: SpatialStageSource + ?Sized>(
    src: &S,
    bounds: Aabb3,
    out: &mut Vec<Collider>,
) {
    out.clear();
    let (play_min, play_max) = src.playable_bounds();
    let (min_tile, max_tile) = bounds.tile_bounds();
    let world = src.world();

    for ty in min_tile.y..=max_tile.y {
        for tx in min_tile.x..=max_tile.x {
            if tx < play_min.x || tx > play_max.x || ty < play_min.y || ty > play_max.y {
                emit_border_wall(tx, ty, bounds, out);
                continue;
            }

            let p = Position::new(tx, ty);
            if src.is_county() {
                emit_bridge_colliders(world, p, bounds, out);
            }

            let f0 = src.spatial_cell(Tile3D::from_pos(p, 0));
            if let Some(c0) = f0
                && c0.surface == Surface::Water
            {
                emit_water_hazard(world, p, bounds, out);
            }

            let terrain_z = world
                .terrain_quad(p)
                .map_or(0.0, |q| (q[0] + q[1] + q[2] + q[3]) * 0.25);

            for fl in 0..src.floors_at(p) {
                let tile = Tile3D::from_pos(p, fl);
                let Some(cell) = src.spatial_cell(tile) else {
                    continue;
                };
                if cell.surface == Surface::Air {
                    continue;
                }

                let b_info = (cell.building_id > 0)
                    .then(|| src.building_by_id(cell.building_id))
                    .flatten();
                let z_base = match b_info {
                    Some(b) => floor_elevation(b.foundation_z, fl),
                    None => terrain_z,
                };

                emit_tile_floor_colliders(src, tile, cell, z_base, b_info, bounds, out);

                if src.has_supply_crate(tile) {
                    let z = if b_info.is_some() {
                        z_base
                    } else {
                        world
                            .terrain_at(tile.center())
                            .map_or(z_base, |terrain| terrain.z)
                    };
                    // Match the body of the visible loot crate, including the lid lip.
                    let center = tile.center().extend(z);
                    let collider = Collider {
                        bounds: Aabb3::new(
                            center + Vec3::new(-0.40, -0.32, 0.0),
                            center + Vec3::new(0.40, 0.32, 0.58),
                        ),
                        kind: ColliderKind::Prop {
                            tile,
                            prop: Some(PropKind::Crate),
                        },
                        material: Material::WoodLight,
                    };
                    if collider.bounds.intersects(bounds) {
                        out.push(collider);
                    }
                }

                if let Some(b) = b_info {
                    if fl >= 1 && !matches!(cell.kind, TileKind::StairsDown | TileKind::StairsBoth)
                    {
                        let (mut rx0, mut rx1, mut ry0, mut ry1) =
                            clipped_footprint(src, p, fl, cell.building_id);
                        trim_slab_around_stairs(
                            src,
                            p,
                            fl,
                            cell.building_id,
                            &mut rx0,
                            &mut rx1,
                            &mut ry0,
                            &mut ry1,
                        );
                        if rx0 < rx1 && ry0 < ry1 {
                            push_if_intersects(
                                out,
                                bounds,
                                Collider {
                                    bounds: Aabb3::new(
                                        Vec3::new(rx0, ry0, z_base - SLAB_THICKNESS),
                                        Vec3::new(rx1, ry1, z_base),
                                    ),
                                    kind: ColliderKind::BuildingSlab {
                                        building_id: cell.building_id,
                                        floor: fl,
                                        is_roof: false,
                                    },
                                    material: Material::WoodLight,
                                },
                            );
                        }
                    }

                    if matches!(cell.kind, TileKind::StairsUp | TileKind::StairsBoth)
                        && fl + 1 < b.floors
                    {
                        emit_stair_underside_enclosures(src, tile, cell, z_base, bounds, out);
                    }

                    if matches!(cell.kind, TileKind::StairsDown | TileKind::StairsBoth) {
                        emit_stairwell_railings(src, tile, cell, z_base, bounds, out);
                    }

                    if !src.roof_open_at(tile)
                        && same_building_above(src, p, fl, cell.building_id, b.floors).is_none()
                    {
                        let z_eave = floor_elevation(b.foundation_z, fl + 1);
                        let z_roof_top = z_eave + roof_rise_at(b, tx, ty, fl);
                        let (rx0, rx1, ry0, ry1) = clipped_footprint(src, p, fl, cell.building_id);
                        push_if_intersects(
                            out,
                            bounds,
                            Collider {
                                bounds: Aabb3::new(
                                    Vec3::new(rx0, ry0, z_eave - SLAB_THICKNESS),
                                    Vec3::new(rx1, ry1, z_roof_top),
                                ),
                                kind: ColliderKind::BuildingSlab {
                                    building_id: cell.building_id,
                                    floor: fl + 1,
                                    is_roof: true,
                                },
                                material: building_wall_material(b.style),
                            },
                        );
                    }
                }
            }
        }
    }
}

pub(crate) fn stage_surface_quads_in<S: SpatialStageSource + ?Sized>(
    src: &S,
    min_tile: Position,
    max_tile: Position,
    out: &mut Vec<SurfaceQuad>,
) {
    out.clear();
    let world = src.world();

    for ty in min_tile.y..=max_tile.y {
        for tx in min_tile.x..=max_tile.x {
            let p = Position::new(tx, ty);
            let x0 = tx as f32 - 0.5;
            let y0 = ty as f32 - 0.5;
            let x1 = tx as f32 + 0.5;
            let y1 = ty as f32 + 0.5;

            if let Some(corners) = world.terrain_quad(p) {
                out.push(SurfaceQuad {
                    surface: HitSurface::Terrain { tile: p },
                    x0,
                    y0,
                    x1,
                    y1,
                    corners,
                    material: Material::None,
                });
            }
            if src.is_county()
                && let Some(corners) = world.bridge_quad(p)
            {
                out.push(SurfaceQuad {
                    surface: HitSurface::BridgeDeck { tile: p },
                    x0,
                    y0,
                    x1,
                    y1,
                    corners,
                    material: Material::BrickMasonry,
                });
            }

            for fl in 0..src.floors_at(p).saturating_sub(1) {
                let tile = Tile3D::from_pos(p, fl);
                let Some(cell) = src.spatial_cell(tile) else {
                    continue;
                };
                if cell.building_id > 0
                    && cell.surface != Surface::Air
                    && matches!(cell.kind, TileKind::StairsUp | TileKind::StairsBoth)
                {
                    let foundation_z = src
                        .building_by_id(cell.building_id)
                        .map_or(0.0, |b| b.foundation_z);
                    let geom =
                        build_stair_geometry(src, tile, floor_elevation(foundation_z, fl), cell);
                    geom.push_quads(Material::WoodLight, out);
                }
            }
        }
    }
}

impl SpatialWorld for ActionSpatialView<'_> {
    fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
        self.game.world().terrain_at(xy)
    }

    fn supports_at(&self, xy: Vec2, out: &mut Vec<SupportSurface>) {
        stage_supports_at(self.game, xy, out);
    }

    fn colliders_in(&self, bounds: Aabb3, out: &mut Vec<Collider>) {
        stage_colliders_in(self.game, bounds, out);
        self.game.prop_colliders_in(bounds, out);
    }

    fn surface_quads_in(&self, min_tile: Position, max_tile: Position, out: &mut Vec<SurfaceQuad>) {
        stage_surface_quads_in(self.game, min_tile, max_tile, out);
    }
}
