//! Reusable fortified-compound blueprint, flat-site selection, and `CountyStage` stamping.
//!
//! Designed as a general-purpose compound generator shared by the Fort Defense scenario
//! and future procedural fortified compounds / militia outposts.

use std::collections::VecDeque;

use crate::spatial::Vec2;
use crate::{CHUNK_SIZE, Feature, Ground, Position, WORLD_SIZE, World};

use super::PropId;
use super::county::CountyStage;
use super::groups::{REGION_SIDE_CHUNKS, RegionKey};
use super::props::{PropAnchor, PropFacing};
use super::types::{
    BuildingId, BuildingInfo, BuildingStyle, BuildingUid, CacheId, CacheKind, CacheLoot,
    CustomCellSpec, DoorAxis, Floor, Material, StairSegment, Surface, Tile3D, TileKind, Vec3,
    Weapon,
};

/// Outer footprint width/height of the standard fortified compound (19×19 tiles).
pub const FORT_SIZE: i32 = 19;
/// Offset of the central two-story Keep inside the 19×19 fort footprint.
pub const KEEP_OFFSET: i32 = 6;
/// Width/height of the central two-story Keep (7×7 tiles).
pub const KEEP_SIZE: i32 = 7;

/// Bit-63 custom cache ID namespace reserved for fort supply caches (`"FT"` = `0x4654`).
pub const FORT_CACHE_ID_BASE: u64 = (1u64 << 63) | (0x4654u64 << 16);

/// Primary terrain elevation span limit (`max_z - min_z`) across the fort footprint and
/// gate aprons so `|foundation_z - terrain_z| <= 0.18m < 0.22m` (`MoveParams::max_step_up`).
pub const MAX_SITE_SLOPE_SPAN: f32 = 0.36;
/// Secondary fallback slope span limit for unusually hilly county seeds.
pub const FALLBACK_SITE_SLOPE_SPAN: f32 = 0.42;

/// Cardinal side of a fortified compound.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CardinalSide {
    North,
    East,
    South,
    West,
}

impl CardinalSide {
    pub const ALL: [Self; 4] = [Self::North, Self::East, Self::South, Self::West];

    #[inline]
    pub const fn index(self) -> usize {
        match self {
            Self::North => 0,
            Self::East => 1,
            Self::South => 2,
            Self::West => 3,
        }
    }
}

/// Tactical role for an allied defender post inside a fort.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FortPostRole {
    PerimeterGround,
    KeepRampart,
}

/// One cardinal exterior gate with explicit outer and inner apron tiles.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FortGate {
    pub side: CardinalSide,
    pub door: Tile3D,
    pub outside_apron: Tile3D,
    pub inside_apron: Tile3D,
}

/// Static post assignment for a defender inside the fort.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FortPostSpec {
    pub tile: Tile3D,
    pub facing: Vec2,
    pub floor_role: FortPostRole,
}

/// Custom supply cache placed inside the fort.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FortCacheSpec {
    pub id: CacheId,
    pub tile: Tile3D,
    pub kind: CacheKind,
    pub loot: CacheLoot,
    /// When `true`, scavengers will not claim this cache (reserved for the player).
    pub protected: bool,
}

/// Reusable descriptor for a walled-courtyard + central two-story Keep compound.
#[derive(Clone, Debug)]
pub struct FortBlueprint {
    size: i32,
    keep_offset: i32,
    keep_size: i32,
    pub perimeter_name: &'static str,
    pub keep_name: &'static str,
    pub style: BuildingStyle,
}

impl Default for FortBlueprint {
    fn default() -> Self {
        Self::standard()
    }
}

impl FortBlueprint {
    /// Standard 19×19 open-sky walled courtyard with a central 7×7 two-story Keep.
    pub const fn standard() -> Self {
        Self {
            size: FORT_SIZE,
            keep_offset: KEEP_OFFSET,
            keep_size: KEEP_SIZE,
            perimeter_name: "Fort Perimeter",
            keep_name: "Fort Keep",
            style: BuildingStyle::ArmyBarracks,
        }
    }

    #[inline]
    pub const fn size(&self) -> i32 {
        self.size
    }

    #[inline]
    pub const fn keep_offset(&self) -> i32 {
        self.keep_offset
    }

    #[inline]
    pub const fn keep_size(&self) -> i32 {
        self.keep_size
    }

    /// Original ground footprints shared by gameplay and the seed survey.
    pub(crate) fn cleared_ground(
        &self,
        origin: Position,
    ) -> [(Position, Position, Option<Surface>); 5] {
        let (ox, oy) = (origin.x, origin.y);
        let last = self.size - 1;
        let half = self.size / 2;
        [
            (
                origin,
                Position::new(ox + last, oy + last),
                Some(Surface::Gravel),
            ),
            (
                Position::new(ox + half - 2, oy - 2),
                Position::new(ox + half + 2, oy - 1),
                None,
            ),
            (
                Position::new(ox + half - 2, oy + last + 1),
                Position::new(ox + half + 2, oy + last + 2),
                None,
            ),
            (
                Position::new(ox - 2, oy + half - 2),
                Position::new(ox - 1, oy + half + 2),
                None,
            ),
            (
                Position::new(ox + last + 1, oy + half - 2),
                Position::new(ox + last + 2, oy + half + 2),
                None,
            ),
        ]
    }

    pub(crate) fn streetlights(&self, origin: Position) -> [Tile3D; 4] {
        let far = self.size - 2;
        [(1, 1), (far, 1), (1, far), (far, far)]
            .map(|(dx, dy)| Tile3D::new(origin.x + dx, origin.y + dy, 0))
    }

