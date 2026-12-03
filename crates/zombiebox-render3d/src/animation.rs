//! Procedural actor poses. Only currently visible monsters are emitted.
pub mod zombie;
use crate::camera::{CameraFrame, CameraMode};
use crate::coords::{ground_align_quat, render_to_sim_normal, render_to_sim_point, sim_to_render_point};
use crate::interaction::{DoorReach, WindowVault};
use crate::mesh::doors::DOOR_REACH_SECONDS;
use crate::mesh::motorcycle::{MotorcycleLocator, motorcycle_locator};
use crate::mesh::vehicles::MotorcycleTransforms;
use crate::mesh::{
    GeometryTag, MaterialFlags, VertexMeta, actors::ActorPart, survivor::SurvivorNode,
};
use crate::player_rig::{
    CombatPose, InteractionPose, RiderContacts, draw_first_person, draw_survivor, stride_distance,
};
use crate::scene::DynamicSceneState;
use glam::{Mat4, Quat, Vec3};
use std::collections::{BTreeMap, VecDeque};
use zombiebox_core::{
    ActionEvent, MonsterId, MonsterKind, Tile3D, Vec2 as SimVec2, Vec3 as SimVec3, VehicleView,
    WallOrientation, Weapon,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActorInstance {
    pub model: [[f32; 4]; 4],
    pub color_tint: [f32; 4],
    pub meta_override: [u32; 2],
    pub emissive_flash: [f32; 4],
    pub is_player: bool,
}
impl ActorInstance {
    pub(crate) fn opacity(&self, player_opacity: u8) -> u8 {
        if self.is_player { player_opacity } else { 255 }
    }
}
pub type ActorBatches = BTreeMap<ActorPart, Vec<ActorInstance>>;

/// Posed world-space firearm muzzle socket in simulation coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MuzzlePose {
    pub pos: SimVec3,
    pub forward: SimVec3,
    pub is_first_person: bool,
}

fn weapon_muzzle_pose(
    part: ActorPart,
    instance: &ActorInstance,
    is_first_person: bool,
) -> Option<MuzzlePose> {
    let local = part.muzzle_local()?;
    let model = Mat4::from_cols_array_2d(&instance.model);
    let pos = render_to_sim_point(model.transform_point3(local));
    let raw_forward = model.transform_vector3(Vec3::Z);
    let forward = if raw_forward.length_squared() > 1e-8 {
        render_to_sim_normal(raw_forward)
    } else {
        SimVec3::new(0.0, 1.0, 0.0)
    };
    Some(MuzzlePose {
        pos,
        forward,
        is_first_person,
    })
}

fn weapon_actor_part(weapon: Weapon) -> ActorPart {
    match weapon {
        Weapon::Axe => ActorPart::Axe,
        Weapon::Pistol => ActorPart::Pistol,
        Weapon::Shotgun => ActorPart::Shotgun,
        Weapon::Flamethrower => ActorPart::Flamethrower,
        Weapon::AssaultRifle => ActorPart::AssaultRifle,
        Weapon::RocketLauncher => ActorPart::RocketLauncher,
    }
}

const CORPSE_LIFETIME: f32 = 6.0;
const MAX_CORPSES: usize = 128;
#[derive(Clone, Copy)]
struct Corpse {
    id: MonsterId,
    kind: MonsterKind,
    at: SimVec3,
    floor: u8,
    facing: SimVec2,
    ground_normal: SimVec3,
    remaining: f32,
    elapsed: f32,
    pose_phase: Option<f32>,
}
#[derive(Clone, Copy)]
enum PlayerAction {
    Swing,
    Shove,
    Recoil(Weapon),
}

struct PlayerLocomotion {
    sample: Option<(u64, SimVec2)>,
    phase: f32,
    speed: f32,
    target_speed: f32,
    heading: f32,
}

impl Default for PlayerLocomotion {
    fn default() -> Self {
        Self {
            sample: None,
            phase: 0.25,
            speed: 0.0,
            target_speed: 0.0,
            heading: 0.0,
        }
    }
}

impl PlayerLocomotion {
    fn update(&mut self, tick: u64, position: SimVec2, grounded: bool, dt: f32) {
        let previous = self.sample.replace((tick, position));
        if !grounded {
            self.speed = 0.0;
            self.target_speed = 0.0;
            return;
        }

        // Render frames can share a simulation tick. Advance the stride only on new travel.
        if let Some((previous_tick, previous_position)) = previous
            && tick > previous_tick
        {
            let delta = position - previous_position;
            let distance = delta.length();
            let seconds = (tick - previous_tick) as f32 * zombiebox_core::DT;
            let speed = distance / seconds;
            if (0.035..=8.0).contains(&speed) {
                self.target_speed = speed;
                self.heading = delta.x.atan2(delta.y);
                self.phase = (self.phase + distance / stride_distance(speed)).fract();
            } else {
                self.target_speed = 0.0;
            }
        }

        let speed_step = 46.0 * dt;
        self.speed += (self.target_speed - self.speed).clamp(-speed_step, speed_step);
    }
}

const SCAVENGER_AIM_PITCH_HOLD: f32 = 0.45;

