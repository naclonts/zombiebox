//! Run-owned County mech patrols, with coarse road travel outside collision windows.

use super::actors::{CombatTarget, SurvivorDamage};
use super::groups::PatrolCursor;
use super::{
    ActionEvent, ActionGame, ActorId, BodyState, CombatWorld, DT, MaterialCategory, MonsterId,
    MoveParams, NoiseEvent, NoiseKind, Pose, Stage, StageWithProps, Tile3D, Vec2, Vec3, Weapon, ai,
    mix64, resolve_actor_support, weapons,
};
use crate::spatial::kinematics::{BodyObstacle, move_kinematic_avoiding_bodies};
use crate::spatial::{BodyShape, ColliderKind, Hit3, HitSurface, QueryFilter, Ray3};
use crate::world::encounters::{
    COUNTY_ROAD_ENCOUNTER_COUNT, extend_road_encounter_route, linear_road_encounter_route,
    road_encounter_route,
};
use crate::{Position, World};

const PATROL_SALT: u64 = 0x6d65_6368_7061_7472;
const START_CLEARANCE: u32 = 80;
const MECH_ROUTE_EXTENSION: u16 = 48;
const PATROL_SPEED: f32 = 2.15;
const PURSUIT_SPEED: f32 = 3.0;
const SIGHT_RANGE: f32 = 48.0;
const PURSUIT_TICKS: u64 = 600;
const TRACK_BEHIND_COVER_TICKS: u64 = 45;
const ATTACK_VISIBLE_TICKS: u64 = 8;
const MAX_HP: u8 = 16;
pub(super) const SHAPE: BodyShape = BodyShape::new(0.78, 2.95);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MechWeapon {
    PowerFist,
    Gatling,
    RocketLauncher,
    Flamethrower,
}

impl MechWeapon {
    const ALL: [Self; 4] = [
        Self::PowerFist,
        Self::Gatling,
        Self::RocketLauncher,
        Self::Flamethrower,
    ];

    fn range(self) -> f32 {
        match self {
            Self::PowerFist => 1.65,
            Self::Gatling => 16.0,
            Self::RocketLauncher => 20.0,
            Self::Flamethrower => 5.0,
        }
    }

    fn cooldown(self) -> u64 {
        match self {
            Self::PowerFist => 37,
            Self::Gatling => 18,
            Self::RocketLauncher => 105,
            Self::Flamethrower => 27,
        }
    }

    fn survivor_damage(self) -> u8 {
        match self {
            Self::PowerFist | Self::RocketLauncher => 2,
            Self::Gatling | Self::Flamethrower => 1,
        }
    }

    fn game_weapon(self) -> Weapon {
        match self {
            Self::PowerFist => Weapon::Axe,
            Self::Gatling => Weapon::AssaultRifle,
            Self::RocketLauncher => Weapon::RocketLauncher,
            Self::Flamethrower => Weapon::Flamethrower,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MechView {
    pub id: u64,
    pub pose: Pose,
    pub base_z: f32,
    pub hp: u8,
    pub velocity: Vec2,
    pub weapons: [MechWeapon; 2],
    /// Index of the active weapon mount for the shot animation.
    pub firing: Option<usize>,
}

#[derive(Default)]
pub(super) struct MechPatrols {
    patrols: Vec<Patrol>,
    siege_paused: bool,
}

struct Patrol {
    route: Vec<Tile3D>,
    members: Vec<Mech>,
    siege: bool,
}

struct Mech {
    id: u64,
    body: BodyState,
    supported: bool,
    hp: u8,
    cursor: PatrolCursor,
    pursuit: Option<Pursuit>,
    retaliate_against: Option<(MonsterId, u64)>,
    weapons: [MechWeapon; 2],
    ready: [u64; 2],
    firing: Option<(usize, u64)>,
    next_breach: u64,
}

#[derive(Clone, Copy)]
struct Pursuit {
    id: ActorId,
    goal: Vec2,
    seen: u64,
}

#[derive(Clone, Copy)]
enum Intent {
    Attack {
        target: CombatTarget,
        slot: usize,
        from: Vec3,
    },
    Breach {
        hit: Hit3,
        from: Vec3,
    },
}

impl MechPatrols {
    pub(super) fn generate<'a>(
        world: &World,
        start: Position,
        reserved: &[Position],
        road_packs: impl Iterator<Item = &'a [Tile3D]>,
    ) -> Self {
        let road_packs: Vec<_> = road_packs.collect();
        let infected_routes: Vec<_> = road_packs
            .iter()
            .flat_map(|route| route.iter().map(|tile| tile.pos()))
            .collect();
        // Even a county with few connected roads keeps mech groups away from
        // the points where infected packs initially assemble.
        let infected_starts: Vec<_> = road_packs
            .iter()
            .flat_map(|route| route.iter().take(14).map(|tile| tile.pos()))
            .collect();
        let mut routes = Vec::new();
        let mut occupied = reserved.to_vec();
        for ordinal in 0..COUNTY_ROAD_ENCOUNTER_COUNT {
            let salt = PATROL_SALT ^ ordinal as u64;
            let avoid = |infected: &[Position]| {
                occupied.iter().chain(infected).copied().collect::<Vec<_>>()
            };
            let select = |infected: &[Position]| {
                let blocked = avoid(infected);
                road_encounter_route(world, start, &blocked, START_CLEARANCE, salt).or_else(|| {
                    linear_road_encounter_route(world, start, &blocked, START_CLEARANCE, salt)
                })
            };
            let Some(route) = select(&infected_routes).or_else(|| select(&infected_starts)) else {
                break;
            };
            occupied.extend_from_slice(&route);
            routes.push(route);
        }

        for ordinal in 0..routes.len() {
            let mut route = routes[ordinal].clone();
            let blocked = reserved
                .iter()
                .copied()
                .chain(infected_routes.iter().copied())
                .chain(
                    routes
                        .iter()
                        .enumerate()
                        .filter(|(other, _)| *other != ordinal)
                        .flat_map(|(_, route)| route.iter().copied()),
                );
            extend_road_encounter_route(world, &mut route, blocked, MECH_ROUTE_EXTENSION, |pos| {
                pos.distance(start) >= START_CLEARANCE
            });
            routes[ordinal] = route;
        }

        let patrols = routes
            .into_iter()
            .enumerate()
            .map(|(ordinal, route)| {
                let route: Vec<_> = route
                    .into_iter()
                    .map(|pos| Tile3D::from_pos(pos, 0))
                    .collect();
                let group =
                    mix64(world.seed() ^ PATROL_SALT ^ (ordinal as u64).wrapping_mul(0x9e37_79b9));
                let count = 1 + group % 3;
                let members = (0..count)
                    .map(|member| {
                        let id = (group & !15) | (ordinal as u64 * 4 + member);
                        let mut cursor = PatrolCursor::at(1);
                        let mut pos = route[0].center();
                        cursor.advance(&route, &mut pos, 3.0 * member as f32);
                        let facing = (cursor.goal(&route).center() - pos).normalized();
                        Mech::new(id, pos, facing, cursor)
                    })
                    .collect();
                Patrol {
                    route,
                    members,
                    siege: false,
                }
            })
            .collect();
        Self {
            patrols,
            ..Self::default()
        }
    }

    pub(super) fn spawn_siege_mech(&mut self, id: u64, route: Vec<Tile3D>) {
        let pos = route[0].center();
        let facing = (route[1].center() - pos).normalized();
        self.patrols.push(Patrol {
            route,
            members: vec![Mech::new(id, pos, facing, PatrolCursor::at(1))],
            siege: true,
        });
    }

    pub(super) fn positions(&self) -> impl Iterator<Item = Vec2> + '_ {
        self.members().map(|mech| mech.body.position.xy())
    }

    pub(super) fn siege_threats(&self) -> impl Iterator<Item = Tile3D> + '_ {
        self.patrols
            .iter()
            .filter(|patrol| patrol.siege && !self.siege_paused)
            .flat_map(|patrol| &patrol.members)
            .filter(|mech| mech.hp > 0)
            .map(Mech::tile)
    }

