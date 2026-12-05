//! Stable audio event IDs shared by the native FFI and browser host.
use super::types::{
    ActionEvent, FloorTransition, Material, ProjectileKind, ScavengerCueKind, Vec2, Vec3, Weapon,
};
use super::{ActionGame, MechWeapon};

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
    events
        .iter()
        .fold(0, |mask, event| mask | event_sfx_mask(event))
}

fn event_sfx_mask(event: &ActionEvent) -> u64 {
    let mut mask = 0;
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
        ActionEvent::ShotFired { weapon, .. } | ActionEvent::ScavengerShot { weapon, .. } => {
            mask |= match weapon {
                Weapon::Axe => SFX_AXE_SWING,
                Weapon::Pistol => SFX_PISTOL_FIRE,
                Weapon::AssaultRifle => SFX_ASSAULT_RIFLE_FIRE,
                Weapon::Shotgun => SFX_SHOTGUN_FIRE,
                Weapon::RocketLauncher => SFX_ROCKET_LAUNCH,
                Weapon::Flamethrower => 0,
            }
        }
        ActionEvent::MechShot { weapon, .. } => {
            mask |= match weapon {
                MechWeapon::PowerFist => SFX_AXE_SWING | SFX_AXE_HIT_FLESH,
                MechWeapon::Gatling => SFX_ASSAULT_RIFLE_FIRE,
                MechWeapon::RocketLauncher => SFX_ROCKET_LAUNCH,
                MechWeapon::Flamethrower => SFX_FLAME_STREAM,
            };
        }
        ActionEvent::MechHurt { .. } => {},
        ActionEvent::SurvivorShot { .. } => mask |= SFX_PISTOL_FIRE,
        ActionEvent::Flame { .. } | ActionEvent::ScavengerFlame { .. } => mask |= SFX_FLAME_STREAM,
        ActionEvent::ScavengerCue { kind, .. } => {
            mask |= match kind {
                ScavengerCueKind::Swing => SFX_AXE_SWING,
                ScavengerCueKind::ReloadStart => SFX_RELOAD_START,
                ScavengerCueKind::ReloadFinish => SFX_RELOAD_FINISH,
                ScavengerCueKind::Heal => SFX_MEDKIT_HEAL,
            }
        }
        ActionEvent::ScavengerHurt { .. }
        | ActionEvent::BulletTrace { .. }
        | ActionEvent::ElectricShock { .. }
        | ActionEvent::ThermalReaction { .. } => {}
        ActionEvent::ProjectileLaunched { kind, .. } => {
            mask |= match kind {
                ProjectileKind::Rocket => SFX_ROCKET_LAUNCH,
                ProjectileKind::ShooterBolt => SFX_SHOOTER_FIRE,
            }
        }
        ActionEvent::RocketBlast { .. }
        | ActionEvent::MechBlast { .. }
        | ActionEvent::MechDestroyed { .. } => {
            mask |= SFX_EXPLOSION;
        }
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
        ActionEvent::ScavengerDoorToggled { .. } => {}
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
    mask
}

const GUNFIRE_HEARING_RANGE: f32 = 64.0;
const EXPLOSION_HEARING_RANGE: f32 = 96.0;
pub(crate) const SCAVENGER_LOCAL_CUE_RANGE: f32 = 14.0;
pub const MAX_SPATIAL_SFX: usize = 32;

/// Audio accumulated across all simulation ticks in a presentation frame.
/// Centered sounds retain the legacy mask and haptic behavior.
#[derive(Default)]
pub struct FrameAudio {
    pub centered: u64,
    /// Byte layout per cue: sound ID, gain (0–255), signed pan (-127–127),
    /// low-pass cutoff in tens of Hz (zero bypasses the filter).
    pub spatial: Vec<u32>,
}

impl FrameAudio {
    pub fn clear(&mut self) {
        self.centered = 0;
        self.spatial.clear();
    }

    pub fn legacy_mask(&self) -> u64 {
        self.spatial
            .iter()
            .fold(self.centered, |mask, cue| mask | (1 << (cue & 0xff)))
    }