    pub(crate) fn structures(
        &self,
        origin: Position,
        foundation_z: f32,
    ) -> [(BuildingInfo, Vec<CustomCellSpec>); 2] {
        let (ox, oy) = (origin.x, origin.y);
        let last = self.size - 1;
        let half = self.size / 2;
        let keep_min = self.keep_offset;
        let keep_max = self.keep_offset + self.keep_size - 1;

        // The outer curtain wall is a 1-floor building containing only
        //    the 1-tile perimeter ring. Omitting courtyard tiles leaves them at building_id == 0
        //    (open sky, rain-exposed, zero roof slabs), while clipped_footprint gives the 1-tile
        //    curtain wall a clean masonry parapet coping with zero courtyard overhang.
        let mut perimeter_cells = Vec::with_capacity((self.size as usize) * 4 - 4);
        for dy in 0..self.size {
            for dx in 0..self.size {
                let on_ring = dx == 0 || dx == last || dy == 0 || dy == last;
                if !on_ring {
                    continue;
                }
                let (kind, material, door_axis, load_bearing) = match (dx, dy) {
                    // 4 cardinal breachable gates with explicit tangent DoorAxis
                    (9, 0) | (9, 18) => (
                        TileKind::Door {
                            open: false,
                            exterior: true,
                        },
                        Material::WoodDoor,
                        Some(DoorAxis::AlongX),
                        false,
                    ),
                    (0, 9) | (18, 9) => (
                        TileKind::Door {
                            open: false,
                            exterior: true,
                        },
                        Material::WoodDoor,
                        Some(DoorAxis::AlongY),
                        false,
                    ),
                    // 8 flanking F0 windows (3 tiles from every gate, preserving 3×3 clearances)
                    (4, 0)
                    | (14, 0)
                    | (4, 18)
                    | (14, 18)
                    | (0, 4)
                    | (0, 14)
                    | (18, 4)
                    | (18, 14) => (TileKind::Window, Material::Glass, None, false),
                    _ => (TileKind::ExteriorWall, Material::BrickMasonry, None, true),
                };
                perimeter_cells.push(CustomCellSpec {
                    pos: Position::new(ox + dx, oy + dy),
                    floor: 0,
                    surface: Surface::Gravel,
                    kind,
                    material,
                    indoor: false,
                    load_bearing,
                    door_axis,
                    stair_dir: (0, 0),
                    stair_segment: StairSegment::Single,
                });
            }
        }
        let (perim_wings, perim_wing_count) =
            BuildingInfo::single_wing_array(ox, oy, self.size, self.size, 1);
        let perimeter_info = BuildingInfo {
            id: 0,
            uid: BuildingUid::default(),
            name: self.perimeter_name,
            x: ox,
            y: oy,
            width: self.size,
            height: self.size,
            floors: 1,
            style: self.style,
            front_door: Position::new(ox + half, oy),
            foundation_z,
            wings: perim_wings,
            wing_count: perim_wing_count,
        };

        // The central 7×7 two-story Keep is a separate building.
        let mut keep_cells = Vec::with_capacity((self.keep_size * self.keep_size * 2) as usize);
        // F0 Keep cells
        for dy in keep_min..=keep_max {
            for dx in keep_min..=keep_max {
                let on_keep_perim =
                    dx == keep_min || dx == keep_max || dy == keep_min || dy == keep_max;
                let (kind, material, load_bearing, door_axis, stair_dir, stair_segment) = if on_keep_perim {
                    match (dx, dy) {
                        (9, 6) | (9, 12) => (
                            TileKind::Door {
                                open: true,
                                exterior: true,
                            },
                            Material::WoodDoor,
                            false,
                            Some(DoorAxis::AlongX),
                            (0, 0),
                            StairSegment::Single,
                        ),
                        (6, 9) | (12, 9) => (
                            TileKind::Door {
                                open: true,
                                exterior: true,
                            },
                            Material::WoodDoor,
                            false,
                            Some(DoorAxis::AlongY),
                            (0, 0),
                            StairSegment::Single,
                        ),
                        _ => (
                            TileKind::ExteriorWall,
                            Material::BrickMasonry,
                            true,
                            None,
                            (0, 0),
                            StairSegment::Single,
                        ),
                    }
                } else if dx == 8 && dy == 8 {
                    // 2-tile ~41° straight flight: Lower at (8, 8) entered from West (7, 8, 0)
                    (
                        TileKind::StairsUp,
                        Material::None,
                        false,
                        None,
                        (-1, 0),
                        StairSegment::Lower,
                    )
                } else if dx == 9 && dy == 8 {
                    // Upper at (9, 8) climbing East to (10, 8, 1)
                    (
                        TileKind::StairsUp,
                        Material::None,
                        false,
                        None,
                        (1, 0),
                        StairSegment::Upper,
                    )
                } else {
                    (
                        TileKind::Empty,
                        Material::None,
                        false,
                        None,
                        (0, 0),
                        StairSegment::Single,
                    )
                };
                keep_cells.push(CustomCellSpec {
                    pos: Position::new(ox + dx, oy + dy),
                    floor: 0,
                    surface: Surface::WoodFloor,
                    kind,
                    material,
                    indoor: !on_keep_perim,
                    load_bearing,
                    door_axis,
                    stair_dir,
                    stair_segment,
                });
            }
        }
        // F1 Keep firing deck cells (12 open firing embrasures + masonry corners/piers)
        for dy in keep_min..=keep_max {
            for dx in keep_min..=keep_max {
                let on_keep_perim =
                    dx == keep_min || dx == keep_max || dy == keep_min || dy == keep_max;
                let (kind, material, stair_dir, stair_segment) = if on_keep_perim {
                    let is_embrasure = matches!(
                        (dx, dy),
                        (7, 6)
                            | (9, 6)
                            | (11, 6)
                            | (7, 12)
                            | (9, 12)
                            | (11, 12)
                            | (6, 7)
                            | (6, 9)
                            | (6, 11)
                            | (12, 7)
                            | (12, 9)
                            | (12, 11)
                    );
                    if is_embrasure {
                        (
                            TileKind::BrokenWindow,
                            Material::BrickMasonry,
                            (0, 0),
                            StairSegment::Single,
                        )
                    } else {
                        (
                            TileKind::ExteriorWall,
                            Material::BrickMasonry,
                            (0, 0),
                            StairSegment::Single,
                        )
                    }
                } else if dx == 8 && dy == 8 {
                    (TileKind::StairsDown, Material::None, (-1, 0), StairSegment::Lower)
                } else if dx == 9 && dy == 8 {
                    // Top landing East at (10, 8, 1)
                    (TileKind::StairsDown, Material::None, (1, 0), StairSegment::Upper)
                } else {
                    (TileKind::Empty, Material::None, (0, 0), StairSegment::Single)
                };
                keep_cells.push(CustomCellSpec {
                    pos: Position::new(ox + dx, oy + dy),
                    floor: 1,
                    surface: Surface::WoodFloor,
                    kind,
                    material,
                    indoor: !on_keep_perim,
                    load_bearing: false,
                    door_axis: None,
                    stair_dir,
                    stair_segment,
                });
            }
        }
        let (keep_wings, keep_wing_count) = BuildingInfo::single_wing_array(
            ox + keep_min,
            oy + keep_min,
            self.keep_size,
            self.keep_size,
            2,
        );
        let keep_info = BuildingInfo {
            id: 0,
            uid: BuildingUid::default(),
            name: self.keep_name,
            x: ox + keep_min,
            y: oy + keep_min,
            width: self.keep_size,
            height: self.keep_size,
            floors: 2,
            style: self.style,
            front_door: Position::new(ox + half, oy + keep_min),
            foundation_z,
            wings: keep_wings,
            wing_count: keep_wing_count,
        };
        [(perimeter_info, perimeter_cells), (keep_info, keep_cells)]
    }

    /// Stamp this fort blueprint onto `stage` at `origin` with floor elevation `foundation_z`.
    pub fn stamp(
        &self,
        stage: &mut CountyStage,
        world: &World,
        origin: Position,
        foundation_z: f32,
        viewer_pos: Vec2,
        viewer_floor: Floor,
    ) -> FortLayout {
        self.stamp_with_cache_base(
            stage,
            world,
            origin,
            foundation_z,
            viewer_pos,
            viewer_floor,
            FORT_CACHE_ID_BASE,
        )
    }