    pub(super) fn set_siege_paused(&mut self, paused: bool) {
        self.siege_paused = paused;
    }

    pub(super) fn finish_siege(&mut self) {
        for patrol in self.patrols.iter_mut().filter(|patrol| patrol.siege) {
            patrol.members.retain(|mech| mech.hp > 0);
            patrol.siege = false;
        }
        self.patrols.retain(|patrol| !patrol.members.is_empty());
    }

    fn members(&self) -> impl Iterator<Item = &Mech> {
        self.patrols
            .iter()
            .filter(|patrol| !patrol.siege || !self.siege_paused)
            .flat_map(|patrol| &patrol.members)
            .filter(|mech| mech.hp > 0)
    }

    pub(super) fn targets<'a>(
        &'a self,
        stage: &'a Stage,
    ) -> impl Iterator<Item = CombatTarget> + 'a {
        self.members()
            .filter(|mech| matches!(stage, Stage::County(county) if county.contains_world_tile(mech.tile().pos())))
            .map(|mech| mech.target(stage))
    }

    pub(super) fn hurt(
        &mut self,
        id: u64,
        damage: u8,
        source: Option<MonsterId>,
        tick: u64,
    ) -> bool {
        for mech in self
            .patrols
            .iter_mut()
            .filter(|patrol| !patrol.siege || !self.siege_paused)
            .flat_map(|patrol| &mut patrol.members)
        {
            if mech.id == id && mech.hp > 0 {
                mech.hp = mech.hp.saturating_sub(damage);
                if let Some(source) = source {
                    mech.retaliate_against = Some((source, tick + PURSUIT_TICKS));
                }
                return mech.hp == 0;
            }
        }
        false
    }
}

impl Mech {
    fn new(id: u64, pos: Vec2, facing: Vec2, cursor: PatrolCursor) -> Self {
        let loadout = mix64(id ^ 0x7765_6170_6f6e_7300);
        let first = (loadout % 4) as usize;
        let second = (first + 1 + ((loadout >> 8) % 3) as usize) % 4;
        Self {
            id,
            body: BodyState::from_pose_2d(pos, facing, 0.0, crate::spatial::SupportId::Terrain),
            supported: false,
            hp: MAX_HP,
            cursor,
            pursuit: None,
            retaliate_against: None,
            weapons: [MechWeapon::ALL[first], MechWeapon::ALL[second]],
            ready: [0, 0],
            firing: None,
            next_breach: 0,
        }
    }

    fn tile(&self) -> Tile3D {
        Tile3D::from_vec2(self.body.position.xy(), 0)
    }

    fn pose(&self) -> Pose {
        Pose {
            position: self.body.position.xy(),
            facing: Vec2::new(self.body.heading.cos(), self.body.heading.sin()),
            floor: 0,
        }
    }

    fn target(&self, world: &dyn CombatWorld) -> CombatTarget {
        let pose = self.pose();
        let base_z = if self.supported {
            self.body.position.z
        } else {
            resolve_actor_support(world, pose.position, pose.floor).0
        };
        CombatTarget {
            id: ActorId::Mech(self.id),
            pose,
            foot: pose.position.extend(base_z),
            shape: SHAPE,
        }
    }