pub struct ActorAnimator {
    phase: f32,
    pub(crate) scavenger_muzzles: Vec<(u64, MuzzlePose)>,
    pub(crate) player_muzzle: Option<MuzzlePose>,
    scavenger_aim_pitches: BTreeMap<u64, (f32, f32)>,
    player_locomotion: PlayerLocomotion,
    draw_player: bool,
    first_person: Option<CameraFrame>,
    corpses: VecDeque<Corpse>,
    action: Option<(PlayerAction, f32)>,
    door: Option<DoorReach>,
    vault: Option<WindowVault>,
    was_mounted: bool,
}
impl Default for ActorAnimator {
    fn default() -> Self {
        Self {
            phase: 0.0,
            scavenger_muzzles: Vec::new(),
            player_muzzle: None,
            scavenger_aim_pitches: BTreeMap::new(),
            player_locomotion: PlayerLocomotion::default(),
            draw_player: true,
            first_person: None,
            corpses: VecDeque::new(),
            action: None,
            door: None,
            vault: None,
            was_mounted: false,
        }
    }
}
impl ActorAnimator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn set_draw_player(&mut self, draw: bool) {
        self.draw_player = draw;
        self.first_person = None;
    }
    pub fn set_player_camera(&mut self, camera: CameraFrame) {
        self.first_person = (camera.mode == CameraMode::FirstPerson).then_some(camera);
        self.draw_player = self.first_person.is_none();
    }
    pub fn notify_teleport(&mut self) {
        self.phase = 0.0;
        self.scavenger_aim_pitches.clear();
        self.player_locomotion = PlayerLocomotion::default();
        self.action = None;
        self.door = None;
        self.vault = None;
    }
    /// Consume each simulation event once, including events accumulated across catch-up ticks.
    pub fn observe_events(&mut self, events: &[ActionEvent]) {
        self.observe_events_with_ground(events, |_, _| SimVec3::Z);
    }

    /// Consume events while sampling the ground normal for corpse placement.
    pub fn observe_events_with_ground(
        &mut self,
        events: &[ActionEvent],
        ground_normal: impl Fn(SimVec2, u8) -> SimVec3,
    ) {
        let mut last_scavenger_shot: Option<(u64, SimVec3)> = None;
        for event in events {
            match *event {
                ActionEvent::AxeSwing { .. } => self.action = Some((PlayerAction::Swing, 0.30)),
                ActionEvent::UnarmedShove { .. } => self.action = Some((PlayerAction::Shove, 0.25)),
                ActionEvent::ShotFired { weapon, .. } => {
                    last_scavenger_shot = None;
                    self.action = Some((PlayerAction::Recoil(weapon), 0.18));
                }
                ActionEvent::ScavengerShot { id, muzzle, .. } => {
                    last_scavenger_shot = id.view_id().map(|key| (key, muzzle));
                }
                ActionEvent::BulletTrace { from, to, .. } => {
                    if let Some((key, shot_muzzle)) = last_scavenger_shot
                        && (from - shot_muzzle).length_squared() < 0.01
                    {
                        let delta = to - from;
                        let horiz = delta.x.hypot(delta.y);
                        if horiz > 0.15 {
                            let pitch = delta.z.atan2(horiz).clamp(-0.65, 0.65);
                            if pitch.abs() > 0.04 {
                                self.scavenger_aim_pitches
                                    .insert(key, (pitch, SCAVENGER_AIM_PITCH_HOLD));
                            }
                        }
                    }
                }
                ActionEvent::DoorToggled { at, pos, .. } => {
                    self.door = Some(DoorReach {
                        tile: at,
                        center: sim_to_render_point(pos),
                        elapsed: 0.0,
                    });
                }
                ActionEvent::WindowClimbed { at, from, to } => {
                    self.door = None;
                    self.vault = Some(WindowVault::new(at, from, to));
                }
                ActionEvent::FloorChanged { .. } => {
                    self.door = None;
                    self.vault = None;
                }
                ActionEvent::MonsterDown {
                    id,
                    kind,
                    at,
                    floor,
                    facing,
                    ..
                } => {
                    self.corpses.retain(|c| c.id != id);
                    if self.corpses.len() == MAX_CORPSES {
                        self.corpses.pop_front();
                    }
                    self.corpses.push_back(Corpse {
                        id,
                        kind,
                        at,
                        floor,
                        facing,
                        ground_normal: ground_normal(at.xy(), floor),
                        remaining: CORPSE_LIFETIME,
                        elapsed: 0.0,
                        pose_phase: None,
                    });
                }
                _ => {}
            }
        }
    }

    /// Build visible skinned records for living zombies and their brief collapse.
    /// This presentation path does not modify gameplay state or collision bodies.
    pub fn prepare_zombie_records(
        &mut self,
        scene: &DynamicSceneState,
        skeletons: &[(zombie::ZombieArchetype, zombie::ZombieSkeleton)],
    ) -> Vec<zombie::ZombieDrawRecord> {
        let mut records = zombie::visible_zombie_records(scene, skeletons);
        for corpse in &mut self.corpses {
            if scene.monsters.iter().any(|m| m.id == corpse.id)
                || !scene
                    .local_visibility
                    .is_actor_visible(corpse.at.xy(), corpse.floor)
            {
                continue;
            }
            let archetype = zombie::zombie_archetype(corpse.kind, corpse.id);
            let Some((_, rig)) = skeletons.iter().find(|(kind, _)| *kind == archetype) else {
                continue;
            };
            let phase = *corpse.pose_phase.get_or_insert_with(|| {
                scene.sim_tick as f32 * zombiebox_core::DT * 7.0
                    + (corpse.id.0 % 997) as f32 * 0.021
            });
            let death = (corpse.elapsed / 0.32).clamp(0.0, 1.0);
            let height = match corpse.kind {
                MonsterKind::Shambler => 0.98,
                MonsterKind::Brisk => 1.02,
                MonsterKind::Bloater => 1.15,
                MonsterKind::Shooter => 1.0,
            };
            let motion = zombie::ZombieMotion {
                kind: corpse.kind,
                phase,
                speed: 0.0,
                hitstun: false,
                telegraph: 0.0,
                swelling: false,
                death,
            };
            let root = Mat4::from_translation(Vec3::new(corpse.at.x, corpse.at.z, corpse.at.y))
                * Mat4::from_quat(ground_align_quat(corpse.ground_normal))
                * Mat4::from_rotation_y(corpse.facing.x.atan2(corpse.facing.y));
            let collapse = root
                * Mat4::from_translation(Vec3::Y * (-height * 0.42 * death))
                * Mat4::from_translation(Vec3::Y * (height * 0.5))
                * Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2 * death)
                * Mat4::from_translation(Vec3::Y * (-height * 0.5));
            records.push(zombie::ZombieDrawRecord {
                id: corpse.id,
                kind: corpse.kind,
                archetype,
                root: collapse * Mat4::from_scale(Vec3::splat(height)),
                skin_palette: zombie::skin_palette(rig, motion),
                color_tint: [1.0; 4],
                meta_override: actor_meta(corpse.floor),
                emissive_flash: [0.0; 4],
                height,
                telegraph_progress: 0.0,
                shooter_weapon: None,
            });
        }
        records
    }
    #[must_use]
    pub fn prepare(&mut self, scene: &DynamicSceneState, dt: f32) -> ActorBatches {
        self.prepare_with_openings(scene, dt, |_, _| None, |_| None)
    }

    pub(crate) fn prepare_with_openings(
        &mut self,
        scene: &DynamicSceneState,
        dt: f32,
        door_handle: impl FnOnce(Tile3D, Vec3) -> Option<Vec3>,
        window_opening: impl FnOnce(Tile3D) -> Option<(WallOrientation, f32)>,
    ) -> ActorBatches {
        let elapsed = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        self.phase = (self.phase + elapsed * 8.0) % std::f32::consts::TAU;
        let mut out = ActorBatches::new();
        let equipped = scene.player.render.equipped;
        let motion = match self.action {
            Some((PlayerAction::Swing, remaining)) if equipped == Some(Weapon::Axe) => {
                CombatPose::Swing((1.0 - remaining / 0.30).clamp(0.0, 1.0))
            }
            Some((PlayerAction::Shove, remaining)) => {
                CombatPose::Shove((remaining / 0.25 * std::f32::consts::PI).sin().max(0.0))
            }
            Some((PlayerAction::Recoil(weapon), remaining)) if equipped == Some(weapon) => {
                CombatPose::Recoil((remaining / 0.18).clamp(0.0, 1.0).powi(3))
            }
            _ => CombatPose::Ready,
        };
        let p = &scene.player.render;
        let angle = p.pose.facing.x.atan2(p.pose.facing.y);
        self.player_locomotion.update(
            scene.sim_tick,
            p.body.position.xy(),
            p.body.motion.is_grounded() && scene.mounted_vehicle.is_none(),
            elapsed,
        );
        let pitch = p
            .aim_dir
            .z
            .atan2((p.aim_dir.x * p.aim_dir.x + p.aim_dir.y * p.aim_dir.y).sqrt());
        let mut render_position =
            Vec3::new(p.body.position.x, p.body.position.z, p.body.position.y);
        let mut render_angle = angle;
        let mut interaction = InteractionPose::default();
        if let Some(vault) = self.vault {
            if let Some(pose) = vault.pose(render_position, angle, window_opening(vault.tile)) {
                (render_position, render_angle, interaction) = pose;
            } else {
                self.vault = None;
            }
        } else if let Some(door) = self.door {
            let handle =
                door_handle(door.tile, render_position).unwrap_or(door.center + Vec3::Y * 0.59);
            if p.pose.floor == door.tile.floor && render_position.distance(handle) < 1.38 {
                (render_position, render_angle, interaction) =
                    door.pose(render_position, angle, handle);
            }
        }
        let move_angle = self.player_locomotion.heading - render_angle;
        let aim = ((p.aim_dir.x.atan2(p.aim_dir.y) - render_angle + std::f32::consts::PI)
            .rem_euclid(std::f32::consts::TAU)
            - std::f32::consts::PI)
            * (1.0 - interaction.amount);
        let player_root = Mat4::from_translation(render_position)
            * Mat4::from_quat(
                ground_align_quat(p.ground_normal) * Quat::from_rotation_y(render_angle),
            );
        let weapon = p.equipped.map(weapon_actor_part);
        let meta = actor_meta(p.pose.floor);
        let mounted = scene.mounted_vehicle.and_then(|id| {
            scene
                .vehicles
                .iter()
                .find_map(|(vehicle_id, v)| (*vehicle_id == id).then_some(*v))
        });
        if self.was_mounted != mounted.is_some() {
            self.action = None;
            self.door = None;
            self.vault = None;
            self.was_mounted = mounted.is_some();
        }
        self.scavenger_muzzles.clear();
        self.player_muzzle = None;
        if self.draw_player && mounted.is_none() {
            draw_survivor(
                &mut out,
                player_root,
                self.player_locomotion.phase,
                self.player_locomotion.speed,
                aim,
                pitch,
                weapon,
                meta,
                motion,
                false,
                interaction,
                move_angle,
                None,
            );
            for instances in out.values_mut() {
                for instance in instances {
                    instance.is_player = true;
                }
            }
            if let Some(part) = weapon {
                self.player_muzzle = out
                    .get(&part)
                    .and_then(|v| v.last())
                    .and_then(|instance| weapon_muzzle_pose(part, instance, false));
            }
        }
        // Scavengers reuse the human rig and obey the same room visibility as infected.
        for survivor in &scene.survivors {
            if !scene
                .local_visibility
                .is_actor_visible(survivor.pose.position, survivor.pose.floor)
            {
                continue;
            }
            let before: BTreeMap<ActorPart, usize> = out
                .iter()
                .map(|(part, instances)| (*part, instances.len()))
                .collect();
            let root =
                Mat4::from_translation(Vec3::new(
                    survivor.pose.position.x,
                    survivor.base_z,
                    survivor.pose.position.y,
                )) * Mat4::from_rotation_y(survivor.pose.facing.x.atan2(survivor.pose.facing.y));
            let survivor_weapon = survivor.equipped.map(weapon_actor_part);
            let scavenger_pitch = self
                .scavenger_aim_pitches
                .get(&survivor.id)
                .map_or(0.0, |(p, _)| *p);
            draw_survivor(
                &mut out,
                root,
                self.phase / std::f32::consts::TAU + survivor.variant as f32 * 0.7,
                survivor.speed,
                0.0,
                scavenger_pitch,
                survivor_weapon,
                actor_meta(survivor.pose.floor),
                if survivor.firing {
                    CombatPose::Recoil(0.7)
                } else {
                    CombatPose::Ready
                },
                false,
                match survivor.activity {
                    zombiebox_core::SurvivorActivity::Searching => InteractionPose {
                        hands: [Some((Vec3::new(-0.18, 0.65, 0.40), 0.8)), None],
                        amount: 0.8,
                        lean: 0.24,
                        ..InteractionPose::default()
                    },
                    zombiebox_core::SurvivorActivity::Resting => InteractionPose {
                        amount: 0.3,
                        lean: 0.08,
                        pelvis_drop: 0.04,
                        ..InteractionPose::default()
                    },
                    _ => InteractionPose::default(),
                },
                0.0,
                None,
            );
            if let Some(part) = survivor_weapon
                && let Some(instance) = out
                    .get(&part)
                    .and_then(|v| v.get(before.get(&part).copied().unwrap_or(0)))
                && let Some(muzzle) = weapon_muzzle_pose(part, instance, false)
            {
                self.scavenger_muzzles.push((survivor.id, muzzle));
            }
            for (part, instances) in &mut out {
                let start = before.get(part).copied().unwrap_or(0);
                for instance in instances.iter_mut().skip(start) {
                    instance.color_tint = match survivor.group_tint % 4 {
                        0 => [0.48, 0.82, 0.55, 1.0],
                        1 => [0.75, 0.69, 0.42, 1.0],
                        2 => [0.55, 0.68, 0.83, 1.0],
                        _ => [0.78, 0.55, 0.46, 1.0],
                    };
                }
            }
        }
        if let (Some(camera), Some(part), None) = (&self.first_person, weapon, mounted) {
            let view_meta = VertexMeta::DEFAULT
                .with_tag(GeometryTag::Actor)
                .with_floor(p.pose.floor)
                .with_flags(MaterialFlags::ACTOR_MIN_LIGHT | MaterialFlags::FIRST_PERSON_HELD)
                .pack();
            draw_first_person(
                &mut out,
                camera,
                part,
                motion,
                self.player_locomotion.phase,
                self.player_locomotion.speed,
                view_meta,
            );
            self.player_muzzle = out
                .get(&part)
                .and_then(|v| v.last())
                .and_then(|instance| weapon_muzzle_pose(part, instance, true));
        }
        if self.draw_player
            && let Some(VehicleView::Motorcycle(moto)) = mounted
        {
            let transforms = MotorcycleTransforms::from_view(moto, 0.0);
            let (parent, local) = motorcycle_locator(MotorcycleLocator::Seat);
            let seat = transforms.part_transform(parent).transform_point3(local);
            let (_, bike_orientation, _) = transforms.body.to_scale_rotation_translation();
            let seat_local = Vec3::from_array(SurvivorNode::Pelvis.bind_translation())
                + Quat::from_rotation_x(-0.25)
                    * Vec3::from_array(SurvivorNode::SocketSeat.bind_translation());
            let rider_root = Mat4::from_translation(seat - bike_orientation * seat_local)
                * Mat4::from_quat(bike_orientation);
            let locator = |point| {
                let (parent, local) = motorcycle_locator(point);
                transforms.part_transform(parent).transform_point3(local)
            };
            let contacts = RiderContacts {
                hands: [
                    locator(MotorcycleLocator::GripLeft),
                    locator(MotorcycleLocator::GripRight),
                ],
                feet: [
                    locator(MotorcycleLocator::FootboardLeft),
                    locator(MotorcycleLocator::FootboardRight),
                ],
            };
            draw_survivor(
                &mut out,
                rider_root,
                self.phase,
                0.0,
                0.0,
                0.0,
                None,
                actor_meta(p.pose.floor),
                CombatPose::Ready,
                true,
                InteractionPose::default(),
                0.0,
                Some(contacts),
            );
        }
        if let Some((_, remaining)) = &mut self.action {
            *remaining -= elapsed;
            if *remaining <= 0.0 {
                self.action = None;
            }
        }
        if let Some(door) = &mut self.door {
            door.elapsed += elapsed;
            if door.elapsed >= DOOR_REACH_SECONDS {
                self.door = None;
            }
        }
        if let Some(vault) = &mut self.vault
            && !vault.advance(elapsed)
        {
            self.vault = None;
        }
        for corpse in &mut self.corpses {
            corpse.remaining -= elapsed;
            corpse.elapsed += elapsed;
        }
        self.corpses.retain(|c| c.remaining > 0.0);
        self.scavenger_aim_pitches.retain(|_, (_, remaining)| {
            *remaining -= elapsed;
            *remaining > 0.0
        });
        out
    }
}

