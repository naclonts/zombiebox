//! Fixed-tick motorcycle handling and terrain response.

use std::f32::consts::TAU;

use crate::spatial::{
    Aabb3, BodyShape, BodyState, MotionState, MoveParams, SpatialWorld, SupportId, Vec2, Vec3,
    move_kinematic_with_horizontal_vel, support_normal_at,
};

use super::MotorcyclePhase;

/// World units per second converted to displayed miles per hour.
pub(crate) const MPH_PER_UNIT_PER_SECOND: f32 = 2.24;

/// Conservative bike footprint used by the shared kinematic solver.
pub(crate) const MOTORCYCLE_SHAPE: BodyShape = BodyShape::new(0.36, 0.92);

/// Speed below which a bike counts as stopped for phase changes and a clean dismount.
pub(crate) const MOTORCYCLE_STOP_SPEED: f32 = 0.28;

/// Sanitized rider controls. Values are finite and clamped by [`sanitize`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MotorcycleInput {
    /// Steering in `[-1, 1]`, positive is rider-right. Bikes lean into the turn at speed.
    pub steer: f32,
    /// Throttle in `[0, 1]`.
    pub throttle: f32,
    /// Brake in `[0, 1]`. Holding it at rest pushes the bike backward at walking pace.
    pub brake: f32,
    /// Optional rider weight shift in `[-1, 1]`, positive is rider-right.
    pub lean: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotorcycleCrashKind {
    LowSpeedTip,
    HighSpeedEjection,
}

impl MotorcycleInput {
    pub(crate) fn sanitized(self) -> Self {
        fn unit(v: f32) -> f32 {
            if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        }
        fn positive(v: f32) -> f32 {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
        Self {
            steer: unit(self.steer),
            throttle: positive(self.throttle),
            brake: positive(self.brake),
            lean: unit(self.lean),
        }
    }
}

/// Tunable handling curves for the prototype cruiser.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MotorcycleTuning {
    pub max_speed: f32,
    pub throttle_accel: f32,
    pub brake_decel: f32,
    pub reverse_accel: f32,
    pub reverse_max_speed: f32,
    pub rolling_resistance: f32,
    pub aero_drag: f32,
    pub wheelbase: f32,
    pub low_speed_steer: f32,
    pub high_speed_steer: f32,
    pub steer_response: f32,
    pub lean_response: f32,
    pub max_lean: f32,
    pub support_step_up: f32,
    pub support_step_down: f32,
    pub max_slope: f32,
}

impl Default for MotorcycleTuning {
    fn default() -> Self {
        Self {
            // ~90 mph at the top of the prototype range.
            max_speed: 90.0 / MPH_PER_UNIT_PER_SECOND,
            throttle_accel: 7.2,
            brake_decel: 14.0,
            // A walking-pace push backward; the rider's legs provide this instead of the engine.
            reverse_accel: 2.0,
            reverse_max_speed: 0.92,
            rolling_resistance: 0.55,
            aero_drag: 0.055,
            wheelbase: 1.50,
            low_speed_steer: 0.62,
            high_speed_steer: 0.13,
            steer_response: 13.0,
            lean_response: 5.5,
            max_lean: 0.62,
            support_step_up: 0.28,
            support_step_down: 0.42,
            max_slope: 1.35,
        }
    }
}

/// Read-only infected candidate considered for a bike impact.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VehicleContactBody {
    pub id: u64,
    pub bounds: Aabb3,
}

/// Contact report produced by one fixed motorcycle tick.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct MotorcycleStep {
    pub contact_target: Option<u64>,
    pub contact_point: Vec3,
    pub contact_normal: Vec3,
    pub pre_impact_speed: f32,
    /// Closing speed normal to the surface and bike damage from a hard landing.
    pub landing_impact: Option<(f32, u8)>,
    pub wipeout: Option<MotorcycleWipeout>,
    pub impact: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MotorcycleWipeout {
    LowSpeedTip,
    HighSpeedEjection,
}

impl From<MotorcycleWipeout> for MotorcycleCrashKind {
    fn from(value: MotorcycleWipeout) -> Self {
        match value {
            MotorcycleWipeout::LowSpeedTip => Self::LowSpeedTip,
            MotorcycleWipeout::HighSpeedEjection => Self::HighSpeedEjection,
        }
    }
}

/// Authoritative per-bike simulation state.
pub(crate) struct MotorcycleState {
    pub body: BodyState,
    pub phase: MotorcyclePhase,
    /// `0..=100`; zero disables powered motion.
    pub condition: u8,
    pub steer_angle: f32,
    pub rider_lean: f32,
    pub traction_use: f32,
    last_throttle: f32,
    wheel_travel: f32,
    tip_ticks: u16,
    launch_cooldown: u8,
    pub recovery_ticks: u16,
    contact_cooldown: u8,
    contact_latched: bool,
}

