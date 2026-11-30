//! Stable audio event IDs shared by the native FFI and browser host.
use super::types::{ActionEvent, FloorTransition, Material, ProjectileKind, Weapon};

pub const SFX_AXE_SWING: u64 = 1 << 0;
pub const SFX_AXE_HIT_FLESH: u64 = 1 << 1;
pub const SFX_AXE_HIT_WOOD: u64 = 1 << 2;
pub const SFX_PISTOL_FIRE: u64 = 1 << 3;
pub const SFX_SHOTGUN_FIRE: u64 = 1 << 4;
pub const SFX_ROCKET_LAUNCH: u64 = 1 << 5;
pub const SFX_EXPLOSION: u64 = 1 << 6;
pub const SFX_DRY_FIRE: u64 = 1 << 7;
pub const SFX_RELOAD_START: u64 = 1 << 8;
pub const SFX_RELOAD_FINISH: u64 = 1 << 9;
pub const SFX_GLASS_SHATTER: u64 = 1 << 10;
pub const SFX_WOOD_SPLINTER: u64 = 1 << 11;
pub const SFX_STONE_THUD: u64 = 1 << 12;
pub const SFX_STREETLIGHT_BREAK: u64 = 1 << 13;
pub const SFX_DOOR_TOGGLE: u64 = 1 << 14;
pub const SFX_WINDOW_CLIMB: u64 = 1 << 15;
pub const SFX_STAIRS_STEP: u64 = 1 << 16;
pub const SFX_PICKUP: u64 = 1 << 17;
pub const SFX_MEDKIT_HEAL: u64 = 1 << 18;
pub const SFX_WEAPON_SWITCH: u64 = 1 << 19;
pub const SFX_MONSTER_ALERT: u64 = 1 << 20;
pub const SFX_MONSTER_HIT: u64 = 1 << 21;
pub const SFX_MONSTER_DOWN: u64 = 1 << 22;
pub const SFX_BLOATER_BURST: u64 = 1 << 23;
pub const SFX_SHOOTER_FIRE: u64 = 1 << 24;
pub const SFX_PLAYER_HURT: u64 = 1 << 25;
pub const SFX_WIN: u64 = 1 << 26;
pub const SFX_DEATH: u64 = 1 << 27;
pub const SFX_STRUCTURAL_BREACH: u64 = 1 << 28;
pub const SFX_VEHICLE_CRASH: u64 = 1 << 29;
pub const SFX_VEHICLE_SKID: u64 = 1 << 30;
pub const SFX_VEHICLE_IMPACT: u64 = 1 << 31;
// Bit 32 is reserved by the Android UI. Keep this registry append-only.
pub const SFX_ASSAULT_RIFLE_FIRE: u64 = 1 << 33;
pub const SFX_FUEL_PUMP_BLAST: u64 = 1 << 34;
pub const SFX_FLAME_STREAM: u64 = 1 << 35;

