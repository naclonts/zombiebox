//! Routes elemental contact through the action systems that own health and durability.

use std::collections::HashSet;

use super::actors::{CombatTarget, SurvivorDamage};
use super::elements::{
    ElementField, FLAME_HEAT_PULSE, FireTarget, MIN_REACTIVE_HEAT, ThermalProfile,
};
use super::{
    ActionEvent, ActionGame, CombatWorld, DamageKind, Floor, Material, PLAYER_RADIUS, PropAnchor,
    PropId, Tile3D, TileDamageResult, Vec2, Vec3, ai, block, weapons,
};
use crate::spatial::{FLOOR_H, resolve_tile_support};

// A rocket-sized pulse alone does not ignite an object. Thermal injury and
// structural damage accrue at the field update rate, independent of frame rate.

impl ActionGame {
    pub(super) fn apply_elemental_flame(&mut self, from: Vec3, to: Vec3, floor: Floor) {
        self.elements.last_player_flame = Some(self.tick);
        self.apply_flame_from_caster(
            from,
            to,
            floor,
            self.player_body.position,
            self.player.floor,
        );
    }

    pub(super) fn apply_flame_from_caster(
        &mut self,
        from: Vec3,
        to: Vec3,
        floor: Floor,
        caster: Vec3,
        caster_floor: Floor,
    ) {
        let player_center = caster.xy();
        let start = Tile3D::from_vec2(from.xy(), floor);
        let segment = to - from;
        let horizontal_length_squared = segment.xy().length_squared();
        let mut heat_column = |tile: Tile3D| {
            let distance_fraction = if horizontal_length_squared > 1e-8 {
                ((tile.center() - from.xy()).dot(segment.xy()) / horizontal_length_squared)
                    .clamp(0.0, 1.0)
            } else {
                1.0
            };
            let z = from.z + segment.z * distance_fraction;
            let base_z = resolve_tile_support(&self.stage, tile).0;
            let offset = ((z - base_z + 0.02) / FLOOR_H).floor() as i32;
            let max_floor = self.stage.bounds().2.saturating_sub(1);
            let hit_floor = (i32::from(floor) + offset).clamp(0, i32::from(max_floor)) as u8;
            let contact = Tile3D::new(tile.x, tile.y, hit_floor);
            let offset = contact.center() - player_center;
            let dx = (offset.x.abs() - 0.5).max(0.0);
            let dy = (offset.y.abs() - 0.5).max(0.0);
            if contact.floor != caster_floor || dx * dx + dy * dy > PLAYER_RADIUS * PLAYER_RADIUS {
                self.deposit_heat(contact, FLAME_HEAT_PULSE);
            }
        };

        heat_column(start);
        block::trace_grid_dda(from.xy(), to.xy(), 32, |x, y, _, _| {
            heat_column(Tile3D::new(x, y, floor));
            true
        });
    }

    pub(super) fn step_elemental_targets(&mut self) {
        if self.tick % 6 != 0 {
            return;
        }
        let heated = self.elements.heated_tiles(MIN_REACTIVE_HEAT);
        if heated.is_empty() {
            self.step_fire();
            return;
        }

        // One fixture can occupy several hot tiles. Every qualifying structure
        // cell is independent, including a wall behind a wall-mounted fixture.
        let mut contacted_fixtures = HashSet::new();
        for (tile, heat) in heated {
            let Some(cell) = self.spatial_cell(tile) else {
                continue;
            };
            if let Some(anchor) = self.prop_anchor_at(tile)
                && anchor.id.def().material.thermal_profile().reacts(heat)
                && contacted_fixtures.insert(anchor.anchor_uid)
            {
                self.damage_heated_fixture(anchor, heat);
            }
            if cell.material.thermal_profile().reacts(heat)
                && let Some(result) = self.stage.damage_tile(tile, DamageKind::Thermal)
            {
                let z = resolve_tile_support(&self.stage, tile).0;
                self.emit_thermal_damage(tile, tile.center().extend(z + 0.5), heat, result);
            }
        }

        // Readable decorations have their own placement list, which allows them
        // to occupy the same tile as a primary fixture.
        for index in 0..self.readable_fixtures.len() {
            let anchor = self.readable_fixtures[index].1;
            let heat = self.elements.sample(anchor.tile).heat;
            if anchor.id.def().material.thermal_profile().reacts(heat)
                && contacted_fixtures.insert(anchor.anchor_uid)
            {
                self.damage_heated_fixture(anchor, heat);
            }
        }

        let flesh = Material::Flesh.thermal_profile();
        for infected in &mut self.monsters {
            if infected.is_alive()
                && flesh.reacts(footprint_heat(
                    &self.elements,
                    infected.body.position.xy(),
                    infected.radius(),
                    infected.floor,
                ))
            {
                ai::damage_monster(infected, 1, Vec2::ZERO, 0, false, &mut self.events);
                let pos = infected.body.position + Vec3::Z * (infected.spec().height * 0.5);
                self.events.push(ActionEvent::ThermalReaction {
                    at: Tile3D::from_vec2(pos.xy(), infected.floor),
                    pos,
                    melted: false,
                });
            }
        }

        let player = CombatTarget::player(self.player, self.player_body.position, PLAYER_RADIUS);
        if self.hurt_iframes == 0 && flesh.reacts(contact_heat(&self.elements, player)) {
            SurvivorDamage {
                health: &mut self.health,
                iframes: &mut self.hurt_iframes,
                knockback: &mut self.player_knockback,
                robot: None,
            }
            .hurt(player, player.foot, 1, Vec2::ZERO, false, &mut self.events);
            self.events.push(ActionEvent::ThermalReaction {
                at: Tile3D::from_vec2(player.foot.xy(), self.player.floor),
                pos: player.chest(),
                melted: false,
            });
        }

        if let super::Stage::County(county) = &self.stage {
            for person in county.local_scavengers(self.player.position) {
                let target = CombatTarget::scavenger(
                    person.id,
                    person.pose,
                    person.pose.position.extend(person.base_z),
                );
                if flesh.reacts(contact_heat(&self.elements, target)) {
                    self.events.push(ActionEvent::ScavengerHurt {
                        id: person.id,
                        damage: 1,
                    });
                    self.events.push(ActionEvent::ThermalReaction {
                        at: Tile3D::from_vec2(target.foot.xy(), target.pose.floor),
                        pos: target.chest(),
                        melted: false,
                    });
                }
            }
        }

        if let Some(target) = CombatTarget::robot(&self.robot)
            && ThermalProfile::ROBOT.reacts(contact_heat(&self.elements, target))
        {
            self.robot.hurt(1, Vec2::ZERO);
            self.events.push(ActionEvent::ThermalReaction {
                at: Tile3D::from_vec2(target.foot.xy(), target.pose.floor),
                pos: target.chest(),
                melted: true,
            });
        }

        let affected_vehicles: Vec<_> = self
            .vehicles
            .iter()
            .filter_map(|(id, state)| {
                let heat = footprint_heat(&self.elements, state.body().position.xy(), 0.45, 0);
                ThermalProfile::MOTORCYCLE.reacts(heat).then_some(id)
            })
            .collect();
        for id in affected_vehicles {
            if let Some(bike) = self.vehicles.motorcycle_mut(id) {
                bike.condition = bike.condition.saturating_sub(2);
                if bike.condition == 0 && self.vehicles.mounted() == Some(id) {
                    self.vehicles.set_mounted(None);
                }
            }
        }
        self.step_fire();
    }

