//! Run-local, transient heat and surface moisture.
use std::collections::{HashMap, HashSet, VecDeque};

use super::{Material, Surface, Tile3D};

pub const ELEMENT_MAX_VALUE: u16 = 1000;
pub const ELEMENT_MAX_ACTIVE_CELLS: usize = 4096;
pub const ROCKET_HEAT_PULSE: u16 = 100;
pub const FLAME_HEAT_PULSE: u16 = 75;

/// Thresholds in the action field's heat units. `None` means the material does
/// not undergo that transition within the simulation (for example, glass does
/// not ignite and wood chars before it can melt).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThermalProfile {
    pub ignition: Option<u16>,
    pub melting: Option<u16>,
}

impl ThermalProfile {
    pub const ROBOT: Self = Self::new(None, Some(920));
    pub const MOTORCYCLE: Self = Self::new(Some(410), Some(860));

    const fn new(ignition: Option<u16>, melting: Option<u16>) -> Self {
        Self { ignition, melting }
    }

    pub fn reacts(self, heat: u16) -> bool {
        self.ignition.is_some_and(|threshold| heat >= threshold)
            || self.melting.is_some_and(|threshold| heat >= threshold)
    }
}

impl Material {
    pub const fn thermal_profile(self) -> ThermalProfile {
        let (ignition, melting) = match self {
            Self::None | Self::Caustic => (None, None),
            Self::Glass => (None, Some(650)),
            Self::WoodLight => (Some(160), None),
            Self::WoodDoor => (Some(215), None),
            Self::Drywall => (Some(280), Some(920)),
            Self::WoodSiding => (Some(205), None),
            Self::BrickMasonry => (None, Some(980)),
            Self::MetalPole => (None, Some(900)),
            Self::TreeWood => (Some(260), None),
            Self::Flesh => (Some(140), None),
        };
        ThermalProfile::new(ignition, melting)
    }
}

impl Surface {
    /// Ground and deck profiles are independent of a wall or prop occupying
    /// the same tile. Surface reactions can use these thresholds when enabled.
    pub const fn thermal_profile(self) -> ThermalProfile {
        let (ignition, melting) = match self {
            Self::Air | Self::Water => (None, None),
            Self::Grass | Self::Field => (Some(170), None),
            Self::Forest => (Some(220), None),
            Self::Trail | Self::Gravel | Self::Mountain => (None, Some(995)),
            Self::Road | Self::Driveway => (Some(550), Some(420)),
            Self::Sidewalk | Self::Bridge | Self::KitchenTile => (None, Some(975)),
            Self::Porch | Self::WoodFloor => (Some(200), None),
            Self::Carpet => (Some(165), Some(300)),
        };
        ThermalProfile::new(ignition, melting)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ElementSample {
    pub heat: u16,
    pub wetness: u16,
}

#[derive(Clone, Copy)]
pub(super) enum ElementKind {
    Heat,
    Water,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum FireTarget {
    Structure(Tile3D),
    Fixture(u64),
}

#[derive(Default)]
pub(super) struct ElementField {
    cells: HashMap<Tile3D, ElementSample>,
    // Remaining fuel survives cooling and streaming revisits. Zero marks spent fuel.
    fuel: HashMap<Tile3D, u16>,
    target_fuel: HashMap<FireTarget, u16>,
    burning: Vec<Tile3D>,
    pub(super) spent_fuel_fixtures: HashSet<u64>,
    pub(super) fuel_blast_queue: VecDeque<Tile3D>,
    pub(super) scanned_prop_revision: u64,
    pub(super) shocked_lights: HashSet<Tile3D>,
    pub(super) damaged_lights: HashSet<Tile3D>,
    pub(super) last_player_flame: Option<u64>,
}

impl ElementField {
    pub fn burning_tiles(&self) -> Vec<Tile3D> {
        self.burning.clone()
    }

    pub fn fuel(&self, tile: Tile3D) -> Option<u16> {
        self.fuel.get(&tile).copied()
    }
    pub fn set_fuel(&mut self, tile: Tile3D, amount: u16) {
        self.fuel.insert(tile, amount);
    }
    pub fn consume_target_fuel(&mut self, id: FireTarget) -> bool {
        let fuel = self.target_fuel.entry(id).or_insert(300);
        if *fuel == 0 {
            return false;
        }
        *fuel -= 1;
        true
    }
    pub fn set_burning(&mut self, tiles: Vec<Tile3D>) {
        self.burning = tiles;
    }
    pub fn debit_heat(&mut self, tile: Tile3D, amount: u16) {
        if let Some(cell) = self.cells.get_mut(&tile) {
            cell.heat = cell.heat.saturating_sub(amount);
        }
    }

    pub fn heated_tiles(&self, minimum: u16) -> Vec<(Tile3D, u16)> {
        let mut tiles: Vec<_> = self
            .cells
            .iter()
            .filter_map(|(tile, sample)| (sample.heat >= minimum).then_some((*tile, sample.heat)))
            .collect();
        tiles.sort_unstable_by_key(|(tile, _)| (tile.floor, tile.y, tile.x));
        tiles
    }

    pub fn sample(&self, tile: Tile3D) -> ElementSample {
        self.cells.get(&tile).copied().unwrap_or_default()
    }

    /// A full field rejects new cells; existing cells can always be updated.
    pub fn deposit(&mut self, tile: Tile3D, amount: u16, kind: ElementKind) -> bool {
        if amount == 0 {
            return true;
        }
        if !self.cells.contains_key(&tile) && self.cells.len() >= ELEMENT_MAX_ACTIVE_CELLS {
            return false;
        }
        let cell = self.cells.entry(tile).or_default();
        let (own, opposite) = match kind {
            ElementKind::Heat => (&mut cell.heat, &mut cell.wetness),
            ElementKind::Water => (&mut cell.wetness, &mut cell.heat),
        };
        let cancelled = amount.min(*opposite);
        *opposite -= cancelled;
        *own = own
            .saturating_add(amount - cancelled)
            .min(ELEMENT_MAX_VALUE);
        if cell.heat == 0 && cell.wetness == 0 {
            self.cells.remove(&tile);
        }
        true
    }

    pub fn relax(&mut self, mut active: impl FnMut(Tile3D) -> bool) {
        self.cells.retain(|tile, cell| {
            if !active(*tile) {
                return true;
            }
            cell.heat = cell.heat.saturating_sub(1);
            cell.wetness = cell.wetness.saturating_sub(1);
            cell.heat != 0 || cell.wetness != 0
        });
    }
}