    fn walk_distant(&mut self, route: &[Tile3D]) {
        let mut pos = self.body.position.xy();
        let before = pos;
        if self.pursuit.take().is_some() || self.supported {
            self.cursor.rejoin(route, pos);
        }
        self.supported = false;
        // Mechs forced off the road by combat return to the route under live collision.
        if !self.cursor.near_segment(route, pos, 0.8) {
            self.body.velocity = Vec3::ZERO;
            return;
        }
        self.cursor.advance(route, &mut pos, PATROL_SPEED * DT);
        let movement = pos - before;
        if movement.length_squared() > 1e-8 {
            self.body.heading = movement.y.atan2(movement.x);
        }
        self.body.velocity = (movement / DT).extend(0.0);
        self.body.position = pos.extend(self.body.position.z);
    }

    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        world: &dyn CombatWorld,
        route: &[Tile3D],
        siege: bool,
        tick: u64,
        humans: &[CombatTarget],
        infected: &[CombatTarget],
        bodies: &[BodyObstacle],
    ) -> Option<Intent> {
        let at = self.body.position.xy();
        if !self.supported {
            let (z, support, _) = resolve_actor_support(world, at, 0);
            self.body = BodyState::from_pose_2d(at, self.pose().facing, z, support);
            self.supported = true;
        }

        let eye = self.body.position + Vec3::Z * 2.3;
        let visible_human = humans
            .iter()
            .copied()
            .filter(|target| {
                eye.distance(target.chest()) <= SIGHT_RANGE && clear_ray(world, eye, target.chest())
            })
            .min_by(|a, b| eye.distance(a.foot).total_cmp(&eye.distance(b.foot)));
        if let Some(target) = visible_human {
            self.pursuit = Some(Pursuit {
                id: target.id,
                goal: target.pose.position,
                seen: tick,
            });
        } else if let Some(pursuit) = &mut self.pursuit {
            let elapsed = tick.saturating_sub(pursuit.seen);
            if elapsed >= PURSUIT_TICKS {
                self.pursuit = None;
                if !siege {
                    self.cursor.rejoin(route, at);
                }
            } else if elapsed <= TRACK_BEHIND_COVER_TICKS
                && let Some(target) = humans.iter().find(|target| target.id == pursuit.id)
            {
                // Keep momentum through the doorway when a freshly sighted actor ducks inside.
                pursuit.goal = target.pose.position;
            }
        }

        if self.pursuit.is_none()
            && at.distance(self.cursor.goal(route).center()) <= 0.25
            && (!siege || Some(&self.cursor.goal(route)) != route.last())
        {
            self.cursor.reach_goal(route);
        }
        let retaliation = self.retaliate_against.and_then(|(id, until)| {
            (tick < until)
                .then(|| {
                    infected
                        .iter()
                        .copied()
                        .find(|target| target.id == ActorId::Infected(id))
                })
                .flatten()
        });
        let desired = retaliation
            .map(|target| target.pose.position)
            .or_else(|| self.pursuit.map(|pursuit| pursuit.goal))
            .unwrap_or_else(|| self.cursor.goal(route).center());
        let direction = (desired - at).normalized();
        let blocker = infected
            .iter()
            .copied()
            .filter(|target| {
                let delta = target.pose.position - at;
                let along = delta.dot(direction);
                let clearance = SHAPE.radius + target.shape.radius;
                along > 0.0
                    && along < clearance + 0.24
                    && delta.perp_dot(direction).abs() < clearance
                    && target.foot.z + target.shape.height > self.body.position.z
                    && target.foot.z < self.body.position.z + SHAPE.height
                    && clear_ray(world, self.body.position + Vec3::Z * 0.55, target.chest())
            })
            .min_by(|a, b| {
                a.pose
                    .position
                    .distance(at)
                    .total_cmp(&b.pose.position.distance(at))
            });

        if self.firing.is_none_or(|(_, until)| tick >= until) {
            for target in [blocker, retaliation, visible_human].into_iter().flatten() {
                let to_target = (target.pose.position - at).normalized();
                let from = self.body.position
                    + Vec3::Z * 1.3
                    + (to_target * (SHAPE.radius + 0.02)).extend(0.0);
                let distance = self.body.position.distance(target.foot);
                // Prefer short-range arms when both are ready and can land a hit.
                let priority = [
                    MechWeapon::PowerFist,
                    MechWeapon::Flamethrower,
                    MechWeapon::Gatling,
                    MechWeapon::RocketLauncher,
                ];
                let slot = priority
                    .iter()
                    .filter_map(|weapon| self.weapons.iter().position(|own| own == weapon))
                    .find(|&slot| {
                        let weapon = self.weapons[slot];
                        tick >= self.ready[slot]
                            && distance <= weapon.range() + target.shape.radius
                            && clear_ray(world, self.body.position + Vec3::Z * 1.3, from)
                            && clear_ray(world, from, target.chest())
                    });
                if let Some(slot) = slot {
                    self.body.heading = to_target.y.atan2(to_target.x);
                    self.body.velocity = Vec3::ZERO;
                    self.ready[slot] = tick + self.weapons[slot].cooldown();
                    self.firing = Some((slot, tick + ATTACK_VISIBLE_TICKS));
                    return Some(Intent::Attack { target, slot, from });
                }
            }
        }

        if at.distance(desired) < 0.07 {
            self.body.velocity = Vec3::ZERO;
            return None;
        }
        let hunting = siege || self.pursuit.is_some() || retaliation.is_some();
        let speed = if hunting { PURSUIT_SPEED } else { PATROL_SPEED };
        let params = MoveParams {
            max_step_up: 0.32,
            ..MoveParams::default()
        };
        let move_in = |direction: Vec2| {
            move_kinematic_avoiding_bodies(
                world,
                SHAPE,
                self.body,
                direction * speed,
                DT,
                &params,
                bodies,
            )
        };
        let mut movement = move_in(direction);
        let forward = (movement.state.position.xy() - at).dot(direction);
        if forward < speed * DT * 0.35 {
            // A firing mech waits for its arm if the body in front still occupies the route.
            if blocker.is_some() {
                self.body.velocity = Vec3::ZERO;
                return None;
            }
            if hunting
                && tick >= self.next_breach
                && let Some(hit) = breach_obstruction(world, self.body.position, direction)
            {
                let from = self.body.position + Vec3::Z * 1.3;
                self.body.heading = direction.y.atan2(direction.x);
                self.body.velocity = Vec3::ZERO;
                self.next_breach = tick + 55;
                return Some(Intent::Breach { hit, from });
            }
            // A consistent passing side lets patrols move past each other at turnarounds.
            for angle in [0.72, -0.72, 1.30, -1.30] {
                let attempt = move_in(direction.rotate(angle));
                let displacement = attempt.state.position.xy() - at;
                if displacement.length_squared() > (speed * DT * 0.5).powi(2) {
                    movement = attempt;
                    break;
                }
            }
        }
        self.body = movement.state;
        let traveled = self.body.position.xy() - at;
        if traveled.length_squared() > 1e-7 {
            self.body.heading = traveled.y.atan2(traveled.x);
        }
        self.body.velocity = (traveled / DT).extend(self.body.velocity.z);
        None
    }
}