    pub fn collect(&mut self, game: &ActionGame, screen_right: Option<Vec2>) {
        let eye = game.player_eye_position();
        let forward = game.player_pose().facing;
        let right = screen_right.unwrap_or_else(|| Vec2::new(-forward.y, forward.x));
        for event in game.events() {
            let mask = event_sfx_mask(event);
            if let Some((source, reach)) = spatial_source(event) {
                if self.spatial.len() < MAX_SPATIAL_SFX
                    && let Some(cue) = mix_spatial(game, eye, right, source, reach, mask)
                {
                    self.spatial.push(cue);
                }
            } else {
                self.centered |= mask;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SoundReach {
    Local(f32),
    Report(f32),
}

impl SoundReach {
    fn gain(self, distance: f32) -> f32 {
        match self {
            Self::Local(range) => (1.0 - distance / range).max(0.0).powi(2),
            Self::Report(range) => (1.0 - distance / range).max(0.0),
        }
    }
}

fn spatial_source(event: &ActionEvent) -> Option<(Vec3, SoundReach)> {
    use SoundReach::{Local, Report};
    match *event {
        ActionEvent::SurvivorShot { muzzle, .. } | ActionEvent::ScavengerShot { muzzle, .. } => {
            Some((muzzle, Report(GUNFIRE_HEARING_RANGE)))
        }
        ActionEvent::MechShot { from, weapon, .. } => {
            let reach = match weapon {
                MechWeapon::Gatling | MechWeapon::RocketLauncher => Report(GUNFIRE_HEARING_RANGE),
                MechWeapon::PowerFist | MechWeapon::Flamethrower => Local(32.0),
            };
            Some((from, reach))
        }
        ActionEvent::ScavengerFlame { from, .. } => Some((from, Local(32.0))),
        ActionEvent::ScavengerCue { at, .. } => Some((at, Local(SCAVENGER_LOCAL_CUE_RANGE))),
        ActionEvent::ProjectileLaunched {
            kind: ProjectileKind::ShooterBolt,
            from,
            ..
        } => Some((from, Report(GUNFIRE_HEARING_RANGE))),
        ActionEvent::RocketBlast { at, .. }
        | ActionEvent::MechBlast { at, .. }
        | ActionEvent::FuelPumpBlast { at, .. }
        | ActionEvent::MechDestroyed { at, .. } => {
            Some((at + Vec3::Z * 0.2, Report(EXPLOSION_HEARING_RANGE)))
        }
        ActionEvent::BloaterBurst { at, .. } => Some((at + Vec3::Z * 0.5, Report(48.0))),
        ActionEvent::MonsterAlerted { at, .. } | ActionEvent::MonsterDown { at, .. } => {
            Some((at + Vec3::Z * 0.5, Local(16.0)))
        }
        ActionEvent::MonsterHit { hit_pos, .. } => Some((hit_pos, Local(16.0))),
        _ => None,
    }
}

fn mix_spatial(
    game: &ActionGame,
    eye: Vec3,
    right: Vec2,
    source: Vec3,
    reach: SoundReach,
    mask: u64,
) -> Option<u32> {
    let offset = source - eye;
    let mut gain = reach.gain(offset.length());
    if gain < 0.5 / 255.0 {
        return None;
    }
    let mut cutoff = 0;
    if !game.has_line_of_sight_from(eye, source) {
        gain *= 0.35;
        cutoff = 100;
    }
    let gain = (gain * 255.0).round() as u8;
    if gain == 0 {
        return None;
    }
    let pan = offset.xy().normalized().dot(right).clamp(-1.0, 1.0);
    Some(u32::from_le_bytes([
        mask.trailing_zeros() as u8,
        gain,
        (pan * 127.0).round() as i8 as u8,
        cutoff,
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directional_cues_fall_off_and_keep_player_fire_centered() {
        let mut game = ActionGame::county(42);
        let eye = game.player_eye_position();
        let forward = game.player_pose().facing;
        let right = Vec2::new(-forward.y, forward.x).extend(0.0);
        game.events.extend([
            ActionEvent::SurvivorShot {
                muzzle: eye + right,
                floor: 0,
            },
            ActionEvent::SurvivorShot {
                muzzle: eye - right,
                floor: 0,
            },
            ActionEvent::SurvivorShot {
                muzzle: eye + right * 12.0,
                floor: 0,
            },
            ActionEvent::SurvivorShot {
                muzzle: eye + right * 110.0,
                floor: 0,
            },
            ActionEvent::ShotFired {
                weapon: Weapon::Pistol,
                from: eye,
                muzzle: eye,
                floor: 0,
                facing: forward,
                dir: forward.extend(0.0),
            },
        ]);

        let mut audio = FrameAudio::default();
        audio.collect(&game, None);
        assert_eq!(audio.centered, SFX_PISTOL_FIRE);
        assert_eq!(audio.spatial.len(), 3);
        let [id, near_gain, pan_right, _] = audio.spatial[0].to_le_bytes();
        let [_, _, pan_left, _] = audio.spatial[1].to_le_bytes();
        let [_, far_gain, _, _] = audio.spatial[2].to_le_bytes();
        assert_eq!(id, SFX_PISTOL_FIRE.trailing_zeros() as u8);
        assert_eq!(pan_right as i8, 127);
        assert_eq!(pan_left as i8, -127);
        assert!(near_gain > far_gain);
    }

    #[test]
    fn gunfire_and_blasts_carry_in_open_air() {
        let eye = Vec3::Z;
        let source = eye + Vec3::X * 30.0;
        let (_, gunfire) = spatial_source(&ActionEvent::SurvivorShot {
            muzzle: source,
            floor: 0,
        })
        .unwrap();
        let (_, blast) = spatial_source(&ActionEvent::RocketBlast {
            at: source,
            floor: 0,
            radius: 2.5,
        })
        .unwrap();
        let (_, reload) = spatial_source(&ActionEvent::ScavengerCue {
            id: crate::GroupMemberId {
                group: crate::GroupId::RoadPack(0),
                slot: 0,
            },
            at: source,
            kind: ScavengerCueKind::ReloadStart,
        })
        .unwrap();
        assert!(gunfire.gain(15.0) >= 0.75);
        assert!(gunfire.gain(30.0) >= 0.5);
        assert!(blast.gain(30.0) > gunfire.gain(30.0));
        assert!(blast.gain(70.0) > 0.0);
        assert_eq!(gunfire.gain(70.0), 0.0);
        assert_eq!(reload.gain(30.0), 0.0);
    }

    #[test]
    fn cover_softens_and_filters_the_cue() {
        let game = ActionGame::county(42);
        let eye = game.player_eye_position();
        // A wall in the starting district blocks the ray before this point.
        let source = Vec3::new(258.0, 270.0, 4.7);
        assert!(!game.has_line_of_sight_to_point(source));
        let distance = (source - eye).length();
        let reach = SoundReach::Report(GUNFIRE_HEARING_RANGE);
        let clear_gain = (reach.gain(distance) * 255.0).round() as u8;
        let [_, gain, _, cutoff] = mix_spatial(
            &game,
            eye,
            Vec2::new(1.0, 0.0),
            source,
            reach,
            SFX_PISTOL_FIRE,
        )
        .expect("muffled cue")
        .to_le_bytes();
        assert!(gain < clear_gain / 2);
        assert_eq!(cutoff, 100);
    }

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
                fixture: crate::PropId::FuelPump,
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

    #[test]
    fn scavenger_heal_cue_uses_narrower_local_range() {
        use crate::action::groups::{GroupId, GroupMemberId, RegionKey};

        let mut game = ActionGame::county(42);
        let eye = game.player_eye_position();
        let forward = game.player_pose().facing;
        let right = Vec2::new(-forward.y, forward.x).extend(0.0);
        let id = GroupMemberId {
            group: GroupId::Scavengers(RegionKey { x: 0, y: 0 }),
            slot: 0,
        };
        game.events.extend([
            ActionEvent::ScavengerCue {
                id,
                at: eye + right * 6.0,
                kind: ScavengerCueKind::Heal,
            },
            ActionEvent::ScavengerCue {
                id,
                at: eye + right * 15.0,
                kind: ScavengerCueKind::Heal,
            },
        ]);

        let mut audio = FrameAudio::default();
        audio.collect(&game, None);
        assert_eq!(audio.spatial.len(), 1);
        let [sfx_id, gain, _, _] = audio.spatial[0].to_le_bytes();
        assert_eq!(sfx_id, SFX_MEDKIT_HEAL.trailing_zeros() as u8);
        assert!(gain > 0);
    }
}
