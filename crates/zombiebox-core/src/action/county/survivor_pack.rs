use super::CountyStage;
use crate::action::ai::Monster;
use crate::action::audio::PISTOL_HEARING_RANGE;
use crate::action::{
    ActionEvent, DT, PLAYER_MAX_SPEED, SurvivorView, Tile3D, Vec2, WEAPON_MUZZLE_HEIGHT, Weapon,
    damage_monster, mix64, weapon_spec,
};
use crate::spatial::{QueryFilter, Ray3, SpatialWorld, Vec3, resolve_actor_support};
use crate::world::encounters::road_pack_route;
use crate::{MonsterId, Position, World};

const SURVIVOR_ID_PREFIX: u64 = 1 << 59;
const SURVIVOR_COUNT: usize = 3;
const SURVIVOR_STEP_DISTANCE: f32 = PLAYER_MAX_SPEED * DT;
const SHOT_COOLDOWN: u8 = 45;
const RECOIL_INTERVALS: u8 = 6;

#[derive(Clone)]
pub(super) struct SurvivorPack {
    pub(super) route: Vec<Tile3D>,
    pub(super) members: [SurvivorMember; SURVIVOR_COUNT],
}

#[derive(Clone)]
pub(super) struct SurvivorMember {
    pub(super) id: MonsterId,
    pub(super) pos: Vec2,
    pub(super) waypoint: usize,
    pub(super) hp: u8,
    pub(super) variant: u8,
    pub(super) cooldown: u8,
    shot_facing: Vec2,
}

impl CountyStage {
    pub(in crate::action) fn install_survivor_pack(
        &mut self,
        world: &World,
        start: Position,
        reserved: &[Position],
    ) {
        let mut blocked = reserved.to_vec();
        for pack in &self.road_packs {
            blocked.extend(pack.route.iter().map(|tile| tile.pos()));
        }
        let route = road_pack_route(world, start, &blocked)
            .or_else(|| quiet_road_route(world, start, &blocked));
        let Some(route) = route else { return };
        let route: Vec<_> = route.into_iter().map(|p| Tile3D::from_pos(p, 0)).collect();
        let key = mix64(world.seed() ^ 0x7375_7276_6976_6f72) & ((1 << 59) - 8);
        let members = std::array::from_fn(|slot| SurvivorMember {
            id: MonsterId(SURVIVOR_ID_PREFIX | key | slot as u64),
            pos: route[slot % route.len()].center(),
            waypoint: (slot + 1) % route.len(),
            hp: 4,
            variant: slot as u8,
            cooldown: (slot as u8) * 10,
            shot_facing: Vec2::ZERO,
        });
        self.survivor_pack = Some(SurvivorPack { route, members });
    }

    pub(in crate::action) fn step_survivor_pack(
        &mut self,
        tick: u64,
        listener: Vec3,
        monsters: &mut [Monster],
        events: &mut Vec<ActionEvent>,
    ) {
        let Some(mut pack) = self.survivor_pack.take() else {
            return;
        };
        let combat_tick = tick % 2 == 0;
        for member in &mut pack.members {
            if member.hp == 0 {
                continue;
            }
            let destination = pack.route[member.waypoint].center();
            let offset = destination - member.pos;
            if offset.length_squared() <= SURVIVOR_STEP_DISTANCE * SURVIVOR_STEP_DISTANCE {
                member.pos = destination;
                member.waypoint = (member.waypoint + 1) % pack.route.len();
            } else {
                member.pos += offset.clamp_length(SURVIVOR_STEP_DISTANCE);
            }

            if combat_tick {
                member.cooldown = member.cooldown.saturating_sub(1);
            }
        }
        if combat_tick {
            self.step_survivor_combat(&mut pack, tick, listener, monsters, events);
        }
        self.survivor_pack = Some(pack);
    }