    pub(super) fn step_elemental_releases(&mut self) {
        // A fixture is marked consumed before it enters the queue, including
        // fixtures destroyed by another queued release.
        if self.elements.scanned_prop_revision != self.prop_revision {
            self.elements.scanned_prop_revision = self.prop_revision;
            for anchor in &self.prop_anchors {
                if matches!(anchor.id, PropId::FuelPump | PropId::GasTank)
                    && self.prop_hp.get(&anchor.anchor_uid) == Some(&0)
                    && self.elements.spent_fuel_fixtures.insert(anchor.anchor_uid)
                {
                    self.elements
                        .fuel_blast_queue
                        .push_back((anchor.tile, anchor.id));
                }
            }
        }
        for _ in 0..8 {
            let Some((tile, fixture)) = self.elements.fuel_blast_queue.pop_front() else {
                break;
            };
            let pos = tile
                .center()
                .extend(resolve_tile_support(&self.stage, tile).0 + 0.7);
            self.stage
                .register_dynamic_flash(pos, tile.floor, 7.5, 220, 10);
            self.events.push(ActionEvent::FuelPumpBlast {
                fixture,
                at: pos,
                floor: tile.floor,
                radius: 2.5,
            });
            self.deposit_heat(tile, 100);
            for infected in &mut self.monsters {
                if infected.is_alive()
                    && infected.floor == tile.floor
                    && infected.body.position.xy().distance(tile.center()) < 2.5
                    && !weapons::is_blast_occluded_3d(
                        &self.stage,
                        pos,
                        infected.body.position + Vec3::Z * 0.5,
                    )
                {
                    ai::damage_monster(infected, 8, Vec2::ZERO, 0, false, &mut self.events);
                }
            }
            let player =
                CombatTarget::player(self.player, self.player_body.position, PLAYER_RADIUS);
            if self.hurt_iframes == 0
                && player.pose.floor == tile.floor
                && player.foot.xy().distance(tile.center()) < 2.5
                && !weapons::is_blast_occluded_3d(&self.stage, pos, player.chest())
            {
                SurvivorDamage {
                    health: &mut self.health,
                    iframes: &mut self.hurt_iframes,
                    knockback: &mut self.player_knockback,
                    robot: None,
                }
                .hurt(player, pos, 8, Vec2::ZERO, false, &mut self.events);
            }
            if let Some(robot) = CombatTarget::robot(&self.robot)
                && robot.pose.floor == tile.floor
                && robot.foot.xy().distance(tile.center()) < 2.5
                && !weapons::is_blast_occluded_3d(&self.stage, pos, robot.chest())
            {
                self.robot.hurt(8, Vec2::ZERO);
            }
            for y in -2i32..=2 {
                for x in -2i32..=2 {
                    if x * x + y * y <= 4 {
                        let target = Tile3D::new(tile.x + x, tile.y + y, tile.floor);
                        let target_pos = target
                            .center()
                            .extend(resolve_tile_support(&self.stage, target).0 + 0.5);
                        if target == tile
                            || !weapons::is_blast_occluded_3d(&self.stage, pos, target_pos)
                        {
                            let _ = self.damage_tile(target, DamageKind::RocketBlast);
                        }
                    }
                }
            }
        }
        let lights: Vec<_> = self
            .events
            .iter()
            .filter_map(|event| match event {
                ActionEvent::MaterialHit { at, .. }
                    if self.spatial_cell(*at).is_some_and(|c| {
                        matches!(
                            c.kind,
                            super::TileKind::Streetlight | super::TileKind::BrokenStreetlight
                        )
                    }) =>
                {
                    Some(*at)
                }
                _ => None,
            })
            .collect();
        for tile in lights {
            if !self.elements.shocked_lights.contains(&tile) {
                self.elements.damaged_lights.insert(tile);
            }
        }
        if self.tick % 6 == 0 && !self.elements.damaged_lights.is_empty() {
            let mut ready: Vec<_> = self
                .elements
                .damaged_lights
                .iter()
                .copied()
                .filter(|tile| {
                    self.elements.sample(*tile).wetness > 0 && self.spatial_cell(*tile).is_some()
                })
                .collect();
            ready.sort_unstable_by_key(|tile| (tile.floor, tile.y, tile.x));
            for tile in ready {
                self.elements.damaged_lights.remove(&tile);
                self.elements.shocked_lights.insert(tile);
                self.shock_wet_area(tile);
            }
        }
    }