impl MotorcycleState {
    pub(crate) fn parked(body: BodyState) -> Self {
        Self {
            body,
            phase: MotorcyclePhase::Parked,
            condition: 100,
            steer_angle: 0.0,
            rider_lean: 0.0,
            traction_use: 0.0,
            last_throttle: 0.0,
            wheel_travel: 0.0,
            tip_ticks: 0,
            launch_cooldown: 0,
            recovery_ticks: 0,
            contact_cooldown: 0,
            contact_latched: false,
        }
    }

    #[inline]
    pub(crate) fn speed(&self) -> f32 {
        self.body.velocity.xy().length()
    }

    #[inline]
    pub(crate) fn is_operable(&self) -> bool {
        self.condition > 0
    }

    #[inline]
    pub(crate) fn is_stopped(&self) -> bool {
        self.speed() <= MOTORCYCLE_STOP_SPEED
    }

    pub(crate) fn speed_mph_x10(&self) -> u16 {
        (self.speed() * MPH_PER_UNIT_PER_SECOND * 10.0)
            .round()
            .clamp(0.0, u16::MAX as f32) as u16
    }

    pub(crate) fn engine_load(&self) -> u8 {
        (self.last_throttle * 100.0).round().clamp(0.0, 100.0) as u8
    }

    pub(crate) fn set_parked(&mut self) {
        self.body.velocity = Vec3::ZERO;
        self.phase = MotorcyclePhase::Parked;
        self.steer_angle = 0.0;
        self.rider_lean = 0.0;
        self.traction_use = 0.0;
        self.last_throttle = 0.0;
        self.tip_ticks = 0;
    }

    /// Takes over a bike that may already be rolling or skidding.
    ///
    /// Momentum is deliberately preserved so a survivor can catch a moving
    /// motorcycle; only the unused rider inputs and crash timers are cleared.
    pub(crate) fn begin_ride(&mut self) {
        self.steer_angle = 0.0;
        self.rider_lean = 0.0;
        self.traction_use = 0.0;
        self.last_throttle = 0.0;
        self.tip_ticks = 0;
        self.recovery_ticks = 0;
        self.contact_cooldown = 0;
        self.contact_latched = false;
        self.body.pitch = 0.0;
        self.body.roll = 0.0;
        self.phase = if self.is_stopped() {
            MotorcyclePhase::Parked
        } else {
            MotorcyclePhase::Rolling
        };
    }

    /// Releases the rider while leaving the bike's momentum intact.
    pub(crate) fn release_rider(&mut self) {
        self.begin_ride();
    }
}