pub fn events_to_sfx_mask(events: &[ActionEvent]) -> u64 {
    let mut mask = 0;
    for event in events {
        match *event {
            ActionEvent::UnarmedShove { .. } => mask |= SFX_AXE_SWING,
            ActionEvent::AxeSwing {
                hit_flesh,
                hit_solid,
                ..
            } => {
                mask |= SFX_AXE_SWING;
                if hit_flesh {
                    mask |= SFX_AXE_HIT_FLESH;
                }
                if hit_solid {
                    mask |= SFX_AXE_HIT_WOOD;
                }
            }
            ActionEvent::ShotFired { weapon, .. } => {
                mask |= match weapon {
                    Weapon::Axe => SFX_AXE_SWING,
                    Weapon::Pistol => SFX_PISTOL_FIRE,
                    Weapon::AssaultRifle => SFX_ASSAULT_RIFLE_FIRE,
                    Weapon::Shotgun => SFX_SHOTGUN_FIRE,
                    Weapon::RocketLauncher => SFX_ROCKET_LAUNCH,
                    Weapon::Flamethrower => 0,
                }
            }
            ActionEvent::Flame { .. } => mask |= SFX_FLAME_STREAM,
            ActionEvent::BulletTrace { .. }
            | ActionEvent::ElectricShock { .. }
            | ActionEvent::ThermalReaction { .. } => {}
            ActionEvent::ProjectileLaunched { kind, .. } => {
                mask |= match kind {
                    ProjectileKind::Rocket => SFX_ROCKET_LAUNCH,
                    ProjectileKind::ShooterBolt => SFX_SHOOTER_FIRE,
                }
            }
            ActionEvent::RocketBlast { .. } => mask |= SFX_EXPLOSION,
            ActionEvent::FuelPumpBlast { .. } => mask |= SFX_FUEL_PUMP_BLAST,
            ActionEvent::DryFire { .. } => mask |= SFX_DRY_FIRE,
            ActionEvent::MaterialHit {
                material,
                destroyed,
                light_changed,
                ..
            } => match material {
                Material::Glass => mask |= SFX_GLASS_SHATTER,
                Material::WoodLight | Material::WoodDoor | Material::TreeWood => {
                    mask |= SFX_WOOD_SPLINTER
                }
                Material::Drywall | Material::WoodSiding | Material::BrickMasonry => {
                    mask |= SFX_STONE_THUD;
                    if destroyed {
                        mask |= SFX_STRUCTURAL_BREACH;
                    }
                }
                Material::MetalPole => {
                    if destroyed || light_changed {
                        mask |= SFX_STREETLIGHT_BREAK
                    } else {
                        mask |= SFX_STONE_THUD
                    }
                }
                Material::Flesh => mask |= SFX_MONSTER_HIT,
                Material::None | Material::Caustic => {}
            },
            ActionEvent::StructuralCollapse { .. } => mask |= SFX_STRUCTURAL_BREACH,
            ActionEvent::DoorToggled { .. } => mask |= SFX_DOOR_TOGGLE,
            ActionEvent::WindowClimbed { .. } => mask |= SFX_WINDOW_CLIMB,
            ActionEvent::Footstep { .. } | ActionEvent::ActorLanded { .. } => {}
            ActionEvent::WeaponSwitched { .. } => mask |= SFX_WEAPON_SWITCH,
            ActionEvent::ReloadStarted { .. } => mask |= SFX_RELOAD_START,
            ActionEvent::ReloadCompleted { .. } => mask |= SFX_RELOAD_FINISH,
            ActionEvent::Looted { .. } => mask |= SFX_PICKUP,
            ActionEvent::Healed { .. } => mask |= SFX_MEDKIT_HEAL,
            ActionEvent::MonsterAlerted { .. } => mask |= SFX_MONSTER_ALERT,
            ActionEvent::MonsterTelegraph { .. } | ActionEvent::BloaterSwell { .. } => {}
            ActionEvent::MonsterHit { .. } => mask |= SFX_MONSTER_HIT,
            ActionEvent::MonsterDown { .. } => mask |= SFX_MONSTER_DOWN,
            ActionEvent::BloaterBurst { .. } => mask |= SFX_BLOATER_BURST,
            ActionEvent::PlayerHurt { .. } => mask |= SFX_PLAYER_HURT,
            ActionEvent::FloorChanged { via, .. } => {
                mask |= match via {
                    FloorTransition::Stairs => SFX_STAIRS_STEP,
                    FloorTransition::WindowDrop => SFX_WINDOW_CLIMB,
                    FloorTransition::Collapse => SFX_STRUCTURAL_BREACH,
                }
            }
            ActionEvent::Died => mask |= SFX_DEATH,
            ActionEvent::Won => mask |= SFX_WIN,
            ActionEvent::VehicleCrash { .. } => mask |= SFX_VEHICLE_CRASH,
            ActionEvent::VehicleSkidStarted { .. } => mask |= SFX_VEHICLE_SKID,
            ActionEvent::VehicleImpact { .. } => mask |= SFX_VEHICLE_IMPACT,
        }
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::types::{Vec2, Vec3};

    #[test]
    fn rifle_and_prop_blast_have_stable_distinct_ids() {
        let events = [
            ActionEvent::ShotFired {
                weapon: Weapon::AssaultRifle,
                from: Vec3::ZERO,
                muzzle: Vec3::ZERO,
                floor: 0,
                facing: Vec2::new(1.0, 0.0),
                dir: Vec3::new(1.0, 0.0, 0.0),
            },
            ActionEvent::RocketBlast {
                at: Vec3::ZERO,
                floor: 0,
                radius: 2.0,
            },
            ActionEvent::FuelPumpBlast {
                at: Vec3::ZERO,
                floor: 0,
                radius: 2.5,
            },
        ];
        let mask = events_to_sfx_mask(&events);
        assert_ne!(mask & SFX_ASSAULT_RIFLE_FIRE, 0);
        assert_ne!(mask & SFX_EXPLOSION, 0);
        assert_ne!(mask & SFX_FUEL_PUMP_BLAST, 0);
        assert_eq!(SFX_ASSAULT_RIFLE_FIRE.trailing_zeros(), 33);
        assert_eq!(SFX_FUEL_PUMP_BLAST.trailing_zeros(), 34);
        assert_eq!(SFX_FLAME_STREAM.trailing_zeros(), 35);
    }
}