    fn shock_wet_area(&mut self, origin: Tile3D) {
        use std::collections::{HashSet, VecDeque};
        let mut queue = VecDeque::from([(origin, 12u8)]);
        let mut visited = HashSet::new();
        while let Some((tile, strength)) = queue.pop_front() {
            if strength == 0 || visited.len() >= 128 || !visited.insert(tile) {
                continue;
            }
            if self.elements.sample(tile).wetness == 0 {
                continue;
            }
            let pos = tile
                .center()
                .extend(resolve_tile_support(&self.stage, tile).0 + 0.1);
            self.events
                .push(ActionEvent::ElectricShock { at: tile, pos });
            for infected in &mut self.monsters {
                if infected.is_alive()
                    && Tile3D::from_vec2(infected.body.position.xy(), infected.floor) == tile
                {
                    ai::damage_monster(infected, 3, Vec2::ZERO, 0, false, &mut self.events);
                }
            }
            if let Some(robot) = CombatTarget::robot(&self.robot)
                && Tile3D::from_vec2(robot.foot.xy(), robot.pose.floor) == tile
            {
                self.robot.shock();
            }
            for (dx, dy) in [(0, -1), (-1, 0), (1, 0), (0, 1)] {
                let next = Tile3D::new(tile.x + dx, tile.y + dy, tile.floor);
                if self
                    .spatial_cell(next)
                    .is_some_and(|c| !blocks_fire(c.kind))
                {
                    queue.push_back((next, strength - 1));
                }
            }
        }
    }

    /// Flames are run-local and remain visible while their surface fuel burns.
    pub fn burning_tiles(&self) -> Vec<Tile3D> {
        self.elements.burning_tiles()
    }

    /// Heated tiles at or above `minimum` heat, sorted by `(floor, y, x)`.
    pub fn heated_tiles(&self, minimum: u16) -> Vec<(Tile3D, u16)> {
        self.elements.heated_tiles(minimum)
    }

    fn step_fire(&mut self) {
        let recent_humans = match &self.stage {
            super::Stage::County(county) => county.local_scavengers(self.player.position),
            _ => Vec::new(),
        };
        // Snapshot geometry and temperatures before committing any transfer. Only
        // loaded supported surfaces advance; off-window fuel and heat persist.
        let wind = self.environment().wind;
        let legacy_order = [(0i32, -1i32), (-1, 0), (1, 0), (0, 1)];
        let mut wind_order = legacy_order;
        wind_order.sort_by_key(|&(dx, dy)| {
            -(wind.direction[0] as i32 * dx + wind.direction[1] as i32 * dy)
        });
        let heated = self.elements.heated_tiles(100);
        let mut transfers = Vec::new();
        let mut debits = Vec::new();
        let mut burning = Vec::new();
        let mut fixtures = HashSet::new();
        for (tile, heat) in heated {
            let Some(cell) = self.spatial_cell(tile) else {
                continue;
            };
            if !self.stage.has_floor(tile) {
                continue;
            }
            let fuel_capacity = match cell.surface {
                super::Surface::Grass | super::Surface::Field | super::Surface::Forest => 180,
                super::Surface::Porch | super::Surface::WoodFloor | super::Surface::Carpet => 300,
                _ => 0,
            };
            if fuel_capacity > 0
                && cell
                    .surface
                    .thermal_profile()
                    .ignition
                    .is_some_and(|t| heat >= t)
            {
                let fuel = self.elements.fuel(tile).unwrap_or(fuel_capacity);
                if fuel > 0 {
                    self.elements.set_fuel(tile, fuel.saturating_sub(1));
                    burning.push(tile);
                    transfers.push((tile, 55));
                }
            }
            let mut target_burns = false;
            if cell
                .material
                .thermal_profile()
                .ignition
                .is_some_and(|t| heat >= t)
                && self
                    .elements
                    .consume_target_fuel(FireTarget::Structure(tile))
            {
                target_burns = true;
            }
            if let Some(anchor) = self.prop_anchor_at(tile)
                && anchor
                    .id
                    .def()
                    .material
                    .thermal_profile()
                    .ignition
                    .is_some_and(|t| heat >= t)
                && fixtures.insert(anchor.anchor_uid)
                && self
                    .elements
                    .consume_target_fuel(FireTarget::Fixture(anchor.anchor_uid))
            {
                target_burns = true;
            }
            if target_burns {
                if burning.last() != Some(&tile) {
                    burning.push(tile);
                }
                transfers.push((tile, 55));
            }
            // Ground-level heat cannot pass through an intact solid cell. Limit
            // each source's outgoing energy and only transfer over level support.
            if blocks_fire(cell.kind) {
                continue;
            }
            let z = resolve_tile_support(&self.stage, tile).0;
            let mut remaining = heat / 8;
            let exposed = wind.speed_kmh > 0 && self.rain_exposed(tile);
            for (dx, dy) in if exposed { wind_order } else { legacy_order } {
                let next = Tile3D::new(tile.x + dx, tile.y + dy, tile.floor);
                let Some(_) = self.spatial_cell(next) else {
                    continue;
                };
                if !self.stage.has_floor(next)
                    || (resolve_tile_support(&self.stage, next).0 - z).abs() > 0.35
                {
                    continue;
                }
                // A held stream must not diffuse straight back into its own
                // muzzle footprint. Existing heat on that footprint still hurts.
                if self
                    .elements
                    .last_player_flame
                    .is_some_and(|tick| self.tick.saturating_sub(tick) <= 5)
                    && next.floor == self.player.floor
                {
                    let offset = next.center() - self.player_body.position.xy();
                    let dx = (offset.x.abs() - 0.5).max(0.0);
                    let dy = (offset.y.abs() - 0.5).max(0.0);
                    if dx * dx + dy * dy <= PLAYER_RADIUS * PLAYER_RADIUS {
                        continue;
                    }
                }
                if recent_humans.iter().any(|person| {
                    person.pose.floor == next.floor
                        && person
                            .last_flame
                            .is_some_and(|tick| self.tick.saturating_sub(tick) <= 5)
                        && {
                            let offset = next.center() - person.pose.position;
                            let dx = (offset.x.abs() - 0.5).max(0.0);
                            let dy = (offset.y.abs() - 0.5).max(0.0);
                            dx * dx + dy * dy <= PLAYER_RADIUS * PLAYER_RADIUS
                        }
                }) {
                    continue;
                }
                let difference = heat.saturating_sub(self.elements.sample(next).heat);
                let projection = if exposed {
                    wind.direction[0] as i32 * dx + wind.direction[1] as i32 * dy
                } else {
                    0
                };
                let bias = projection * i32::from(wind.speed_kmh.min(30)) / 600;
                let scale = (100 + bias) as u32;
                let base = (u32::from(difference / 16) * scale / 100) as u16;
                let cap = (12 * scale / 100) as u16;
                let amount = base.min(remaining).min(cap);
                if amount > 0 {
                    remaining -= amount;
                    transfers.push((next, amount));
                    debits.push((tile, amount));
                }
            }
        }
        self.elements.set_burning(burning);
        for (tile, amount) in debits {
            self.elements.debit_heat(tile, amount);
        }
        for (tile, amount) in transfers {
            self.deposit_heat(tile, amount);
        }
    }