/// Advances one motorcycle by one fixed `DT` step.
///
/// `input == None` advances an unmanned coast/skid; a mounted bike must pass
/// sanitized neutral input instead when the client sample is missing.
pub(crate) fn step_motorcycle(
    bike: &mut MotorcycleState,
    input: Option<MotorcycleInput>,
    world: &dyn SpatialWorld,
    contacts: &[VehicleContactBody],
    tuning: &MotorcycleTuning,
) -> MotorcycleStep {
    let dt = crate::action::DT;
    let pre_impact_speed = bike.speed();
    let condition_before = bike.condition;
    let travel_before = bike.body.position;
    bike.recovery_ticks = bike.recovery_ticks.saturating_sub(1);
    bike.contact_cooldown = bike.contact_cooldown.saturating_sub(1);
    bike.launch_cooldown = bike.launch_cooldown.saturating_sub(1);
    let mounted = input.is_some();
    let powered = mounted && bike.is_operable() && bike.recovery_ticks == 0;
    let input = if powered {
        input.unwrap_or_default().sanitized()
    } else {
        MotorcycleInput::default()
    };
    let grounded = bike.body.motion.is_grounded();

    let speed = bike.speed();
    let speed_t = (speed / tuning.max_speed).clamp(0.0, 1.0);
    let steer_limit =
        tuning.low_speed_steer + (tuning.high_speed_steer - tuning.low_speed_steer) * speed_t;
    let steer_response = tuning.steer_response * (1.0 - 0.4 * speed_t);
    bike.steer_angle +=
        (input.steer * steer_limit - bike.steer_angle) * (1.0 - (-steer_response * dt).exp());
    let steer = (bike.steer_angle / steer_limit).clamp(-1.0, 1.0);
    bike.last_throttle = input.throttle;

    let mut velocity = bike.body.velocity.xy();
    let heading = bike.body.facing_xy();

    // Use the contact surface so a bridge rides flat even over sloping riverbed terrain.
    let slope_accel = if grounded {
        let normal = support_normal_at(
            world,
            bike.body.position.xy(),
            bike.body.motion.support(),
            0,
        );
        normal.xy() * (4.5 * normal.z)
    } else {
        Vec2::ZERO
    };

    if powered && grounded {
        if input.throttle > 0.0 {
            let uphill_load = (-heading.dot(slope_accel)).max(0.0);
            let drive = tuning.throttle_accel + uphill_load * 0.55 * (1.0 - speed_t);
            velocity += heading * (drive * input.throttle * dt);
        }
        if input.brake > 0.0 {
            let forward_speed = velocity.dot(heading);
            let at_rest = velocity.length() <= MOTORCYCLE_STOP_SPEED;
            if input.throttle <= 0.001 && (forward_speed < 0.0 || at_rest) {
                // Once stopped, holding brake becomes a walking-pace leg push.
                velocity -= heading * (tuning.reverse_accel * input.brake * dt);
            } else {
                velocity = decelerate(velocity, tuning.brake_decel * input.brake * dt);
            }
        }
    }

    // Apply slope gravity when moving or rolling unbraked.
    let holding_brake = input.brake > 0.0 && velocity.length() <= MOTORCYCLE_STOP_SPEED;
    if bike.phase != MotorcyclePhase::Parked && !holding_brake {
        velocity += slope_accel * dt;
    }

    if grounded {
        // Forward drive and leg-powered reverse have independent caps. Coasting
        // downhill allows a small speed boost beyond the nominal engine cap.
        let forward_speed = velocity.dot(heading);
        let top_speed = if forward_speed < 0.0 {
            tuning.reverse_max_speed
        } else {
            tuning.max_speed + heading.dot(slope_accel).max(0.0) * 0.35
        };
        let speed = velocity.length();
        if speed > top_speed {
            velocity *= top_speed / speed;
        }
        let slide_drag = if bike.phase == MotorcyclePhase::Skidding {
            2.0
        } else {
            0.0
        };
        let drag = tuning.aero_drag * speed + tuning.rolling_resistance + slide_drag;
        velocity = decelerate(velocity, drag * dt);
    }

    let current_speed = velocity.length();
    const LOW_SPEED_MPH: f32 = 8.0;
    const ROAD_STEERING_MPH: f32 = 19.0;
    let speed_mph = current_speed * MPH_PER_UNIT_PER_SECOND;
    let forward_speed = velocity.dot(heading);
    // Blend from direct low-speed steering to speed-limited cornering with automatic lean.
    let blend = smoothstep((speed_mph - LOW_SPEED_MPH) / (ROAD_STEERING_MPH - LOW_SPEED_MPH));
    let turn = (steer + input.lean * 0.55).clamp(-1.0, 1.0);
    let lean = if grounded && forward_speed < 0.0 {
        input.lean
    } else {
        (steer * blend + input.lean * (1.0 - 0.6 * blend)).clamp(-1.0, 1.0)
    };
    if !matches!(
        bike.phase,
        MotorcyclePhase::Tipped | MotorcyclePhase::Skidding
    ) {
        bike.rider_lean = approach(
            bike.rider_lean,
            lean * tuning.max_lean,
            tuning.lean_response * dt,
        );
    }

    bike.traction_use = 0.0;
    if grounded && current_speed > 0.02 && bike.phase != MotorcyclePhase::Skidding {
        let bicycle_yaw = forward_speed * bike.steer_angle.tan() / tuning.wheelbase;
        let yaw_rate = if forward_speed < 0.0 {
            bicycle_yaw
        } else {
            let road_yaw = turn * 13.0 / (current_speed + 3.0);
            bicycle_yaw * (1.0 - blend) + road_yaw * blend
        };
        bike.body.heading = wrap_angle(bike.body.heading + yaw_rate * dt);
        let heading = bike.body.facing_xy();
        let right = Vec2::new(-heading.y, heading.x);
        let lateral = velocity.dot(right);
        bike.traction_use = (current_speed * yaw_rate.abs() / 13.8).min(1.0);
        let grip_response = 16.0 - 5.0 * bike.traction_use;
        velocity -= right * (lateral * (1.0 - (-grip_response * dt).exp()));
    } else if !grounded {
        // Limited pose adjustment in the air. Travel keeps its takeoff momentum.
        bike.body.heading = wrap_angle(bike.body.heading + turn * 0.35 * dt);
    }

    // Low-speed regime (~0-8 mph): Track speed-dependent maximum safe lean angle.
    // At near-zero speed, any significant sustained lean causes a tip.
    // At ~2 mph, safe lean is small; by ~8 mph centripetal force balances full max lean.
    let max_safe_lean = if speed_mph >= LOW_SPEED_MPH {
        tuning.max_lean + 0.1
    } else {
        let t_lean = (speed_mph / LOW_SPEED_MPH).clamp(0.0, 1.0);
        0.15 + (tuning.max_lean - 0.15) * t_lean
    };

    let unsafe_lean = grounded
        && powered
        && (input.lean.abs() * tuning.max_lean > max_safe_lean
            || (speed_mph < 2.5 && input.lean.abs() > 0.6));

    if unsafe_lean {
        bike.tip_ticks = bike.tip_ticks.saturating_add(1);
    } else {
        bike.tip_ticks = bike.tip_ticks.saturating_sub(1);
    }
    if bike.tip_ticks >= 9
        && matches!(
            bike.phase,
            MotorcyclePhase::Parked | MotorcyclePhase::Rolling
        )
    {
        bike.phase = MotorcyclePhase::Tipped;
        bike.condition = bike.condition.saturating_sub(5);
        bike.recovery_ticks = 45;
        bike.body.velocity = velocity.extend(0.0);
        bike.body.roll = if bike.rider_lean.abs() > 0.05 {
            bike.rider_lean.signum() * 1.2
        } else {
            1.2
        };
        return MotorcycleStep {
            contact_point: bike.body.position,
            contact_normal: Vec3::Z,
            pre_impact_speed,
            wipeout: Some(MotorcycleWipeout::LowSpeedTip),
            ..MotorcycleStep::default()
        };
    }
    bike.body.roll = bike.rider_lean;
    if mounted
        && bike.launch_cooldown == 0
        && bike.body.motion == MotionState::Grounded(SupportId::Terrain)
        && let Some(launch_speed) =
            crest_launch_speed(world, bike.body.position.xy(), velocity, forward_speed)
    {
        bike.body.velocity.z = launch_speed;
        bike.body.pitch = (launch_speed / current_speed).atan().min(0.45);
    }

    let params = MoveParams {
        max_step_up: tuning.support_step_up,
        max_step_down: tuning.support_step_down,
        max_walkable_slope: tuning.max_slope,
        can_vault_broken_windows: false,
        avoid_water: true,
        doorway_assist: false,
        gravity: 17.0,
        ..MoveParams::default()
    };
    let moved = move_kinematic_with_horizontal_vel(
        world,
        MOTORCYCLE_SHAPE,
        bike.body,
        velocity,
        dt,
        &params,
    );
    bike.body = moved.state;
    let solid_impact_speed = if moved.blocked_xy && !moved.hit_colliders.is_empty() {
        (velocity - bike.body.velocity.xy()).length()
    } else {
        0.0
    };
    let landing_speed = if moved.landed_impact_speed > 0.0 && bike.body.motion.is_grounded() {
        bike.launch_cooldown = 24;
        let normal = support_normal_at(
            world,
            bike.body.position.xy(),
            bike.body.motion.support(),
            0,
        );
        (-normal.dot(bike.body.velocity.xy().extend(-moved.landed_impact_speed))).max(0.0)
    } else {
        0.0
    };
    let mut hit_target = None;
    for contact in contacts {
        let p = bike.body.position;
        if p.z >= contact.bounds.min.z - 0.25 && p.z <= contact.bounds.max.z + 0.25 {
            let nearest = Vec2::new(
                p.x.clamp(contact.bounds.min.x, contact.bounds.max.x),
                p.y.clamp(contact.bounds.min.y, contact.bounds.max.y),
            );
            if p.xy().distance(nearest) <= MOTORCYCLE_SHAPE.radius + 0.12 {
                hit_target = Some(hit_target.map_or(contact.id, |id: u64| id.min(contact.id)));
            }
        }
    }
    let in_contact = hit_target.is_some() || moved.blocked_xy;
    let new_contact = in_contact && !bike.contact_latched && bike.contact_cooldown == 0;
    bike.contact_latched = in_contact;
    let mut impact = false;
    if hit_target.is_some() {
        bike.body.velocity.x *= 0.48;
        bike.body.velocity.y *= 0.48;
        if new_contact {
            impact = pre_impact_speed > 1.0;
            bike.condition = bike
                .condition
                .saturating_sub((pre_impact_speed * 0.45).round().clamp(1.0, 14.0) as u8);
            bike.contact_cooldown = 14;
        } else {
            hit_target = None;
        }
    }
    if moved.blocked_xy {
        bike.body.velocity.x *= 0.24;
        bike.body.velocity.y *= 0.24;
        if new_contact && pre_impact_speed > 1.0 && hit_target.is_none() {
            impact = true;
            bike.condition = bike
                .condition
                .saturating_sub((pre_impact_speed * 0.8).round().clamp(1.0, 18.0) as u8);
            bike.contact_cooldown = 14;
        }
    }
    const HARD_LANDING_SPEED: f32 = 10.0;
    let landing_impact = if landing_speed >= HARD_LANDING_SPEED {
        let damage = ((landing_speed - HARD_LANDING_SPEED) * 2.5 + 3.0)
            .round()
            .min(22.0) as u8;
        bike.condition = bike.condition.saturating_sub(damage);
        bike.body.velocity.x *= 0.75;
        bike.body.velocity.y *= 0.75;
        Some((landing_speed, damage))
    } else {
        None
    };
    let mut wipeout = None;
    if mounted
        && condition_before > 0
        && (bike.condition == 0
            || (new_contact && solid_impact_speed >= 12.0)
            || landing_speed >= 14.0)
    {
        bike.phase = MotorcyclePhase::Skidding;
        bike.recovery_ticks = 70;
        bike.last_throttle = 0.0;
        wipeout = Some(MotorcycleWipeout::HighSpeedEjection);
    }
    if !bike.body.motion.is_grounded() {
        let flight_angle = bike.body.velocity.z.atan2(bike.speed().max(1.0));
        bike.body.pitch = approach(bike.body.pitch, flight_angle.clamp(-0.55, 0.45), 2.3 * dt);
    } else {
        bike.body.pitch = 0.0;
    }
    bike.wheel_travel += (bike.body.position - travel_before).xy().length();

    let now_speed = bike.speed();
    if matches!(
        bike.phase,
        MotorcyclePhase::Skidding | MotorcyclePhase::Tipped
    ) {
        if now_speed <= MOTORCYCLE_STOP_SPEED && bike.body.motion.is_grounded() {
            bike.phase = MotorcyclePhase::Tipped;
            bike.body.velocity = Vec3::ZERO;
        }
    } else {
        bike.phase = if now_speed <= MOTORCYCLE_STOP_SPEED && bike.body.motion.is_grounded() {
            MotorcyclePhase::Parked
        } else {
            MotorcyclePhase::Rolling
        };
    }

    MotorcycleStep {
        contact_target: hit_target,
        contact_point: bike.body.position,
        contact_normal: Vec3::Z,
        pre_impact_speed,
        landing_impact,
        wipeout,
        impact,
    }
}

