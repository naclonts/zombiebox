use super::CountyStage;
use crate::action::ai::Monster;
use crate::action::{ActionEvent, SurvivorView, Tile3D, Vec2, Weapon, damage_monster, mix64};
use crate::spatial::resolve_tile_support;
use crate::world::encounters::road_pack_route;
use crate::{MonsterId, Position, World};

const SURVIVOR_ID_PREFIX: u64 = 1 << 59;
const SURVIVOR_COUNT: usize = 3;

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
            waypoint: slot % route.len(),
            hp: 4,
            variant: slot as u8,
            cooldown: (slot as u8) * 10,
        });
        self.survivor_pack = Some(SurvivorPack { route, members });
    }

    pub(in crate::action) fn step_survivor_pack(
        &mut self,
        tick: u64,
        monsters: &mut [Monster],
        events: &mut Vec<ActionEvent>,
    ) {
        let Some(pack) = &mut self.survivor_pack else {
            return;
        };
        if tick % 2 != 0 {
            return;
        }
        for (slot, member) in pack.members.iter_mut().enumerate() {
            if member.hp == 0 {
                continue;
            }
            let firing_pos = member.pos;
            member.waypoint = (member.waypoint + 1 + slot % 2) % pack.route.len();
            member.pos = pack.route[member.waypoint].center();
            member.cooldown = member.cooldown.saturating_sub(1);
            if member.cooldown == 0
                && let Some(target) = monsters
                    .iter_mut()
                    .filter(|m| m.is_targetable())
                    .filter(|m| m.floor == 0 && m.pos.distance(firing_pos) <= 64.0)
                    .min_by(|a, b| {
                        a.pos
                            .distance(firing_pos)
                            .total_cmp(&b.pos.distance(firing_pos))
                    })
            {
                let dir = (target.pos - member.pos).normalized();
                events.push(ActionEvent::ShotFired {
                    weapon: Weapon::Pistol,
                    from: firing_pos.extend(0.8),
                    muzzle: firing_pos.extend(0.95),
                    floor: 0,
                    facing: dir,
                    dir: dir.extend(0.0),
                });
                damage_monster(target, 1, Vec2::ZERO, 2, false, events);
                member.cooldown = 45;
            }
        }
        // Infected that reach the group can wound a survivor. This is a small
        // deterministic melee exchange and never considers the player/Spot.
        for monster in monsters
            .iter()
            .filter(|m| m.is_targetable() && m.floor == 0)
        {
            if tick % 45 != (monster.id.0 as u64 % 45) {
                continue;
            }
            if let Some(member) = pack.members.iter_mut().filter(|m| m.hp > 0).min_by(|a, b| {
                a.pos
                    .distance(monster.pos)
                    .total_cmp(&b.pos.distance(monster.pos))
            }) && member.pos.distance(monster.pos) <= 1.1
            {
                member.hp = member.hp.saturating_sub(1);
            }
        }
    }

    pub(in crate::action) fn survivor_views(&self) -> Vec<SurvivorView> {
        let Some(pack) = &self.survivor_pack else {
            return Vec::new();
        };
        pack.members
            .iter()
            .filter(|m| m.hp > 0 && self.contains_world_tile(Tile3D::from_vec2(m.pos, 0).pos()))
            .map(|m| {
                let tile = Tile3D::from_vec2(m.pos, 0);
                let (base_z, _, _) = resolve_tile_support(self, tile);
                SurvivorView {
                    id: m.id.0,
                    pose: crate::action::Pose {
                        position: m.pos,
                        facing: Vec2::new(1.0, 0.0),
                        floor: 0,
                    },
                    hp: m.hp,
                    max_hp: 4,
                    variant: m.variant,
                    base_z,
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
        .map(|(_, _, route)| route)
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
        let before = game.survivor_views();
        game.step(ActionInput::default());
        game.step(ActionInput::default());
        let after = game.survivor_views();
        assert_eq!(
            before.iter().map(|view| view.id).collect::<Vec<_>>(),
            after.iter().map(|view| view.id).collect::<Vec<_>>()
        );
        assert!(
            before
                .iter()
                .zip(&after)
                .any(|(before, after)| before.pose.position != after.pose.position)
        );
    }

    #[test]
    fn survivor_pack_fires_a_seeded_pistol_hit() {
        let mut game = ActionGame::county(42);
        let Stage::County(county) = &game.stage else {
            panic!("expected county")
        };
        let survivor = county
            .survivor_pack
            .as_ref()
            .expect("survivor pack")
            .members[0]
            .pos;
        let target = game
            .monsters
            .iter_mut()
            .find(|monster| monster.is_targetable())
            .expect("road infected");
        target.pos = survivor + Vec2::new(1.0, 0.0);
        target.ensure_body_synced(&game.stage);
        let target_id = target.id;
        let hp = target.hp;
        game.step(ActionInput::default());
        game.step(ActionInput::default());
        assert!(game.events.iter().any(|event| matches!(
            event,
            ActionEvent::ShotFired {
                weapon: Weapon::Pistol,
                ..
            }
        )));
        assert!(
            game.monsters
                .iter()
                .any(|monster| monster.id == target_id && monster.hp < hp)
        );
    }
}