    fn damage_heated_fixture(&mut self, anchor: PropAnchor, heat: u16) {
        if let Some(result) = self.damage_prop_anchor(anchor, DamageKind::Thermal) {
            let hit_at = anchor.pivot(resolve_tile_support(&self.stage, anchor.tile).0);
            self.emit_thermal_damage(anchor.tile, hit_at + Vec3::Z * 0.4, heat, result);
        }
    }

    fn emit_thermal_damage(
        &mut self,
        tile: Tile3D,
        position: Vec3,
        heat: u16,
        result: TileDamageResult,
    ) {
        let melted = result
            .material
            .thermal_profile()
            .melting
            .is_some_and(|threshold| heat >= threshold);
        let result = TileDamageResult {
            sound_radius: if result.destroyed {
                result.sound_radius
            } else {
                0.0
            },
            ..result
        };
        weapons::emit_tile_damage_effects(
            tile,
            position,
            Vec3::Z,
            result,
            &mut self.events,
            &mut self.noises,
        );
        self.events.push(ActionEvent::ThermalReaction {
            at: tile,
            pos: position,
            melted,
        });
    }
}

fn blocks_fire(kind: super::TileKind) -> bool {
    matches!(
        kind,
        super::TileKind::ExteriorWall
            | super::TileKind::InteriorWall
            | super::TileKind::Pillar
            | super::TileKind::Window
            | super::TileKind::Door { open: false, .. }
            | super::TileKind::GarageDoor { open: false, .. }
    )
}

fn contact_heat(elements: &ElementField, target: CombatTarget) -> u16 {
    footprint_heat(
        elements,
        target.foot.xy(),
        target.shape.radius,
        target.pose.floor,
    )
}