/// Estimate the ramp lip over roughly one wheelbase, ignoring triangle seams
/// on a constant climb. Small rolls in the ground stay in suspension travel.
fn crest_launch_speed(
    world: &dyn SpatialWorld,
    xy: Vec2,
    velocity: Vec2,
    forward_speed: f32,
) -> Option<f32> {
    if forward_speed < 8.5 {
        return None;
    }
    let direction = velocity.normalized();
    let offset = direction * 0.7;
    let before = world.terrain_at(xy - offset)?;
    let center = world.terrain_at(xy)?;
    let ahead = world.terrain_at(xy + offset)?;
    if ahead.water_z.is_some_and(|water| water > ahead.z + 0.05) {
        return None;
    }
    let incoming_rise = center.z - before.z;
    let outgoing_rise = ahead.z - center.z;
    let crest = incoming_rise >= 0.08 && incoming_rise - outgoing_rise >= 0.12;
    let ledge = incoming_rise >= -0.07 && outgoing_rise <= -0.30;
    if !crest && !ledge {
        return None;
    }
    let at_lip = (-center.normal.xy().dot(direction) / center.normal.z.max(0.01)).max(0.0);
    let launch_speed = velocity.length() * at_lip.max(incoming_rise / 0.7) + 0.6;
    Some(launch_speed.clamp(2.8, 10.0))
}

