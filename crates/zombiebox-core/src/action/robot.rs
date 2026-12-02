//! Deterministic companion robot policy, navigation, and local threat memory.

use crate::spatial::{BodyShape, BodyState, Vec2, Vec3};
use crate::spatial::kinematics::BodyObstacle;

use super::actors::CombatTarget;
use super::ai::{self, Monster, Pathfinder};
use super::types::{CombatWorld, DT, MonsterId, MonsterKind, NoiseEvent, Pose, Tile3D, mix64};

use super::vehicles::MPH_PER_UNIT_PER_SECOND;

/// Matches the 70% visual scale used by the Spot presentation.
const ROBOT_SCALE: f32 = 0.7;
pub(super) const ROBOT_SHAPE: BodyShape = BodyShape::new(0.28 * ROBOT_SCALE, 0.58 * ROBOT_SCALE);
pub(super) const ROBOT_MAX_HEALTH: u8 = 6;
/// Top travel speed, in world units per second (60 mph).
const SPEED: f32 = 60.0 / MPH_PER_UNIT_PER_SECOND;
const RETURN_SPEED: f32 = SPEED;
const TURN_RATE: f32 = 6.0;
const ATTACK_RANGE: f32 = 0.88;
const ATTACK_WINDUP: u8 = 12;
const ATTACK_RECOVERY: u8 = 24;
const MEMORY_TICKS: u64 = 240;
const SCOUT_RADIUS: f32 = 1.1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum RobotMode {
    #[default]
    Defensive = 0,
    Offensive = 1,
    Stay = 2,
    Scout = 3,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum RobotBehavior {
    #[default]
    Idle = 0,
    Follow = 1,
    Patrol = 2,
    Investigate = 3,
    Intercept = 4,
    Pursue = 5,
    Attack = 6,
    Evade = 7,
    Return = 8,
    MoveTo = 9,
    Inactive = 10,
    ScoutBlocked = 11,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RobotCommand {
    Defensive,
    Offensive,
    Stay,
    Scout(Tile3D),
    Recall,
    Repair,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RobotView {
    pub pose: Pose,
    pub base_z: f32,
    pub velocity: Vec2,
    pub facing: Vec2,
    pub health: u8,
    pub active: bool,
    pub mode: RobotMode,
    pub behavior: RobotBehavior,
    pub scout_destination: Option<Tile3D>,
    pub scout_complete: bool,
    pub scout_blocked: bool,
    pub last_reported_threat: Option<Tile3D>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RobotAttackIntent {
    pub target: MonsterId,
    pub damage: u8,
    pub impulse: Vec2,
}

#[derive(Clone, Copy, Debug)]
struct Observation {
    tile: Tile3D,
    velocity: Vec2,
    seen_tick: u64,
    confidence: f32,
}

/// A single friendly robot companion. Policy state is intentionally separate from its mode.
#[derive(Clone, Debug)]
pub struct Robot {
    body: BodyState,
    pose: Pose,
    velocity: Vec2,
    health: u8,
    active: bool,
    mode: RobotMode,
    behavior: RobotBehavior,
    order_position: Option<Tile3D>,
    scout_destination: Option<Tile3D>,
    scout_complete: bool,
    scout_blocked: bool,
    last_reported_threat: Option<Tile3D>,
    memory: Vec<(MonsterId, Observation)>,
    patrol_goal: Option<Tile3D>,
    patrol_ticks: u16,
    attack_target: Option<MonsterId>,
    attack_ticks: u8,
    attack_cooldown: u8,
    hurt_impulse: Vec2,
    shock_ticks: u8,
    recalled: bool,
    path: Vec<Tile3D>,
    path_goal: Option<Tile3D>,
    repath_ticks: u8,
    terrain_version: u64,
    stair_cooldown: u8,
    noise_memory: Option<(Tile3D, u64, u8)>,
}

impl Robot {
    pub fn new(pose: Pose, body: BodyState) -> Self {
        Self {
            body,
            pose,
            velocity: Vec2::ZERO,
            health: ROBOT_MAX_HEALTH,
            active: true,
            mode: RobotMode::Defensive,
            behavior: RobotBehavior::Idle,
            order_position: None,
            scout_destination: None,
            scout_complete: false,
            scout_blocked: false,
            last_reported_threat: None,
            memory: Vec::new(),
            patrol_goal: None,
            patrol_ticks: 0,
            attack_target: None,
            attack_ticks: 0,
            attack_cooldown: 0,
            hurt_impulse: Vec2::ZERO,
            shock_ticks: 0,
            recalled: false,
            path: Vec::new(),
            path_goal: None,
            repath_ticks: 0,
            terrain_version: 0,
            stair_cooldown: 0,
            noise_memory: None,
        }
    }

    /// Construct a permanently disabled companion robot (used in scenarios without Spot).
    pub fn disabled(pose: Pose, body: BodyState) -> Self {
        Self {
            health: 0,
            active: false,
            behavior: RobotBehavior::Inactive,
            ..Self::new(pose, body)
        }
    }

    pub fn view(&self) -> RobotView {
        RobotView {
            pose: self.pose,
            base_z: self.body.position.z,
            velocity: self.velocity,
            facing: self.pose.facing,
            health: self.health,
            active: self.active,
            mode: self.mode,
            behavior: self.behavior,
            scout_destination: self.scout_destination,
            scout_complete: self.scout_complete,
            scout_blocked: self.scout_blocked,
            last_reported_threat: self.last_reported_threat,
        }
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
        if !active {
            self.velocity = Vec2::ZERO;
            self.behavior = RobotBehavior::Inactive;
            self.attack_target = None;
            self.attack_ticks = 0;
        }
    }

    pub fn command(&mut self, command: RobotCommand) {
        if command != RobotCommand::Repair {
            self.path.clear();
            self.path_goal = None;
            self.repath_ticks = 0;
            self.patrol_goal = None;
            self.patrol_ticks = u16::MAX;
        }
        match command {
            RobotCommand::Defensive => {
                self.mode = RobotMode::Defensive;
                self.order_position = None;
                self.scout_complete = false;
                self.scout_destination = None;
                self.scout_blocked = false;
                self.last_reported_threat = None;
                self.noise_memory = None;
                self.recalled = false;
            }
            RobotCommand::Offensive => {
                self.mode = RobotMode::Offensive;
                self.order_position = None;
                self.scout_complete = false;
                self.scout_destination = None;
                self.scout_blocked = false;
                self.last_reported_threat = None;
                self.noise_memory = None;
                self.recalled = false;
            }
            RobotCommand::Stay => {
                self.mode = RobotMode::Stay;
                self.order_position = Some(Tile3D::from_vec2(self.pose.position, self.pose.floor));
                self.scout_complete = false;
                self.recalled = false;
                self.scout_destination = None;
                self.scout_blocked = false;
                self.last_reported_threat = None;
                self.noise_memory = None;
            }
            RobotCommand::Scout(tile) => {
                self.mode = RobotMode::Scout;
                self.scout_destination = Some(tile);
                self.scout_complete = false;
                self.scout_blocked = false;
                self.order_position = Some(tile);
                self.recalled = false;
                self.last_reported_threat = None;
                self.noise_memory = None;
            }
            RobotCommand::Recall => {
                self.mode = RobotMode::Defensive;
                self.order_position = None;
                self.scout_complete = false;
                self.scout_destination = None;
                self.attack_target = None;
                self.attack_ticks = 0;
                self.recalled = true;
                self.scout_blocked = false;
                self.last_reported_threat = None;
                self.noise_memory = None;
            }
            RobotCommand::Repair => {
                self.health = self.health.saturating_add(3).min(ROBOT_MAX_HEALTH)
            }
        }
    }

    pub fn hurt(&mut self, amount: u8, impulse: Vec2) {
        if !self.active {
            return;
        }
        self.health = self.health.saturating_sub(amount);
        self.hurt_impulse += impulse;
        if self.health == 0 {
            self.velocity = Vec2::ZERO;
            self.behavior = RobotBehavior::Inactive;
        }
    }

    #[cfg(test)]
    pub(super) fn shock_remaining(&self) -> u8 {
        self.shock_ticks
    }

    pub(super) fn shock(&mut self) {
        self.shock_ticks = 60;
        self.velocity = Vec2::ZERO;
    }

    /// Advances policy and kinematics once. Attack intent is resolved by the action runtime.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        world: &dyn CombatWorld,
        pathfinder: &mut Pathfinder,
        player: Pose,
        player_body: BodyState,
        monsters: &[Monster],
        noises: &[NoiseEvent],
        seed: u64,
        tick: u64,
    ) -> Option<RobotAttackIntent> {
        self.step_with_bodies(world, pathfinder, player, player_body, monsters, noises, seed, tick, &[])
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step_with_bodies(
        &mut self,
        world: &dyn CombatWorld,
        pathfinder: &mut Pathfinder,
        player: Pose,
        player_body: BodyState,
        monsters: &[Monster],
        noises: &[NoiseEvent],
        seed: u64,
        tick: u64,
        humans: &[CombatTarget],
    ) -> Option<RobotAttackIntent> {
        if !self.active || self.health == 0 {
            self.behavior = RobotBehavior::Inactive;
            self.velocity = Vec2::ZERO;
            return None;
        }
        if self.shock_ticks > 0 {
            self.shock_ticks -= 1;
            self.velocity = Vec2::ZERO;
            self.behavior = RobotBehavior::Idle;
            return None;
        }
        self.attack_cooldown = self.attack_cooldown.saturating_sub(1);
        self.patrol_ticks = self.patrol_ticks.saturating_add(1);
        self.repath_ticks = self.repath_ticks.saturating_sub(1);
        self.stair_cooldown = self.stair_cooldown.saturating_sub(1);
        if let Some(noise) = noises
            .iter()
            .filter(|n| {
                n.priority >= 2
                    && ai::audible_noise(
                        world,
                        n,
                        self.body.position,
                        self.body.position + Vec3::new(0.0, 0.0, 0.48),
                    )
            })
            .max_by_key(|n| n.priority)
        {
            self.noise_memory = Some((
                Tile3D::from_vec2(noise.origin, noise.floor),
                tick,
                noise.priority,
            ));
        }
        if self
            .noise_memory
            .is_some_and(|(_, seen, _)| tick.saturating_sub(seen) > 120)
        {
            self.noise_memory = None;
        }
        if ai::perception_due(tick, mix64(seed) & 3) {
            self.remember_visible(world, monsters, player, tick);
        }

        // Complete committed windups unless the target has died or moved out of reach.
        if let Some(id) = self.attack_target {
            let emergency_bloater =
                monsters
                    .iter()
                    .find(|m| m.id == id && m.alive)
                    .is_some_and(|m| {
                        matches!(m.state, ai::AwarenessState::DyingSwell { fuse_ticks: 1.. })
                            && m.pos.distance(self.pose.position) < 3.0
                    });
            if emergency_bloater {
                self.attack_target = None;
                self.attack_ticks = 0;
                self.behavior = RobotBehavior::Evade;
            } else if self.attack_ticks > 0 {
                self.attack_ticks -= 1;
                self.behavior = RobotBehavior::Attack;
                self.velocity = Vec2::ZERO;
            } else {
                self.attack_target = None;
                self.attack_cooldown = ATTACK_RECOVERY;
                if let Some(enemy) = monsters.iter().find(|m| m.id == id && m.alive) {
                    let delta = enemy.pos - self.pose.position;
                    if enemy.floor == self.pose.floor
                        && (enemy.body.position.z - self.body.position.z).abs() <= 0.65
                        && delta.length() <= ATTACK_RANGE + 0.18
                        && self.has_los(world, enemy)
                    {
                        return Some(RobotAttackIntent {
                            target: id,
                            damage: 1,
                            impulse: delta.normalized() * 0.34,
                        });
                    }
                }
            }
        }

        if self.recalled
            && self.pose.floor == player.floor
            && self.pose.position.distance(player.position) <= 4.0
        {
            self.recalled = false;
        }
        let target = self.choose_target(monsters, player, player_body.velocity.xy(), tick);
        let close_danger = monsters
            .iter()
            .filter(|m| m.alive && m.floor == self.pose.floor)
            .filter(|m| {
                self.memory
                    .iter()
                    .any(|(id, o)| *id == m.id && tick.saturating_sub(o.seen_tick) <= 4)
            })
            .filter(|m| {
                (m.pos - self.pose.position).length() < 2.4
                    && (matches!(
                        m.state,
                        ai::AwarenessState::Attack {
                            phase: ai::AttackPhase::Windup,
                            ..
                        }
                    ) || matches!(m.state, ai::AwarenessState::DyingSwell { fuse_ticks: 1.. }))
            })
            .max_by(|a, b| {
                threat_score(a, player, player_body.velocity.xy()).total_cmp(&threat_score(
                    b,
                    player,
                    player_body.velocity.xy(),
                ))
            });

        let destination = if self.attack_target.is_some() {
            self.behavior = RobotBehavior::Attack;
            None
        } else {
            self.choose_destination(world, player, player_body.velocity.xy(), target, seed, tick)
        };

        if self.attack_target.is_none() && self.attack_cooldown == 0 && !self.recalled {
            if let Some(enemy) = target.filter(|e| {
                e.alive
                    && e.floor == self.pose.floor
                    && (e.pos - self.pose.position).length() <= ATTACK_RANGE
                    && (self.mode != RobotMode::Scout
                        || matches!(
                            e.state,
                            ai::AwarenessState::Attack {
                                phase: ai::AttackPhase::Windup,
                                ..
                            }
                        ))
                    && !matches!(e.state, ai::AwarenessState::DyingSwell { fuse_ticks: 1.. })
                    && self.has_los(world, e)
            }) {
                self.attack_target = Some(enemy.id);
                self.attack_ticks = ATTACK_WINDUP;
                self.behavior = RobotBehavior::Attack;
                self.velocity = Vec2::ZERO;
            }
        }

        let nearby = |at: Vec2| (at - self.pose.position).length_squared() <= 16.0;
        let mut obstacles = vec![BodyObstacle {
            foot: player_body.position,
            shape: super::PLAYER_SHAPE,
        }];
        obstacles.extend(monsters.iter()
            .filter(|monster| monster.is_alive() && nearby(monster.pos))
            .map(Monster::movement_obstacle));
        obstacles.extend(humans.iter().copied()
            .filter(|human| nearby(human.foot.xy()))
            .map(CombatTarget::movement_obstacle));
        let mut desired = Vec2::ZERO;
        if self.attack_target.is_none() {
            if let Some(destination) = destination {
                let Some(velocity) = self.path_velocity(world, pathfinder, destination, &obstacles) else {
                    return None;
                };
                desired = velocity;
            }
            // Separation from owner, plus an emergency sidestep from imminent attackers.
            let owner_delta = self.pose.position - player.position;
            if self.pose.floor == player.floor
                && self.mode != RobotMode::Stay
                && owner_delta.length() < 1.65
                && owner_delta.length() > 0.01
            {
                desired += owner_delta.normalized() * (1.65 - owner_delta.length()) * 2.0;
            }
            if let Some(enemy) = close_danger {
                let away = (self.pose.position - enemy.pos).normalized();
                desired = (desired + away * 2.4).normalized() * SPEED;
                self.behavior = RobotBehavior::Evade;
            }
            desired = desired.clamp_length(self.travel_speed());
        }
        // Acceleration and turn limits prevent instant reversals and snapping.
        let delta_v = (desired - self.velocity).clamp_length(9.0 / 60.0);
        self.velocity += delta_v;
        self.velocity += self.hurt_impulse;
        self.hurt_impulse *= 0.78;
        self.velocity = self.velocity.clamp_length(self.travel_speed());
        let desired_facing = self
            .attack_target
            .and_then(|id| monsters.iter().find(|enemy| enemy.id == id && enemy.alive))
            .map_or(self.velocity, |enemy| enemy.pos - self.pose.position);
        if desired_facing.length_squared() > 0.01 {
            self.pose.facing = self
                .pose
                .facing
                .turn_toward(desired_facing, TURN_RATE * DT);
        }
        self.body.heading = self.pose.facing.y.atan2(self.pose.facing.x);
        self.body = ai::step_actor_kinematic(world, self.body, ROBOT_SHAPE, self.velocity, &obstacles);
        self.pose.position = self.body.position.xy();
        self.pose.floor =
            crate::spatial::semantic_floor_for_body(world, self.body, self.pose.floor);
        None
    }

    fn choose_destination(
        &mut self,
        world: &dyn CombatWorld,
        player: Pose,
        player_velocity: Vec2,
        target: Option<&Monster>,
        seed: u64,
        tick: u64,
    ) -> Option<Tile3D> {
        let owner_tile = Tile3D::from_vec2(player.position, player.floor);
        let owner_distance = self.pose.position.distance(player.position);
        match self.mode {
            RobotMode::Defensive => {
                if self.recalled || self.pose.floor != player.floor || owner_distance > 7.5 {
                    self.behavior = RobotBehavior::Return;
                    return Some(owner_tile);
                }
                if let Some(enemy) = target.filter(|enemy| {
                    self.known_threat_score(enemy, player, player_velocity, tick) > 0.45
                }) {
                    self.behavior = RobotBehavior::Intercept;
                    return Some(self.target_tile(enemy, tick));
                }
                if owner_distance > 5.0 || (owner_distance > 3.0 && player_velocity.length() > 0.45)
                {
                    self.behavior = RobotBehavior::Follow;
                    let offset = follow_goal(self.pose, player, player_velocity);
                    return Some(if world.is_walkable(offset, false) {
                        offset
                    } else {
                        owner_tile
                    });
                }
                if let Some((tile, _, _)) = self.noise_memory {
                    if tile.floor == player.floor
                        && tile.center().distance(player.position) <= 8.0
                        && tile.center().distance(self.pose.position) > 0.8
                    {
                        self.behavior = RobotBehavior::Investigate;
                        return Some(tile);
                    }
                }
                self.choose_patrol(seed, tick, player, world)
            }
            RobotMode::Offensive => {
                if self.pose.position.distance(player.position) > 20.0 {
                    self.behavior = RobotBehavior::Return;
                    Some(Tile3D::from_vec2(player.position, player.floor))
                } else if let Some(enemy) = target {
                    self.behavior = RobotBehavior::Pursue;
                    Some(self.target_tile(enemy, tick))
                } else {
                    self.behavior = RobotBehavior::Patrol;
                    self.choose_patrol(seed, tick, player, world)
                }
            }
            RobotMode::Stay => {
                if let Some(enemy) = target.filter(|e| {
                    let anchor = self
                        .order_position
                        .unwrap_or_else(|| Tile3D::from_vec2(self.pose.position, self.pose.floor));
                    (self.target_tile(e, tick).center() - anchor.center()).length() <= 2.0
                }) {
                    self.behavior = RobotBehavior::Intercept;
                    Some(self.target_tile(enemy, tick))
                } else {
                    self.behavior = RobotBehavior::Idle;
                    self.order_position
                }
            }
            RobotMode::Scout => {
                if let Some(threat) = target
                    .map(|enemy| self.target_tile(enemy, tick))
                    .filter(|tile| tile.center().distance(self.pose.position) <= 2.4)
                {
                    self.behavior = RobotBehavior::Evade;
                    Some(Tile3D::from_vec2(
                        self.pose.position
                            + (self.pose.position - threat.center()).normalized() * 3.0,
                        self.pose.floor,
                    ))
                } else if self.scout_blocked && self.terrain_version == world.terrain_version() {
                    self.behavior = RobotBehavior::ScoutBlocked;
                    None
                } else if let Some(dest) = self.scout_destination {
                    if (dest.center() - self.pose.position).length() <= SCOUT_RADIUS
                        && dest.floor == self.pose.floor
                    {
                        self.scout_complete = true;
                        self.behavior = RobotBehavior::Investigate;
                        None
                    } else {
                        self.behavior = RobotBehavior::MoveTo;
                        Some(dest)
                    }
                } else {
                    self.behavior = RobotBehavior::Idle;
                    None
                }
            }
        }
    }

    fn travel_speed(&self) -> f32 {
        match self.behavior {
            RobotBehavior::Return => RETURN_SPEED,
            RobotBehavior::Follow => super::PLAYER_MAX_SPEED + 0.2,
            _ => SPEED,
        }
    }

    /// Returns None after completing a stair transition, which already moved the body.
    fn path_velocity(
        &mut self,
        world: &dyn CombatWorld,
        pathfinder: &mut Pathfinder,
        destination: Tile3D,
        obstacles: &[BodyObstacle],
    ) -> Option<Vec2> {
        let here = Tile3D::from_vec2(self.pose.position, self.pose.floor);
        let version = world.terrain_version();
        if self.path_goal != Some(destination)
            || self.repath_ticks == 0
            || self.terrain_version != version
        {
            let found = pathfinder.find_open_path(world, here, destination, &mut self.path);
            self.path_goal = Some(destination);
            self.repath_ticks = 12;
            self.terrain_version = version;
            if self.mode == RobotMode::Scout && self.behavior == RobotBehavior::MoveTo {
                self.scout_blocked = !found && here != destination;
                if self.scout_blocked {
                    self.behavior = RobotBehavior::ScoutBlocked;
                }
            }
        }

        let Some(next) = self.path.last().copied() else {
            return Some(Vec2::ZERO);
        };
        if next.floor == here.floor {
            let delta = next.center() - self.pose.position;
            let distance = delta.length();
            if distance < 0.18 {
                self.path.pop();
                return Some(Vec2::ZERO);
            }
            return Some(
                delta.normalized() * (self.travel_speed() * (distance / 0.65).clamp(0.25, 1.0)),
            );
        }

        let (links, count) = world.stair_links(here);
        if let Some((paired, landing_dir)) = links
            .into_iter()
            .take(count)
            .flatten()
            .find(|(paired, _)| *paired == next)
        {
            if self.stair_cooldown > 0 {
                return Some(Vec2::ZERO);
            }
            let landing = ai::actor_stair_landing(world, paired, landing_dir, self.pose.facing, false);
            if obstacles.iter().any(|body| body.overlaps(landing.position, ROBOT_SHAPE)) {
                return Some(Vec2::ZERO);
            }
            self.body = landing;
            self.pose.floor = paired.floor;
            self.pose.position = self.body.position.xy();
            self.velocity = Vec2::ZERO;
            self.path.pop();
            self.stair_cooldown = 36;
            return None;
        }

        let (links, count) = world.stair_links(next);
        let entry = links
            .into_iter()
            .take(count)
            .flatten()
            .find(|(tile, _)| tile.floor == here.floor);
        Some(entry.map_or(Vec2::ZERO, |(tile, _)| {
            (tile.center() - self.pose.position).normalized() * SPEED
        }))
    }

    fn remember_visible(
        &mut self,
        world: &dyn CombatWorld,
        monsters: &[Monster],
        player: Pose,
        tick: u64,
    ) {
        self.memory
            .retain(|(_, o)| tick.saturating_sub(o.seen_tick) <= MEMORY_TICKS);
        for m in monsters.iter().filter(|m| {
            m.alive && m.floor == self.pose.floor && m.pos.distance(self.pose.position) <= 18.0
        }) {
            if self.has_los(world, m) {
                let tile = enemy_tile(m);
                if let Some((_, obs)) = self.memory.iter_mut().find(|(id, _)| *id == m.id) {
                    obs.tile = tile;
                    obs.velocity = m.body.velocity.xy();
                    obs.seen_tick = tick;
                    obs.confidence = 1.0;
                } else {
                    self.memory.push((
                        m.id,
                        Observation {
                            tile,
                            velocity: m.body.velocity.xy(),
                            seen_tick: tick,
                            confidence: 1.0,
                        },
                    ));
                }
                if self.mode == RobotMode::Scout && (m.pos - player.position).length() < 18.0 {
                    self.last_reported_threat = Some(tile);
                }
            }
        }
        for (_, obs) in &mut self.memory {
            obs.confidence *= 0.992;
        }
        if self.memory.len() > 32 {
            self.memory.sort_by_key(|(_, o)| o.seen_tick);
            self.memory.drain(..self.memory.len() - 32);
        }
    }

    fn choose_target<'a>(
        &self,
        monsters: &'a [Monster],
        player: Pose,
        player_velocity: Vec2,
        tick: u64,
    ) -> Option<&'a Monster> {
        monsters
            .iter()
            .filter(|m| {
                let stay_anchor = self
                    .order_position
                    .unwrap_or_else(|| Tile3D::from_vec2(self.pose.position, self.pose.floor));
                let known = self.known_tile(m, tick);
                m.alive
                    && (self.mode != RobotMode::Stay
                        || (known.center() - stay_anchor.center()).length() <= 2.0)
            })
            .filter(|m| {
                self.known_tile(m, tick)
                    .center()
                    .distance(self.pose.position)
                    <= 20.0
            })
            .filter(|m| {
                self.mode != RobotMode::Defensive
                    || (self.known_tile(m, tick).center() - player.position).length() <= 9.0
            })
            .filter(|m| {
                self.mode != RobotMode::Offensive
                    || ((self.known_tile(m, tick).center() - player.position).length() <= 20.0
                        && (self.known_tile(m, tick).center() - self.pose.position).length()
                            <= 20.0)
            })
            .filter(|m| {
                self.mode == RobotMode::Offensive
                    || self.known_tile(m, tick).floor == self.pose.floor
            })
            .filter(|m| {
                self.memory.iter().any(|(id, o)| {
                    *id == m.id && tick.saturating_sub(o.seen_tick) < 75 && o.confidence > 0.35
                })
            })
            .max_by(|a, b| {
                self.known_threat_score(a, player, player_velocity, tick)
                    .total_cmp(&self.known_threat_score(b, player, player_velocity, tick))
            })
    }

    fn target_tile(&self, enemy: &Monster, tick: u64) -> Tile3D {
        let known = self.known_tile(enemy, tick);
        if self.mode == RobotMode::Stay {
            let anchor = self.order_position.unwrap_or(known);
            let offset = known.center() - anchor.center();
            if offset.length() > 1.75 {
                return Tile3D::from_vec2(
                    anchor.center() + offset.normalized() * 1.75,
                    anchor.floor,
                );
            }
        }
        known
    }

    fn known_tile(&self, enemy: &Monster, tick: u64) -> Tile3D {
        if self.has_live_observation(enemy.id, tick) {
            return enemy_tile(enemy);
        }
        self.memory
            .iter()
            .find(|(id, o)| {
                *id == enemy.id && tick.saturating_sub(o.seen_tick) < 75 && o.confidence > 0.35
            })
            .map(|(_, o)| o.tile)
            .unwrap_or_else(|| enemy_tile(enemy))
    }

    fn has_live_observation(&self, id: MonsterId, tick: u64) -> bool {
        self.memory
            .iter()
            .any(|(seen, o)| *seen == id && o.seen_tick == tick)
    }

    fn known_threat_score(
        &self,
        m: &Monster,
        player: Pose,
        player_velocity: Vec2,
        tick: u64,
    ) -> f32 {
        if let Some((_, o)) = self.memory.iter().find(|(id, o)| {
            *id == m.id && o.seen_tick != tick && tick.saturating_sub(o.seen_tick) < 75
        }) {
            threat_score_at(
                o.tile.center(),
                o.velocity,
                m.kind,
                m.facing,
                player,
                player_velocity,
            )
        } else {
            threat_score(m, player, player_velocity)
        }
    }

    fn has_los(&self, world: &dyn CombatWorld, m: &Monster) -> bool {
        ai::line_of_sight(
            world,
            self.body.position + Vec3::new(0.0, 0.0, 0.34),
            m.body.position + Vec3::new(0.0, 0.0, 0.45),
        )
    }

    fn choose_patrol(
        &mut self,
        seed: u64,
        tick: u64,
        player: Pose,
        world: &dyn CombatWorld,
    ) -> Option<Tile3D> {
        if self.patrol_goal.is_some() && self.patrol_ticks < 180 {
            let goal = self.patrol_goal.unwrap();
            let still_leashed = self.mode != RobotMode::Offensive
                || goal.center().distance(player.position) <= 20.0;
            if still_leashed {
                self.behavior = RobotBehavior::Patrol;
                return self.patrol_goal;
            }
            self.patrol_goal = None;
        }
        self.patrol_ticks = 0;
        let anchor = if self.mode == RobotMode::Stay {
            self.order_position
                .unwrap_or(Tile3D::from_vec2(self.pose.position, self.pose.floor))
        } else {
            Tile3D::from_vec2(player.position, player.floor)
        };
        let roll = mix64(seed ^ tick.rotate_left(13) ^ self.pose.position.x.to_bits() as u64);
        for n in 0..16 {
            let h = mix64(roll.wrapping_add(n));
            let angle = (h as u16 as f32) / 65535.0 * std::f32::consts::TAU;
            let radius = if self.mode == RobotMode::Stay {
                1.2 + ((h >> 18) & 0xff) as f32 / 255.0 * 0.7
            } else if self.mode == RobotMode::Offensive {
                15.0 + ((h >> 18) & 0xff) as f32 / 255.0 * 4.5
            } else {
                2.2 + ((h >> 18) & 0xff) as f32 / 255.0 * 2.8
            };
            let tile = Tile3D::new(
                anchor.x + (angle.cos() * radius).round() as i32,
                anchor.y + (angle.sin() * radius).round() as i32,
                anchor.floor,
            );
            if world.is_walkable(tile, false) && (tile.center() - self.pose.position).length() > 1.1
            {
                self.patrol_goal = Some(tile);
                self.behavior = RobotBehavior::Patrol;
                return self.patrol_goal;
            }
        }
        self.behavior = RobotBehavior::Idle;
        None
    }
}

fn enemy_tile(m: &Monster) -> Tile3D {
    Tile3D::from_vec2(m.pos, m.floor)
}

fn follow_goal(robot: Pose, player: Pose, player_velocity: Vec2) -> Tile3D {
    let away = (robot.position - player.position).normalized();
    let drift = player_velocity.normalized() * 0.55;
    Tile3D::from_vec2(
        player.position + player_velocity * 0.45 + away * 3.4 + drift,
        player.floor,
    )
}

/// Predicted threat score: urgency to owner, approach speed, facing and telegraphed attacks.
fn threat_score(m: &Monster, player: Pose, player_velocity: Vec2) -> f32 {
    threat_score_at(
        m.pos,
        m.body.velocity.xy(),
        m.kind,
        m.facing,
        player,
        player_velocity,
    )
}

fn threat_score_at(
    pos: Vec2,
    enemy_velocity: Vec2,
    kind: MonsterKind,
    facing: Vec2,
    player: Pose,
    player_velocity: Vec2,
) -> f32 {
    let rel = pos - player.position;
    let dist = rel.length().max(0.01);
    let vel = enemy_velocity - player_velocity;
    let closing = (-rel.dot(vel) / dist).max(0.0);
    let t = (-rel.dot(vel) / vel.length_squared().max(0.001)).clamp(0.0, 3.0);
    let closest = (rel + vel * t).length();
    let toward = facing.dot((player.position - pos).normalized()).max(0.0);
    (1.0 - closest / 9.0).clamp(0.0, 1.0) * 0.52
        + (closing / 3.0).clamp(0.0, 1.0) * 0.23
        + toward * 0.15
        + if matches!(kind, MonsterKind::Bloater | MonsterKind::Shooter) {
            0.1
        } else {
            0.0
        }
}

#[cfg(test)]
mod tests {
    use super::super::types::CombatWorld;
    use super::super::{ActionGame, ActionInput};
    use super::*;
    #[test]
    fn command_transitions_and_inactive_robot_are_stable() {
        let pose = Pose {
            position: Vec2::new(2.0, 3.0),
            facing: Vec2::new(1.0, 0.0),
            floor: 0,
        };
        let body = BodyState::from_pose_2d(
            pose.position,
            pose.facing,
            0.0,
            crate::spatial::SupportId::Terrain,
        );
        let mut r = Robot::new(pose, body);
        r.command(RobotCommand::Scout(Tile3D::new(8, 9, 0)));
        assert_eq!(r.view().mode, RobotMode::Scout);
        assert_eq!(r.view().scout_destination, Some(Tile3D::new(8, 9, 0)));
        r.hurt(2, Vec2::new(1.0, 0.0));
        assert_eq!(r.view().health, 4);
        r.set_active(false);
        assert_eq!(r.view().behavior, RobotBehavior::Inactive);
        r.hurt(3, Vec2::ZERO);
        assert_eq!(r.view().health, 4);
    }

    #[test]
    fn seeded_patrol_roll_is_repeatable() {
        let roll = |seed| mix64(seed ^ 8u64.rotate_left(13) ^ 1.0f32.to_bits() as u64);
        assert_eq!(roll(42), roll(42));
        assert_ne!(roll(42), roll(43));
    }

    #[test]
    fn all_orders_run_through_county_runtime_and_scout_reports_completion() {
        let mut game = ActionGame::county(42);
        assert!(game.robot().active);
        for (command, mode) in [
            (RobotCommand::Defensive, RobotMode::Defensive),
            (RobotCommand::Offensive, RobotMode::Offensive),
            (RobotCommand::Stay, RobotMode::Stay),
        ] {
            assert!(game.command_robot(command));
            for _ in 0..6 {
                game.step(ActionInput::default());
            }
            assert_eq!(game.robot().mode, mode);
        }
        let here = Tile3D::from_vec2(game.robot().pose.position, game.robot().pose.floor);
        assert!(game.command_robot(RobotCommand::Scout(here)));
        game.step(ActionInput::default());
        assert_eq!(game.robot().mode, RobotMode::Scout);
        assert!(game.robot().scout_complete);
        assert!(!game.robot().scout_blocked);
        assert!(game.command_robot(RobotCommand::Recall));
        game.step(ActionInput::default());
        assert_eq!(game.robot().mode, RobotMode::Defensive);
    }

    #[test]
    fn scout_uses_linked_stairs_between_floors() {
        let mut game = ActionGame::residential(42);
        let (min, max, floors) = game.stage.bounds();
        let mut link = None;
        'scan: for floor in 0..floors {
            for y in min.y..=max.y {
                for x in min.x..=max.x {
                    let tile = Tile3D::new(x, y, floor);
                    let (links, count) = game.stage.stair_links(tile);
                    if let Some((paired, dir)) =
                        links.into_iter().take(count).flatten().find(|(paired, _)| {
                            paired.floor != floor && game.stage.is_walkable(*paired, false)
                        })
                    {
                        link = Some((tile, paired, dir));
                        break 'scan;
                    }
                }
            }
        }
        let (start, goal, _) = link.expect("Birch Street has a stair pair");
        let (z, support, _) = crate::spatial::resolve_tile_support(&game.stage, start);
        game.robot.pose = Pose {
            position: start.center(),
            floor: start.floor,
            ..game.robot.pose
        };
        game.robot.body =
            BodyState::from_pose_2d(start.center(), game.robot.pose.facing, z, support);
        game.robot.velocity = Vec2::ZERO;
        assert!(game.command_robot(RobotCommand::Scout(goal)));
        game.step(ActionInput::default());
        assert_eq!(game.robot().pose.floor, goal.floor);
        assert!(game.robot().pose.position.distance(goal.center()) < 1.5);
    }
}