    pub(super) fn stamp_county(
        &self,
        stage: &mut CountyStage,
        world: &World,
        site: CountyFortSite,
        viewer: super::Pose,
    ) -> FortLayout {
        // The low five bits hold the local cache slot. Separate this domain
        // from preset caches, combat drops, and the generated chunk cache IDs.
        let base = (1 << 63)
            | super::pack_chunk_slot_id(
                site.origin.x.div_euclid(CHUNK_SIZE),
                site.origin.y.div_euclid(CHUNK_SIZE),
                0x7fe0,
            );
        self.stamp_with_cache_base(
            stage,
            world,
            site.origin,
            site.foundation_z,
            viewer.position,
            viewer.floor,
            base,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn stamp_with_cache_base(
        &self,
        stage: &mut CountyStage,
        world: &World,
        origin: Position,
        foundation_z: f32,
        viewer_pos: Vec2,
        viewer_floor: Floor,
        cache_base: u64,
    ) -> FortLayout {
        debug_assert_eq!(self.size, FORT_SIZE);
        debug_assert_eq!(self.keep_offset, KEEP_OFFSET);
        debug_assert_eq!(self.keep_size, KEEP_SIZE);

        let ox = origin.x;
        let oy = origin.y;
        let last = self.size - 1; // 18
        let half = self.size / 2; // 9
        let keep_min = self.keep_offset; // 6
        let keep_max = self.keep_offset + self.keep_size - 1; // 12

        // Clear the courtyard and gate approaches before placing the fort.
        for (min, max, surface) in self.cleared_ground(origin) {
            stage.clear_outdoor_rect(world, min, max, surface);
        }

        let [perimeter_id, keep_id] = self.structures(origin, foundation_z).map(|(info, cells)| {
            stage.stamp_custom_building(world, info, &cells, viewer_pos, viewer_floor)
        });

        // 4. Build metadata for gates, Keep doors, stairs, player spawn, defender posts, and caches.
        let gates = [
            FortGate {
                side: CardinalSide::North,
                door: Tile3D::new(ox + half, oy, 0),
                outside_apron: north_gate_apron(origin),
                inside_apron: Tile3D::new(ox + half, oy + 1, 0),
            },
            FortGate {
                side: CardinalSide::East,
                door: Tile3D::new(ox + last, oy + half, 0),
                outside_apron: Tile3D::new(ox + last + 1, oy + half, 0),
                inside_apron: Tile3D::new(ox + last - 1, oy + half, 0),
            },
            FortGate {
                side: CardinalSide::South,
                door: Tile3D::new(ox + half, oy + last, 0),
                outside_apron: Tile3D::new(ox + half, oy + last + 1, 0),
                inside_apron: Tile3D::new(ox + half, oy + last - 1, 0),
            },
            FortGate {
                side: CardinalSide::West,
                door: Tile3D::new(ox, oy + half, 0),
                outside_apron: Tile3D::new(ox - 1, oy + half, 0),
                inside_apron: Tile3D::new(ox + 1, oy + half, 0),
            },
        ];

        let keep_doors = [
            Tile3D::new(ox + half, oy + keep_min, 0), // North
            Tile3D::new(ox + keep_max, oy + half, 0), // East
            Tile3D::new(ox + half, oy + keep_max, 0), // South
            Tile3D::new(ox + keep_min, oy + half, 0), // West
        ];

        let stairs_bottom = Tile3D::new(ox + 8, oy + 8, 0);
        let stairs_top = Tile3D::new(ox + 9, oy + 8, 1);
        let player_spawn = Tile3D::new(ox + 9, oy + 10, 0);

        let defender_posts = vec![
            // F0 Ground posts
            FortPostSpec {
                tile: Tile3D::new(ox + 9, oy + 2, 0),
                facing: Vec2::new(0.0, -1.0),
                floor_role: FortPostRole::PerimeterGround,
            },
            FortPostSpec {
                tile: Tile3D::new(ox + 9, oy + 16, 0),
                facing: Vec2::new(0.0, 1.0),
                floor_role: FortPostRole::PerimeterGround,
            },
            FortPostSpec {
                tile: Tile3D::new(ox + 4, oy + 9, 0),
                facing: Vec2::new(-1.0, 0.0),
                floor_role: FortPostRole::PerimeterGround,
            },
            // F1 2F Keep firing deck posts
            FortPostSpec {
                tile: Tile3D::new(ox + 9, oy + 7, 1),
                facing: Vec2::new(0.0, -1.0),
                floor_role: FortPostRole::KeepRampart,
            },
            FortPostSpec {
                tile: Tile3D::new(ox + 11, oy + 9, 1),
                facing: Vec2::new(1.0, 0.0),
                floor_role: FortPostRole::KeepRampart,
            },
            FortPostSpec {
                tile: Tile3D::new(ox + 7, oy + 10, 1),
                facing: Vec2::new(-0.7, 0.7).normalized(),
                floor_role: FortPostRole::KeepRampart,
            },
        ];

        let mut caches = vec![
            // 4 protected player specialty weapon caches
            FortCacheSpec {
                id: cache_base | 1,
                tile: Tile3D::new(ox + 10, oy + 10, 0),
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::Shotgun),
                    shotgun_ammo: 16,
                    medkits: 1,
                    ..CacheLoot::default()
                },
                protected: true,
            },
            FortCacheSpec {
                id: cache_base | 2,
                tile: Tile3D::new(ox + 10, oy + 8, 0),
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::AssaultRifle),
                    rifle_ammo: 72,
                    ..CacheLoot::default()
                },
                protected: true,
            },
            FortCacheSpec {
                id: cache_base | 3,
                tile: Tile3D::new(ox + 11, oy + 7, 1),
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::Flamethrower),
                    flame_fuel: 150,
                    medkits: 1,
                    ..CacheLoot::default()
                },
                protected: true,
            },
            FortCacheSpec {
                id: cache_base | 4,
                tile: Tile3D::new(ox + 7, oy + 11, 1),
                kind: CacheKind::Weapon,
                loot: CacheLoot {
                    weapon: Some(Weapon::RocketLauncher),
                    rockets: 5,
                    ..CacheLoot::default()
                },
                protected: true,
            },
            // 4 unprotected shared fort resupply caches (claimable by player and allied scavengers)
            FortCacheSpec {
                id: cache_base | 5,
                tile: Tile3D::new(ox + 7, oy + 11, 0),
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    pistol_ammo: 24,
                    shotgun_ammo: 12,
                    rifle_ammo: 48,
                    medkits: 2,
                    ..CacheLoot::default()
                },
                protected: false,
            },
            FortCacheSpec {
                id: cache_base | 6,
                tile: Tile3D::new(ox + 9, oy + 3, 0),
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    pistol_ammo: 24,
                    shotgun_ammo: 8,
                    rifle_ammo: 24,
                    medkits: 2,
                    ..CacheLoot::default()
                },
                protected: false,
            },
            FortCacheSpec {
                id: cache_base | 7,
                tile: Tile3D::new(ox + 9, oy + 15, 0),
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    pistol_ammo: 24,
                    shotgun_ammo: 8,
                    rifle_ammo: 24,
                    medkits: 2,
                    ..CacheLoot::default()
                },
                protected: false,
            },
            FortCacheSpec {
                id: cache_base | 8,
                tile: Tile3D::new(ox + 11, oy + 11, 1),
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    pistol_ammo: 24,
                    rifle_ammo: 48,
                    medkits: 2,
                    ..CacheLoot::default()
                },
                protected: false,
            },
        ];

        // Two rows along each courtyard flank, with a gap on the gate axis.
        for (index, (x, y)) in [2, 16]
            .into_iter()
            .flat_map(|x| [3, 4, 5, 13, 14, 15].map(|y| (x, y)))
            .enumerate()
        {
            caches.push(FortCacheSpec {
                id: cache_base | (9 + index as u64),
                tile: Tile3D::new(ox + x, oy + y, 0),
                kind: CacheKind::Mixed,
                loot: CacheLoot {
                    pistol_ammo: 40,
                    shotgun_ammo: 14,
                    rifle_ammo: 72,
                    rockets: 3,
                    flame_fuel: 100,
                    medkits: 1,
                    ..CacheLoot::default()
                },
                protected: false,
            });
        }

        for cache in &caches {
            stage.add_custom_cache(
                cache.id,
                cache.tile,
                cache.kind,
                cache.loot,
                cache.protected,
            );
        }

        // 5. Streetlights at the four courtyard corners. Open-sky lamps mirror the
        //    county streetlight (destructible, F1 Keep bleed) and keep the wall
        //    corners, gates, cache rows, and Keep clear of obstructions.
        let streetlights = self.streetlights(origin);
        for &tile in &streetlights {
            assert!(
                stage.add_custom_streetlight(world, tile),
                "fort courtyard corner streetlight at ({}, {}) blocked",
                tile.x,
                tile.y
            );
        }

        FortLayout {
            origin,
            center: Position::new(ox + half, oy + half),
            bounds: (origin, Position::new(ox + last, oy + last)),
            foundation_z,
            perimeter_id,
            keep_id,
            gates,
            keep_doors,
            stairs_bottom,
            stairs_top,
            player_spawn,
            defender_posts,
            caches,
            streetlights,
        }
    }
}

/// Concrete world-space layout produced by stamping a fort onto a `CountyStage`.
#[derive(Clone, Debug)]
pub struct FortLayout {
    pub origin: Position,
    pub center: Position,
    /// Inclusive XY bounds `(origin, origin + (FORT_SIZE - 1, FORT_SIZE - 1))`.
    pub bounds: (Position, Position),
    pub foundation_z: f32,
    pub perimeter_id: BuildingId,
    pub keep_id: BuildingId,
    /// `[North, East, South, West]` exterior courtyard gates.
    pub gates: [FortGate; 4],
    /// `[North, East, South, West]` Keep ground-floor doors.
    pub keep_doors: [Tile3D; 4],
    pub stairs_bottom: Tile3D,
    pub stairs_top: Tile3D,
    pub player_spawn: Tile3D,
    pub defender_posts: Vec<FortPostSpec>,
    pub caches: Vec<FortCacheSpec>,
    /// `[NW, NE, SW, SE]` courtyard corner streetlight tiles (open sky, F0).
    pub streetlights: [Tile3D; 4],
}

