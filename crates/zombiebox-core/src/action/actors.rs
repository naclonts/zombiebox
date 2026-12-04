//! Identity and geometry shared by combat and NPC perception.

use super::groups::GroupMemberId;
use super::robot::{ROBOT_SHAPE, Robot};
use super::{
    ActionEvent, MonsterId, PLAYER_HURT_IFRAMES, PLAYER_SHAPE, Pose, WEAPON_MUZZLE_HEIGHT,
};
use crate::spatial::kinematics::BodyObstacle;
use crate::spatial::{BodyShape, Vec2, Vec3};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActorId {
    Player,
    Robot,
    Scavenger(GroupMemberId),
    Infected(MonsterId),
    Mech(u64),
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Faction {
    Survivors,
    Infected,
    Mechs,
}

impl ActorId {
    pub(super) fn faction(self) -> Faction {
        match self {
            Self::Player | Self::Robot | Self::Scavenger(_) => Faction::Survivors,
            Self::Infected(_) => Faction::Infected,
            Self::Mech(_) => Faction::Mechs,
        }
    }
}

impl Faction {
    pub(super) fn hostile_to(self, other: Self) -> bool {
        self != other
            && !matches!(
                (self, other),
                (Self::Infected, Self::Mechs) | (Self::Mechs, Self::Infected)
            )
    }
}

#[derive(Clone, Copy)]
pub(super) struct CombatTarget {
    pub id: ActorId,
    pub pose: Pose,
    pub foot: Vec3,
    pub shape: BodyShape,
}

impl CombatTarget {
    pub fn player(pose: Pose, foot: Vec3, radius: f32) -> Self {
        Self {
            id: ActorId::Player,
            pose,
            foot,
            shape: BodyShape::new(radius, PLAYER_SHAPE.height),
        }
    }

    pub fn scavenger(id: GroupMemberId, pose: Pose, foot: Vec3) -> Self {
        Self {
            id: ActorId::Scavenger(id),
            pose,
            foot,
            shape: PLAYER_SHAPE,
        }
    }

    pub(super) fn infected(monster: &super::ai::Monster) -> Self {
        Self {
            id: ActorId::Infected(monster.id),
            pose: Pose {
                position: monster.pos,
                facing: monster.facing,
                floor: monster.floor,
            },
            foot: monster.body.position,
            shape: monster.spec().body_shape(),
        }
    }

    pub fn robot(robot: &Robot) -> Option<Self> {
        let view = robot.view();
        (view.active && view.health > 0).then_some(Self {
            id: ActorId::Robot,
            pose: view.pose,
            foot: view.pose.position.extend(view.base_z),
            shape: ROBOT_SHAPE,
        })
    }

    pub fn chest(self) -> Vec3 {
        self.foot + Vec3::Z * WEAPON_MUZZLE_HEIGHT.min(self.shape.height * 0.8)
    }

    pub(super) fn movement_obstacle(self) -> BodyObstacle {
        BodyObstacle {
            foot: self.foot,
            shape: self.shape,
        }
    }
}

pub(super) struct SurvivorDamage<'a> {
    pub health: &'a mut u8,
    pub iframes: &'a mut u8,
    pub knockback: &'a mut Vec2,
    pub robot: Option<&'a mut Robot>,
}

impl SurvivorDamage<'_> {
    pub fn hurt(
        &mut self,
        target: CombatTarget,
        from: Vec3,
        damage: u8,
        impulse: Vec2,
        shove_during_iframes: bool,
        events: &mut Vec<ActionEvent>,
    ) {
        match target.id {
            ActorId::Robot => {
                if let Some(robot) = &mut self.robot {
                    robot.hurt(damage, impulse);
                }
            }
            ActorId::Player => {
                if shove_during_iframes || *self.iframes == 0 {
                    *self.knockback += impulse;
                }
                if *self.iframes == 0 {
                    *self.health = self.health.saturating_sub(damage);
                    *self.iframes = PLAYER_HURT_IFRAMES;
                    events.push(ActionEvent::PlayerHurt {
                        at: target.foot,
                        floor: target.pose.floor,
                        damage,
                        remaining_hp: *self.health,
                        from,
                    });
                }
            }
            ActorId::Scavenger(id) => events.push(ActionEvent::ScavengerHurt { id, damage }),
            ActorId::Infected(_) => {}
            ActorId::Mech(id) => events.push(ActionEvent::MechHurt {
                id,
                damage,
                source: None,
            }),
        }
    }
}