fn clear_ray(world: &dyn CombatWorld, from: Vec3, to: Vec3) -> bool {
    Ray3::from_points(from, to).is_none_or(|(ray, distance)| {
        world
            .raycast_filtered(ray, (distance - 0.05).max(0.0), QueryFilter::LINE_OF_SIGHT)
            .is_none()
    })
}

fn breach_obstruction(world: &dyn CombatWorld, foot: Vec3, direction: Vec2) -> Option<Hit3> {
    const PROBE_RADIUS: f32 = 0.34;
    let side = Vec2::new(-direction.y, direction.x) * (SHAPE.radius - PROBE_RADIUS * 0.5);
    let reach = (direction * (SHAPE.radius + 0.35)).extend(0.0);
    [0.85, 1.65, 2.5].into_iter().find_map(|height| {
        [Vec2::ZERO, side, -side].into_iter().find_map(|offset| {
            let from = foot + offset.extend(height);
            let hit = world.sphere_cast(from, from + reach, PROBE_RADIUS)?;
            match hit.surface {
                HitSurface::Collider(
                    ColliderKind::Wall { .. }
                    | ColliderKind::ClosedDoor { .. }
                    | ColliderKind::WindowSill { .. }
                    | ColliderKind::WindowGlass { .. }
                    | ColliderKind::BuildingSlab { .. }
                    | ColliderKind::Prop { .. },
                ) => Some(hit),
                _ => None,
            }
        })
    })
}

impl ActionGame {
    /// Whether structural breaching has opened the roof over the given floor tile.
    pub fn mech_roof_open_at(&self, tile: Tile3D) -> bool {
        matches!(&self.stage, Stage::County(county) if county.mech_roof_open_at(tile))
    }

    pub fn mech_views(&self) -> Vec<MechView> {
        let Stage::County(county) = &self.stage else {
            return Vec::new();
        };
        self.mechs
            .members()
            .filter(|mech| county.contains_world_tile(mech.tile().pos()))
            .map(|mech| {
                let target = mech.target(&self.stage);
                MechView {
                    id: mech.id,
                    pose: target.pose,
                    base_z: target.foot.z,
                    hp: mech.hp,
                    velocity: mech.body.velocity.xy(),
                    weapons: mech.weapons,
                    firing: mech
                        .firing
                        .filter(|&(_, until)| self.tick < until)
                        .map(|(slot, _)| slot),
                }
            })
            .collect()
    }

    pub(super) fn step_mechs(&mut self) {
        let Stage::County(county) = &self.stage else {
            return;
        };
        if self.mechs.patrols.is_empty() {
            return;
        }
        let player =
            CombatTarget::player(self.player, self.player_body.position, super::PLAYER_RADIUS);
        let mut humans: Vec<_> = county
            .local_scavengers(self.player.position)
            .iter()
            .map(|person| {
                CombatTarget::scavenger(
                    person.id,
                    person.pose,
                    person.pose.position.extend(person.base_z),
                )
            })
            .collect();
        if self.health > 0 {
            humans.insert(0, player);
        }
        let infected: Vec<_> = self
            .monsters
            .iter()
            .filter(|monster| monster.is_alive())
            .map(|monster| CombatTarget {
                foot: monster.resolved_body(&self.stage).position,
                ..CombatTarget::infected(monster)
            })
            .collect();
        let bodies: Vec<_> = humans
            .iter()
            .chain(&infected)
            .copied()
            .chain(CombatTarget::robot(&self.robot))
            .chain(self.mechs.targets(&self.stage))
            .collect();
        let mut intents = Vec::new();
        let mut obstacles = Vec::new();
        let combat = StageWithProps {
            stage: &mut self.stage,
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &mut self.prop_hp,
            terrain_version: &mut self.prop_revision,
        };
        let Stage::County(county) = &*combat.stage else {
            return;
        };
        for patrol in &mut self.mechs.patrols {
            if patrol.siege && self.mechs.siege_paused {
                continue;
            }
            for mech in patrol.members.iter_mut().filter(|mech| mech.hp > 0) {
                if !county.contains_world_tile(mech.tile().pos()) {
                    if !patrol.siege {
                        mech.walk_distant(&patrol.route);
                    }
                    continue;
                }
                obstacles.clear();
                obstacles.extend(
                    bodies
                        .iter()
                        .filter(|target| {
                            target.id != ActorId::Mech(mech.id)
                                && target.foot.xy().distance(mech.body.position.xy()) < 4.0
                        })
                        .copied()
                        .map(CombatTarget::movement_obstacle),
                );
                if let Some(intent) = mech.step(
                    &combat,
                    &patrol.route,
                    patrol.siege,
                    self.tick,
                    &humans,
                    &infected,
                    &obstacles,
                ) {
                    intents.push((mech.id, mech.weapons, intent));
                }
            }
        }
        for (id, weapons, intent) in intents {
            match intent {
                Intent::Attack { target, slot, from } => {
                    self.fire_mech(id, weapons[slot], from, target);
                }
                Intent::Breach { hit, from } => self.breach_with_mech(id, hit, from),
            }
        }
    }