    fn step_survivor_combat(
        &self,
        pack: &mut SurvivorPack,
        tick: u64,
        listener: Vec3,
        monsters: &mut [Monster],
        events: &mut Vec<ActionEvent>,
    ) {
        let muzzles = pack.members.each_ref().map(|member| {
            if member.hp == 0 || member.pos.distance(listener.xy()) >= PISTOL_HEARING_RANGE {
                return None;
            }
            let (base_z, _, _) = resolve_actor_support(self, member.pos, 0);
            let muzzle = member.pos.extend(base_z + WEAPON_MUZZLE_HEIGHT);
            ((muzzle - listener).length() < PISTOL_HEARING_RANGE).then_some(muzzle)
        });
        if muzzles.iter().all(Option::is_none) {
            return;
        }
        let targets = |m: &&mut Monster| m.is_targetable() && m.floor == 0;
        let range = weapon_spec(Weapon::Pistol).range;
        for (member, muzzle) in pack.members.iter_mut().zip(muzzles) {
            let Some(from) = muzzle.filter(|_| member.cooldown == 0) else {
                continue;
            };
            let mut closest = range;
            let mut target = None;
            for monster in monsters.iter_mut().filter(targets) {
                let at = monster.body.position + Vec3::new(0.0, 0.0, monster.spec().height * 0.6);
                let distance = (at - from).length();
                if distance < closest && self.clear_shot(from, at) {
                    closest = distance;
                    target = Some((monster, at));
                }
            }
            if let Some((target, at)) = target {
                let direction = (at - from).xy().normalized();
                member.shot_facing = direction;
                member.cooldown = SHOT_COOLDOWN;
                events.push(ActionEvent::SurvivorShot {
                    muzzle: from + (at - from).normalized() * 0.3,
                    floor: 0,
                });
                damage_monster(target, 1, Vec2::ZERO, 2, false, events);
            }
        }
        // One nearby survivor can be wounded by each infected melee strike.
        for monster in monsters.iter_mut().filter(targets) {
            if tick % 45 != monster.id.0 % 45 {
                continue;
            }
            let at = monster.body.position + Vec3::new(0.0, 0.0, monster.spec().height * 0.6);
            let closest = pack
                .members
                .iter_mut()
                .zip(muzzles)
                .filter_map(|(member, muzzle)| {
                    muzzle.filter(|_| member.hp > 0).map(|from| (member, from))
                })
                .filter_map(|(member, from)| {
                    let distance = (at - from).length();
                    (distance <= 1.1 && self.clear_shot(from, at)).then_some((member, distance))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((member, _)) = closest {
                member.hp -= 1;
            }
        }
    }

    fn clear_shot(&self, from: Vec3, to: Vec3) -> bool {
        let Some((ray, distance)) = Ray3::from_points(from, to) else {
            return true;
        };
        distance <= 0.08
            || self
                .raycast_filtered(ray, distance - 0.04, QueryFilter::LINE_OF_SIGHT)
                .is_none()
    }

    pub(in crate::action) fn survivor_views(&self) -> Vec<SurvivorView> {
        let Some(pack) = &self.survivor_pack else {
            return Vec::new();
        };
        pack.members
            .iter()
            .filter(|m| m.hp > 0 && self.contains_world_tile(Tile3D::from_vec2(m.pos, 0).pos()))
            .map(|m| {
                let (base_z, _, _) = resolve_actor_support(self, m.pos, 0);
                let firing = m.cooldown > SHOT_COOLDOWN - RECOIL_INTERVALS;
                SurvivorView {
                    id: m.id.0,
                    pose: crate::action::Pose {
                        position: m.pos,
                        facing: if firing && m.shot_facing != Vec2::ZERO {
                            m.shot_facing
                        } else {
                            (pack.route[m.waypoint].center() - m.pos).normalized()
                        },
                        floor: 0,
                    },
                    hp: m.hp,
                    max_hp: 4,
                    variant: m.variant,
                    base_z,
                    firing,
                }
            })
            .collect()
    }
}

fn quiet_road_route(world: &World, start: Position, blocked: &[Position]) -> Option<Vec<Position>> {
    let town = world.town_plan()?;
    town.roads
        .iter()
        .enumerate()
        .filter_map(|(index, road)| {
            let mut best = Vec::new();
            let mut run = Vec::new();
            for &p in &road.centerline {
                let clear = p.distance(start) > 20 && blocked.iter().all(|q| p.distance(*q) > 1);
                if clear {
                    run.push(p);
                } else if run.len() > best.len() {
                    best = std::mem::take(&mut run);
                } else {
                    run.clear();
                }
            }
            if run.len() > best.len() {
                best = run;
            }
            (best.len() >= 8).then_some((best.len(), mix64(world.seed() ^ index as u64), best))
        })
        .max_by_key(|(len, tie, _)| (*len, *tie))
        .map(|(_, _, mut route)| {
            // Follow the same road back from the end of the fallback route.
            let outbound_len = route.len();
            route.extend_from_within(1..outbound_len - 1);
            route[outbound_len..].reverse();
            route
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{ActionGame, ActionInput, Stage};

    #[test]
    fn seed_42_survivors_have_separate_stable_routes_and_views() {
        let mut game = ActionGame::county(42);
        let Stage::County(county) = &game.stage else {
            panic!("expected county")
        };
        let pack = county.survivor_pack.as_ref().expect("survivor pack");
        assert_eq!(pack.members.len(), SURVIVOR_COUNT);
        let ids: Vec<_> = pack.members.iter().map(|member| member.id).collect();
        assert!(ids.windows(2).all(|pair| pair[0] != pair[1]));
        assert!(pack.route.iter().all(|tile| {
            county.road_packs.iter().all(|infected| {
                infected
                    .route
                    .iter()
                    .all(|other| tile.manhattan_2d(*other) > 1)
            })
        }));
        assert_eq!(game.survivor_views().len(), SURVIVOR_COUNT);
        let start = game.survivor_views();
        let mut previous = start.clone();
        for _ in 0..24 {
            game.step(ActionInput::default());
            let current = game.survivor_views();
            assert_eq!(current.len(), SURVIVOR_COUNT);
            for (before, after) in previous.iter().zip(&current) {
                assert_eq!(before.id, after.id);
                let speed = before.pose.position.distance(after.pose.position) / DT;
                assert!(
                    speed <= PLAYER_MAX_SPEED + 0.005,
                    "survivor {} moved at {speed} units/s",
                    after.id
                );
            }
            previous = current;
        }
        for (before, after) in start.iter().zip(&previous) {
            assert!(before.pose.position.distance(after.pose.position) > 0.5);
        }
    }

    #[test]
    fn distant_survivors_patrol_without_fighting_at_seed_42_spawn() {
        let mut game = ActionGame::county(42);
        let initial = game.survivor_views();
        for _ in 0..60 {
            game.step(ActionInput::default());
            assert!(
                !game
                    .events()
                    .iter()
                    .any(|event| matches!(event, ActionEvent::SurvivorShot { .. }))
            );
        }
        let later = game.survivor_views();
        assert_eq!(later.len(), initial.len());
        for (before, after) in initial.iter().zip(&later) {
            assert_ne!(before.pose.position, after.pose.position);
            assert_eq!(before.hp, after.hp);
        }
    }

    #[test]
    fn survivor_pack_fires_a_grounded_pistol_shot_when_player_is_near() {
        let mut game = ActionGame::county(42);
        let survivor = game.survivor_views()[0];
        let nearby = Tile3D::from_vec2(survivor.pose.position + Vec2::new(6.0, 0.0), 0);
        game.teleport(nearby)
            .expect("walkable road near the patrol");
        let Stage::County(county) = &mut game.stage else {
            panic!("expected county")
        };
        let player_eye = game.player_body.position + Vec3::new(0.0, 0.0, 0.8);
        let mut target = game
            .monsters
            .iter()
            .find(|monster| monster.is_targetable())
            .expect("road infected")
            .clone();
        target.pos = survivor.pose.position + Vec2::new(1.0, 0.0);
        target.ensure_body_synced(county.as_ref());
        let hp = target.hp;
        let mut events = Vec::new();
        county.step_survivor_pack(
            2,
            player_eye,
            std::slice::from_mut(&mut target),
            &mut events,
        );
        let muzzle = events
            .iter()
            .find_map(|event| match event {
                ActionEvent::SurvivorShot { muzzle, .. } => Some(*muzzle),
                _ => None,
            })
            .expect("nearby pistol shot");
        assert!(target.hp < hp);
        let shooter = county.survivor_views()[0];
        assert!(shooter.firing);
        assert!(muzzle.x > shooter.pose.position.x);
        assert!((muzzle.z - shooter.base_z - WEAPON_MUZZLE_HEIGHT).abs() < 0.3);
    }
}
