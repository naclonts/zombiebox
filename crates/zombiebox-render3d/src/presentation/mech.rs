use std::collections::BTreeMap;
use std::f32::consts::{FRAC_PI_2, PI, TAU};

use glam::{Mat4, Vec3};
use zombiebox_core::{ActionGame, MechView, MechWeapon};

use crate::animation::MuzzlePose;
use crate::camera::CameraFrame;
use crate::coords::{RenderAabb, render_to_sim_point, render_to_sim_vec};
use crate::gpu::{GpuContext, GpuRenderer, InstanceBatch, InstanceRaw, PrototypeMeshId};
use crate::mesh::mech::{self, Bone, Joint, MAX_JOINTS};
use crate::mesh::{GeometryTag, MaterialFlags, MeshBuffer, MeshBuilder, VertexMeta, emit_cone};
use crate::scene::point_has_line_of_sight;

pub(super) struct MechPresentation {
    chassis: Chassis,
    arms: [Arm; 4],
    animations: BTreeMap<u64, Animation>,
    effects: MeshBuilder,
    pub(super) muzzles: Vec<(u64, MuzzlePose)>,
    last_tick: u64,
}

struct Chassis {
    rig: Rig,
    pelvis: usize,
    torso: usize,
    sensor: usize,
    sockets: [usize; 2],
    legs: [Leg; 2],
}

struct Leg {
    hip: usize,
    knee: usize,
    ankle: usize,
    foot_sole: [Vec3; 2],
}

struct Arm {
    weapon: MechWeapon,
    rig: Rig,
    upper: usize,
    elbow: usize,
    wrist: Option<usize>,
    barrel: Option<usize>,
    locators: Vec<usize>,
}

struct Rig {
    bones: Vec<Bone>,
    parts: Vec<Part>,
}

struct Part {
    joint: usize,
    prototype: PrototypeMeshId,
    instances: Vec<InstanceRaw>,
}

#[derive(Default)]
struct Animation {
    stride: f32,
    gait_weight: f32,
    firing: Option<usize>,
    attack_time: f32,
    barrel_rotation: f32,
    rocket_tube: usize,
}

fn joint(joints: &[Joint], name: &str) -> usize {
    joints.iter().position(|joint| joint.name == name).unwrap()
}

impl Rig {
    fn register(
        ctx: &GpuContext,
        renderer: &mut GpuRenderer,
        label: &str,
        joints: &[Joint],
    ) -> Self {
        let parts = joints
            .iter()
            .enumerate()
            .filter(|(_, joint)| !joint.mesh.is_empty())
            .map(|(index, joint)| Part {
                joint: index,
                prototype: renderer.register_prototype(
                    ctx,
                    &format!("{label}_{}", joint.name),
                    &joint.mesh,
                ),
                instances: Vec::new(),
            })
            .collect();
        Self {
            bones: joints.iter().map(Bone::from).collect(),
            parts,
        }
    }

    fn draw(&mut self, transforms: &[Mat4; MAX_JOINTS], root: Mat4) {
        for part in &mut self.parts {
            part.instances
                .push(InstanceRaw::from_transform(root * transforms[part.joint]));
        }
    }
}

impl Chassis {
    fn register(ctx: &GpuContext, renderer: &mut GpuRenderer) -> Self {
        let joints = mech::load(mech::BODY);
        let legs = ["L", "R"].map(|side| {
            let hip = joint(&joints, &format!("hip_{side}"));
            let knee = joint(&joints, &format!("knee_{side}"));
            let ankle = joint(&joints, &format!("ankle_{side}"));
            let bounds = joints[ankle].mesh.compute_aabb().unwrap();
            Leg {
                hip,
                knee,
                ankle,
                foot_sole: [
                    bounds.min,
                    Vec3::new(bounds.min.x, bounds.min.y, bounds.max.z),
                ],
            }
        });
        Self {
            rig: Rig::register(ctx, renderer, "mech", &joints),
            pelvis: joint(&joints, "pelvis"),
            torso: joint(&joints, "torso"),
            sensor: joint(&joints, "sensor_head"),
            sockets: ["socket_L", "socket_R"].map(|name| joint(&joints, name)),
            legs,
        }
    }

