//! Routes elemental contact through the action systems that own health and durability.

use std::collections::HashSet;

use super::actors::{CombatTarget, SurvivorDamage};
use super::elements::{ElementField, FLAME_HEAT_PULSE, ThermalProfile};
use super::{
    ActionEvent, ActionGame, CombatWorld, DamageKind, Floor, Material, PLAYER_RADIUS, PropAnchor,
    Tile3D, TileDamageResult, Vec2, Vec3, ai, block, weapons,
};
use crate::spatial::{FLOOR_H, resolve_tile_support};

// A rocket-sized pulse alone does not ignite an object. Thermal injury and
// structural damage accrue at the field update rate, independent of frame rate.
const MIN_REACTIVE_HEAT: u16 = 140;

impl ActionGame {
    pub(super) fn apply_elemental_flame(&mut self, from: Vec3, to: Vec3, floor: Floor) {
        let source = Tile3D::from_vec2(self.player_body.position.xy(), floor);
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
            if contact != source {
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
    use crate::{ActionInput, CellAttachment, PropFacing, PropId, PropSpan, Weapon, weapon_spec};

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
        assert_eq!(game.element_sample(behind).heat, 0);
        assert_eq!(
            game.element_sample(Tile3D::new(target.x, target.y, target.floor + 1))
                .heat,
            0
        );
    }
}