impl FortLayout {
    #[inline]
    pub fn contains(&self, pos: Position) -> bool {
        pos.x >= self.bounds.0.x
            && pos.x <= self.bounds.1.x
            && pos.y >= self.bounds.0.y
            && pos.y <= self.bounds.1.y
    }

    pub(super) fn near(&self, pos: Position) -> bool {
        let (min, max) = self.bounds;
        let nearest = Position::new(pos.x.clamp(min.x, max.x), pos.y.clamp(min.y, max.y));
        pos.distance(nearest) <= 8
    }

    #[inline]
    pub fn gate(&self, side: CardinalSide) -> &FortGate {
        &self.gates[side.index()]
    }

    pub fn shared_resupply_cache_ids(&self) -> Vec<CacheId> {
        self.caches
            .iter()
            .filter(|c| !c.protected)
            .map(|c| c.id)
            .collect()
    }

    pub(super) fn gas_tanks(&self) -> [PropAnchor; 8] {
        let id = PropId::GasTank;
        let def = id.def();
        // Two pairs in the courtyard can chain together. The outer tanks sit on
        // the lateral edges of the cleared approaches, away from the gate axes.
        let offsets = [
            (4, 3),
            (6, 3),
            (12, 15),
            (14, 15),
            (7, -2),
            (20, 7),
            (11, 20),
            (-2, 11),
        ];
        std::array::from_fn(|index| {
            let (dx, dy) = offsets[index];
            PropAnchor {
                anchor_uid: 0x464f_5254_4741_5300 + index as u64,
                tile: Tile3D::new(self.origin.x + dx, self.origin.y + dy, 0),
                id,
                span: def.span,
                attachment: def.attachment,
                facing: PropFacing::North,
                offset: Vec3::ZERO,
            }
        })
    }
}

/// Stamp the standard 19×19 fort with central 7×7 two-story Keep onto `stage`.
pub fn stamp_fort(
    stage: &mut CountyStage,
    world: &World,
    origin: Position,
    foundation_z: f32,
    viewer_pos: Vec2,
    viewer_floor: Floor,
) -> FortLayout {
    FortBlueprint::standard().stamp(stage, world, origin, foundation_z, viewer_pos, viewer_floor)
}

/// Generation-only site coordinates, calculated with the resident population.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CountyFortSite {
    pub origin: Position,
    pub foundation_z: f32,
}

impl CountyFortSite {
    pub fn center(self) -> Position {
        Position::new(self.origin.x + FORT_SIZE / 2, self.origin.y + FORT_SIZE / 2)
    }

    pub fn resident_tile(self, ordinal: usize) -> Tile3D {
        let half = FORT_SIZE / 2;
        let (dx, dy) = [
            (half - 2, -2),
            (FORT_SIZE + 1, half - 2),
            (half + 2, FORT_SIZE + 1),
            (-2, half + 2),
        ][ordinal % 4];
        Tile3D::new(self.origin.x + dx, self.origin.y + dy, 0)
    }

    pub(crate) fn atlas_entry(self) -> Position {
        north_gate_apron(self.origin).pos()
    }
}

fn north_gate_apron(origin: Position) -> Tile3D {
    Tile3D::new(origin.x + FORT_SIZE / 2, origin.y - 1, 0)
}

pub(crate) const MAX_COUNTY_FORTS_PER_REGION: usize = 2;
const COUNTY_FORT_SEPARATION: i32 = FORT_SIZE + 8;

/// Select up to [`MAX_COUNTY_FORTS_PER_REGION`] non-overlapping fortified compounds near a
/// scavenger home in a county region.
pub(crate) fn plan_county_forts(
    world: &World,
    region: RegionKey,
    home: impl FnOnce() -> Option<Tile3D>,
) -> Vec<CountyFortSite> {
    let wake = world.wake_position();
    let Some(home) = home() else {
        return Vec::new();
    };
    let side = CHUNK_SIZE * REGION_SIDE_CHUNKS;
    let region_x = region.x * side;
    let region_y = region.y * side;
    let half = FORT_SIZE / 2;
    let padding = half + 3;
    let mut candidates = Vec::new();
    for y in (region_y + padding..region_y + side - padding).step_by(3) {
        for x in (region_x + padding..region_x + side - padding).step_by(3) {
            let d = (x - home.x).abs() + (y - home.y).abs();
            if (24..=76).contains(&d) && Position::new(x, y).distance(wake) > 30 {
                candidates.push((d, y, x));
            }
        }
    }
    candidates.sort_unstable();
    let mut sites = Vec::with_capacity(MAX_COUNTY_FORTS_PER_REGION);
    for (_, y, x) in candidates {
        let origin = Position::new(x - half, y - half);
        let too_close = sites.iter().any(|existing: &CountyFortSite| {
            (origin.x - existing.origin.x).abs() < COUNTY_FORT_SEPARATION
                && (origin.y - existing.origin.y).abs() < COUNTY_FORT_SEPARATION
        });
        if too_close {
            continue;
        }
        let Some((foundation_z, _, _)) =
            evaluate_fort_site(world, None, origin, FALLBACK_SITE_SLOPE_SPAN)
        else {
            continue;
        };
        let site = CountyFortSite { origin, foundation_z };
        let apron = Tile3D::new(x, origin.y - 3, 0);
        if crate::world::scavengers::search_route(world, region, home, apron).is_some() {
            sites.push(site);
            if sites.len() >= MAX_COUNTY_FORTS_PER_REGION {
                break;
            }
        }
    }
    sites
}

/// Find a flat, dry, building-free 19×19 fort site (with 2-tile outer apron clearance and
/// walkable approach bands on all four cardinal sides) near `near_spawn`, falling back to a
/// deterministic county-wide scan for unusually hilly seeds.
pub fn find_fort_site(
    world: &World,
    stage: &CountyStage,
    near_spawn: Position,
) -> Result<(Position, f32), &'static str> {
    let half = FORT_SIZE / 2;
    let base_ox = near_spawn.x - half;
    let base_oy = near_spawn.y - half;

    // Pass 1: Deterministic ring/spiral search around `near_spawn` (stride 2, radius up to 64).
    for r in (0..=64_i32).step_by(2) {
        if r == 0 {
            let origin = Position::new(base_ox, base_oy);
            if let Some((foundation_z, _span, min_spawns)) =
                evaluate_fort_site(world, Some(stage), origin, MAX_SITE_SLOPE_SPAN)
                && min_spawns >= 6
            {
                return Ok((origin, foundation_z));
            }
            continue;
        }
        // Top and bottom edges of ring r
        for dx in (-r..=r).step_by(2) {
            for dy in [-r, r] {
                let origin = Position::new(base_ox + dx, base_oy + dy);
                if let Some((foundation_z, _span, min_spawns)) =
                    evaluate_fort_site(world, Some(stage), origin, MAX_SITE_SLOPE_SPAN)
                    && min_spawns >= 6
                {
                    return Ok((origin, foundation_z));
                }
            }
        }
        // Left and right interior edges of ring r
        for dy in (-(r - 2)..=(r - 2)).step_by(2) {
            for dx in [-r, r] {
                let origin = Position::new(base_ox + dx, base_oy + dy);
                if let Some((foundation_z, _span, min_spawns)) =
                    evaluate_fort_site(world, Some(stage), origin, MAX_SITE_SLOPE_SPAN)
                    && min_spawns >= 6
                {
                    return Ok((origin, foundation_z));
                }
            }
        }
    }

    // Pass 2: Deterministic county-wide coarse scan minimizing terrain elevation span.
    let mut best_preferred: Option<(f32, Position, f32)> = None;
    let mut best_any: Option<(f32, Position, f32)> = None;
    let scan_min = 40;
    let scan_max = WORLD_SIZE - 40 - FORT_SIZE;
    for oy in (scan_min..=scan_max).step_by(6) {
        for ox in (scan_min..=scan_max).step_by(6) {
            let origin = Position::new(ox, oy);
            let Some((foundation_z, span, min_spawns)) =
                evaluate_fort_site(world, Some(stage), origin, f32::INFINITY)
            else {
                continue;
            };
            if min_spawns >= 6
                && span <= FALLBACK_SITE_SLOPE_SPAN
                && best_preferred.is_none_or(|(best_span, _, _)| span < best_span)
            {
                best_preferred = Some((span, origin, foundation_z));
            }
            if min_spawns >= 1 && best_any.is_none_or(|(best_span, _, _)| span < best_span) {
                best_any = Some((span, origin, foundation_z));
            }
        }
    }

    if let Some((_, origin, foundation_z)) = best_preferred.or(best_any) {
        return Ok((origin, foundation_z));
    }

    Err("no suitable flat building-free site for fort")
}