    fn fire_mech(&mut self, id: u64, weapon: MechWeapon, from: Vec3, target: CombatTarget) {
        let to = target.chest();
        let direction = (to - from).normalized();
        let mut world = StageWithProps {
            stage: &mut self.stage,
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &mut self.prop_hp,
            terrain_version: &mut self.prop_revision,
        };
        self.events.push(ActionEvent::MechShot {
            id,
            weapon,
            from,
            to,
            floor: target.pose.floor,
        });
        if weapon == MechWeapon::RocketLauncher && !matches!(target.id, ActorId::Infected(_)) {
            weapons::launch_mech_rocket(
                &world,
                id,
                from,
                direction,
                weapon.range(),
                &mut self.next_proj_id,
                &mut self.projectiles,
            );
            return;
        }
        if weapon == MechWeapon::Gatling {
            world.register_dynamic_flash(from, 0, 4.0, 170, 4);
            self.events.push(ActionEvent::BulletTrace {
                weapon: weapon.game_weapon(),
                from,
                to,
                hit_normal: -direction,
                hit_material: if matches!(target.id, ActorId::Mech(_)) {
                    MaterialCategory::Metal
                } else {
                    MaterialCategory::Flesh
                },
            });
        }
        if weapon == MechWeapon::RocketLauncher {
            weapons::rocket_structure_blast(
                &mut world,
                ActorId::Mech(id),
                to,
                -direction,
                &mut self.events,
                &mut self.noises,
            );
        } else {
            let (radius, kind) = match weapon {
                MechWeapon::Gatling => (16.0, NoiseKind::PistolShot),
                _ => (4.0, NoiseKind::AxeSwing),
            };
            self.noises.push(NoiseEvent {
                origin: from.xy(),
                origin_z: from.z,
                floor: 0,
                radius,
                priority: 4,
                kind,
            });
        }

        if let ActorId::Infected(monster_id) = target.id {
            if let Some(monster) = self
                .monsters
                .iter_mut()
                .find(|monster| monster.id == monster_id && monster.is_alive())
            {
                ai::damage_monster(
                    monster,
                    weapon.survivor_damage() + 1,
                    direction.xy() * 0.20,
                    6,
                    false,
                    &mut self.events,
                );
                if monster.is_alive() {
                    ai::retaliate_against_mech(monster, id, from.xy());
                }
            }
        } else {
            SurvivorDamage {
                health: &mut self.health,
                iframes: &mut self.hurt_iframes,
                knockback: &mut self.player_knockback,
                robot: None,
            }
            .hurt(
                target,
                from,
                weapon.survivor_damage(),
                direction.xy() * 0.15,
                false,
                &mut self.events,
            );
        }
    }

    fn breach_with_mech(&mut self, id: u64, hit: Hit3, from: Vec3) {
        let mut world = StageWithProps {
            stage: &mut self.stage,
            anchors: &self.prop_anchors,
            index: &self.prop_index,
            hp: &mut self.prop_hp,
            terrain_version: &mut self.prop_revision,
        };
        let at = match hit.surface {
            HitSurface::Collider(
                ColliderKind::Wall { tile }
                | ColliderKind::ClosedDoor { tile }
                | ColliderKind::WindowSill { tile, .. }
                | ColliderKind::WindowGlass { tile }
                | ColliderKind::Prop { tile, .. },
            ) => {
                let z = resolve_actor_support(&world, tile.center(), tile.floor).0;
                tile.center().extend(z + 0.7)
            }
            _ => hit.point,
        };
        weapons::rocket_structure_blast(
            &mut world,
            ActorId::Mech(id),
            at,
            hit.normal,
            &mut self.events,
            &mut self.noises,
        );
        if let Stage::County(county) = &mut *world.stage {
            match hit.surface {
                HitSurface::Collider(ColliderKind::BuildingSlab {
                    building_id,
                    floor,
                    is_roof,
                }) => {
                    county.clear_mech_overhang(
                        building_id,
                        at.xy(),
                        (at.xy() - from.xy()).normalized(),
                        floor,
                        is_roof,
                    );
                }
                HitSurface::Collider(
                    ColliderKind::WindowSill { tile, .. } | ColliderKind::WindowGlass { tile },
                ) => {
                    county.clear_mech_window(tile);
                }
                _ => {}
            }
        }
    }