    fn pose(&self, animation: &Animation, idle_scan: f32) -> ([Mat4; MAX_JOINTS], f32) {
        let mut rotations = [Mat4::IDENTITY; MAX_JOINTS];
        let sway = animation.stride.cos() * animation.gait_weight;
        rotations[self.pelvis] = Mat4::from_rotation_z(sway * 0.035);
        if animation.firing.is_none() {
            rotations[self.torso] = Mat4::from_rotation_y(sway * 0.12);
            rotations[self.sensor] = Mat4::from_rotation_y(idle_scan * 0.12);
        }
        for (leg, phase) in self
            .legs
            .iter()
            .zip([animation.stride, animation.stride + PI])
        {
            let hip = phase.sin() * 0.32 * animation.gait_weight;
            let knee = (phase.cos() * 0.5 + 0.5) * 0.36 * animation.gait_weight;
            rotations[leg.hip] = Mat4::from_rotation_x(hip);
            rotations[leg.knee] = Mat4::from_rotation_x(knee);
            rotations[leg.ankle] = Mat4::from_rotation_x(-hip - knee);
        }
        let transforms = mech::transforms(&self.rig.bones, Mat4::IDENTITY, &rotations);
        let lowest = self
            .legs
            .iter()
            .flat_map(|leg| {
                leg.foot_sole
                    .map(|point| transforms[leg.ankle].transform_point3(point).y)
            })
            .fold(f32::INFINITY, f32::min);
        (transforms, (-lowest).clamp(-0.22, 0.22))
    }
}

impl Arm {
    fn register(
        ctx: &GpuContext,
        renderer: &mut GpuRenderer,
        weapon: MechWeapon,
        source: &'static [u8],
    ) -> Self {
        let joints = mech::load(source);
        Self {
            weapon,
            rig: Rig::register(ctx, renderer, &format!("mech_{weapon:?}"), &joints),
            upper: joint(&joints, "arm"),
            elbow: joint(&joints, "arm_elbow"),
            wrist: joints.iter().position(|joint| joint.name == "arm_wrist"),
            barrel: joints
                .iter()
                .position(|joint| joint.name == "arm_barrel_spin"),
            locators: joints
                .iter()
                .enumerate()
                .filter(|(_, joint)| {
                    joint.name.starts_with("arm_muzzle") || joint.name == "arm_strike"
                })
                .map(|(index, _)| index)
                .collect(),
        }
    }

    fn pose(
        &self,
        mount: Mat4,
        slot: usize,
        animation: &Animation,
    ) -> ([Mat4; MAX_JOINTS], Option<Mat4>) {
        let mut rotations = [Mat4::IDENTITY; MAX_JOINTS];
        let firing = animation.firing == Some(slot);
        let attack = (1.0 - animation.attack_time * 5.5).clamp(0.0, 1.0);
        if firing {
            let upper = match self.weapon {
                MechWeapon::PowerFist => -0.60 * attack,
                MechWeapon::RocketLauncher => -0.13 * attack,
                MechWeapon::Gatling | MechWeapon::Flamethrower => -0.05 * attack,
            };
            rotations[self.upper] = Mat4::from_rotation_x(upper);
            if let Some(wrist) = self.wrist {
                rotations[self.elbow] = Mat4::from_rotation_x(-0.72 * attack);
                rotations[wrist] = Mat4::from_rotation_x(0.26 * attack);
            }
        } else {
            let sign = if slot == 0 { 1.0 } else { -1.0 };
            rotations[self.elbow] =
                Mat4::from_rotation_x(sign * animation.stride.sin() * animation.gait_weight * 0.08);
        }
        if let Some(barrel) = self.barrel {
            rotations[barrel] = Mat4::from_rotation_z(animation.barrel_rotation);
        }
        let transforms = mech::transforms(&self.rig.bones, mount, &rotations);
        let attack_locator = firing.then(|| {
            let locator = self.locators[animation.rocket_tube % self.locators.len()];
            transforms[locator]
        });
        (transforms, attack_locator)
    }
}

impl Animation {
    fn advance(&mut self, view: MechView, dt: f32) {
        let speed = view.velocity.length();
        self.stride = (self.stride + speed * dt * 5.0).rem_euclid(TAU);
        let target = (speed / 2.0).clamp(0.0, 1.0);
        self.gait_weight += (target - self.gait_weight) * (1.0 - (-dt * 12.0).exp());
        if view.firing != self.firing {
            self.attack_time = 0.0;
            if view
                .firing
                .is_some_and(|slot| view.weapons[slot] == MechWeapon::RocketLauncher)
            {
                self.rocket_tube = (self.rocket_tube + 1) % 4;
            }
        } else {
            self.attack_time += dt;
        }
        self.firing = view.firing;
        if self
            .firing
            .is_some_and(|slot| view.weapons[slot] == MechWeapon::Gatling)
        {
            self.barrel_rotation = (self.barrel_rotation + dt * 42.0).rem_euclid(TAU);
        }
    }
}