/// Validate a candidate fort origin and return `(foundation_z, elevation_span, min_cardinal_spawns)`.
fn evaluate_fort_site(
    world: &World,
    preset: Option<&CountyStage>,
    origin: Position,
    max_span: f32,
) -> Option<(f32, f32, usize)> {
    let ox = origin.x;
    let oy = origin.y;
    let pad_min_x = ox - 2;
    let pad_max_x = ox + FORT_SIZE + 1;
    let pad_min_y = oy - 2;
    let pad_max_y = oy + FORT_SIZE + 1;

    // 1. Keep footprint + 2-tile outer apron well inside the 512×512 starter valley.
    if preset.is_some()
        && (pad_min_x < 32 || pad_min_y < 32 || pad_max_x >= WORLD_SIZE - 32 || pad_max_y >= WORLD_SIZE - 32)
    {
        return None;
    }

    // 2. Check ground suitability across [ox-2..ox+21) × [oy-2..oy+21).
    for wy in pad_min_y..=pad_max_y {
        for wx in pad_min_x..=pad_max_x {
            let tile = world.tile_at(Position::new(wx, wy))?;
            if !is_dry_buildable_ground(tile.ground, tile.water)
                || preset.is_none() && (tile.ground.is_road() || tile.cache || tile.feature == Feature::Path)
            {
                return None;
            }
            if is_building_feature(tile.feature) {
                return None;
            }
        }
    }

    // 3. Measure terrain elevation span across [ox-1..ox+20) × [oy-1..oy+20) plus gate apron
    //    sweep margins so doorway vertical steps stay bounded everywhere.
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;
    for wy in (oy - 1)..=(oy + FORT_SIZE) {
        for wx in (ox - 1)..=(ox + FORT_SIZE) {
            let z = world.terrain_at(Vec2::new(wx as f32, wy as f32))?.z;
            min_z = min_z.min(z);
            max_z = max_z.max(z);
        }
    }
    let gate_probes = [
        // North gate (ox+9, oy) normal sweep
        Vec2::new((ox + 9) as f32, oy as f32 - 0.65),
        Vec2::new((ox + 9) as f32, oy as f32 + 0.65),
        // South gate (ox+9, oy+18) normal sweep
        Vec2::new((ox + 9) as f32, (oy + 18) as f32 - 0.65),
        Vec2::new((ox + 9) as f32, (oy + 18) as f32 + 0.65),
        // West gate (ox, oy+9) normal sweep
        Vec2::new(ox as f32 - 0.65, (oy + 9) as f32),
        Vec2::new(ox as f32 + 0.65, (oy + 9) as f32),
        // East gate (ox+18, oy+9) normal sweep
        Vec2::new((ox + 18) as f32 - 0.65, (oy + 9) as f32),
        Vec2::new((ox + 18) as f32 + 0.65, (oy + 9) as f32),
    ];
    for probe in gate_probes {
        let z = world.terrain_at(probe)?.z;
        min_z = min_z.min(z);
        max_z = max_z.max(z);
    }
    let span = max_z - min_z;
    if span > max_span {
        return None;
    }

    // 4. Reject if any existing building, blueprint structure, or cache overlaps the site.
    if rect_has_placed_site(world, preset, pad_min_x, pad_min_y, pad_max_x, pad_max_y) {
        return None;
    }
    if preset.is_some_and(|stage| stage.caches().iter().any(|c| {
        c.pos.x >= ox - 1
            && c.pos.x <= ox + FORT_SIZE
            && c.pos.y >= oy - 1
            && c.pos.y <= oy + FORT_SIZE
    })) {
        return None;
    }

    // 5. Verify walkable outdoor spawn tiles exist in all 4 cardinal approach bands.
    let min_spawns = count_min_cardinal_spawns(world, preset, origin);
    if min_spawns < if preset.is_some() { 1 } else { 6 } {
        return None;
    }

    let foundation_z = 0.5 * (min_z + max_z);
    Some((foundation_z, span, min_spawns))
}

#[inline]
fn is_dry_buildable_ground(ground: Ground, water: Option<crate::Water>) -> bool {
    water.is_none()
        && !matches!(
            ground,
            Ground::River | Ground::Lake | Ground::Mountain | Ground::Bridge
        )
}

#[inline]
fn is_building_feature(feature: Feature) -> bool {
    matches!(
        feature,
        Feature::Wall(_)
            | Feature::Door
            | Feature::Window
            | Feature::Stairs
            | Feature::Floor
            | Feature::Furniture
    )
}

