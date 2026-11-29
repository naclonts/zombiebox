//! Local rain pulses for controlled elemental encounters.
use super::{ActionGame, CombatWorld, MAX_COUNTY_FLOORS, Surface, Tile3D};
use crate::spatial::{Aabb3, ColliderKind, FLOOR_H, SpatialWorld, resolve_tile_support};

impl ActionGame {
    /// Wet an exposed tile at its support height. Returns true if the field accepted
    /// the pulse. Roofs, floor slabs and bridge decks intercept precipitation.
    pub fn deposit_rain(&mut self, tile: Tile3D, amount: u16) -> bool {
        let Some(cell) = self.tile_render_info(tile.pos(), tile.floor) else {
            return false;
        };
        if cell.surface == Surface::Air {
            return false;
        }
        let z = resolve_tile_support(&self.stage, tile).0;
        let xy = tile.center();
        let column = Aabb3::new(
            xy.extend(z + 0.02),
            xy.extend(z + FLOOR_H * (MAX_COUNTY_FLOORS + 2) as f32),
        );
        let mut colliders = Vec::new();
        self.stage.colliders_in(column, &mut colliders);
        let sheltered = colliders.iter().any(|c| {
            matches!(
                c.kind,
                ColliderKind::BuildingSlab { .. } | ColliderKind::BridgeDeck { .. }
            )
        });
        !sheltered && self.deposit_water(tile, amount)
    }
}

/// Coordinates for the optional, controlled rain comparison scene.
#[derive(Clone, Copy, Debug)]
pub struct RainTrial {
    pub sheltered: Tile3D,
    pub exposed: Tile3D,
    pub support: Tile3D,
}

impl ActionGame {
    /// Build two identical crates beside a deliberately breachable shelter.
    pub fn rain_trial(seed: u64) -> Result<(Self, RainTrial), &'static str> {
        use super::{BuildingInfo, BuildingStyle, BuildingUid, CellAttachment, CustomCellSpec,
            Material, PropAnchor, PropFacing, PropId, PropSpan, TileKind};
        use crate::Position;

        let mut game = Self::county(seed);
        let spawn = game.player_tile();
        let start = (-12..=12).flat_map(|dy| (-12..=12).map(move |dx| (dx, dy)))
            .map(|(dx, dy)| Tile3D::new(spawn.x + dx, spawn.y + dy, 0))
            .find(|base| (-1..=3).all(|dx| {
                let tile = Tile3D::new(base.x + dx, base.y, 0);
                game.stage.is_walkable(tile, false)
                    && game.spatial_cell(tile).is_some_and(|cell| cell.building_id == 0)
                    && game.prop_anchor_at(tile).is_none()
            })).ok_or("no clear space for rain trial")?;
        let support = start;
        let sheltered = Tile3D::new(start.x + 1, start.y, 0);
        let exposed = Tile3D::new(start.x + 3, start.y, 0);
        let foundation_z = resolve_tile_support(&game.stage, start).0;
        let (wings, wing_count) = BuildingInfo::single_wing_array(start.x, start.y, 2, 1, 2);
        let info = BuildingInfo {
            id: 0, uid: BuildingUid::default(), name: "Rain trial shelter",
            x: start.x, y: start.y, width: 2, height: 1, floors: 2,
            style: BuildingStyle::HospitalClinical, front_door: start.pos(), foundation_z,
            wings, wing_count,
        };
        let mut cells = Vec::new();
        for x in start.x..=start.x + 1 {
            for floor in 0..2 {
                let bearing = x == start.x && floor == 0;
                cells.push(CustomCellSpec {
                    pos: Position::new(x, start.y), floor, surface: Surface::WoodFloor,
                    kind: if bearing { TileKind::InteriorWall } else { TileKind::Empty },
                    material: if bearing { Material::Drywall } else { Material::None },
                    indoor: true, load_bearing: bearing, door_axis: None, stair_dir: (0, 0),
                });
            }
        }
        game.stamp_custom_building(info, &cells);
        for (uid, tile) in [(u64::MAX - 1, sheltered), (u64::MAX - 2, exposed)] {
            if !game.add_prop_fixture(PropAnchor {
                anchor_uid: uid, tile, id: PropId::Crate, span: PropSpan::new(1, 1),
                attachment: CellAttachment::Floor, facing: PropFacing::North,
                offset: Default::default(),
            }) { return Err("could not place rain trial crate"); }
        }
        game.teleport(Tile3D::new(start.x - 1, start.y, 0))
            .ok_or("could not enter rain trial")?;
        Ok((game, RainTrial { sheltered, exposed, support }))
    }
}