impl MechPresentation {
    pub(super) fn register(ctx: &GpuContext, renderer: &mut GpuRenderer) -> Self {
        Self {
            chassis: Chassis::register(ctx, renderer),
            arms: mech::WEAPONS.map(|(weapon, data)| Arm::register(ctx, renderer, weapon, data)),
            animations: BTreeMap::new(),
            effects: MeshBuilder::new(),
            muzzles: Vec::new(),
            last_tick: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.animations.clear();
        self.last_tick = 0;
    }

    pub(super) fn prepare(&mut self, game: &ActionGame, camera: &CameraFrame) {
        let tick = game.tick_count();
        let dt = (tick.saturating_sub(self.last_tick).min(6) as f32)
            / zombiebox_core::ACTION_TICKS_PER_SECOND as f32;
        self.last_tick = tick;
        let walkers = game.mech_views();
        self.animations
            .retain(|id, _| walkers.iter().any(|view| view.id == *id));
        for rig in std::iter::once(&mut self.chassis.rig)
            .chain(self.arms.iter_mut().map(|arm| &mut arm.rig))
        {
            for part in &mut rig.parts {
                part.instances.clear();
            }
        }
        self.effects.as_mesh_mut().clear();
        self.muzzles.clear();
        for view in walkers {
            let animation = self.animations.entry(view.id).or_default();
            animation.advance(view, dt);
            let origin = Vec3::new(view.pose.position.x, view.base_z, view.pose.position.y);
            let bounds = RenderAabb::new(
                origin + Vec3::new(-2.6, -0.25, -2.6),
                origin + Vec3::new(2.6, 3.4, 2.6),
            );
            if !camera.frustum.intersects_aabb(bounds)
                || ![1.6, 2.5].into_iter().any(|height| {
                    point_has_line_of_sight(game, render_to_sim_point(origin + Vec3::Y * height))
                })
            {
                continue;
            }
            let heading = view.pose.facing.x.atan2(view.pose.facing.y);
            let idle_scan = ((tick % 720) as f32 * TAU / 720.0 + (view.id & 7) as f32).sin();
            let (body, lift) = self.chassis.pose(animation, idle_scan);
            let root =
                Mat4::from_translation(origin + Vec3::Y * lift) * Mat4::from_rotation_y(heading);
            self.chassis.rig.draw(&body, root);
            for (slot, weapon) in view.weapons.into_iter().enumerate() {
                let arm = self
                    .arms
                    .iter_mut()
                    .find(|arm| arm.weapon == weapon)
                    .unwrap();
                let (arm_pose, attack_locator) =
                    arm.pose(body[self.chassis.sockets[slot]], slot, animation);
                arm.rig.draw(&arm_pose, root);
                if let Some(locator) = attack_locator {
                    let world = root * locator;
                    self.muzzles.push((
                        view.id,
                        MuzzlePose {
                            pos: render_to_sim_point(world.transform_point3(Vec3::ZERO)),
                            forward: render_to_sim_vec(world.transform_vector3(Vec3::Z)),
                            is_first_person: false,
                        },
                    ));
                    active_flash(&mut self.effects, weapon, world, animation.attack_time);
                }
            }
        }
    }

    pub(super) fn batches(&self) -> impl Iterator<Item = InstanceBatch<'_>> {
        std::iter::once(&self.chassis.rig)
            .chain(self.arms.iter().map(|arm| &arm.rig))
            .flat_map(|rig| &rig.parts)
            .filter(|part| !part.instances.is_empty())
            .map(|part| InstanceBatch {
                mesh: part.prototype,
                instances: &part.instances,
            })
    }

    pub(super) fn append_effects(&self, effects: &mut MeshBuffer) {
        effects.append(self.effects.as_mesh());
    }
}

fn active_flash(builder: &mut MeshBuilder, weapon: MechWeapon, locator: Mat4, time: f32) {
    let (radius, length, color) = match weapon {
        MechWeapon::PowerFist if time < 0.065 => (0.14, 0.32, [0.65, 0.82, 1.0, 1.0]),
        MechWeapon::Gatling if (time * 44.0) as u32 % 2 == 0 => {
            (0.13, 0.64, [1.0, 0.75, 0.24, 1.0])
        }
        MechWeapon::RocketLauncher if time < 0.095 => (0.24, 0.85, [1.0, 0.55, 0.12, 1.0]),
        MechWeapon::Flamethrower => (0.13, 0.35, [1.0, 0.45, 0.06, 1.0]),
        _ => return,
    };
    let first_vertex = builder.as_mesh().vertices.len();
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_flags(MaterialFlags::UNLIT);
    // Cones are authored along +Y. The GLB weapon locator's +Z is forward.
    emit_cone(builder, Vec3::ZERO, radius, length, 5, true, color, meta);
    emit_cone(
        builder,
        Vec3::Y * 0.02,
        radius * 0.56,
        length * 0.68,
        4,
        true,
        [1.0, 0.94, 0.72, 1.0],
        meta,
    );
    let transform = locator * Mat4::from_rotation_x(FRAC_PI_2);
    for vertex in &mut builder.as_mesh_mut().vertices[first_vertex..] {
        vertex.position = transform
            .transform_point3(Vec3::from_array(vertex.position))
            .to_array();
        vertex.normal = transform
            .transform_vector3(Vec3::from_array(vertex.normal))
            .to_array();
    }
}