fn actor_meta(floor: u8) -> [u32; 2] {
    VertexMeta::DEFAULT
        .with_tag(GeometryTag::Actor)
        .with_floor(floor)
        .with_flags(MaterialFlags::ACTOR_MIN_LIGHT | MaterialFlags::CUTAWAY_EXEMPT)
        .pack()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::SceneManager;
    use zombiebox_core::{ActionGame, TileVisibility};

    fn zombie_skeletons() -> Vec<(zombie::ZombieArchetype, zombie::ZombieSkeleton)> {
        crate::mesh::zombie_skeletons::all_zombie_skeletons()
            .into_iter()
            .map(|(name, rig)| {
                let archetype = match name {
                    "walker" => zombie::ZombieArchetype::Walker,
                    "woman" => zombie::ZombieArchetype::Woman,
                    "runner" => zombie::ZombieArchetype::Runner,
                    "bloated" => zombie::ZombieArchetype::Bloated,
                    "soldier" => zombie::ZombieArchetype::Soldier,
                    _ => unreachable!(),
                };
                (archetype, rig)
            })
            .collect()
    }

    #[test]
    fn skeletal_records_use_archetype_meshes_and_preserve_player_batches() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let mut animator = ActorAnimator::new();
        let records = animator.prepare_zombie_records(&scene, &zombie_skeletons());
        assert_eq!(records.len(), scene.monsters.len());
        assert!(records.iter().all(|record| record.skin_palette.len() == 66));
        assert!(records.iter().all(|record| {
            record.archetype == zombie::zombie_archetype(record.kind, record.id)
        }));
        let batches = animator.prepare(&scene, 0.0);
        assert_eq!(batches[&ActorPart::Survivor(SurvivorNode::Pelvis)].len(), 1);
        for removed in [
            ActorPart::Body,
            ActorPart::Head,
            ActorPart::Limb,
            ActorPart::ZombieBody,
            ActorPart::ZombieHead,
            ActorPart::ZombieArmL,
            ActorPart::ZombieArmR,
            ActorPart::ZombieLegL,
            ActorPart::ZombieLegR,
            ActorPart::BoltLauncher,
        ] {
            assert!(
                !batches.contains_key(&removed),
                "legacy actor {removed:?} emitted"
            );
        }
    }

    #[test]
    fn county_survivors_emit_visible_tinted_human_rig_batches() {
        let game = ActionGame::county(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        scene.survivors = vec![zombiebox_core::SurvivorView {
            id: 123,
            pose: scene.player.render.pose,
            hp: 6,
            max_hp: 6,
            variant: 0,
            base_z: scene.player.foot_pos.z,
            firing: false,
            speed: 0.0,
            equipped: Some(Weapon::Flamethrower),
            group_tint: 1,
            activity: zombiebox_core::SurvivorActivity::Holding,
        }];
        let mut animator = ActorAnimator::new();
        let batches = animator.prepare(&scene, 0.016);
        let pelvis = &batches[&ActorPart::Survivor(SurvivorNode::Pelvis)];
        assert_eq!(pelvis.len(), 2);
        assert!(pelvis[0].is_player);
        assert!(!pelvis[1].is_player);
        assert_eq!(pelvis[0].opacity(0), 0);
        assert_eq!(pelvis[1].opacity(0), 255);
        assert_ne!(pelvis[0].color_tint, pelvis[1].color_tint);
        assert_eq!(animator.scavenger_muzzles[0].0, 123);
        assert!(batches.contains_key(&ActorPart::Flamethrower));
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        let hidden = animator.prepare(&scene, 0.016);
        assert_eq!(hidden[&ActorPart::Survivor(SurvivorNode::Pelvis)].len(), 1);
        assert!(animator.scavenger_muzzles.is_empty());
    }

    #[test]
    fn moving_scavenger_keeps_both_legs_attached_through_full_cycles() {
        let game = ActionGame::county(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        scene.survivors = vec![zombiebox_core::SurvivorView {
            id: 123, pose: scene.player.render.pose, hp: 6, max_hp: 6,
            variant: 3, base_z: scene.player.foot_pos.z, firing: false,
            speed: 2.0, equipped: None, group_tint: 1,
            activity: zombiebox_core::SurvivorActivity::Traveling,
        }];
        let mut animator = ActorAnimator::new();
        // A whole-number cycle offset must produce the same two feet. This
        // catches an unwrapped phase being passed to one ankle's gait helper.
        scene.survivors[0].variant = 0;
        let baseline = animator.prepare(&scene, 0.0);
        scene.survivors[0].variant = 10;
        let offset = animator.prepare(&scene, 0.0);
        for node in [SurvivorNode::FootL, SurvivorNode::FootR] {
            let a = Mat4::from_cols_array_2d(&baseline[&ActorPart::Survivor(node)][1].model);
            let b = Mat4::from_cols_array_2d(&offset[&ActorPart::Survivor(node)][1].model);
            assert!(a.abs_diff_eq(b, 1e-4), "whole-cycle offset changed {node:?}");
        }
        scene.survivors[0].variant = 3;
        // Rotate the actor through the views a player sees while following it.
        for facing in [SimVec2::new(0.0, 1.0), SimVec2::new(1.0, 0.0), SimVec2::new(0.0, -1.0)] {
            scene.survivors[0].pose.facing = facing;
            for _ in 0..120 {
                let batches = animator.prepare(&scene, 1.0 / 60.0);
                let pelvis = Mat4::from_cols_array_2d(&batches[&ActorPart::Survivor(SurvivorNode::Pelvis)][1].model).w_axis.truncate();
                for node in [SurvivorNode::ThighL, SurvivorNode::ShinL, SurvivorNode::FootL,
                             SurvivorNode::ThighR, SurvivorNode::ShinR, SurvivorNode::FootR] {
                    let part = &batches[&ActorPart::Survivor(node)];
                    assert_eq!(part.len(), 2, "missing {node:?}");
                    let point = Mat4::from_cols_array_2d(&part[1].model).w_axis.truncate();
                    assert!(point.is_finite() && point.distance(pelvis) < 1.5, "detached {node:?}: {point:?}, pelvis {pelvis:?}");
                }
            }
        }
    }

    #[test]
    fn atlas_marker_near_precinct_resolves_to_a_visible_scene_actor() {
        let mut game = ActionGame::county(42);
        let police = game.world().landmarks().iter().find(|l| l.kind == zombiebox_core::LandmarkKind::Police).unwrap().entrance;
        assert!(game.teleport(Tile3D::from_pos(police, 0)).is_some());
        for _ in 0..180 { game.step(zombiebox_core::ActionInput::default()); }
        let json = game.scavenger_atlas_json();
        let members = json.split("\"homes\"").next().unwrap();
        let mut actors = Vec::new();
        for entry in members.split("{\"id\":\"").skip(1) {
            let Some((id, rest)) = entry.split_once("\",\"x\":") else { continue };
            let Some((x, rest)) = rest.split_once(",\"y\":") else { continue };
            let Some((y, rest)) = rest.split_once(",\"floor\":") else { continue };
            let Some((floor, _)) = rest.split_once('}') else { continue };
            actors.push((id.parse::<u64>().unwrap(), x.parse::<f32>().unwrap(), y.parse::<f32>().unwrap(), floor.parse::<u8>().unwrap()));
        }
        actors.sort_by(|a,b| ((a.1-police.x as f32).powi(2)+(a.2-police.y as f32).powi(2)).total_cmp(&((b.1-police.x as f32).powi(2)+(b.2-police.y as f32).powi(2))));
        let &(id,x,y,floor) = actors.first().expect("scavenger marker");
        eprintln!("police {police:?}, marker {id} ({x}, {y}, {floor})");
        let near = game.survivor_views().into_iter().find(|v| v.id == id);
        let police_scene = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0).dynamic;
        eprintln!("precinct local actor {near:?}, marker visibility {:?}", police_scene.local_visibility.visibility_at(Tile3D::new(x as i32,y as i32,floor)));
        assert!(game.teleport(Tile3D::new(x.round() as i32,y.round() as i32,floor)).is_some());
        let actor = game.survivor_views().into_iter().find(|v| v.id == id).expect("marker has local actor");
        let scene = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0).dynamic;
        eprintln!("player {:?}, actor {:?}, visibility {:?}",game.player_tile(),actor.pose, scene.local_visibility.visibility_at(Tile3D::from_vec2(actor.pose.position, actor.pose.floor)));
        assert!(scene.local_visibility.is_actor_visible(actor.pose.position, actor.pose.floor));
        assert!(scene.survivors.iter().any(|v| v.id == id));
        let batches = ActorAnimator::new().prepare(&scene, 0.0);
        assert!(batches[&ActorPart::Survivor(SurvivorNode::Pelvis)].len() >= 2);
    }

    #[test]
    fn sloped_ground_normal_tilts_actor_roots() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let mut flat_animator = ActorAnimator::new();
        let flat = flat_animator.prepare(&scene, 0.0);
        let flat_player = flat[&ActorPart::Survivor(SurvivorNode::Pelvis)][0].model;
        let flat_monster =
            flat_animator.prepare_zombie_records(&scene, &zombie_skeletons())[0].root;

        let slope = zombiebox_core::Vec3::new(-0.35, 0.0, 1.0).normalized();
        scene.player.render.ground_normal = slope;
        for monster in &mut scene.monsters {
            monster.ground_normal = slope;
        }
        let mut sloped_animator = ActorAnimator::new();
        let sloped = sloped_animator.prepare(&scene, 0.0);
        let sloped_monster =
            sloped_animator.prepare_zombie_records(&scene, &zombie_skeletons())[0].root;
        assert_ne!(
            flat_player,
            sloped[&ActorPart::Survivor(SurvivorNode::Pelvis)][0].model
        );
        assert_ne!(flat_monster, sloped_monster);
    }

    #[test]
    fn hidden_monsters_never_emit_skeletal_records() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        assert!(!scene.monsters.is_empty());
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        let rigs = zombie_skeletons();
        let mut animator = ActorAnimator::new();
        assert!(animator.prepare_zombie_records(&scene, &rigs).is_empty());
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let visible = animator.prepare_zombie_records(&scene, &rigs);
        assert_eq!(visible.len(), scene.monsters.len());
        scene.local_visibility.cells.clear();
        assert!(animator.prepare_zombie_records(&scene, &rigs).is_empty());
    }

    #[test]
    fn gait_follows_travel_and_settles_with_stale_velocity() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        scene.monsters.clear();
        scene.player.render.body.velocity.x = 3.0;
        let mut animator = ActorAnimator::new();
        let left_boot = ActorPart::Survivor(SurvivorNode::FootL);
        let right_boot = ActorPart::Survivor(SurvivorNode::FootR);
        let idle = animator.prepare(&scene, 0.0);
        let idle_height = idle[&left_boot][0].model[3][1];
        assert!((idle_height - idle[&right_boot][0].model[3][1]).abs() < 1e-5);

        let dt = zombiebox_core::DT;
        let mut lifted = [false; 2];
        for _ in 0..30 {
            scene.sim_tick += 1;
            scene.player.render.body.position.x += 3.0 * dt;
            let moving = animator.prepare(&scene, dt);
            for (boot, lifted) in [left_boot, right_boot].into_iter().zip(&mut lifted) {
                *lifted |= moving[&boot][0].model[3][1] > idle_height + 0.05;
            }
        }
        assert_eq!(lifted, [true; 2]);

        let phase_at_stop = animator.player_locomotion.phase;
        for _ in 0..10 {
            scene.sim_tick += 1;
            let _ = animator.prepare(&scene, dt);
        }
        assert_eq!(animator.player_locomotion.phase, phase_at_stop);
        let stopped = animator.prepare(&scene, dt);
        assert!((stopped[&left_boot][0].model[3][1] - idle_height).abs() < 1e-5);
        assert!((stopped[&right_boot][0].model[3][1] - idle_height).abs() < 1e-5);
        scene.sim_tick += 1;
        let later = animator.prepare(&scene, dt);
        assert_eq!(stopped[&left_boot], later[&left_boot]);
        assert_eq!(stopped[&right_boot], later[&right_boot]);
    }

    #[test]
    fn corpse_visibility_expiry_and_capacity() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        let monster = scene.monsters[0];
        scene.monsters.clear();
        let event = ActionEvent::MonsterDown {
            id: monster.id,
            kind: monster.kind,
            at: monster.body.position,
            floor: monster.floor,
            facing: monster.facing,
            overkill: false,
        };
        let mut animator = ActorAnimator::new();
        animator.observe_events(&[event]);
        let rigs = zombie_skeletons();
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let visible = animator.prepare_zombie_records(&scene, &rigs);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, monster.id);
        assert!(visible[0].root.w_axis.y < monster.body.position.z + 0.2);
        for _ in 0..4 {
            let _ = animator.prepare(&scene, 0.1);
        }
        let fallen = animator.prepare_zombie_records(&scene, &rigs);
        assert_eq!(fallen.len(), 1);
        assert!(fallen[0].root.w_axis.y < monster.body.position.z + 0.15);
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        assert!(animator.prepare_zombie_records(&scene, &rigs).is_empty());
        for _ in 0..61 {
            let _ = animator.prepare(&scene, 0.1);
        }
        assert!(animator.corpses.is_empty());
        for id in 0..150 {
            animator.observe_events(&[ActionEvent::MonsterDown {
                id: MonsterId(id),
                kind: monster.kind,
                at: monster.body.position,
                floor: monster.floor,
                facing: monster.facing,
                overkill: false,
            }]);
        }
        assert_eq!(animator.corpses.len(), MAX_CORPSES);
    }

    #[test]
    fn action_events_move_arm_then_expire() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        scene.monsters.clear();
        let mut animator = ActorAnimator::new();
        let idle = animator.prepare(&scene, 0.0);
        let p = scene.player.render;
        animator.observe_events(&[ActionEvent::UnarmedShove {
            from: p.body.position,
            floor: p.pose.floor,
            facing: p.pose.facing,
        }]);
        let _ = animator.prepare(&scene, 0.1);
        let active = animator.prepare(&scene, 0.0);
        assert_ne!(
            idle[&ActorPart::Survivor(SurvivorNode::UpperArmR)],
            active[&ActorPart::Survivor(SurvivorNode::UpperArmR)]
        );
        for _ in 0..4 {
            let _ = animator.prepare(&scene, 0.1);
        }
        assert_eq!(
            idle[&ActorPart::Survivor(SurvivorNode::UpperArmR)],
            animator.prepare(&scene, 0.0)[&ActorPart::Survivor(SurvivorNode::UpperArmR)]
        );
    }

    #[test]
    fn window_climb_blends_between_explicit_endpoints_and_expires() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        scene.monsters.clear();
        let from = scene.player.render.body.position;
        let to = SimVec3::new(from.x + 2.0, from.y, from.z);
        let window = Tile3D::new(game.player_tile().x + 1, game.player_tile().y, 0);
        scene.player.render.body.position = to;
        let mut animator = ActorAnimator::new();
        animator.observe_events(&[ActionEvent::WindowClimbed {
            at: window,
            from,
            to,
        }]);
        let start =
            animator.prepare(&scene, 0.0)[&ActorPart::Survivor(SurvivorNode::Pelvis)][0].model[3];
        assert!((start[0] - from.x).abs() < 1e-4);
        assert!((start[2] - from.y).abs() < 1e-4);
        for _ in 0..3 {
            let _ = animator.prepare(&scene, 0.1);
        }
        let mid =
            animator.prepare(&scene, 0.0)[&ActorPart::Survivor(SurvivorNode::Pelvis)][0].model[3];
        assert!(
            (from.x + 0.8..=from.x + 1.2).contains(&mid[0]),
            "mid x {} from {}",
            mid[0],
            from.x
        );
        assert!(mid[1] > from.z);
        for _ in 0..3 {
            let _ = animator.prepare(&scene, 0.1);
        }
        assert!(animator.vault.is_none());
    }

    #[test]
    fn firearm_muzzle_poses_extract_for_third_person_first_person_and_scavengers() {
        use crate::camera::{CameraRig, CameraTarget};

        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new()
            .prepare_at_focus(&game, game.player_tile().pos(), 0.0)
            .dynamic;
        for cell in &mut scene.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        scene.player.render.pose.facing = SimVec2::new(1.0, 0.0);
        scene.player.render.aim_dir = SimVec3::new(1.0, 0.0, 0.0);
        scene.player.render.ground_normal = SimVec3::Z;

        // Verify exact authored weapon-local socket_muzzle coordinates.
        assert_eq!(ActorPart::Pistol.muzzle_local(), Some(Vec3::new(0.0, 0.079, 0.129)));
        assert_eq!(ActorPart::Shotgun.muzzle_local(), Some(Vec3::new(0.0, 0.077, 0.370)));
        assert_eq!(ActorPart::RocketLauncher.muzzle_local(), Some(Vec3::new(0.0, 0.103, 0.355)));
        assert_eq!(ActorPart::AssaultRifle.muzzle_local(), Some(Vec3::new(0.0, 0.120, 0.564)));
        assert_eq!(ActorPart::Flamethrower.muzzle_local(), Some(Vec3::new(0.0, 0.082, 0.501)));
        assert_eq!(ActorPart::Axe.muzzle_local(), None);

        let body_pos = scene.player.render.body.position;
        let mut camera_rig = CameraRig::new(640, 360);
        camera_rig.set_mode(CameraMode::FirstPerson);
        let fp_camera = camera_rig.update(
            CameraTarget {
                position: body_pos,
                aim: SimVec2::new(1.0, 0.0),
                ..CameraTarget::default()
            },
            0.0,
        );

        for weapon in [
            Weapon::Pistol,
            Weapon::Shotgun,
            Weapon::AssaultRifle,
            Weapon::RocketLauncher,
            Weapon::Flamethrower,
        ] {
            scene.player.render.equipped = Some(weapon);
            scene.survivors = vec![zombiebox_core::SurvivorView {
                id: 77,
                pose: scene.player.render.pose,
                hp: 6,
                max_hp: 6,
                variant: 0,
                base_z: body_pos.z,
                firing: false,
                speed: 0.0,
                equipped: Some(weapon),
                group_tint: 0,
                activity: zombiebox_core::SurvivorActivity::Holding,
            }];

            // 3rd person + NPC scavenger
            let mut animator_3p = ActorAnimator::new();
            let _ = animator_3p.prepare(&scene, 0.0);
            let p3 = animator_3p
                .player_muzzle
                .unwrap_or_else(|| panic!("3P muzzle missing for {weapon:?}"));
            assert!(!p3.is_first_person);
            assert!(
                p3.pos.x > body_pos.x + 0.25,
                "3P {weapon:?} muzzle must sit ahead of torso: {p3:?} vs {body_pos:?}"
            );
            assert!(
                p3.forward.x > 0.9,
                "3P {weapon:?} muzzle forward must align with facing: {p3:?}"
            );
            assert_eq!(animator_3p.scavenger_muzzles.len(), 1);
            let (scav_id, scav_pose) = animator_3p.scavenger_muzzles[0];
            assert_eq!(scav_id, 77);
            assert!(!scav_pose.is_first_person);
            assert!(scav_pose.pos.x > body_pos.x + 0.25);

            // 1st person
            let mut animator_1p = ActorAnimator::new();
            animator_1p.set_player_camera(fp_camera);
            let _ = animator_1p.prepare(&scene, 0.0);
            let p1 = animator_1p
                .player_muzzle
                .unwrap_or_else(|| panic!("1P muzzle missing for {weapon:?}"));
            assert!(p1.is_first_person);
            let cam_fwd = render_to_sim_normal(fp_camera.forward);
            assert!(
                p1.forward.dot(cam_fwd) > 0.9,
                "1P {weapon:?} muzzle forward must align with camera: {p1:?} vs {cam_fwd:?}"
            );
        }

        // Melee Axe must not report a firearm muzzle.
        scene.player.render.equipped = Some(Weapon::Axe);
        scene.survivors.clear();
        let mut animator = ActorAnimator::new();
        let _ = animator.prepare(&scene, 0.0);
        assert!(animator.player_muzzle.is_none());
    }
}