fn smoothstep(value: f32) -> f32 {
    let t = value.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn approach(current: f32, target: f32, max_delta: f32) -> f32 {
    let delta = (target - current).clamp(-max_delta, max_delta);
    current + delta
}

fn decelerate(velocity: Vec2, amount: f32) -> Vec2 {
    let speed = velocity.length();
    if speed <= amount {
        Vec2::ZERO
    } else {
        velocity * ((speed - amount) / speed)
    }
}

fn wrap_angle(angle: f32) -> f32 {
    let mut a = angle % TAU;
    if a > std::f32::consts::PI {
        a -= TAU;
    } else if a < -std::f32::consts::PI {
        a += TAU;
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spatial::{
        Collider, ColliderKind, SupportId, SupportSurface, TerrainSample, TerrainTriangle,
    };
    use crate::{Material, Position, Surface, Tile3D};

    struct TestWorld {
        z: f32,
        water_z: Option<f32>,
        supports: Vec<SupportSurface>,
        colliders: Vec<Collider>,
    }

    impl SpatialWorld for TestWorld {
        fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
            Some(TerrainSample {
                z: self.z,
                normal: Vec3::Z,
                tile: Position::new(xy.x.floor() as i32, xy.y.floor() as i32),
                water_z: self.water_z,
                triangle: TerrainTriangle::UpperLeft,
            })
        }

        fn supports_at(&self, _xy: Vec2, out: &mut Vec<SupportSurface>) {
            out.clear();
            out.extend_from_slice(&self.supports);
        }

        fn colliders_in(&self, bounds: Aabb3, out: &mut Vec<Collider>) {
            out.clear();
            out.extend(
                self.colliders
                    .iter()
                    .copied()
                    .filter(|c| c.bounds.intersects(bounds)),
            );
        }
    }

    fn support(
        id: SupportId,
        z: f32,
        walkable: bool,
        surface: Surface,
        water_z: Option<f32>,
    ) -> SupportSurface {
        SupportSurface {
            id,
            z,
            normal: Vec3::Z,
            walkable,
            is_stair: false,
            floor: 0,
            surface,
            water_z,
        }
    }

    struct TerrainProfile(fn(f32) -> (f32, f32));

    impl SpatialWorld for TerrainProfile {
        fn terrain_at(&self, xy: Vec2) -> Option<TerrainSample> {
            let (z, grade) = self.0(xy.x);
            Some(TerrainSample {
                z,
                normal: Vec3::new(-grade, 0.0, 1.0).normalized_or_up(),
                tile: Position::new(xy.x.floor() as i32, xy.y.floor() as i32),
                water_z: None,
                triangle: TerrainTriangle::UpperLeft,
            })
        }

        fn supports_at(&self, xy: Vec2, out: &mut Vec<SupportSurface>) {
            let terrain = self.terrain_at(xy).unwrap();
            out.clear();
            out.push(SupportSurface {
                normal: terrain.normal,
                ..support(SupportId::Terrain, terrain.z, true, Surface::Grass, None)
            });
        }

        fn colliders_in(&self, _bounds: Aabb3, out: &mut Vec<Collider>) {
            out.clear();
        }
    }

    fn bike_on_profile(world: &TerrainProfile, x: f32, speed: f32) -> MotorcycleState {
        let xy = Vec2::new(x, 0.0);
        let mut bike = MotorcycleState::parked(BodyState::from_pose_2d(
            xy,
            Vec2::new(1.0, 0.0),
            world.terrain_at(xy).unwrap().z,
            SupportId::Terrain,
        ));
        bike.body.velocity.x = speed;
        bike
    }

    #[test]
    fn throttle_climbs_a_continuous_steep_grade_from_rest() {
        let world = TerrainProfile(|x| (x * 1.04, 1.04));
        let mut bike = bike_on_profile(&world, 0.0, 0.0);
        let throttle = MotorcycleInput {
            throttle: 1.0,
            ..MotorcycleInput::default()
        };
        for _ in 0..90 {
            let step = step_motorcycle(
                &mut bike,
                Some(throttle),
                &world,
                &[],
                &MotorcycleTuning::default(),
            );
            assert!(bike.body.motion.is_grounded());
            assert!(!step.impact);
        }
        assert!(
            bike.body.position.x > 5.0,
            "bike climbed from rest: {:?}",
            bike.body
        );
        assert!(bike.body.position.z > 5.0);
        assert_eq!(bike.condition, 100);
    }

    #[test]
    fn full_lock_near_the_speed_cap_stays_planted_on_clear_ground() {
        let world = TerrainProfile(|_| (0.0, 0.0));
        let tuning = MotorcycleTuning::default();
        let mut bike = bike_on_profile(&world, 0.0, tuning.max_speed);
        for tick in 1..=120 {
            let input = MotorcycleInput {
                steer: (tick as f32 / 12.0).min(1.0),
                throttle: 1.0,
                ..MotorcycleInput::default()
            };
            let step = step_motorcycle(&mut bike, Some(input), &world, &[], &tuning);
            assert!(step.wipeout.is_none());
        }
        assert_eq!(bike.condition, 100);
        assert!(bike.body.motion.is_grounded());
        assert!(bike.body.heading > 0.5);
        assert!(bike.traction_use > 0.85);
    }

    #[test]
    fn rolling_over_a_crest_at_speed_launches_and_lands_without_damage() {
        let world = TerrainProfile(|x| {
            if x < 0.0 {
                (x * 0.30, 0.30)
            } else {
                (-x * 0.15, -0.15)
            }
        });
        let tuning = MotorcycleTuning::default();
        for speed in [3.0, 16.0] {
            let mut bike = bike_on_profile(&world, -0.6, speed);
            let mut air_ticks = 0;
            let mut peak_clearance = 0.0_f32;
            for _ in 0..90 {
                let step = step_motorcycle(
                    &mut bike,
                    Some(MotorcycleInput::default()),
                    &world,
                    &[],
                    &tuning,
                );
                if !bike.body.motion.is_grounded() {
                    air_ticks += 1;
                    let ground = world.terrain_at(bike.body.position.xy()).unwrap().z;
                    peak_clearance = peak_clearance.max(bike.body.position.z - ground);
                }
                assert!(step.wipeout.is_none());
                assert!(step.landing_impact.is_none());
            }
            assert_eq!(bike.condition, 100);
            assert!(bike.body.motion.is_grounded());
            if speed > 10.0 {
                assert!(air_ticks > 12, "airtime: {air_ticks} ticks");
                assert!(peak_clearance > 0.5, "clearance: {peak_clearance}");
            } else {
                assert_eq!(air_ticks, 0);
            }
        }
    }

    #[test]
    fn hard_landings_damage_then_severe_landings_eject() {
        let world = TerrainProfile(|_| (0.0, 0.0));
        let tuning = MotorcycleTuning::default();
        for fall_speed in [11.0, 16.0] {
            let mut bike = bike_on_profile(&world, 0.0, 9.0);
            bike.body.position.z = 0.12;
            bike.body.motion = MotionState::Airborne;
            bike.body.velocity.z = -fall_speed;
            let step = step_motorcycle(
                &mut bike,
                Some(MotorcycleInput::default()),
                &world,
                &[],
                &tuning,
            );
            assert!(bike.body.motion.is_grounded());
            assert!(step.landing_impact.is_some());
            assert!(
                !step.impact,
                "landing damage is separate from solid-object impacts"
            );
            assert!(bike.condition < 100);
            assert_eq!(step.wipeout.is_some(), fall_speed > 14.0);
        }
    }

    #[test]
    fn closer_solid_wall_prevents_contact_with_infected_behind_it() {
        let wall_tile = Tile3D::new(2, 0, 0);
        let world = TestWorld {
            z: 0.0,
            water_z: None,
            supports: vec![support(SupportId::Terrain, 0.0, true, Surface::Road, None)],
            colliders: vec![Collider {
                bounds: Aabb3::new(Vec3::new(1.5, -1.0, 0.0), Vec3::new(1.65, 1.0, 2.5)),
                kind: ColliderKind::Wall { tile: wall_tile },
                material: Material::BrickMasonry,
            }],
        };
        let mut bike = MotorcycleState::parked(BodyState::from_pose_2d(
            Vec2::new(1.0, 0.0),
            Vec2::new(1.0, 0.0),
            0.0,
            SupportId::Terrain,
        ));
        bike.body.velocity = Vec3::new(17.0, 0.0, 0.0);
        let infected = VehicleContactBody {
            id: 7,
            bounds: Aabb3::from_center_half_extents(
                Vec3::new(2.65, 0.0, 0.8),
                Vec3::new(0.25, 0.25, 0.8),
            ),
        };

        let result = step_motorcycle(
            &mut bike,
            Some(MotorcycleInput::default()),
            &world,
            &[infected],
            &MotorcycleTuning::default(),
        );

        assert!(result.impact, "bike should hit the nearer wall");
        assert_eq!(result.wipeout, Some(MotorcycleWipeout::HighSpeedEjection));
        assert_eq!(
            result.contact_target, None,
            "wall occludes the infected contact"
        );
        assert!(
            bike.body.position.x < 1.2,
            "sweep stops the bike before the wall: {:?}",
            bike.body.position
        );
    }

    #[test]
    fn holding_brake_at_a_stop_pushes_backward_at_walking_pace() {
        let world = TestWorld {
            z: 0.0,
            water_z: None,
            supports: vec![support(SupportId::Terrain, 0.0, true, Surface::Road, None)],
            colliders: Vec::new(),
        };
        let mut bike = MotorcycleState::parked(BodyState::from_pose_2d(
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0, 0.0),
            0.0,
            SupportId::Terrain,
        ));
        let tuning = MotorcycleTuning::default();
        let mut top_speed = 0.0_f32;

        for _ in 0..120 {
            let step = step_motorcycle(
                &mut bike,
                Some(MotorcycleInput {
                    brake: 1.0,
                    ..MotorcycleInput::default()
                }),
                &world,
                &[],
                &tuning,
            );
            assert!(step.wipeout.is_none());
            top_speed = top_speed.max(bike.speed());
        }

        assert!(
            bike.body.position.x < -0.8,
            "holding brake should push the bike backward: {:?}",
            bike.body.position
        );
        assert!(
            top_speed <= tuning.reverse_max_speed + 0.02,
            "reverse should stay at pushing pace: {top_speed}"
        );
        assert!((top_speed * MPH_PER_UNIT_PER_SECOND) < 2.5);
        assert_eq!(bike.condition, 100);
    }

    #[test]
    fn reverse_handlebar_steering_uses_bicycle_kinematics() {
        let world = TestWorld {
            z: 0.0,
            water_z: None,
            supports: vec![support(SupportId::Terrain, 0.0, true, Surface::Road, None)],
            colliders: Vec::new(),
        };
        let mut bike = MotorcycleState::parked(BodyState::from_pose_2d(
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0, 0.0),
            0.0,
            SupportId::Terrain,
        ));
        let tuning = MotorcycleTuning::default();

        for _ in 0..90 {
            let step = step_motorcycle(
                &mut bike,
                Some(MotorcycleInput {
                    steer: 1.0,
                    brake: 1.0,
                    ..MotorcycleInput::default()
                }),
                &world,
                &[],
                &tuning,
            );
            assert!(step.wipeout.is_none());
        }

        assert!(
            bike.body.heading < -0.2,
            "a right handlebar input should swing the nose left while backing: {}",
            bike.body.heading
        );
        assert!(bike.body.position.x < -0.4);
    }

    #[test]
    fn motorcycle_supports_bridge_deck_over_submerged_bed_and_stops_at_deep_water() {
        let bridge = Position::new(10, 10);
        let bridge_world = TestWorld {
            z: -2.0,
            water_z: Some(-0.1),
            supports: vec![
                support(SupportId::Terrain, -2.0, false, Surface::Water, Some(-0.1)),
                support(
                    SupportId::Bridge(bridge),
                    0.95,
                    true,
                    Surface::Bridge,
                    Some(-0.1),
                ),
            ],
            colliders: vec![Collider {
                bounds: Aabb3::new(Vec3::new(-5.0, -5.0, -2.0), Vec3::new(15.0, 15.0, -0.1)),
                kind: ColliderKind::WaterHazard { tile: bridge },
                material: Material::None,
            }],
        };
        let mut bridge_bike = MotorcycleState::parked(BodyState::from_pose_2d(
            Vec2::new(bridge.x as f32, bridge.y as f32),
            Vec2::new(1.0, 0.0),
            0.95,
            SupportId::Bridge(bridge),
        ));
        bridge_bike.body.velocity = Vec3::new(3.0, 0.0, 0.0);
        step_motorcycle(
            &mut bridge_bike,
            Some(MotorcycleInput::default()),
            &bridge_world,
            &[],
            &MotorcycleTuning::default(),
        );
        assert!((bridge_bike.body.position.z - 0.95).abs() < 0.02);
        assert_eq!(
            bridge_bike.body.motion,
            crate::spatial::MotionState::Grounded(SupportId::Bridge(bridge))
        );

        let water = Position::new(1, 0);
        let water_world = TestWorld {
            z: 0.0,
            water_z: Some(-0.1),
            supports: vec![support(SupportId::Terrain, 0.0, true, Surface::Road, None)],
            colliders: vec![Collider {
                bounds: Aabb3::new(Vec3::new(1.5, -2.0, -2.0), Vec3::new(3.0, 2.0, 1.8)),
                kind: ColliderKind::WaterHazard { tile: water },
                material: Material::None,
            }],
        };
        let mut water_bike = MotorcycleState::parked(BodyState::from_pose_2d(
            Vec2::new(0.9, 0.0),
            Vec2::new(1.0, 0.0),
            0.0,
            SupportId::Terrain,
        ));
        water_bike.body.velocity = Vec3::new(MotorcycleTuning::default().max_speed, 0.0, 0.0);
        let blocked = step_motorcycle(
            &mut water_bike,
            Some(MotorcycleInput::default()),
            &water_world,
            &[],
            &MotorcycleTuning::default(),
        );
        assert!(blocked.impact, "deep-water hazard should block the bike");
        assert!(
            water_bike.body.position.x < 1.2,
            "bike must remain on the dry side: {:?}",
            water_bike.body.position
        );
    }
}