fn rect_has_placed_site(
    world: &World,
    stage: Option<&CountyStage>,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
) -> bool {
    if stage.is_some_and(|stage| stage.all_buildings().iter().any(|b| {
        let bx1 = b.x + b.width - 1;
        let by1 = b.y + b.height - 1;
        b.x <= max_x && bx1 >= min_x && b.y <= max_y && by1 >= min_y
    })) {
        return true;
    }
    let min_cx = min_x.div_euclid(CHUNK_SIZE);
    let max_cx = max_x.div_euclid(CHUNK_SIZE);
    let min_cy = min_y.div_euclid(CHUNK_SIZE);
    let max_cy = max_y.div_euclid(CHUNK_SIZE);
    for cy in min_cy..=max_cy {
        for cx in min_cx..=max_cx {
            let town = world.expansion_town(cx, cy);
            let Some(sites) = town.as_ref().map_or_else(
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
            if stage.is_none() {
                let in_rect = |pos: Position| {
                    (min_x..=max_x).contains(&pos.x) && (min_y..=max_y).contains(&pos.y)
                };
                if sites.loot.iter().copied().chain(expansion.loot.iter())
                    .any(|loot| in_rect(loot.position))
                    || world.road_layout().and_then(|roads| roads.chunk(cx, cy))
                        .is_some_and(|roads| roads.signs.iter().any(|sign| in_rect(sign.tile)))
                {
                    return true;
                }
            }
            if sites.buildings.iter().copied().chain(expansion.buildings.iter()).any(|b| {
                b.min.x <= max_x && b.max.x >= min_x && b.min.y <= max_y && b.max.y >= min_y
            }) {
                return true;
            }
            if sites.structures.iter().any(|s| {
                s.bounds.min.x <= max_x
                    && s.bounds.max.x >= min_x
                    && s.bounds.min.y <= max_y
                    && s.bounds.max.y >= min_y
            }) {
                return true;
            }
        }
    }
    false
}

fn in_cleared_gate_apron(ox: i32, oy: i32, p: Position) -> bool {
    let half = FORT_SIZE / 2;
    let last = FORT_SIZE - 1;
    let north = p.x >= ox + half - 2 && p.x <= ox + half + 2 && p.y >= oy - 2 && p.y <= oy - 1;
    let south = p.x >= ox + half - 2
        && p.x <= ox + half + 2
        && p.y >= oy + last + 1
        && p.y <= oy + last + 2;
    let west = p.x >= ox - 2 && p.x <= ox - 1 && p.y >= oy + half - 2 && p.y <= oy + half + 2;
    let east = p.x >= ox + last + 1
        && p.x <= ox + last + 2
        && p.y >= oy + half - 2
        && p.y <= oy + half + 2;
    north || south || west || east
}

fn outdoor_support_sample(world: &World, center: Vec2, is_bridge: bool) -> Option<(f32, f32)> {
    if is_bridge && let Some(deck) = world.bridge_deck_at(center) {
        let grade = deck.normal.xy().length() / deck.normal.z.max(1e-6);
        return Some((deck.z, grade));
    }
    let sample = world.terrain_at(center)?;
    if sample.normal.z <= 0.05 {
        return None;
    }
    let grade = sample.normal.xy().length() / sample.normal.z;
    Some((sample.z, grade))
}

fn count_min_cardinal_spawns(world: &World, stage: Option<&CountyStage>, origin: Position) -> usize {
    const BFS_PAD: i32 = 24;
    const MAX_WALKABLE_SLOPE: f32 = 0.80;
    const MAX_APPROACH_STEP_DZ: f32 = 0.65;
    const MAX_SPAWN_TERRAIN_GRADE: f32 = 0.70;
    const MAX_BRIDGE_STEP_DZ: f32 = 0.22;

    let ox = origin.x;
    let oy = origin.y;
    let last = FORT_SIZE - 1;
    let half = FORT_SIZE / 2;

    let min_x = ox - BFS_PAD;
    let max_x = ox + last + BFS_PAD;
    let min_y = oy - BFS_PAD;
    let max_y = oy + last + BFS_PAD;
    let width = (max_x - min_x + 1) as usize;
    let height = (max_y - min_y + 1) as usize;
    let idx_of = |x: i32, y: i32| -> Option<usize> {
        if x < min_x || x > max_x || y < min_y || y > max_y {
            return None;
        }
        Some(((y - min_y) as usize) * width + (x - min_x) as usize)
    };

    // Pre-mark building footprints in the BFS region once for O(1) per-tile checks.
    let mut blocked_building = vec![false; width * height];
    let mut mark_rect = |rx0: i32, ry0: i32, rx1: i32, ry1: i32| {
        let cx0 = rx0.max(min_x);
        let cx1 = rx1.min(max_x);
        let cy0 = ry0.max(min_y);
        let cy1 = ry1.min(max_y);
        if cx0 > cx1 || cy0 > cy1 {
            return;
        }
        for wy in cy0..=cy1 {
            let row = ((wy - min_y) as usize) * width;
            for wx in cx0..=cx1 {
                blocked_building[row + (wx - min_x) as usize] = true;
            }
        }
    };
    if let Some(stage) = stage {
        for b in stage.all_buildings() {
            mark_rect(b.x, b.y, b.x + b.width - 1, b.y + b.height - 1);
        }
    }
    let min_cx = min_x.div_euclid(CHUNK_SIZE);
    let max_cx = max_x.div_euclid(CHUNK_SIZE);
    let min_cy = min_y.div_euclid(CHUNK_SIZE);
    let max_cy = max_y.div_euclid(CHUNK_SIZE);
    for cy in min_cy..=max_cy {
        for cx in min_cx..=max_cx {
            let town = world.expansion_town(cx, cy);
            let Some(sites) = town.as_ref().map_or_else(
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
            for b in sites.buildings.iter().copied().chain(expansion.buildings.iter()) {
                mark_rect(b.min.x, b.min.y, b.max.x, b.max.y);
            }
            for s in sites.structures {
                mark_rect(
                    s.bounds.min.x,
                    s.bounds.min.y,
                    s.bounds.max.x,
                    s.bounds.max.y,
                );
            }
        }
    }

    // Bounded outdoor F0 BFS from the 4 future gate outside aprons.
    let mut visited = vec![false; width * height];
    let mut queue: VecDeque<(Position, f32, bool)> = VecDeque::new();
    let gate_aprons = [
        Position::new(ox + half, oy - 1),
        Position::new(ox + last + 1, oy + half),
        Position::new(ox + half, oy + last + 1),
        Position::new(ox - 1, oy + half),
    ];
    for apron in gate_aprons {
        let Some(idx) = idx_of(apron.x, apron.y) else {
            continue;
        };
        if blocked_building[idx] {
            continue;
        }
        let center = Vec2::new(apron.x as f32, apron.y as f32);
        if let Some((z, _)) = outdoor_support_sample(world, center, false) {
            visited[idx] = true;
            queue.push_back((apron, z, false));
        }
    }

    while let Some((cur, cur_z, cur_bridge)) = queue.pop_front() {
        for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
            let np = Position::new(cur.x + dx, cur.y + dy);
            if np.x >= ox && np.x <= ox + last && np.y >= oy && np.y <= oy + last {
                continue;
            }
            let Some(nidx) = idx_of(np.x, np.y) else {
                continue;
            };
            if visited[nidx] || blocked_building[nidx] {
                continue;
            }
            let Some(tile) = world.tile_at(np) else {
                continue;
            };
            let next_bridge = tile.ground == Ground::Bridge;
            let cleared_apron = in_cleared_gate_apron(ox, oy, np);
            if !cleared_apron && (!tile.walkable() || (!next_bridge && tile.water.is_some())) {
                continue;
            }
            let center = Vec2::new(np.x as f32, np.y as f32);
            let Some((next_z, next_grade)) = outdoor_support_sample(world, center, next_bridge)
            else {
                continue;
            };
            if next_grade > MAX_WALKABLE_SLOPE {
                continue;
            }
            if !cur_bridge && !next_bridge {
                let mid = Vec2::new(0.5 * (cur.x + np.x) as f32, 0.5 * (cur.y + np.y) as f32);
                if outdoor_support_sample(world, mid, false)
                    .is_none_or(|(_, grade)| grade > MAX_WALKABLE_SLOPE)
                {
                    continue;
                }
            }
            let max_dz = if cur_bridge != next_bridge {
                MAX_BRIDGE_STEP_DZ
            } else {
                MAX_APPROACH_STEP_DZ
            };
            if (next_z - cur_z).abs() > max_dz {
                continue;
            }
            visited[nidx] = true;
            queue.push_back((np, next_z, next_bridge));
        }
    }

    let bands = [
        // North band: y in oy - 18 ..= oy - 10, x in ox - 4 ..= ox + 22
        (ox - 4, oy - 18, ox + 22, oy - 10),
        // East band: x in ox + 28 ..= ox + 36, y in oy - 4 ..= oy + 22
        (ox + 28, oy - 4, ox + 36, oy + 22),
        // South band: y in oy + 28 ..= oy + 36, x in ox - 4 ..= ox + 22
        (ox - 4, oy + 28, ox + 22, oy + 36),
        // West band: x in ox - 18 ..= ox - 10, y in oy - 4 ..= oy + 22
        (ox - 18, oy - 4, ox - 10, oy + 22),
    ];

    let mut min_count = usize::MAX;
    for (x0, y0, x1, y1) in bands {
        let mut count = 0usize;
        for wy in y0..=y1 {
            for wx in x0..=x1 {
                let Some(idx) = idx_of(wx, wy) else {
                    continue;
                };
                if !visited[idx] || blocked_building[idx] {
                    continue;
                }
                let p = Position::new(wx, wy);
                let Some(tile) = world.tile_at(p) else {
                    continue;
                };
                if !is_dry_buildable_ground(tile.ground, tile.water) || !tile.walkable() {
                    continue;
                }
                let center = Vec2::new(wx as f32, wy as f32);
                if outdoor_support_sample(world, center, false)
                    .is_none_or(|(_, grade)| grade > MAX_SPAWN_TERRAIN_GRADE)
                {
                    continue;
                }
                count += 1;
                if count >= 6 {
                    break;
                }
            }
            if count >= 6 {
                break;
            }
        }
        min_count = min_count.min(count);
        if min_count == 0 {
            return 0;
        }
    }
    min_count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{
        ActionEvent, ActionGame, ActionInput, EnvironmentLighting, ObjectiveKind, PLAYER_HEIGHT,
        PLAYER_RADIUS, RobotBehavior, RobotCommand,
    };
    use crate::spatial::collision::sweep_circle_rect_2d;
    use crate::spatial::{Aabb3, ColliderKind, FLOOR_H, SpatialWorld, Vec3};

    #[test]
    fn fort_defense_stamps_cleanly_across_multiple_seeds() {
        let seeds = [1u64, 7, 42, 99, 1337];
        for seed in seeds {
            let mut game = ActionGame::fort_defense(seed)
                .unwrap_or_else(|err| panic!("seed {seed} fort_defense failed: {err}"));
            assert!(game.is_fort_defense(), "seed {seed}");
            assert!(!game.is_rain_trial(), "seed {seed}");
            assert_eq!(
                game.siege_hud(),
                Some(crate::action::SiegeHud {
                    wave: 1,
                    total_waves: 5,
                    breather_secs: 6,
                    defenders_alive: 6,
                    defenders_total: 6,
                    active_wave: false,
                }),
                "seed {seed}"
            );
            assert_eq!(game.siege_status(), [1, 5, 6, 6, 6, 0x02], "seed {seed}");

            let layout = game.fort_layout().expect("fort_layout").clone();
            let ox = layout.origin.x;
            let oy = layout.origin.y;

            // 1. Open-sky courtyard: building_id == 0, rain_exposed == true, zero roof colliders.
            for dy in 1..=(FORT_SIZE - 2) {
                for dx in 1..=(FORT_SIZE - 2) {
                    let in_keep = (KEEP_OFFSET..KEEP_OFFSET + KEEP_SIZE).contains(&dx)
                        && (KEEP_OFFSET..KEEP_OFFSET + KEEP_SIZE).contains(&dy);
                    if in_keep {
                        continue;
                    }
                    let tile = Tile3D::new(ox + dx, oy + dy, 0);
                    let cell = game.spatial_cell(tile).expect("courtyard cell");
                    assert_eq!(
                        cell.building_id, 0,
                        "seed {seed} courtyard tile {tile:?} must have building_id == 0"
                    );
                    assert_eq!(cell.surface, Surface::Gravel);
                    assert!(
                        game.rain_exposed(tile),
                        "seed {seed} courtyard tile {tile:?} must be open sky (rain_exposed)"
                    );
                    let mut colliders = Vec::new();
                    let xy = tile.center();
                    let column = Aabb3::new(
                        xy.extend(layout.foundation_z + 0.05),
                        xy.extend(layout.foundation_z + FLOOR_H * 4.0),
                    );
                    game.spatial().colliders_in(column, &mut colliders);
                    assert!(
                        !colliders.iter().any(|c| matches!(
                            c.kind,
                            ColliderKind::BuildingSlab { is_roof: true, .. }
                        )),
                        "seed {seed} courtyard tile {tile:?} has unexpected roof collider"
                    );
                }
            }

            // 2. Keep F1 has solid support and bidirectional stair links with clear landings.
            assert_eq!(
                game.spatial_cell(layout.stairs_bottom).unwrap().kind,
                TileKind::StairsUp
            );
            assert_eq!(
                game.spatial_cell(layout.stairs_top).unwrap().kind,
                TileKind::StairsDown
            );
            let bottom_approach = Tile3D::new(ox + 7, oy + 8, 0);
            let top_landing = Tile3D::new(ox + 10, oy + 8, 1);
            assert_eq!(
                game.spatial_cell(bottom_approach).unwrap().kind,
                TileKind::Empty
            );
            assert_eq!(
                game.spatial_cell(top_landing).unwrap().kind,
                TileKind::Empty
            );
            let mut f1_supports = Vec::new();
            game.spatial()
                .supports_at(top_landing.center(), &mut f1_supports);
            assert!(
                f1_supports.iter().any(|s| s.floor == 1),
                "seed {seed} Keep F1 must have floor-1 support"
            );
            assert_eq!(
                game.blueprint_stair_landing(layout.stairs_bottom),
                Some((-1, 0)),
                "seed {seed} bottom stair landing dir"
            );
            assert_eq!(
                game.blueprint_stair_landing(layout.stairs_top),
                Some((1, 0)),
                "seed {seed} top stair landing dir"
            );

            // 3. All 4 cardinal outer gates + 4 Keep doors pass bilateral 0.23m capsule sweep
            //    and vertical step height <= 0.22m.
            let base = layout.foundation_z;
            for gate in &layout.gates {
                let outside_z = game
                    .spatial()
                    .terrain_at(gate.outside_apron.center())
                    .expect("outside apron terrain")
                    .z;
                assert!(
                    (layout.foundation_z - outside_z).abs() <= 0.22,
                    "seed {seed} {:?} gate vertical step {:.3}m exceeds max_step_up",
                    gate.side,
                    (layout.foundation_z - outside_z).abs()
                );
                let axis = match gate.side {
                    CardinalSide::North | CardinalSide::South => DoorAxis::AlongX,
                    CardinalSide::East | CardinalSide::West => DoorAxis::AlongY,
                };
                assert_bilateral_door_sweep(&mut game, gate.door, axis, base, true, seed);
            }
            for (idx, &door) in layout.keep_doors.iter().enumerate() {
                let axis = match idx {
                    0 | 2 => DoorAxis::AlongX,
                    _ => DoorAxis::AlongY,
                };
                assert_bilateral_door_sweep(&mut game, door, axis, base, false, seed);
            }

            // 4. 20 fort caches (4 protected + 16 shared), zero ambient monsters.
            assert_eq!(layout.caches.len(), 20);
            assert_eq!(layout.caches.iter().filter(|c| c.protected).count(), 4);
            assert_eq!(layout.shared_resupply_cache_ids().len(), 16);
            let hud = game.hud();
            assert_eq!(hud.caches_total, 20, "seed {seed}");
            assert_eq!(hud.caches_found, 0, "seed {seed}");
            assert_eq!(hud.zombie_count, 0, "seed {seed}");
            assert_eq!(
                hud.objective_kind,
                ObjectiveKind::FortBreather,
                "seed {seed}"
            );
            assert!(game.monster_views().is_empty(), "seed {seed}");

            // 5. Spot is completely disabled and rejects commands across ticks.
            let robot = game.robot();
            assert!(!robot.active, "seed {seed}");
            assert_eq!(robot.health, 0, "seed {seed}");
            assert_eq!(robot.behavior, RobotBehavior::Inactive, "seed {seed}");
            assert!(!game.command_robot(RobotCommand::Recall), "seed {seed}");
            assert!(!game.command_robot(RobotCommand::Offensive), "seed {seed}");
            for _ in 0..10 {
                game.step(ActionInput::default());
            }
            assert!(!game.robot().active, "seed {seed}");
            assert_eq!(game.robot().health, 0, "seed {seed}");

            // 6. Real seed-driven county calendar/weather and starting loadout.
            let env = game.environment();
            assert_eq!(env.lighting, EnvironmentLighting::County, "seed {seed}");
            assert!(env.date.is_some(), "seed {seed}");
            assert!(game.inventory().has_weapon(Weapon::Pistol), "seed {seed}");
            assert!(game.inventory().has_weapon(Weapon::Axe), "seed {seed}");
            assert!(game.inventory().medkits >= 1, "seed {seed}");
        }
    }

    #[test]
    fn fort_defense_seed_42_is_deterministic() {
        let a = ActionGame::fort_defense(42).expect("seed 42 run A");
        let b = ActionGame::fort_defense(42).expect("seed 42 run B");
        let la = a.fort_layout().unwrap();
        let lb = b.fort_layout().unwrap();
        assert_eq!(la.origin, lb.origin);
        assert_eq!(la.foundation_z, lb.foundation_z);
        assert_eq!(la.gates, lb.gates);
        assert_eq!(la.keep_doors, lb.keep_doors);
        assert_eq!(la.player_spawn, lb.player_spawn);
        assert_eq!(la.caches, lb.caches);
        assert_eq!(la.defender_posts, lb.defender_posts);
        let tanks = |game: &ActionGame| {
            game.prop_anchors()
                .iter()
                .copied()
                .filter(|anchor| anchor.id == PropId::GasTank)
                .collect::<Vec<_>>()
        };
        let placed = tanks(&a);
        assert_eq!(placed, tanks(&b));
        assert_eq!(placed.len(), 8);
        assert_eq!(
            placed.iter().filter(|a| la.contains(a.tile.pos())).count(),
            4
        );
    }

    #[test]
    fn fort_defense_gas_tanks_chain_once_after_player_shoots_one() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let origin = game.fort_layout().unwrap().origin;
        let start = Tile3D::new(origin.x + 1, origin.y + 3, 0);
        let pair = [
            Tile3D::new(origin.x + 4, origin.y + 3, 0),
            Tile3D::new(origin.x + 6, origin.y + 3, 0),
        ];
        assert_eq!(game.teleport(start), Some(start));
        for tile in pair {
            assert_eq!(
                game.prop_anchor_at(tile).map(|a| a.id),
                Some(PropId::GasTank)
            );
        }

        let mut blasts = Vec::new();
        for _ in 0..60 {
            game.step(ActionInput {
                aim: Some(Vec2::new(1.0, 0.0)),
                fire: blasts.is_empty(),
                select_weapon: Some(Weapon::Pistol),
                ..ActionInput::default()
            });
            blasts.extend(game.events().iter().filter_map(|event| match *event {
                ActionEvent::FuelPumpBlast {
                    fixture, at, floor, ..
                } => {
                    assert_eq!(fixture, PropId::GasTank);
                    assert!(game.blasts().iter().any(|blast| {
                        blast.kind == crate::BlastKind::GasTank && blast.position == at
                    }));
                    Some(Tile3D::from_vec2(at.xy(), floor))
                }
                _ => None,
            }));
        }
        assert_eq!(blasts, pair);
        assert_eq!(game.hud().health, game.hud().max_health);
        for tile in pair {
            assert!(
                game.prop_views()
                    .iter()
                    .all(|view| view.anchor.tile != tile),
                "spent gas tanks should disappear"
            );
        }
    }

    #[test]
    fn stamped_fort_and_cleared_courtyard_survive_chunk_eviction() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().unwrap().clone();
        let far = Tile3D::new(layout.center.x + 350, layout.center.y + 350, 0);
        assert!(game.teleport(far).is_some(), "teleport far outside window");
        assert!(
            game.teleport(layout.player_spawn).is_some(),
            "return to fort"
        );
        // Perimeter gate, Keep F1 stairs, and cleared courtyard gravel must survive eviction.
        assert!(matches!(
            game.spatial_cell(layout.gates[0].door).unwrap().kind,
            TileKind::Door {
                open: false,
                exterior: true
            }
        ));
        assert_eq!(
            game.spatial_cell(layout.stairs_top).unwrap().kind,
            TileKind::StairsDown
        );
        let courtyard_tile = Tile3D::new(layout.origin.x + 2, layout.origin.y + 2, 0);
        let cell = game.spatial_cell(courtyard_tile).unwrap();
        assert_eq!(cell.building_id, 0);
        assert_eq!(cell.surface, Surface::Gravel);
        assert_eq!(cell.kind, TileKind::Empty);
    }

    fn assert_bilateral_door_sweep(
        game: &mut ActionGame,
        door: Tile3D,
        axis: DoorAxis,
        base: f32,
        starts_closed: bool,
        seed: u64,
    ) {
        let normal = axis.normal();
        let direction = Vec2::new(normal.0 as f32, normal.1 as f32);
        let center = door.center();
        let states = if starts_closed {
            [false, true]
        } else {
            [true, false]
        };

        for (step, expected_open) in states.into_iter().enumerate() {
            if step == 1 {
                let toggled = game.toggle_door(door);
                assert_eq!(
                    toggled,
                    Some(expected_open),
                    "seed {seed} door {door:?} toggle"
                );
            }
            let query = Aabb3::new(
                center.extend(base) - Vec3::new(1.5, 1.5, 0.01),
                center.extend(base + PLAYER_HEIGHT) + Vec3::new(1.5, 1.5, 0.01),
            );
            let mut colliders = Vec::new();
            game.spatial().colliders_in(query, &mut colliders);
            for sign in [-1.0_f32, 1.0_f32] {
                let start = center - direction * (sign * 0.8);
                let delta = direction * (sign * 1.6);
                let hit = colliders.iter().find(|c| {
                    c.bounds.max.z > base + 0.001
                        && c.bounds.min.z < base + PLAYER_HEIGHT - 0.001
                        && sweep_circle_rect_2d(
                            start,
                            delta,
                            PLAYER_RADIUS,
                            c.bounds.min.xy(),
                            c.bounds.max.xy(),
                        )
                        .is_some()
                });
                if expected_open {
                    assert!(
                        hit.is_none(),
                        "seed {seed} open door {door:?} {axis:?} dir={sign} blocked by {hit:?}"
                    );
                } else {
                    assert!(
                        hit.is_some_and(
                            |c| matches!(c.kind, ColliderKind::ClosedDoor { tile } if tile == door)
                        ),
                        "seed {seed} closed door {door:?} {axis:?} dir={sign} unexpected hit {hit:?}"
                    );
                }
            }
        }
        // Restore original door state
        let _ = game.toggle_door(door);
    }

    #[test]
    fn plan_county_fort_places_across_eligible_regions_deterministically_without_overlap() {
        for seed in [42u64, 7, 99] {
            let world = World::new(seed);
            let wake = world.wake_position();
            let starter = RegionKey::from_chunk(
                wake.x.div_euclid(CHUNK_SIZE),
                wake.y.div_euclid(CHUNK_SIZE),
            );
            let mut sites = Vec::new();
            let mut bypassed_old_filter = 0usize;
            for ry in -2..4 {
                for rx in -2..4 {
                    let region = RegionKey { x: rx, y: ry };
                    let plan = crate::world::scavengers::describe_region(&world, region);
                    let home_tile = plan.home.as_ref().map(|home| home.shelter_slots[0]);
                    let region_sites = plan_county_forts(&world, region, || home_tile);
                    let repeat = plan_county_forts(&world, region, || home_tile);
                    assert_eq!(
                        region_sites
                            .iter()
                            .map(|s| (s.origin, s.foundation_z.to_bits()))
                            .collect::<Vec<_>>(),
                        repeat
                            .iter()
                            .map(|s| (s.origin, s.foundation_z.to_bits()))
                            .collect::<Vec<_>>(),
                        "seed {seed} region {region:?} fort placement must be deterministic"
                    );
                    if !region_sites.is_empty() {
                        assert!(
                            home_tile.is_some(),
                            "seed {seed} region {region:?} placed fort without scavenger home"
                        );
                        let region_seed = region.scavenger_seed(world.seed());
                        if region != starter
                            && !crate::mix64(region_seed ^ 0x666f_7274_7369_7465).is_multiple_of(3)
                        {
                            bypassed_old_filter += 1;
                        }
                        for site in region_sites {
                            sites.push((region, site));
                        }
                    }
                }
            }
            assert!(
                bypassed_old_filter > 0,
                "seed {seed} should place forts in regions formerly excluded by the 1-in-3 filter"
            );
            assert!(
                sites.len() >= 4,
                "seed {seed} should place multiple forts across -2..4 x -2..4, got {}",
                sites.len()
            );
            for i in 0..sites.len() {
                for j in (i + 1)..sites.len() {
                    let (ra, a) = sites[i];
                    let (rb, b) = sites[j];
                    let overlaps_x =
                        a.origin.x < b.origin.x + FORT_SIZE && b.origin.x < a.origin.x + FORT_SIZE;
                    let overlaps_y =
                        a.origin.y < b.origin.y + FORT_SIZE && b.origin.y < a.origin.y + FORT_SIZE;
                    assert!(
                        !(overlaps_x && overlaps_y),
                        "seed {seed} forts in {ra:?} ({:?}) and {rb:?} ({:?}) overlap",
                        a.origin,
                        b.origin
                    );
                }
            }
        }
    }
}