    pub(super) fn apply_mech_damage(&mut self, from_event: usize, targets: &[CombatTarget]) {
        let mut destroyed = Vec::new();
        let mut hurt = |id, damage, source| {
            if self.mechs.hurt(id, damage, source, self.tick) {
                destroyed.push(id);
            }
        };
        for &event in &self.events[from_event..] {
            match event {
                ActionEvent::MechHurt { id, damage, source } => {
                    hurt(id, damage, source);
                }
                ActionEvent::RocketBlast { at, radius, .. }
                | ActionEvent::MechBlast { at, radius, .. }
                | ActionEvent::FuelPumpBlast { at, radius, .. }
                | ActionEvent::BloaterBurst { at, radius, .. } => {
                    for target in targets {
                        let ActorId::Mech(id) = target.id else {
                            continue;
                        };
                        if matches!(event, ActionEvent::MechBlast { id: owner, .. } if id == owner)
                        {
                            continue;
                        }
                        let z =
                            at.z.clamp(target.foot.z + 0.15, target.foot.z + SHAPE.height - 0.15);
                        let closest = target.foot.with_z(z);
                        let distance = at.distance(closest);
                        if distance <= radius + SHAPE.radius
                            && !weapons::is_blast_occluded_3d(&self.stage, at, closest)
                        {
                            let damage = if distance <= 1.65 { 5 } else { 3 };
                            let source = if let ActionEvent::BloaterBurst { id, .. } = event {
                                Some(id)
                            } else {
                                None
                            };
                            hurt(id, damage, source);
                        }
                    }
                }
                _ => {}
            }
        }
        for id in destroyed {
            if let Some(target) = targets.iter().find(|target| target.id == ActorId::Mech(id)) {
                let at = target.foot + Vec3::Z * (SHAPE.height * 0.55);
                let floor = target.pose.floor;
                self.stage.register_dynamic_flash(at, floor, 9.0, 235, 10);
                self.events.push(ActionEvent::MechDestroyed { at, floor });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActionInput, BuildingInfo, BuildingStyle, BuildingUid, CustomCellSpec, Material,
        MonsterKind, StairSegment, Surface, TileKind, WingRect,
    };

    fn signature(game: &ActionGame) -> Vec<Vec<(u64, [MechWeapon; 2], Vec2)>> {
        game.mechs
            .patrols
            .iter()
            .map(|patrol| {
                patrol
                    .members
                    .iter()
                    .map(|mech| (mech.id, mech.weapons, mech.body.position.xy()))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn ordinary_county_mech_patrols_replay_and_keep_casualties_across_atlas_travel() {
        let mut game = ActionGame::county(42);
        let spawn = game.player_tile();
        let mut replay = ActionGame::county(42);
        let initial = signature(&game);
        assert_eq!(initial.len(), COUNTY_ROAD_ENCOUNTER_COUNT);
        for seed in [0, 7, u64::MAX] {
            let other = ActionGame::county(seed);
            assert_eq!(
                other.mechs.patrols.len(),
                COUNTY_ROAD_ENCOUNTER_COUNT,
                "seed {seed}"
            );
        }
        assert_eq!(signature(&replay), initial);
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        let infected_tiles: Vec<_> = county
            .road_pack_routes()
            .flatten()
            .map(|tile| tile.pos())
            .collect();
        assert!(game.mechs.patrols.iter().all(|patrol| {
            patrol
                .route
                .iter()
                .all(|tile| tile.pos().distance(spawn.pos()) >= START_CLEARANCE)
                && patrol.route.iter().all(|tile| {
                    infected_tiles
                        .iter()
                        .all(|other| tile.pos().distance(*other) > 1)
                })
        }));
        assert!(initial.iter().all(|group| (1..=3).contains(&group.len())
            && group.iter().all(|(_, arms, _)| arms[0] != arms[1])));
        let different_seed = ActionGame::county(7);
        let different_loadouts: Vec<_> = different_seed
            .mechs
            .members()
            .map(|mech| mech.weapons)
            .collect();
        let initial_loadouts: Vec<_> = initial
            .iter()
            .flatten()
            .map(|(_, weapons, _)| *weapons)
            .collect();
        assert_ne!(different_loadouts, initial_loadouts);
        assert_eq!(
            replay.teleport(Tile3D::new(700, 700, 0)),
            Some(Tile3D::new(700, 700, 0))
        );
        assert!(replay.mech_views().is_empty());
        assert_eq!(replay.teleport(spawn), Some(spawn));
        assert_eq!(signature(&replay), initial);

        let killed = initial[0][0].0;
        let (wounded, arms, old_pos) = initial[1][0];
        game.mechs.hurt(killed, MAX_HP, None, 0);
        game.mechs.hurt(wounded, 4, None, 0);
        game.teleport(Tile3D::new(700, 700, 0)).unwrap();
        game.monsters.clear();
        for _ in 0..70 {
            game.step(ActionInput::default());
        }
        let traveled = game
            .mechs
            .members()
            .find(|mech| mech.id == wounded)
            .unwrap()
            .body
            .position
            .xy();
        assert!(traveled.distance(old_pos) > 1.0);
        game.teleport(Tile3D::from_vec2(traveled, 0)).unwrap();
        let local = game.mech_views();
        assert!(!local.iter().any(|view| view.id == killed));
        let restored = local.iter().find(|view| view.id == wounded).unwrap();
        assert_eq!(restored.hp, MAX_HP - 4);
        assert_eq!(restored.weapons, arms);
        assert_eq!(restored.pose.position, traveled);
        assert!(ActionGame::residential(42).mech_views().is_empty());
    }

    fn fixture() -> (ActionGame, Vec2) {
        let mut game = ActionGame::county_with_population(World::new(42), false);
        game.monsters.clear();
        let origin = game.player_tile();
        let center = (4..22)
            .flat_map(|d| (-d..=d).map(move |x| Tile3D::new(origin.x + x, origin.y + d, 0)))
            .find(|at| {
                (0..=11).all(|dx| {
                    (-2..=2).all(|dy| {
                        let tile = Tile3D::new(at.x + dx, at.y + dy, 0);
                        game.stage
                            .circle_walkable(tile.center(), 0, SHAPE.radius, false)
                            && game.stage.building_id(tile) == 0
                    })
                })
            })
            .expect("open stretch");
        let from = center.center();
        let end = Tile3D::new(center.x + 11, center.y, 0);
        let route = vec![center, end];
        let (z, support, _) = resolve_actor_support(&game.stage, from, 0);
        let mech = Mech {
            id: 5,
            body: BodyState::from_pose_2d(from, Vec2::new(1.0, 0.0), z, support),
            supported: true,
            hp: MAX_HP,
            cursor: PatrolCursor::at(1),
            pursuit: None,
            retaliate_against: None,
            weapons: [MechWeapon::PowerFist, MechWeapon::Gatling],
            ready: [0, 0],
            firing: None,
            next_breach: 0,
        };
        game.mechs.patrols.push(Patrol {
            route,
            members: vec![mech],
            siege: false,
        });
        game.health = 0;
        (game, from)
    }

    #[test]
    fn mech_ignores_idle_infected_then_uses_an_arm_to_clear_a_blocker() {
        let (mut game, from) = fixture();
        let sidelined = Tile3D::from_vec2(from + Vec2::new(2.0, 1.6), 0);
        game.monsters.push(ai::Monster::new_in_world(
            MonsterId(3),
            MonsterKind::Shambler,
            0,
            sidelined,
            &game.stage,
        ));
        let hp = game.monsters[0].hp;
        for _ in 0..25 {
            game.tick += 1;
            game.step_mechs();
        }
        assert_eq!(game.monsters[0].hp, hp);
        assert!(game.mech_views()[0].pose.position.x > from.x + 0.6);
        let blocker = Tile3D::from_vec2(from + Vec2::new(2.0, 0.0), 0);
        game.monsters.push(ai::Monster::new_in_world(
            MonsterId(4),
            MonsterKind::Shambler,
            0,
            blocker,
            &game.stage,
        ));
        for _ in 0..45 {
            game.tick += 1;
            game.step_mechs();
        }
        assert_eq!(game.monsters[0].hp, hp);
        assert!(!game.monsters[1].is_alive());
        assert!(
            game.events
                .iter()
                .any(|event| matches!(event, ActionEvent::MechShot { id: 5, .. }))
        );
    }

    #[test]
    fn mech_pursuit_breaches_a_wall_and_roof_then_crosses_the_opening() {
        let (mut game, from) = fixture();
        let first = Tile3D::from_vec2(from + Vec2::new(4.0, -2.0), 0);
        let center = Tile3D::new(first.x, first.y + 2, 0);
        let info = BuildingInfo {
            id: 0,
            uid: BuildingUid::default(),
            name: "Mech breach fixture",
            x: first.x,
            y: first.y,
            width: 3,
            height: 5,
            floors: 1,
            style: BuildingStyle::DowntownStorefront,
            front_door: center.pos(),
            foundation_z: game.world().terrain_at(center.center()).unwrap().z,
            wings: [WingRect::default(); crate::MAX_BUILDING_WINGS],
            wing_count: 0,
        };
        let cells = (0..3)
            .flat_map(|dx| {
                (0..5).map(move |dy| CustomCellSpec {
                    pos: Position::new(first.x + dx, first.y + dy),
                    floor: 0,
                    surface: Surface::WoodFloor,
                    kind: if dx == 0 {
                        TileKind::ExteriorWall
                    } else {
                        TileKind::Empty
                    },
                    material: if dx == 0 {
                        Material::WoodSiding
                    } else {
                        Material::None
                    },
                    indoor: true,
                    load_bearing: dx == 0,
                    stair_dir: (0, 0),
                    stair_segment: StairSegment::Single,
                    door_axis: None,
                })
            })
            .collect::<Vec<_>>();
        game.stamp_custom_building(info, &cells);
        let mech = &mut game.mechs.patrols[0].members[0];
        mech.pursuit = Some(Pursuit {
            id: ActorId::Player,
            goal: from + Vec2::new(8.0, 0.0),
            seen: 0,
        });
        for _ in 0..420 {
            game.events.clear();
            game.tick += 1;
            game.step_mechs();
            let targets = game.mechs.targets(&game.stage).collect::<Vec<_>>();
            game.apply_mech_damage(0, &targets);
        }
        assert_eq!(game.stage.tile_kind(center), TileKind::Rubble);
        assert!(game.mech_roof_open_at(center));
        let view = game.mech_views()[0];
        assert!(view.pose.position.x >= center.center().x + 1.0, "{view:?}");
        assert_eq!(view.hp, MAX_HP);
        game.teleport(Tile3D::new(700, 700, 0)).unwrap();
        game.teleport(Tile3D::from_vec2(from, 0)).unwrap();
        assert_eq!(game.stage.tile_kind(center), TileKind::Rubble);
        assert!(game.mech_roof_open_at(center));
    }

    #[test]
    fn siege_mech_breaches_a_fort_gate_without_a_visible_target() {
        let mut game = ActionGame::fort_defense(42).unwrap();
        let fort = game.fort_layout().unwrap();
        let gate = fort.gates[0].clone();
        let spawn = Tile3D::new(gate.outside_apron.x, gate.outside_apron.y - 5, 0);
        let keep = Tile3D::from_pos(fort.center, 0);
        let Stage::County(county) = &mut game.stage else {
            panic!();
        };
        for defender in county.local_scavengers(game.player.position) {
            county.damage_scavenger(defender.id, u8::MAX);
        }
        game.health = 0;
        game.mechs
            .spawn_siege_mech(15, vec![spawn, gate.outside_apron, gate.inside_apron, keep]);
        assert!(matches!(
            game.stage.tile_kind(gate.door),
            TileKind::Door { open: false, .. }
        ));
        for _ in 0..420 {
            game.events.clear();
            game.tick += 1;
            game.step_mechs();
            game.process_collapses();
            if game.mech_views()[0].pose.position.y > gate.door.center().y + 1.0 {
                break;
            }
        }
        assert_eq!(game.stage.tile_kind(gate.door), TileKind::Rubble);
        let mech = game.mech_views()[0];
        assert!(
            mech.pose.position.y > gate.door.center().y + 1.0,
            "{mech:?}"
        );
    }

    #[test]
    fn a_mech_detects_a_wall_that_grazes_its_capsule_off_center() {
        use crate::SpatialWorld;
        let (mut game, from) = fixture();
        let wall = Tile3D::from_vec2(from + Vec2::new(4.0, 1.0), 0);
        let info = BuildingInfo {
            id: 0,
            uid: BuildingUid::default(),
            name: "Mech jamb fixture",
            x: wall.x,
            y: wall.y,
            width: 1,
            height: 2,
            floors: 1,
            style: BuildingStyle::DowntownStorefront,
            front_door: wall.pos(),
            foundation_z: game.world().terrain_at(wall.center()).unwrap().z,
            wings: [WingRect::default(); crate::MAX_BUILDING_WINGS],
            wing_count: 0,
        };
        let cells = [0, 1].map(|dy| CustomCellSpec {
            pos: Position::new(wall.x, wall.y + dy),
            floor: 0,
            surface: Surface::WoodFloor,
            kind: TileKind::ExteriorWall,
            material: Material::WoodSiding,
            indoor: true,
            load_bearing: true,
            stair_dir: (0, 0),
            stair_segment: StairSegment::Single,
            door_axis: None,
        });
        game.stamp_custom_building(info, &cells);
        let at = from + Vec2::new(2.8, 0.0);
        let foot = at.extend(resolve_actor_support(&game.stage, at, 0).0);
        let direction = Vec2::new(1.0, 0.0);
        let waist = foot + Vec3::Z * 0.85;
        assert!(
            game.stage
                .sphere_cast(waist, waist + Vec3::X * 1.13, 0.34)
                .is_none()
        );
        let hit = breach_obstruction(&game.stage, foot, direction)
            .expect("mech-width flank probe hits the jamb");
        assert!(
            matches!(hit.surface, HitSurface::Collider(ColliderKind::Wall { tile }) if tile == wall)
        );
    }

    #[test]
    fn sight_starts_mech_fire_and_player_rounds_damage_armor() {
        let (mut game, from) = fixture();
        game.health = game.max_health;
        let player_position = Tile3D::from_vec2(from + Vec2::new(8.0, 0.0), 0);
        assert_eq!(game.teleport(player_position), Some(player_position));
        game.inventory.owned_mask |= Weapon::Pistol.bit();
        game.inventory.equipped = Some(Weapon::Pistol);
        game.inventory.mag[Weapon::Pistol.slot()] = 3;
        game.step(ActionInput {
            aim: Some(Vec2::new(-1.0, 0.0)),
            fire: true,
            ..ActionInput::default()
        });
        assert!(game.events.iter().any(|event| matches!(
            event,
            ActionEvent::MechShot {
                id: 5,
                weapon: MechWeapon::Gatling,
                ..
            }
        )));
        assert_eq!(game.health, game.max_health - 1);
        assert!(game.mech_views()[0].hp < MAX_HP);
    }
    #[test]
    fn destroying_a_mech_emits_one_cosmetic_blast() {
        let (mut game, _) = fixture();
        let targets: Vec<_> = game.mechs.targets(&game.stage).collect();
        let hit = ActionEvent::MechHurt {
            id: 5,
            damage: MAX_HP,
            source: None,
        };
        game.events = vec![hit, hit];
        game.apply_mech_damage(0, &targets);
        assert!(game.mech_views().is_empty());
        let wrecks: Vec<_> = game
            .events
            .iter()
            .filter_map(ActionEvent::blast_visual)
            .collect();
        assert_eq!(wrecks.len(), 1);
        let (kind, at, floor, _) = wrecks[0];
        assert_eq!(kind, crate::BlastKind::MechWreck);
        assert_eq!(at, targets[0].foot + Vec3::Z * (SHAPE.height * 0.55));
        assert_eq!(floor, targets[0].pose.floor);
    }

    #[test]
    fn a_mech_acquires_and_hits_a_visible_scavenger() {
        let (mut game, from) = fixture();
        let position = from + Vec2::new(8.0, 0.0);
        let scavenger = CombatTarget::scavenger(
            crate::GroupMemberId {
                group: crate::GroupId::RoadPack(0),
                slot: 0,
            },
            Pose {
                position,
                facing: Vec2::new(-1.0, 0.0),
                floor: 0,
            },
            position.extend(resolve_actor_support(&game.stage, position, 0).0),
        );
        let patrol = &mut game.mechs.patrols[0];
        let intent =
            patrol.members[0].step(&game.stage, &patrol.route, false, 1, &[scavenger], &[], &[]);
        let Some(Intent::Attack { target, slot, from }) = intent else {
            panic!("expected a shot at the visible scavenger");
        };
        let weapon = patrol.members[0].weapons[slot];
        game.fire_mech(5, weapon, from, target);
        assert!(game.events.iter().any(|event| matches!(
            *event, ActionEvent::ScavengerHurt { id, damage: 1 } if ActorId::Scavenger(id) == scavenger.id
        )));
    }

    #[test]
    fn a_shooter_bolt_can_provoke_retaliation_off_the_patrol_route() {
        use crate::{ProjectileId, ProjectileKind};
        let (mut game, from) = fixture();
        let shooter = Tile3D::from_vec2(from + Vec2::new(0.0, 2.0), 0);
        let shooter_id = MonsterId(6);
        game.monsters.push(ai::Monster::new_in_world(
            shooter_id,
            MonsterKind::Shooter,
            0,
            shooter,
            &game.stage,
        ));
        let base = game.mech_views()[0].base_z;
        game.projectiles.push(weapons::Projectile {
            id: ProjectileId(50),
            kind: ProjectileKind::ShooterBolt,
            owner: ActorId::Infected(shooter_id),
            position: (from + Vec2::new(0.0, 1.05)).extend(base + 0.75),
            velocity: Vec3::new(0.0, -20.0, 0.0),
            floor: 0,
            radius: 0.10,
            remaining_range: 5.0,
        });
        game.step(ActionInput::default());
        assert_eq!(game.mech_views()[0].hp, MAX_HP - 1);
        assert!(game.events.iter().any(|event| matches!(
            *event, ActionEvent::MechHurt { id: 5, source: Some(id), .. } if id == shooter_id
        )));
        game.events.clear();
        game.tick += 1;
        game.step_mechs();
        assert!(game.events.iter().any(|event| matches!(
            event,
            ActionEvent::MechShot {
                id: 5,
                weapon: MechWeapon::Gatling,
                ..
            }
        )));
    }
}