fn footprint_heat(elements: &ElementField, center: Vec2, radius: f32, floor: Floor) -> u16 {
    let min = Tile3D::from_vec2(center - Vec2::new(radius, radius), floor);
    let max = Tile3D::from_vec2(center + Vec2::new(radius, radius), floor);
    let mut heat = 0;
    for y in min.y..=max.y {
        for x in min.x..=max.x {
            let tile = Tile3D::new(x, y, floor);
            let offset = tile.center() - center;
            let dx = (offset.x.abs() - 0.5).max(0.0);
            let dy = (offset.y.abs() - 0.5).max(0.0);
            if dx * dx + dy * dy <= radius * radius {
                heat = heat.max(elements.sample(tile).heat);
            }
        }
    }
    heat
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionInput, CHUNK_SIZE, CellAttachment, PropFacing, PropId, PropSpan, Weapon, weapon_spec,
    };

    fn fixture(game: &mut ActionGame, uid: u64, tile: Tile3D, id: PropId, span: PropSpan) {
        assert!(game.add_prop_fixture(PropAnchor {
            anchor_uid: uid,
            tile,
            id,
            span,
            attachment: CellAttachment::Floor,
            facing: PropFacing::North,
            offset: Vec3::ZERO,
        }));
    }

    #[test]
    fn county_wind_biases_exposed_fire_in_both_directions() {
        let (mut game, trial) = ActionGame::rain_trial(42).unwrap();
        game.rain_trial = false;
        let source = trial.exposed;
        let east = Tile3D::new(source.x + 1, source.y, source.floor);
        let west = Tile3D::new(source.x - 1, source.y, source.floor);
        assert!(game.rain_exposed(source));
        for toward_east in [true, false] {
            game.seed = (0..10000)
                .find(|&seed| {
                    let w = super::super::sample_county_environment(seed, 0).wind;
                    w.direction[0] == if toward_east { 1000 } else { -1000 } && w.speed_kmh >= 10
                })
                .unwrap();
            game.elements = Default::default();
            game.deposit_heat(source, 200);
            game.step_fire();
            let e = game.element_sample(east).heat;
            let w = game.element_sample(west).heat;
            assert!(if toward_east { e > w } else { w > e }, "east={e} west={w}");
            assert!(
                e + w
                    + game
                        .element_sample(Tile3D::new(source.x, source.y - 1, source.floor))
                        .heat
                    + game
                        .element_sample(Tile3D::new(source.x, source.y + 1, source.floor))
                        .heat
                    <= 25
            );
        }
    }

    #[test]
    fn fire_is_finite_and_snapshot_order_independent() {
        let mut a = ActionGame::residential(7);
        let mut b = ActionGame::residential(7);
        let origin = Tile3D::from_vec2(a.player.position, a.player.floor);
        let adjacent = Tile3D::new(origin.x + 1, origin.y, origin.floor);
        a.deposit_heat(origin, 700);
        a.deposit_heat(adjacent, 300);
        b.deposit_heat(adjacent, 300);
        b.deposit_heat(origin, 700);
        a.step_fire();
        b.step_fire();
        for tile in [origin, adjacent] {
            assert_eq!(a.element_sample(tile), b.element_sample(tile));
        }
        assert_eq!(a.burning_tiles(), b.burning_tiles());
    }

    #[test]
    fn flame_pulses_do_not_heat_the_survivor_at_tile_seams() {
        for dir in [
            Vec2::new(1.0, 0.0),
            Vec2::new(-1.0, 0.0),
            Vec2::new(0.0, 1.0),
            Vec2::new(0.0, -1.0),
        ] {
            let mut game = ActionGame::residential(7);
            game.monsters.clear();
            let center = game.player.position;
            let seam = Vec2::new(center.x.floor() + 0.99, center.y.floor() + 0.99);
            game.player.position = seam;
            game.player_body.position.x = seam.x;
            game.player_body.position.y = seam.y;
            let weapon = Weapon::Flamethrower;
            game.inventory.owned_mask |= weapon.bit();
            game.inventory.mag[weapon.slot()] = 100;
            let health = game.health;
            for _ in 0..120 {
                game.outcome = super::super::ActionOutcome::Playing;
                game.step(ActionInput {
                    aim: Some(dir),
                    select_weapon: Some(weapon),
                    fire: true,
                    ..ActionInput::default()
                });
            }
            assert_eq!(game.health, health, "direction {dir:?}");
            assert_eq!(
                footprint_heat(&game.elements, seam, PLAYER_RADIUS, game.player.floor),
                0
            );
            let tile = Tile3D::from_vec2(seam, game.player.floor);
            game.deposit_heat(tile, 300);
            game.tick = 6;
            game.step_elemental_targets();
            assert!(game.health < health, "existing heat must still hurt");
        }
    }

    #[test]
    fn county_chunk_seam_transfer_replays_in_opposite_insertion_order() {
        let mut a = ActionGame::county(42);
        let mut b = ActionGame::county(42);
        let spawn = Tile3D::from_vec2(a.player.position, 0);
        let seam_x = (spawn.x.div_euclid(CHUNK_SIZE) + 1) * CHUNK_SIZE;
        let (left, right) = (-12..=12)
            .find_map(|dy| {
                let left = Tile3D::new(seam_x - 1, spawn.y + dy, 0);
                let right = Tile3D::new(seam_x, spawn.y + dy, 0);
                let l = a.spatial_cell(left)?;
                let r = a.spatial_cell(right)?;
                (a.stage.has_floor(left)
                    && a.stage.has_floor(right)
                    && !blocks_fire(l.kind)
                    && !blocks_fire(r.kind)
                    && (resolve_tile_support(&a.stage, left).0
                        - resolve_tile_support(&a.stage, right).0)
                        .abs()
                        <= 0.35)
                    .then_some((left, right))
            })
            .expect("open seam near county spawn");
        a.deposit_heat(left, 600);
        a.deposit_water(right, 1);
        b.deposit_water(right, 1);
        b.deposit_heat(left, 600);
        a.step_fire();
        b.step_fire();
        assert_eq!(a.element_sample(left), b.element_sample(left));
        assert_eq!(a.element_sample(right), b.element_sample(right));
        assert!(a.element_sample(right).heat > 0);
    }

    #[test]
    fn burning_fixture_heats_wall_without_crossing_it() {
        let mut game = ActionGame::residential(7);
        let spawn = Tile3D::from_vec2(game.player.position, 0);
        let mut found = None;
        'search: for y in spawn.y - 40..=spawn.y + 40 {
            for x in spawn.x - 40..=spawn.x + 40 {
                let wall = Tile3D::new(x, y, 0);
                let Some(cell) = game.spatial_cell(wall) else {
                    continue;
                };
                if !blocks_fire(cell.kind) || !game.stage.has_floor(wall) {
                    continue;
                }
                for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                    let source = Tile3D::new(x - dx, y - dy, 0);
                    let behind = Tile3D::new(x + dx, y + dy, 0);
                    let Some(a) = game.spatial_cell(source) else {
                        continue;
                    };
                    let Some(b) = game.spatial_cell(behind) else {
                        continue;
                    };
                    if !blocks_fire(a.kind)
                        && game.stage.is_walkable(source, false)
                        && !matches!(
                            a.kind,
                            super::super::TileKind::Door { .. }
                                | super::super::TileKind::GarageDoor { .. }
                                | super::super::TileKind::StairsUp
                                | super::super::TileKind::StairsDown
                                | super::super::TileKind::StairsBoth
                        )
                        && !blocks_fire(b.kind)
                        && game.stage.has_floor(source)
                        && game.stage.has_floor(behind)
                        && game.prop_anchor_at(source).is_none()
                        && (resolve_tile_support(&game.stage, source).0
                            - resolve_tile_support(&game.stage, wall).0)
                            .abs()
                            <= 0.35
                    {
                        found = Some((source, wall, behind));
                        break 'search;
                    }
                }
            }
        }
        let (source, wall, behind) = found.expect("wall with two supported sides");
        fixture(
            &mut game,
            0x8888,
            source,
            PropId::Crate,
            PropSpan::new(1, 1),
        );
        game.deposit_heat(source, 900);
        game.step_fire();
        assert!(game.burning_tiles().contains(&source));
        assert!(game.element_sample(wall).heat > 0);
        game.deposit_heat(wall, 600);
        game.step_fire();
        assert_eq!(game.element_sample(behind).heat, 0);
    }

    #[test]
    fn authored_pump_blast_destroys_its_neighbor() {
        let mut game = ActionGame::residential(7);
        let pumps: Vec<_> = game
            .prop_anchors
            .iter()
            .filter(|a| a.id == PropId::FuelPump)
            .copied()
            .collect();
        assert_eq!(pumps.len(), 2);
        while game.prop_hp.get(&pumps[0].anchor_uid).copied().unwrap_or(1) != 0 {
            game.damage_tile(pumps[0].tile, DamageKind::RocketBlast)
                .unwrap();
        }
        game.step_elemental_releases();
        assert_eq!(game.prop_hp.get(&pumps[1].anchor_uid), Some(&0));
        game.events.clear();
        game.step_elemental_releases();
        assert_eq!(
            game.events
                .iter()
                .filter(|e| matches!(e, ActionEvent::FuelPumpBlast { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn destroyed_pump_releases_only_once() {
        let mut game = ActionGame::residential(7);
        let tile = Tile3D::from_vec2(game.player.position, game.player.floor);
        fixture(
            &mut game,
            0x6789,
            tile,
            PropId::FuelPump,
            PropSpan::new(1, 1),
        );
        while game.prop_hp.get(&0x6789).copied().unwrap_or(1) != 0 {
            game.damage_tile(tile, DamageKind::RocketBlast).unwrap();
        }
        game.events.clear();
        game.step_elemental_releases();
        assert_eq!(
            game.events
                .iter()
                .filter(|e| matches!(e, ActionEvent::FuelPumpBlast { .. }))
                .count(),
            1
        );
        game.events.clear();
        game.step_elemental_releases();
        assert!(
            !game
                .events
                .iter()
                .any(|e| matches!(e, ActionEvent::FuelPumpBlast { .. }))
        );
    }

    #[test]
    fn fixture_fuel_is_independent_and_finite() {
        let mut game = ActionGame::residential(7);
        let tile = Tile3D::from_vec2(game.player.position, game.player.floor);
        fixture(&mut game, 0x1234, tile, PropId::Crate, PropSpan::new(1, 1));
        game.deposit_heat(tile, 500);
        game.step_fire();
        assert!(game.burning_tiles().contains(&tile));
        for _ in 0..299 {
            assert!(
                game.elements
                    .consume_target_fuel(FireTarget::Fixture(0x1234))
            );
        }
        assert!(
            !game
                .elements
                .consume_target_fuel(FireTarget::Fixture(0x1234))
        );
        assert!(
            game.elements
                .consume_target_fuel(FireTarget::Fixture(0x1235))
        );
    }

    #[test]
    fn damaged_dry_light_shocks_once_when_wet_and_robot_recovers() {
        use super::super::{MonsterId, MonsterKind, robot::Robot};
        let mut game = ActionGame::residential(7);
        let spawn = Tile3D::from_vec2(game.player.position, 0);
        let (light, wet, dry) = (spawn.y - 50..=spawn.y + 50)
            .flat_map(|y| (spawn.x - 50..=spawn.x + 50).map(move |x| Tile3D::new(x, y, 0)))
            .filter(|t| {
                game.spatial_cell(*t)
                    .is_some_and(|c| c.kind == super::super::TileKind::Streetlight)
            })
            .find_map(|light| {
                [(1, 0), (-1, 0), (0, 1), (0, -1)]
                    .into_iter()
                    .find_map(|(dx, dy)| {
                        let wet = Tile3D::new(light.x + dx, light.y + dy, 0);
                        let dry = Tile3D::new(light.x + 2 * dx, light.y + 2 * dy, 0);
                        (game.stage.has_floor(wet)
                            && game.stage.has_floor(dry)
                            && game.spatial_cell(wet).is_some_and(|c| !blocks_fire(c.kind))
                            && game.spatial_cell(dry).is_some_and(|c| !blocks_fire(c.kind)))
                        .then_some((light, wet, dry))
                    })
            })
            .expect("streetlight with adjacent ground");
        let victim = ai::Monster::new(MonsterId(5000), MonsterKind::Bloater, 0, wet);
        let body = victim.body;
        let dry_victim = ai::Monster::new(MonsterId(5001), MonsterKind::Bloater, 0, dry);
        game.monsters = vec![victim, dry_victim];
        let mut pose = game.robot.view().pose;
        pose.position = wet.center();
        pose.floor = wet.floor;
        game.robot = Robot::new(pose, body);
        let damage = game
            .damage_tile(light, DamageKind::Bullet)
            .expect("damage streetlight");
        weapons::emit_tile_damage_effects(
            light,
            light.center().extend(0.5),
            Vec3::Z,
            damage,
            &mut game.events,
            &mut game.noises,
        );
        game.tick = 6;
        game.step_elemental_releases();
        assert!(
            !game
                .events
                .iter()
                .any(|e| matches!(e, ActionEvent::ElectricShock { .. }))
        );
        assert_eq!(game.monsters[0].hp, 8);
        assert_eq!(game.robot.shock_remaining(), 0);
        game.events.clear();
        game.deposit_water(light, 100);
        game.deposit_water(wet, 100);
        game.tick = 12;
        game.step_elemental_releases();
        assert!(
            game.events
                .iter()
                .any(|e| matches!(e, ActionEvent::ElectricShock { at, .. } if *at == wet))
        );
        assert_eq!(game.monsters[0].hp, 5);
        assert_eq!(game.monsters[1].hp, 8);
        assert_eq!(game.robot.shock_remaining(), 60);
        game.events.clear();
        game.tick = 18;
        game.step_elemental_releases();
        assert_eq!(game.monsters[0].hp, 5);
        assert!(
            !game
                .events
                .iter()
                .any(|e| matches!(e, ActionEvent::ElectricShock { .. }))
        );
        for tick in 0..60 {
            let intent = game.robot.step(
                &game.stage,
                &mut game.ai.pathfinder,
                game.player,
                game.player_body,
                &game.monsters,
                &[],
                game.seed,
                tick,
            );
            assert!(intent.is_none());
        }
        assert_eq!(game.robot.shock_remaining(), 0);
    }

    #[test]
    fn wet_shock_frontier_terminates_at_dry_tiles() {
        let mut game = ActionGame::residential(7);
        let origin = Tile3D::from_vec2(game.player.position, game.player.floor);
        let adjacent = Tile3D::new(origin.x + 1, origin.y, origin.floor);
        game.deposit_water(origin, 100);
        game.deposit_water(adjacent, 100);
        game.shock_wet_area(origin);
        assert!(
            game.events
                .iter()
                .filter(|e| matches!(e, ActionEvent::ElectricShock { .. }))
                .count()
                <= 2
        );
    }

    #[test]
    fn threshold_reactions_use_exact_material_and_one_hit_per_fixture() {
        let mut game = ActionGame::residential(7);
        let tile = Tile3D::from_vec2(game.player.position, game.player.floor);
        let next = Tile3D::new(tile.x + 1, tile.y, tile.floor);
        fixture(&mut game, 0xfeed, tile, PropId::Sofa, PropSpan::new(2, 1));
        let ignition = Material::WoodLight.thermal_profile().ignition.unwrap();
        game.deposit_heat(tile, ignition - 1);
        game.tick = 6;
        game.step_elemental_targets();
        assert!(!game.prop_hp.contains_key(&0xfeed));
        game.deposit_heat(tile, 1);
        game.deposit_heat(next, ignition);
        game.step_elemental_targets();
        assert_eq!(game.prop_hp[&0xfeed], PropId::Sofa.def().durability - 8);
        assert_eq!(
            game.events
                .iter()
                .filter(|event| matches!(event, ActionEvent::ThermalReaction { melted: false, .. }))
                .count(),
            2, // One fixture and the survivor standing in it.
        );

        let glass = Material::Glass.thermal_profile();
        let melting = glass.melting.unwrap();
        assert!(glass.ignition.is_none());
        assert!(!glass.reacts(melting - 1));
        assert!(glass.reacts(melting));
        assert!(!Material::MetalPole.thermal_profile().reacts(melting));
        assert!(Material::WoodSiding.thermal_profile().ignition.is_some());
        assert!(Material::BrickMasonry.thermal_profile().ignition.is_none());
    }

    #[test]
    fn held_flamethrower_spends_fuel_on_cadence_and_heats_only_up_to_cover() {
        let mut game = ActionGame::residential(7);
        let origin = Tile3D::from_vec2(game.player.position, game.player.floor);
        let target = Tile3D::new(origin.x + 2, origin.y, origin.floor);
        let behind = Tile3D::new(origin.x + 3, origin.y, origin.floor);
        fixture(&mut game, 0xfeed, target, PropId::Shed, PropSpan::new(1, 1));
        fixture(
            &mut game,
            0xbeef,
            behind,
            PropId::Crate,
            PropSpan::new(1, 1),
        );
        let weapon = Weapon::Flamethrower;
        let slot = weapon.slot();
        game.inventory.owned_mask |= weapon.bit();
        game.inventory.mag[slot] = 6;

        let cooldown = u64::from(weapon_spec(weapon).fire_cooldown);
        let mut fired_at = Vec::new();
        for tick in 0..(6 * cooldown + 1) {
            game.step(ActionInput {
                aim: Some(Vec2::new(1.0, 0.0)),
                select_weapon: Some(weapon),
                fire: true,
                ..ActionInput::default()
            });
            for event in game.events() {
                if let ActionEvent::Flame { to, .. } = event {
                    assert!(to.x < behind.x as f32 - 0.5, "flame crossed cover");
                    fired_at.push(tick);
                }
            }
        }
        assert_eq!(
            fired_at,
            (0..6).map(|pulse| pulse * cooldown).collect::<Vec<_>>()
        );
        assert_eq!(game.inventory.mag[slot], 0);
        assert!(game.prop_hp[&0xfeed] < PropId::Shed.def().durability);
        assert!(!game.prop_hp.contains_key(&0xbeef));
        // The stream stops at cover; a small amount of field heat can still
        // diffuse around the fixture without damaging the crate behind it.
        assert!(
            game.element_sample(behind).heat
                < Material::WoodLight.thermal_profile().ignition.unwrap()
        );
        assert_eq!(
            game.element_sample(Tile3D::new(target.x, target.y, target.floor + 1))
                .heat,
            0
        );
    }

    #[test]
    fn heat_cooling_step_is_monotonic_and_matches_cooldown_timeline() {
        use super::super::elements::{
            ELEMENT_MAX_VALUE, MIN_GLOW_HEAT, MIN_REACTIVE_HEAT, heat_cooling_step,
        };

        assert_eq!(heat_cooling_step(0), 0);
        let mut prev = 0;
        for heat in 1..=ELEMENT_MAX_VALUE {
            let step = heat_cooling_step(heat);
            assert!(step >= 1, "heat={heat} must lose at least 1 per pulse");
            assert!(
                step >= prev,
                "heat_cooling_step must be monotonically non-decreasing at heat={heat}: {step} < {prev}"
            );
            prev = step;
        }

        let mut heat = ELEMENT_MAX_VALUE;
        let mut pulses = 0u32;
        let mut below_reactive = None;
        let mut below_glow = None;
        while heat > 0 {
            pulses += 1;
            heat = heat.saturating_sub(heat_cooling_step(heat));
            if below_reactive.is_none() && heat < MIN_REACTIVE_HEAT {
                below_reactive = Some(pulses);
            }
            if below_glow.is_none() && heat < MIN_GLOW_HEAT {
                below_glow = Some(pulses);
            }
        }
        let below_reactive = below_reactive.expect("cools below MIN_REACTIVE_HEAT");
        let below_glow = below_glow.expect("cools below MIN_GLOW_HEAT");
        // Each pulse is 6 ticks (0.1s at 60 Hz): ~11.5s to <140, ~21.3s to 0.
        assert!(
            (110..=120).contains(&below_reactive),
            "expected ~115 pulses (~11.5s) to cool below MIN_REACTIVE_HEAT, got {below_reactive}"
        );
        assert!(
            below_glow > below_reactive && below_glow < pulses,
            "expected MIN_GLOW_HEAT crossing between reactive and zero: reactive={below_reactive} glow={below_glow} zero={pulses}"
        );
        assert!(
            (205..=220).contains(&pulses),
            "expected ~213 pulses (~21.3s) to cool to 0, got {pulses}"
        );
    }

    #[test]
    fn active_burning_tile_stays_hot_then_cools_gradually_after_burnout() {
        use super::super::elements::{MIN_GLOW_HEAT, MIN_REACTIVE_HEAT};

        let mut game = ActionGame::residential(7);
        game.monsters.clear();
        let spawn = Tile3D::from_vec2(game.player.position, 0);
        // Find a sheltered combustible indoor tile (WoodFloor or Carpet) so rain never interferes.
        let burn_tile = (spawn.y - 30..=spawn.y + 30)
            .flat_map(|y| (spawn.x - 30..=spawn.x + 30).map(move |x| Tile3D::new(x, y, 0)))
            .find(|&t| {
                !game.rain_exposed(t)
                    && game.stage.has_floor(t)
                    && game.prop_anchor_at(t).is_none()
                    && game.spatial_cell(t).is_some_and(|c| {
                        !blocks_fire(c.kind)
                            && matches!(
                                c.surface,
                                super::super::Surface::WoodFloor | super::super::Surface::Carpet
                            )
                            && c.material == Material::None
                    })
            })
            .expect("sheltered combustible indoor floor tile in Birch Street");

        // Give the tile finite surface fuel (5 pulses) and ignite it.
        game.elements.set_fuel(burn_tile, 5);
        game.deposit_heat(burn_tile, 500);
        for _ in 0..5 {
            for _ in 0..6 {
                game.step(ActionInput::default());
            }
            assert!(
                game.burning_tiles().contains(&burn_tile),
                "tile should stay burning while fuel lasts"
            );
            assert!(
                game.elements.is_burning(burn_tile),
                "ElementField::is_burning should track active burning tile"
            );
            assert!(
                game.element_sample(burn_tile).heat >= MIN_REACTIVE_HEAT,
                "burning tile should remain hot while fuel lasts"
            );
        }

        // Fuel is now exhausted; next pulse clears burning status and begins gradual cooling.
        for _ in 0..6 {
            game.step(ActionInput::default());
        }
        assert!(
            !game.burning_tiles().contains(&burn_tile),
            "burned-out tile must leave burning_tiles"
        );
        assert!(!game.elements.is_burning(burn_tile));
        let post_burn_heat = game.element_sample(burn_tile).heat;
        assert!(
            post_burn_heat >= MIN_REACTIVE_HEAT,
            "burned-out ground should still start hot before cooling: {post_burn_heat}"
        );

        let mut saw_cooling_tail = false;
        let mut cooled_to_ambient = false;
        for _ in 0..300 {
            for _ in 0..6 {
                game.step(ActionInput::default());
            }
            let h = game.element_sample(burn_tile).heat;
            if (MIN_GLOW_HEAT..MIN_REACTIVE_HEAT).contains(&h) {
                saw_cooling_tail = true;
            }
            if h == 0 {
                cooled_to_ambient = true;
                break;
            }
        }
        assert!(
            saw_cooling_tail,
            "burned-out tile should pass smoothly through the safe cooling glow regime"
        );
        assert!(
            cooled_to_ambient,
            "burned-out tile should eventually cool all the way to ambient"
        );
    }

    #[test]
    fn non_burning_heated_ground_cools_gradually_and_rain_accelerates_cooling() {
        use super::super::elements::{MIN_GLOW_HEAT, MIN_REACTIVE_HEAT};

        let mut game = ActionGame::residential(7);
        game.monsters.clear();
        let spawn = Tile3D::from_vec2(game.player.position, 0);
        // Find a sheltered non-combustible tile (e.g. gas station canopy or kitchen tile)
        // and a nearby rain-exposed non-combustible road/sidewalk tile within the player rain window.
        let sheltered = (spawn.y - 40..=spawn.y + 40)
            .flat_map(|y| (spawn.x - 40..=spawn.x + 40).map(move |x| Tile3D::new(x, y, 0)))
            .find(|&t| {
                !game.rain_exposed(t)
                    && game.stage.has_floor(t)
                    && game.prop_anchor_at(t).is_none()
                    && game.spatial_cell(t).is_some_and(|c| {
                        !blocks_fire(c.kind)
                            && c.surface.thermal_profile().ignition.is_none()
                            && c.material == Material::None
                    })
            })
            .expect("sheltered non-combustible tile");
        let exposed = (-4..=4)
            .flat_map(|dy| (-4..=4).map(move |dx| Tile3D::new(spawn.x + dx, spawn.y + dy, 0)))
            .find(|&t| {
                t != spawn
                    && t != sheltered
                    && (t.x - sheltered.x).abs() + (t.y - sheltered.y).abs() > 3
                    && game.rain_exposed(t)
                    && game.stage.has_floor(t)
                    && game.prop_anchor_at(t).is_none()
                    && game.spatial_cell(t).is_some_and(|c| {
                        !blocks_fire(c.kind)
                            && c.surface.thermal_profile().ignition.is_none()
                            && c.material == Material::None
                    })
            })
            .expect("rain-exposed non-combustible tile near spawn");

        game.deposit_heat(sheltered, 600);
        game.deposit_heat(exposed, 600);
        // Ensure exposed tile receives rain cancellation while both cool.
        for _ in 0..24 {
            for _ in 0..6 {
                game.step(ActionInput::default());
            }
        }
        let dry_heat = game.element_sample(sheltered).heat;
        let rain_heat = game.element_sample(exposed).heat;
        assert!(
            dry_heat < 600 && dry_heat > MIN_GLOW_HEAT,
            "dry non-burning ground should cool gradually, got {dry_heat}"
        );
        assert!(
            rain_heat < dry_heat,
            "rain must accelerate ground cooling: rain={rain_heat} dry={dry_heat}"
        );

        // Continue stepping until sheltered tile crosses MIN_REACTIVE_HEAT and cools to ambient.
        for _ in 0..250 {
            for _ in 0..6 {
                game.step(ActionInput::default());
            }
            if game.element_sample(sheltered).heat == 0 {
                break;
            }
        }
        assert!(game.element_sample(sheltered).heat < MIN_REACTIVE_HEAT);
        assert_eq!(game.element_sample(sheltered).heat, 0);
    }

    #[test]
    fn heated_tiles_returns_sorted_entries_and_drops_cooled_tiles() {
        use super::super::elements::MIN_GLOW_HEAT;

        let mut game = ActionGame::residential(7);
        game.monsters.clear();
        let spawn = Tile3D::from_vec2(game.player.position, 0);
        let t_cool = Tile3D::new(spawn.x + 2, spawn.y + 1, 0);
        let t_hot = Tile3D::new(spawn.x - 1, spawn.y - 1, 0);
        let t_upper = Tile3D::new(spawn.x, spawn.y, 1);

        // Deposit in unsorted order.
        game.deposit_heat(t_upper, 300);
        game.deposit_heat(t_cool, MIN_GLOW_HEAT + 2);
        game.deposit_heat(t_hot, 500);

        let list = game.heated_tiles(MIN_GLOW_HEAT);
        assert_eq!(list.len(), 3);
        assert!(
            list.windows(2)
                .all(|w| (w[0].0.floor, w[0].0.y, w[0].0.x) < (w[1].0.floor, w[1].0.y, w[1].0.x)),
            "heated_tiles must be sorted by (floor, y, x): {list:?}"
        );
        assert_eq!(list[0], (t_hot, 500));
        assert_eq!(list[1], (t_cool, MIN_GLOW_HEAT + 2));
        assert_eq!(list[2], (t_upper, 300));

        // Step enough pulses for t_cool (at MIN_GLOW_HEAT + 2) to drop below MIN_GLOW_HEAT.
        for _ in 0..3 {
            for _ in 0..6 {
                game.step(ActionInput::default());
            }
        }
        let after = game.heated_tiles(MIN_GLOW_HEAT);
        assert!(
            !after.iter().any(|(tile, _)| *tile == t_cool),
            "cooled tile below MIN_GLOW_HEAT must be dropped: {after:?}"
        );
        assert!(
            after.iter().any(|(tile, _)| *tile == t_hot),
            "hotter tile must remain in heated_tiles: {after:?}"
        );
    }
}
