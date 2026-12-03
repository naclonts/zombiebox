//! Local rain pulses for controlled elemental encounters.
use super::{ActionGame, CombatWorld, MAX_COUNTY_FLOORS, Surface, Tile3D};
use crate::spatial::{Aabb3, ColliderKind, FLOOR_H, SpatialWorld, resolve_tile_support};

impl ActionGame {
    /// Whether a tile has an unobstructed path to the sky.
    pub fn rain_exposed(&self, tile: Tile3D) -> bool {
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
        !colliders.iter().any(|c| {
            matches!(
                c.kind,
                ColliderKind::BuildingSlab { .. } | ColliderKind::BridgeDeck { .. }
            )
        })
    }

    /// Local rainfall is enabled in the Birch encounter; county seed gameplay stays clear.
    pub fn rain_active(&self) -> bool {
        self.rain_parameters().is_some()
    }

    pub(super) fn rain_parameters(&self) -> Option<(u16, u16)> {
        if self.is_rain_trial() || !self.is_county() {
            return Some((5, 150));
        }
        match self.environment().weather {
            super::WeatherKind::LightRain => Some((4, 90)),
            super::WeatherKind::HeavyRain => Some((9, 240)),
            _ => None,
        }
    }

    pub fn is_rain_trial(&self) -> bool {
        self.rain_trial
    }

    pub fn sprinkler_active(&self) -> bool {
        self.sprinkler_active
    }

    pub fn sprinkler_tiles(&self) -> Vec<Tile3D> {
        self.sprinkler_route.clone()
    }

    pub fn toggle_sprinkler(&mut self) -> bool {
        self.sprinkler_active = !self.sprinkler_active;
        self.sprinkler_active
    }

    /// Wet an exposed tile at its support height. Returns true if the field accepted
    /// the pulse. Roofs, floor slabs and bridge decks intercept precipitation.
    pub fn deposit_rain(&mut self, tile: Tile3D, amount: u16) -> bool {
        self.rain_exposed(tile) && self.deposit_water(tile, amount)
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
        use super::{
            BuildingInfo, BuildingStyle, BuildingUid, CellAttachment, CustomCellSpec, Material,
            PropAnchor, PropFacing, PropId, PropSpan, StairSegment, TileKind, Weapon,
        };
        use crate::Position;

        let mut game = Self::county_with_population(crate::World::new(seed), false);
        let spawn = game.player_tile();
        let start = (-12..=12)
            .flat_map(|dy| (-12..=12).map(move |dx| (dx, dy)))
            .map(|(dx, dy)| Tile3D::new(spawn.x + dx, spawn.y + dy, 0))
            .find(|base| {
                (-1..=3).all(|dx| {
                    let tile = Tile3D::new(base.x + dx, base.y, 0);
                    game.stage.is_walkable(tile, false)
                        && game
                            .spatial_cell(tile)
                            .is_some_and(|cell| cell.building_id == 0)
                        && game.prop_anchor_at(tile).is_none()
                }) && (-2..=4).all(|dx| {
                    (-2..=2).all(|dy| {
                        game.spatial_cell(Tile3D::new(base.x + dx, base.y + dy, 0))
                            .is_some_and(|cell| cell.building_id == 0)
                    })
                }) && game
                    .monsters
                    .iter()
                    .all(|monster| !monster.is_alive() || monster.pos.distance(base.center()) > 8.0)
            })
            .ok_or("no clear space for rain trial")?;
        let support = start;
        let sheltered = Tile3D::new(start.x + 1, start.y, 0);
        let exposed = Tile3D::new(start.x + 3, start.y, 0);
        let foundation_z = resolve_tile_support(&game.stage, start).0;
        let (wings, wing_count) = BuildingInfo::single_wing_array(start.x, start.y, 2, 1, 2);
        let info = BuildingInfo {
            id: 0,
            uid: BuildingUid::default(),
            name: "Rain trial shelter",
            x: start.x,
            y: start.y,
            width: 2,
            height: 1,
            floors: 2,
            style: BuildingStyle::HospitalClinical,
            front_door: start.pos(),
            foundation_z,
            wings,
            wing_count,
        };
        let mut cells = Vec::new();
        for x in start.x..=start.x + 1 {
            for floor in 0..2 {
                let bearing = x == start.x && floor == 0;
                cells.push(CustomCellSpec {
                    pos: Position::new(x, start.y),
                    floor,
                    surface: Surface::WoodFloor,
                    kind: if bearing {
                        TileKind::InteriorWall
                    } else {
                        TileKind::Empty
                    },
                    material: if bearing {
                        Material::Drywall
                    } else {
                        Material::None
                    },
                    indoor: true,
                    load_bearing: bearing,
                    door_axis: None,
                    stair_dir: (0, 0),
                    stair_segment: StairSegment::Single,
                });
            }
        }
        game.stamp_custom_building(info, &cells);
        for (uid, tile) in [(u64::MAX - 1, sheltered), (u64::MAX - 2, exposed)] {
            if !game.add_prop_fixture(PropAnchor {
                anchor_uid: uid,
                tile,
                id: PropId::Crate,
                span: PropSpan::new(1, 1),
                attachment: CellAttachment::Floor,
                facing: PropFacing::North,
                offset: Default::default(),
            }) {
                return Err("could not place rain trial crate");
            }
        }
        game.teleport(Tile3D::new(start.x - 1, start.y, 0))
            .ok_or("could not enter rain trial")?;
        let weapon = Weapon::Flamethrower;
        let slot = weapon.slot();
        game.inventory.owned_mask |= weapon.bit();
        game.inventory.equipped = Some(weapon);
        game.inventory.mag[slot] = 10;
        game.inventory.reserve[slot] = 90;
        game.rain_trial = true;
        Ok((
            game,
            RainTrial {
                sheltered,
                exposed,
                support,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionInput, WeatherKind, sample_county_environment};

    #[test]
    fn county_rain_wets_exposed_tiles_and_snow_does_not() {
        let (mut game, trial) = ActionGame::rain_trial(42).unwrap();
        game.rain_trial = false;
        let mut results = Vec::new();
        for kind in [
            WeatherKind::LightRain,
            WeatherKind::HeavyRain,
            WeatherKind::Sunny,
        ] {
            game.seed = (0..10000)
                .find(|&s| sample_county_environment(s, 0).weather == kind)
                .unwrap();
            game.tick = 0;
            game.elements = Default::default();
            for _ in 0..90 {
                game.step(ActionInput::default());
            }
            results.push((
                game.element_sample(trial.exposed).wetness,
                game.element_sample(trial.sheltered).wetness,
            ));
        }
        assert!(results[0].0 > 0 && results[0].1 == 0, "{results:?}");
        assert!(
            results[1].0 > results[0].0 && results[1].1 == 0,
            "{results:?}"
        );
        assert_eq!(results[2], (0, 0));
        let snow_tick = 28 * 36_000; // October can be crossed deterministically; find a winter snow slot.
        let (seed, tick) = (0..100)
            .flat_map(|seed| {
                (snow_tick..84 * 36_000)
                    .step_by(9_000)
                    .map(move |tick| (seed, tick))
            })
            .find(|&(s, t)| sample_county_environment(s, t).weather == WeatherKind::Snow)
            .unwrap();
        game.seed = seed;
        game.tick = tick;
        assert_eq!(game.precipitation_kind(), Some(WeatherKind::Snow));
        assert!(!game.rain_active());
    }
}
