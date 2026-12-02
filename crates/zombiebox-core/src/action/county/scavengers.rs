//! Run-owned scavenger population and supply accounting.
mod economy;
#[cfg(test)]
mod exploration_tests;
mod schedule;

use super::{CacheClaimant, CountyStage};
use crate::action::ai::Pathfinder;
use crate::action::fort::FortPostRole;
use crate::action::groups::{GroupId, GroupMemberId, GroupRoster, RegionKey};
use crate::action::weapons::Inventory;
use crate::action::{
    BuildingId, CacheId, CacheLoot, CombatWorld, DT, Pose, SurvivorView, Tile3D, TileObstruction,
    Vec2, Weapon,
};
use crate::spatial::resolve_actor_support;
use crate::world::scavengers::{
    SiteKey, SitePlan, describe_region, search_route, site_route, site_stair_link,
};
use crate::{CHUNK_SIZE, Position, World};
use economy::Supplies;
use std::collections::{BTreeMap, BTreeSet};

const MOVE_SPEED: f32 = 4.16;
const SEARCH_TICKS: u64 = 120;
const RESUPPLY_SEARCH_TICKS: u64 = SEARCH_TICKS / 4;
const DEFEND_SEARCH_BUDGET: usize = 2;
const DECISION_TICKS: u64 = 300;
const DETAIL_ENTER_DISTANCE: f32 = 40.0;
const DETAIL_EXIT_DISTANCE: f32 = 52.0;
const DETAIL_LIMIT: usize = 24;

#[derive(Clone, Debug)]
pub(in crate::action) struct DefenderSpec {
    pub post: Tile3D,
    pub facing: Vec2,
    pub floor_role: FortPostRole,
    pub initial_loot: Vec<CacheLoot>,
}

#[derive(Clone, Debug)]
pub(in crate::action) struct DefenseConfig {
    pub fort_min: Position,
    pub fort_max: Position,
    pub posts: Vec<(Tile3D, Vec2, FortPostRole)>,
    pub resupply_caches: Vec<CacheId>,
    pub breather_active: bool,
    pub active_threats: Vec<Tile3D>,
}

pub(super) enum GroupDuty {
    Scavenge,
    Defend(DefenseConfig),
}

#[derive(Clone)]
struct Human {
    pose: Pose,
    hp: u8,
    inventory: Inventory,
    cargo: Supplies,
    route: Vec<Tile3D>,
    goal: Option<Tile3D>,
    resupply_cache: Option<CacheId>,
    retry_at: u64,
    search_at: Option<u64>,
    firing_until: u64,
    last_flame: Option<u64>,
    speed: f32,
    last_tick: u64,
    door_wait_until: u64,
    door_to_close: Option<Tile3D>,
}

struct Group {
    duty: GroupDuty,
    home: SitePlan,
    sites: BTreeMap<SiteKey, SitePlan>,
    site_routes: BTreeMap<SiteKey, Vec<Tile3D>>,
    searched_sites: BTreeSet<SiteKey>,
    site_progress: BTreeMap<SiteKey, usize>,
    scouting_site: Option<SiteKey>,
    search_index: usize,
    routes: BTreeMap<CacheId, Vec<Tile3D>>,
    roster: GroupRoster<Human>,
    stock: Supplies,
    lost: Supplies,
    target: Option<(CacheId, Tile3D)>,
    returning: bool,
    next_decision: u64,
    depleted: BTreeSet<CacheId>,
    completed_trips: u64,
    collector_slot: u8,
    escort_slot: Option<u8>,
    fatigue: u8,
    successes: BTreeMap<CacheId, u32>,
}

pub(super) struct Population {
    now: u64,
    auto_activate_regions: bool,
    groups: BTreeMap<RegionKey, Group>,
    activated: BTreeSet<RegionKey>,
    pathfinder: Pathfinder,
    schedule: schedule::Schedule,
    detailed: BTreeSet<GroupMemberId>,
    door_events: Vec<Tile3D>,
    door_close_requests: Vec<Tile3D>,
}

impl Default for Population {
    fn default() -> Self {
        Self::new(true)
    }
}

#[derive(Clone)]
pub(in crate::action) struct ScavengerTarget {
    pub id: GroupMemberId,
    pub pose: Pose,
    pub base_z: f32,
    pub hp: u8,
    pub inventory: Inventory,
    pub last_flame: Option<u64>,
}

impl Population {
    pub(super) fn new(auto_activate_regions: bool) -> Self {
        Self {
            now: 0,
            auto_activate_regions,
            groups: BTreeMap::new(),
            activated: BTreeSet::new(),
            pathfinder: Pathfinder::default(),
            schedule: schedule::Schedule::default(),
            detailed: BTreeSet::new(),
            door_events: Vec::new(),
            door_close_requests: Vec::new(),
        }
    }

    pub(super) fn install_fort_defenders(
        &mut self,
        region: RegionKey,
        home: SitePlan,
        specs: &[DefenderSpec],
        mut config: DefenseConfig,
    ) {
        if config.posts.is_empty() {
            config.posts = specs
                .iter()
                .map(|spec| (spec.post, spec.facing, spec.floor_role))
                .collect();
        }
        let id = GroupId::Scavengers(region);
        let tick = self.now;
        let roster = GroupRoster::new(id, specs.len(), |member_id| {
            let spec = &specs[member_id.slot as usize];
            let mut inventory = Inventory::new();
            for &loot in &spec.initial_loot {
                let _ = inventory.accept_loot(loot);
            }
            let facing = if spec.facing.length_squared() > 1e-4 {
                spec.facing.normalized()
            } else {
                Vec2::new(0.0, -1.0)
            };
            Human {
                pose: Pose {
                    position: spec.post.center(),
                    facing,
                    floor: spec.post.floor,
                },
                hp: 6,
                inventory,
                cargo: Supplies::default(),
                route: Vec::new(),
                goal: None,
                resupply_cache: None,
                retry_at: tick,
                search_at: None,
                firing_until: 0,
                last_flame: None,
                speed: 0.0,
                last_tick: tick,
                door_wait_until: 0,
                door_to_close: None,
            }
        });
        let focus = Position::new(
            (config.fort_min.x + config.fort_max.x) / 2,
            (config.fort_min.y + config.fort_max.y) / 2,
        );
        self.activated.insert(region);
        self.groups.insert(
            region,
            Group {
                duty: GroupDuty::Defend(config),
                home,
                sites: BTreeMap::new(),
                site_routes: BTreeMap::new(),
                searched_sites: BTreeSet::new(),
                site_progress: BTreeMap::new(),
                scouting_site: None,
                search_index: 0,
                routes: BTreeMap::new(),
                roster,
                stock: Supplies::default(),
                lost: Supplies::default(),
                target: None,
                returning: false,
                next_decision: tick.saturating_add(1),
                depleted: BTreeSet::new(),
                completed_trips: 0,
                collector_slot: 0,
                escort_slot: None,
                fatigue: 0,
                successes: BTreeMap::new(),
            },
        );
        self.schedule.insert(schedule::Deadline {
            tick: tick.saturating_add(1),
            district: region,
            member: GroupMemberId { group: id, slot: 0 },
        });
        self.select_detailed(focus);
    }

    fn select_detailed(&mut self, focus: Position) {
        let focus = Vec2::new(focus.x as f32 + 0.5, focus.y as f32 + 0.5);
        let mut detailed = BTreeSet::new();
        let mut candidates = Vec::new();
        for group in self.groups.values() {
            let is_defender = matches!(group.duty, GroupDuty::Defend(_));
            for (id, human) in group.roster.iter() {
                if human.hp == 0 {
                    continue;
                }
                if is_defender {
                    // Keep garrison defenders detailed regardless of player distance so they
                    // keep fighting even if the player kites outside DETAIL_EXIT_DISTANCE.
                    detailed.insert(id);
                    continue;
                }
                let distance = human.pose.position.distance(focus);
                let limit = if self.detailed.contains(&id) {
                    DETAIL_EXIT_DISTANCE
                } else {
                    DETAIL_ENTER_DISTANCE
                };
                if distance <= limit {
                    candidates.push((distance, id));
                }
            }
        }
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        let remaining = DETAIL_LIMIT.saturating_sub(detailed.len());
        detailed.extend(candidates.into_iter().take(remaining).map(|(_, id)| id));
        self.detailed = detailed;
    }
    fn activate(&mut self, world: &World, focus: Position, tick: u64) {
        let side = CHUNK_SIZE * crate::action::groups::REGION_SIDE_CHUNKS;
        let mut regions = Vec::new();
        for y in (focus.y - 52).div_euclid(side)..=(focus.y + 52).div_euclid(side) {
            for x in (focus.x - 52).div_euclid(side)..=(focus.x + 52).div_euclid(side) {
                regions.push(RegionKey { x, y });
            }
        }
        regions.sort();
        for region in regions {
            self.activate_region(world, region, tick);
        }
    }

    fn activate_region(&mut self, world: &World, region: RegionKey, tick: u64) {
        if !self.activated.insert(region) {
            return;
        }
        let plan = describe_region(world, region);
        let Some(home) = plan.home else {
            return;
        };
        let id = GroupId::Scavengers(region);
        let group_seed = crate::action::mix64(
            world.seed() ^ ((region.x as u32 as u64) << 32 | region.y as u32 as u64),
        );
        let roster_size = 3 + (group_seed % 4) as usize;
        let roster = GroupRoster::new(id, roster_size, |id| {
            let slot = home.shelter_slots[if id.slot == 1 {
                0
            } else {
                id.slot as usize % home.shelter_slots.len()
            }];
            let mut inventory = Inventory::new();
            // Every member has a melee fallback; a small deterministic share carry
            // a firearm and finite ammunition from the group's initial equipment.
            inventory.accept_loot(crate::action::CacheLoot {
                weapon: Some(Weapon::Axe),
                ..Default::default()
            });
            let kit = crate::action::mix64(group_seed ^ u64::from(id.slot));
            if id.slot == 1 || kit % 3 == 0 {
                inventory.accept_loot(crate::action::CacheLoot {
                    weapon: Some(Weapon::Pistol),
                    pistol_ammo: 8 + (kit % 9) as u16,
                    medkits: u8::from(kit % 4 == 0),
                    ..Default::default()
                });
            }
            Human {
                pose: Pose {
                    position: slot.center(),
                    facing: Vec2::new(0.0, 1.0),
                    floor: slot.floor,
                },
                hp: 6,
                inventory,
                cargo: Supplies::default(),
                route: Vec::new(),
                goal: None,
                resupply_cache: None,
                retry_at: tick,
                search_at: None,
                firing_until: 0,
                last_flame: None,
                speed: 0.0,
                last_tick: tick,
                door_wait_until: 0,
                door_to_close: None,
            }
        });
        // Descriptors hold world facts; dispatch considers only reachable
        // building search points, never their hidden cache lists.
        let sites = plan
            .sites
            .iter()
            .map(|site| (site.key, site.clone()))
            .collect();
        let site_routes = plan
            .search_routes
            .iter()
            .map(|(key, route)| (*key, route.waypoints.clone()))
            .collect();
        let routes = BTreeMap::new();
        self.groups.insert(
            region,
            Group {
                duty: GroupDuty::Scavenge,
                home,
                sites,
                site_routes,
                searched_sites: BTreeSet::new(),
                site_progress: BTreeMap::new(),
                scouting_site: None,
                search_index: 0,
                routes,
                roster,
                stock: Supplies::default(),
                lost: Supplies::default(),
                target: None,
                returning: false,
                next_decision: tick + 1,
                depleted: BTreeSet::new(),
                completed_trips: 0,
                collector_slot: 1,
                escort_slot: Some(2),
                fatigue: 0,
                successes: BTreeMap::new(),
            },
        );
        self.schedule.insert(schedule::Deadline {
            tick: tick.saturating_add(1),
            district: region,
            member: GroupMemberId { group: id, slot: 0 },
        });
    }

    fn step(
        &mut self,
        stage: &mut CountyStage,
        world: &World,
        focus: Position,
        tick: u64,
        hazards: &BTreeSet<Tile3D>,
    ) {
        self.now = tick;
        if self.auto_activate_regions {
            self.activate(world, focus, tick);
        }
        self.select_detailed(focus);
        self.pathfinder.set_human_hazards(hazards);
        if !hazards.is_empty() {
            for (&region, group) in &self.groups {
                if group.roster.iter().any(|(id, human)| {
                    self.detailed.contains(&id)
                        && hazard_at_position(hazards, human.pose.position, human.pose.floor)
                }) {
                    self.schedule.wake(region, tick);
                }
            }
        }
        let mut search_budget = 1;
        for _ in 0..schedule::TRANSITIONS_PER_TICK {
            let Some(event) = self.schedule.pop_due(tick) else {
                break;
            };
            let key = event.district;
            let group = self.groups.get(&key).expect("scheduled group exists");
            let next = if matches!(group.duty, GroupDuty::Scavenge)
                && group.target.is_none()
                && group.next_decision > event.tick
            {
                group.next_decision
            } else {
                event.tick.saturating_add(1)
            };
            self.schedule.insert(schedule::Deadline {
                tick: next,
                ..event
            });
            // Work is evaluated at the logical deadline, including when catching up.
            let tick = event.tick;
            let group = self.groups.get_mut(&key).expect("group key remains stable");
            let mut fleeing = BTreeSet::new();
            group.roster.retain_mut(|id, human| {
                if let Some(door) = human.door_to_close
                    && human.pose.floor == door.floor
                    && human.pose.position.distance(door.center()) > 2.0
                {
                    self.door_close_requests.push(door);
                    human.door_to_close = None;
                }
                let here = Tile3D::from_vec2(human.pose.position, human.pose.floor);
                if self.detailed.contains(&id)
                    && hazard_at_position(hazards, human.pose.position, human.pose.floor)
                {
                    fleeing.insert(id);
                    human.route.clear();
                    let safe = [(0, -1), (-1, 0), (1, 0), (0, 1)]
                        .into_iter()
                        .map(|(dx, dy)| Tile3D::new(here.x + dx, here.y + dy, here.floor))
                        .find(|tile| {
                            !hazards.contains(tile)
                                && stage.is_walkable(*tile, false)
                                && stage.obstruction(*tile) == TileObstruction::Open
                        });
                    if let Some(tile) = safe {
                        let delta = tile.center() - human.pose.position;
                        let mut position = human.pose.position;
                        stage.move_body(
                            &mut position,
                            human.pose.floor,
                            delta.clamp_length(MOVE_SPEED * DT),
                            0.25,
                            false,
                            false,
                        );
                        human.speed = position.distance(human.pose.position) / DT;
                        human.pose.position = position;
                        human.pose.facing = delta.normalized();
                    }
                }
                true
            });
            if matches!(group.duty, GroupDuty::Defend(_)) {
                step_defend_group(
                    stage,
                    &mut self.pathfinder,
                    &self.detailed,
                    &mut self.door_events,
                    group,
                    tick,
                    hazards,
                    &fleeing,
                );
                continue;
            }
            if group.target.is_none() && tick >= group.next_decision {
                // Select from living members on each dispatch. Reserve the first
                // survivor as a holder, including after casualties.
                let living: Vec<_> = group.roster.iter().map(|(id, _)| id.slot).collect();
                if living.len() < 2 {
                    group.next_decision = tick + DECISION_TICKS;
                    continue;
                }
                group.collector_slot = living[1];
                group.escort_slot = living.get(2).copied();
                let site = group
                    .site_routes
                    .iter()
                    .filter(|(key, _)| !group.searched_sites.contains(key))
                    .filter_map(|(key, route)| {
                        route.last().map(|point| (*key, *point, route.len()))
                    })
                    .min_by_key(|(key, _, length)| (*length, *key));
                group.scouting_site = site.map(|(key, _, _)| key);
                group.search_index = 0;
                group.target = None;
                if let Some((site_key, entrance_point, _)) = site {
                    let mut route = group.site_routes[&site_key].clone();
                    let resume = group.site_progress.get(&site_key).copied().unwrap_or(0);
                    let plan = &group.sites[&site_key];
                    let mut target = entrance_point;
                    if let Some(&point) = plan.search_points.get(resume) {
                        if let Some(interior) = site_route(plan, entrance_point, point) {
                            route.extend(interior.waypoints.into_iter().skip(1));
                            group.search_index = resume;
                            target = point;
                        }
                    }
                    group.target = Some((0, target));
                    group.routes.insert(0, route);
                }
                group.next_decision = tick + DECISION_TICKS;
                group.returning = false;
                if let Some((cache_id, _)) = group.target {
                    let id = GroupMemberId {
                        group: GroupId::Scavengers(RegionKey::from_chunk(
                            group.home.entrance.x.div_euclid(CHUNK_SIZE),
                            group.home.entrance.y.div_euclid(CHUNK_SIZE),
                        )),
                        slot: group.collector_slot,
                    };
                    if let Some(human) = group.roster.get_mut(id) {
                        human.route = group.routes.get(&cache_id).cloned().unwrap_or_default();
                        if !human.route.is_empty() {
                            human.route.remove(0);
                        }
                    }
                }
            }
            let Some((cache_id, cache_tile)) = group.target else {
                continue;
            };
            // A second member escorts the collector while one remains at home.
            let collector_id = GroupMemberId {
                group: GroupId::Scavengers(key),
                slot: group.collector_slot,
            };
            let leader = group
                .roster
                .iter()
                .find(|(id, _)| *id == collector_id)
                .map(|(_, human)| human.pose);
            let follower_id = group.escort_slot.map(|slot| GroupMemberId {
                group: GroupId::Scavengers(key),
                slot,
            });
            if let (Some(leader), Some(follower)) = (
                leader,
                follower_id
                    .filter(|id| !fleeing.contains(id))
                    .and_then(|id| group.roster.get_mut(id)),
            ) {
                follower.speed = 0.0;
                follower.last_tick = tick;
                let here = Tile3D::from_vec2(follower.pose.position, follower.pose.floor);
                let destination = Tile3D::from_vec2(leader.position, leader.floor);
                if follower.hp > 0
                    && follower.pose.position.distance(leader.position) > 1.5
                    && follower_id.is_some_and(|id| self.detailed.contains(&id))
                    && stage.contains_world_tile(here.pos())
                    && stage.contains_world_tile(destination.pos())
                {
                    if follower.route.is_empty() && tick >= follower.retry_at && search_budget > 0 {
                        search_budget -= 1;
                        self.pathfinder.find_human_path(
                            stage,
                            here,
                            destination,
                            &mut follower.route,
                        );
                        follower.retry_at = tick + 30;
                    }
                    if follower
                        .route
                        .first()
                        .is_some_and(|next| hazards.contains(next))
                    {
                        follower.route.clear();
                        follower.retry_at = tick + 30;
                    }
                    if let Some(next) = follower.route.first().copied() {
                        if next.floor != follower.pose.floor {
                            if local_stair_transition(stage, &mut follower.pose, next) {
                                follower.route.remove(0);
                            } else {
                                follower.route.clear();
                                follower.retry_at = tick + 30;
                            }
                        } else {
                            if tick >= follower.door_wait_until && stage.obstruction(next) == TileObstruction::DoorClosed
                                && here.manhattan_2d(next) <= 1
                            {
                                if stage.open_scavenger_door(next) {
                                    follower.door_wait_until = tick + 20;
                                    follower.door_to_close = Some(next);
                                    self.door_events.push(next);
                                } else {
                                    follower.route.clear();
                                    follower.retry_at = tick + 30;
                                }
                            } else if tick >= follower.door_wait_until {
                            let delta = next.center() - follower.pose.position;
                            let mut position = follower.pose.position;
                            stage.move_body(
                                &mut position,
                                follower.pose.floor,
                                delta.clamp_length(MOVE_SPEED * DT),
                                0.25,
                                false,
                                false,
                            );
                            if hazard_at_position(hazards, position, follower.pose.floor) {
                                position = follower.pose.position;
                            }
                            if position.distance(follower.pose.position) < 0.001 {
                                follower.route.clear();
                            } else {
                                follower.speed = position.distance(follower.pose.position) / DT;
                                follower.pose.position = position;
                                follower.pose.facing = delta.normalized();
                            }
                            if follower.pose.position.distance(next.center()) < 0.08
                                && !follower.route.is_empty()
                            {
                                follower.route.remove(0);
                            }
                            }
                        }
                    }
                } else if follower.hp > 0 && follower.pose.position.distance(leader.position) > 1.5
                {
                    let route_goal = if group.returning {
                        group.home.shelter_slots[0]
                    } else {
                        cache_tile
                    };
                    if follower.goal != Some(route_goal) || follower.route.is_empty() {
                        // Plan from this member's actual committed position; projecting
                        // to an unrelated route segment can cross walls or floors.
                        let route = group
                            .sites
                            .values()
                            .find_map(|site| {
                                site_route(site, here, route_goal).map(|r| r.waypoints)
                            })
                            .or_else(|| {
                                search_route(world, key, here, route_goal).map(|r| r.waypoints)
                            })
                            .or_else(|| {
                                group
                                    .returning
                                    .then(|| {
                                        group.sites.values().find_map(|site| {
                                            route_to_home(world, key, site, here, route_goal)
                                        })
                                    })
                                    .flatten()
                            });
                        follower.route = route.unwrap_or_default();
                        if follower.route.first() == Some(&here) {
                            follower.route.remove(0);
                        }
                        follower.goal = Some(route_goal);
                    }
                    if follower
                        .route
                        .first()
                        .is_some_and(|next| hazards.contains(next))
                    {
                        follower.route.clear();
                        follower.retry_at = tick + 30;
                    }
                    if let Some(next) = follower.route.first().copied() {
                        let chunk = (next.x.div_euclid(CHUNK_SIZE), next.y.div_euclid(CHUNK_SIZE));
                        if next.floor != here.floor {
                            if !stage.scavenger_changed_chunks.contains(&chunk)
                                && group
                                    .sites
                                    .values()
                                    .any(|site| site_stair_link(site, here, next))
                            {
                                follower.pose.position = next.center();
                                follower.pose.floor = next.floor;
                                follower.route.remove(0);
                            }
                        } else if here.manhattan_2d(next) <= 1 {
                            if tick >= follower.door_wait_until && stage.contains_world_tile(next.pos()) && stage.obstruction(next) == TileObstruction::DoorClosed {
                                if stage.open_scavenger_door(next) {
                                    follower.door_wait_until = tick + 20;
                                    follower.door_to_close = Some(next);
                                    self.door_events.push(next);
                                } else {
                                    follower.route.clear();
                                    follower.retry_at = tick + 30;
                                }
                            } else if tick >= follower.door_wait_until {
                            let passable = !stage.scavenger_changed_chunks.contains(&chunk)
                                || (stage.contains_world_tile(next.pos())
                                    && stage.is_walkable_world(next, false));
                            if passable {
                                if world
                                    .tile_at(next.pos())
                                    .is_some_and(|tile| tile.feature == crate::Feature::Door)
                                {
                                    stage.scavenger_remote_doors.insert(next);
                                }
                                let delta = next.center() - follower.pose.position;
                                let mut movement = delta.clamp_length(MOVE_SPEED * DT);
                                if hazard_at_position(
                                    hazards,
                                    follower.pose.position + movement,
                                    follower.pose.floor,
                                ) {
                                    follower.route.clear();
                                    follower.retry_at = tick + 30;
                                    movement = Vec2::ZERO;
                                }
                                follower.pose.position += movement;
                                follower.speed = movement.length() / DT;
                                if movement.length_squared() > 0.0 {
                                    follower.pose.facing = delta.normalized();
                                }
                                if !follower.route.is_empty()
                                    && follower.pose.position.distance(next.center()) < 0.08
                                {
                                    follower.route.remove(0);
                                }
                            }
                            }
                        }
                    }
                }
            }
            let home_tile = group.home.shelter_slots[0];
            let goal = if group.returning {
                home_tile
            } else {
                cache_tile
            };
            let id = GroupMemberId {
                group: GroupId::Scavengers(RegionKey::from_chunk(
                    group.home.entrance.x.div_euclid(CHUNK_SIZE),
                    group.home.entrance.y.div_euclid(CHUNK_SIZE),
                )),
                slot: group.collector_slot,
            };
            if fleeing.contains(&id) {
                continue;
            }
            let Some(human) = group.roster.get_mut(id) else {
                group.target = None;
                continue;
            };
            if human.hp == 0 {
                group.target = None;
                continue;
            }
            human.speed = 0.0;
            human.last_tick = tick;
            let local = self.detailed.contains(&id)
                && stage.contains_world_tile(
                    Tile3D::from_vec2(human.pose.position, human.pose.floor).pos(),
                );
            if human.goal != Some(goal) {
                human.goal = Some(goal);
                human.search_at = None;
            }
            let at = Tile3D::from_vec2(human.pose.position, human.pose.floor);
            if at == goal && human.pose.position.distance(goal.center()) < 0.2 {
                if group.returning {
                    group.stock.deposit(&mut human.cargo);
                    group.completed_trips += 1;
                    group.fatigue = group.fatigue.saturating_add(1).min(5);
                    group.stock.equip(&mut human.inventory);
                    group.target = None;
                    group.next_decision = tick + DECISION_TICKS * (1 + u64::from(group.fatigue));
                    human.goal = None;
                } else if let Some(start) = human.search_at {
                    if tick
                        >= start
                            + if group.scouting_site.is_some() {
                                12
                            } else {
                                SEARCH_TICKS
                            }
                    {
                        if let Some(site_key) = group.scouting_site {
                            // Only inspect nearby cache anchors after physically reaching
                            // a search point. Walk the rest of the building in order.
                            let mut found = Vec::new();
                            let cx = at.x.div_euclid(CHUNK_SIZE);
                            let cy = at.y.div_euclid(CHUNK_SIZE);
                            for y in cy - 1..=cy + 1 {
                                for x in cx - 1..=cx + 1 {
                                    for spec in super::county_cache_specs(world, x, y) {
                                        if spec.pos.floor == human.pose.floor
                                            && spec.pos.center().distance(human.pose.position)
                                                <= 2.0
                                        {
                                            found.push((spec.id, spec.pos));
                                        }
                                    }
                                }
                            }
                            found.sort();
                            // A protected, emptied, obstructed, or hazardous cache
                            // must not hide other crates the scout can already see.
                            let found = select_discovered_cache(
                                stage,
                                world,
                                key,
                                &group.sites[&site_key],
                                at,
                                home_tile,
                                &group.depleted,
                                hazards,
                                found,
                            );
                            if let Some((found_id, found_tile, route, mut home_route)) = found {
                                let mut path = route.waypoints;
                                if !path.is_empty() {
                                    path.remove(0);
                                }
                                human.route = path;
                                human.goal = None;
                                human.search_at = None;
                                group.scouting_site = None;
                                home_route.reverse();
                                group.routes.insert(found_id, home_route);
                                group.site_progress.insert(site_key, group.search_index);
                                group.target = Some((found_id, found_tile));
                                continue;
                            }
                            let points = &group.sites[&site_key].search_points;
                            if let Some(index) = points.iter().position(|point| *point == at) {
                                group.search_index = group.search_index.max(index);
                            }
                            let mut next = None;
                            while group.search_index + 1 < points.len() {
                                group.search_index += 1;
                                let point = points[group.search_index];
                                if let Some(route) = site_route(&group.sites[&site_key], at, point)
                                {
                                    next = Some((point, route.waypoints));
                                    break;
                                }
                            }
                            if let Some((point, mut route)) = next {
                                if !route.is_empty() {
                                    route.remove(0);
                                }
                                human.route = route;
                                human.goal = None;
                                human.search_at = None;
                                group.target = Some((0, point));
                            } else {
                                group.scouting_site = None;
                                group.searched_sites.insert(site_key);
                                group.site_progress.remove(&site_key);
                                group.returning = true;
                                human.route = route_to_home(
                                    world,
                                    key,
                                    &group.sites[&site_key],
                                    at,
                                    home_tile,
                                )
                                .unwrap_or_default();
                                if !human.route.is_empty() {
                                    human.route.remove(0);
                                }
                                human.goal = None;
                                human.search_at = None;
                            }
                            continue;
                        }
                        let preview = stage.preview_scavenger_cache(cache_id);
                        let fits = preview.is_some_and(|loot| human.cargo.can_carry(loot));
                        if let Some(loot) = fits
                            .then(|| {
                                stage.try_take_county_cache(
                                    cache_id,
                                    CacheClaimant::Scavenger,
                                    tick,
                                )
                            })
                            .flatten()
                        {
                            *group.successes.entry(cache_id).or_default() += 1;
                            // Keep the pickup in cargo until the collector reaches
                            // home; equipment is distributed from stock on deposit.
                            human.cargo.add_loot(loot);
                        } else if preview.is_none() {
                            group.depleted.insert(cache_id);
                        }
                        group.returning = true;
                        human.route = group.routes.get(&cache_id).cloned().unwrap_or_default();
                        human.route.reverse();
                        if !human.route.is_empty() {
                            human.route.remove(0);
                        }
                        human.goal = None;
                        human.search_at = None;
                    }
                } else {
                    human.search_at = Some(tick);
                }
                continue;
            }
            if local
                && stage.contains_world_tile(goal.pos())
                && human.route.is_empty()
                && tick >= human.retry_at
                && search_budget > 0
            {
                search_budget -= 1;
                self.pathfinder
                    .find_human_path(stage, at, goal, &mut human.route);
                human.retry_at = tick + 30;
            }
            if human
                .route
                .first()
                .is_some_and(|next| hazards.contains(next))
            {
                human.route.clear();
                human.retry_at = tick + 30;
            }
            if let Some(next) = human.route.first().copied() {
                if at.manhattan_2d(next) > 1 {
                    human.route.clear();
                    human.retry_at = tick;
                    continue;
                }
                if next.floor != human.pose.floor {
                    let remote_valid = !local
                        && group
                            .sites
                            .values()
                            .any(|site| site_stair_link(site, at, next))
                        && !stage
                            .scavenger_changed_chunks
                            .contains(&(at.x.div_euclid(CHUNK_SIZE), at.y.div_euclid(CHUNK_SIZE)));
                    if (local && local_stair_transition(stage, &mut human.pose, next))
                        || remote_valid
                    {
                        if remote_valid {
                            human.pose.position = next.center();
                            human.pose.floor = next.floor;
                        }
                        human.route.remove(0);
                    } else {
                        human.route.clear();
                        human.retry_at = tick + 30;
                    }
                    continue;
                }
                let next_local = stage.contains_world_tile(next.pos());
                if tick < human.door_wait_until { continue; }
                if next_local
                    && stage.obstruction(next) == TileObstruction::DoorClosed
                    && at.manhattan_2d(next) <= 1
                {
                    if stage.open_scavenger_door(next) {
                        human.door_wait_until = tick + 20;
                        human.door_to_close = Some(next);
                        self.door_events.push(next);
                    } else {
                        human.route.clear();
                        human.retry_at = tick + 30;
                    }
                    continue;
                }
                let delta = next.center() - human.pose.position;
                let movement = delta.clamp_length(MOVE_SPEED * DT);
                let mut position = human.pose.position;
                if local && next_local {
                    stage.move_body(
                        &mut position,
                        human.pose.floor,
                        movement,
                        0.25,
                        false,
                        false,
                    );
                } else {
                    let chunk = (next.x.div_euclid(CHUNK_SIZE), next.y.div_euclid(CHUNK_SIZE));
                    if stage.scavenger_changed_chunks.contains(&chunk) {
                        if !stage.is_walkable_world(next, false) {
                            continue;
                        }
                    } else if world
                        .tile_at(next.pos())
                        .is_some_and(|tile| tile.feature == crate::Feature::Door)
                    {
                        if at.manhattan_2d(next) > 1 {
                            continue;
                        }
                        stage.scavenger_remote_doors.insert(next);
                    }
                    position += movement;
                }
                if hazard_at_position(hazards, position, human.pose.floor) {
                    position = human.pose.position;
                }
                if position.distance(human.pose.position) < 0.001 {
                    human.route.clear();
                    human.retry_at = tick + 30;
                } else {
                    human.speed = position.distance(human.pose.position) / DT;
                    human.pose.position = position;
                    human.pose.facing = delta.normalized();
                }
                if human.pose.position.distance(next.center()) < 0.08 {
                    human.route.remove(0);
                }
            }
        }
    }
}

#[inline]
fn low_ammo_threshold(weapon: Weapon) -> u16 {
    match weapon {
        Weapon::Axe => 0,
        Weapon::Pistol => 16,
        Weapon::Shotgun => 8,
        Weapon::AssaultRifle => 48,
        Weapon::Flamethrower => 60,
        Weapon::RocketLauncher => 2,
    }
}

#[inline]
fn loot_ammo_for(loot: CacheLoot, weapon: Weapon) -> u16 {
    match weapon {
        Weapon::Axe => 0,
        Weapon::Pistol => loot.pistol_ammo,
        Weapon::Shotgun => loot.shotgun_ammo,
        Weapon::RocketLauncher => loot.rockets,
        Weapon::Flamethrower => loot.flame_fuel,
        Weapon::AssaultRifle => loot.rifle_ammo,
    }
}

fn critically_low(inventory: &Inventory, hp: u8) -> bool {
    if hp <= 3 && inventory.medkits == 0 {
        return true;
    }
    let mut owns_firearm = false;
    let mut total_firearm_ammo = 0u32;
    for weapon in Weapon::ALL {
        if weapon == Weapon::Axe || !inventory.has_weapon(weapon) {
            continue;
        }
        owns_firearm = true;
        let slot = weapon.slot();
        total_firearm_ammo += u32::from(inventory.mag[slot]) + u32::from(inventory.reserve[slot]);
    }
    owns_firearm && total_firearm_ammo == 0
}

fn needs_top_off(inventory: &Inventory) -> bool {
    if inventory.medkits == 0 {
        return true;
    }
    for weapon in Weapon::ALL {
        if weapon == Weapon::Axe || !inventory.has_weapon(weapon) {
            continue;
        }
        let slot = weapon.slot();
        let total = u16::from(inventory.mag[slot]).saturating_add(inventory.reserve[slot]);
        if total < low_ammo_threshold(weapon) {
            return true;
        }
    }
    false
}

fn cache_helps_defender(loot: CacheLoot, inventory: &Inventory, hp: u8) -> bool {
    if (hp < 6 || inventory.medkits == 0) && loot.medkits > 0 {
        return true;
    }
    for weapon in Weapon::ALL {
        if weapon == Weapon::Axe || !inventory.has_weapon(weapon) {
            continue;
        }
        let slot = weapon.slot();
        let total = u16::from(inventory.mag[slot]).saturating_add(inventory.reserve[slot]);
        if total < low_ammo_threshold(weapon) && loot_ammo_for(loot, weapon) > 0 {
            return true;
        }
    }
    false
}

#[inline]
fn tile_inside_fort(config: &DefenseConfig, tile: Tile3D) -> bool {
    tile.x >= config.fort_min.x
        && tile.x <= config.fort_max.x
        && tile.y >= config.fort_min.y
        && tile.y <= config.fort_max.y
}

#[inline]
fn tile_on_fort_perimeter(config: &DefenseConfig, tile: Tile3D) -> bool {
    tile.floor == 0
        && tile_inside_fort(config, tile)
        && (tile.x == config.fort_min.x
            || tile.x == config.fort_max.x
            || tile.y == config.fort_min.y
            || tile.y == config.fort_max.y)
}

fn pick_breach_rally_tile(
    stage: &CountyStage,
    config: &DefenseConfig,
    from: Vec2,
    threat: Tile3D,
    hazards: &BTreeSet<Tile3D>,
) -> Option<Tile3D> {
    let min_x = config.fort_min.x + 1;
    let max_x = config.fort_max.x - 1;
    let min_y = config.fort_min.y + 1;
    let max_y = config.fort_max.y - 1;
    let threat_pos = threat.center();
    let mut best: Option<(f32, Tile3D)> = None;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let tile = Tile3D::new(x, y, 0);
            if hazards.contains(&tile)
                || !stage.is_walkable(tile, false)
                || stage.obstruction(tile) != TileObstruction::Open
            {
                continue;
            }
            let d_threat = tile.center().distance(threat_pos);
            if !(2.5..=4.5).contains(&d_threat) {
                continue;
            }
            let d_from = tile.center().distance(from);
            if best.is_none_or(|(best_d, _)| d_from < best_d) {
                best = Some((d_from, tile));
            }
        }
    }
    best.map(|(_, tile)| tile)
}

fn pick_keep_interior_rally_tile(
    stage: &CountyStage,
    config: &DefenseConfig,
    keep_id: BuildingId,
    from: Vec2,
    threat: Tile3D,
    hazards: &BTreeSet<Tile3D>,
) -> Option<Tile3D> {
    let min_x = config.fort_min.x + 1;
    let max_x = config.fort_max.x - 1;
    let min_y = config.fort_min.y + 1;
    let max_y = config.fort_max.y - 1;
    let threat_pos = threat.center();
    let mut best: Option<(f32, Tile3D)> = None;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let tile = Tile3D::new(x, y, 0);
            if hazards.contains(&tile)
                || !stage.is_walkable(tile, false)
                || stage.obstruction(tile) != TileObstruction::Open
            {
                continue;
            }
            if stage.building_id(tile) != keep_id {
                continue;
            }
            let d_threat = tile.center().distance(threat_pos);
            if !(1.5..=3.8).contains(&d_threat) {
                continue;
            }
            let d_from = tile.center().distance(from);
            if best.is_none_or(|(best_d, _)| d_from < best_d) {
                best = Some((d_from, tile));
            }
        }
    }
    best.map(|(_, tile)| tile)
}

#[allow(clippy::too_many_arguments)]
fn step_defend_group(
    stage: &mut CountyStage,
    pathfinder: &mut Pathfinder,
    detailed: &BTreeSet<GroupMemberId>,
    door_events: &mut Vec<Tile3D>,
    group: &mut Group,
    tick: u64,
    hazards: &BTreeSet<Tile3D>,
    fleeing: &BTreeSet<GroupMemberId>,
) {
    let GroupDuty::Defend(ref config) = group.duty else {
        return;
    };

    let mut search_budget = DEFEND_SEARCH_BUDGET;
    let mut claimed_targets: BTreeSet<CacheId> = group
        .roster
        .iter()
        .filter_map(|(_, human)| (human.hp > 0).then_some(human.resupply_cache).flatten())
        .collect();

    // Identify the Keep building ID (if any) from the first KeepRampart post so F1
    // rampart defenders maintain elevated overwatch while courtyard/approach targets
    // exist, and only send one responder downstairs if threats are exclusively trapped
    // inside the Keep F0 beneath the floor slab.
    let keep_id = config
        .posts
        .iter()
        .find(|(_, _, role)| *role == FortPostRole::KeepRampart)
        .map_or(0, |(tile, _, _)| stage.building_id(*tile));
    let mut keep_f0_threat: Option<Tile3D> = None;
    let mut has_overwatch_threat = false;
    if !config.breather_active && keep_id != 0 {
        for &threat in &config.active_threats {
            if threat.floor > 0 {
                has_overwatch_threat = true;
                break;
            }
            let under_keep_slab = stage.building_id(Tile3D::new(threat.x, threat.y, 1)) == keep_id;
            if under_keep_slab {
                keep_f0_threat.get_or_insert(threat);
            } else {
                has_overwatch_threat = true;
            }
        }
    }
    let keep_breach_responder_slot: Option<u8> = if !has_overwatch_threat && keep_f0_threat.is_some()
    {
        group
            .roster
            .iter()
            .filter_map(|(id, human)| {
                if human.hp == 0 {
                    return None;
                }
                let (_, _, role) = *config.posts.get(id.slot as usize)?;
                (role == FortPostRole::KeepRampart).then_some(id.slot)
            })
            .max()
    } else {
        None
    };

    group.roster.retain_mut(|id, human| {
        if human.hp == 0 {
            return false;
        }
        if fleeing.contains(&id) {
            return true;
        }
        human.speed = 0.0;
        human.last_tick = tick;
        let Some(&(post_tile, post_facing, floor_role)) = config.posts.get(id.slot as usize) else {
            return true;
        };
        if !detailed.contains(&id) {
            return true;
        }

        let at = Tile3D::from_vec2(human.pose.position, human.pose.floor);

        // Priority 1 — Resupply from pooled stock or unprotected shared fort caches.
        let mut desired_goal: Option<Tile3D> = None;
        let want_resupply = (config.breather_active && needs_top_off(&human.inventory))
            || critically_low(&human.inventory, human.hp);
        if want_resupply {
            group.stock.equip(&mut human.inventory);
            let still_needs = (config.breather_active && needs_top_off(&human.inventory))
                || critically_low(&human.inventory, human.hp);
            if still_needs {
                if let Some(cid) = human.resupply_cache {
                    let valid = stage
                        .preview_scavenger_cache(cid)
                        .is_some_and(|loot| cache_helps_defender(loot, &human.inventory, human.hp))
                        && stage
                            .cache_tile_by_id(cid)
                            .is_some_and(|tile| !hazards.contains(&tile));
                    if !valid {
                        claimed_targets.remove(&cid);
                        human.resupply_cache = None;
                        human.search_at = None;
                    }
                }
                if human.resupply_cache.is_none() {
                    let best_cache = config
                        .resupply_caches
                        .iter()
                        .copied()
                        .filter_map(|cid| {
                            let loot = stage.preview_scavenger_cache(cid)?;
                            if !cache_helps_defender(loot, &human.inventory, human.hp) {
                                return None;
                            }
                            let tile = stage.cache_tile_by_id(cid)?;
                            if hazards.contains(&tile) {
                                return None;
                            }
                            let taken_by_other = claimed_targets.contains(&cid);
                            let different_floor = tile.floor != human.pose.floor;
                            let dist = human.pose.position.distance(tile.center());
                            Some((taken_by_other, different_floor, dist, cid))
                        })
                        .min_by(|a, b| {
                            a.0.cmp(&b.0)
                                .then(a.1.cmp(&b.1))
                                .then(a.2.total_cmp(&b.2))
                                .then(a.3.cmp(&b.3))
                        })
                        .map(|(_, _, _, cid)| cid);
                    if let Some(cid) = best_cache {
                        human.resupply_cache = Some(cid);
                        claimed_targets.insert(cid);
                    }
                }
                if let Some(cid) = human.resupply_cache
                    && let Some(cache_tile) = stage.cache_tile_by_id(cid)
                {
                    if at.floor == cache_tile.floor
                        && human.pose.position.distance(cache_tile.center()) < 0.35
                    {
                        human.goal = Some(cache_tile);
                        human.route.clear();
                        if let Some(start) = human.search_at {
                            if tick >= start + RESUPPLY_SEARCH_TICKS {
                                if let Some(loot) =
                                    stage.try_take_county_cache(cid, CacheClaimant::Scavenger, tick)
                                {
                                    let rem = human.inventory.accept_loot(loot);
                                    group.stock.add_loot(rem);
                                }
                                claimed_targets.remove(&cid);
                                human.resupply_cache = None;
                                human.search_at = None;
                                human.goal = None;
                            }
                        } else {
                            human.search_at = Some(tick);
                        }
                        return true;
                    }
                    human.search_at = None;
                    desired_goal = Some(cache_tile);
                }
            } else {
                if let Some(cid) = human.resupply_cache.take() {
                    claimed_targets.remove(&cid);
                }
                human.search_at = None;
            }
        } else {
            if let Some(cid) = human.resupply_cache.take() {
                claimed_targets.remove(&cid);
            }
            human.search_at = None;
        }

        // Priority 2 — Breach response inside the fort.
        if desired_goal.is_none() && !config.breather_active {
            match floor_role {
                FortPostRole::PerimeterGround => {
                    let post_pos = post_tile.center();
                    let threat_near_post = config.active_threats.iter().any(|&t| {
                        t.floor == 0 && t.center().distance(post_pos) <= 5.0
                    });
                    if !threat_near_post {
                        let interior_breach = config
                            .active_threats
                            .iter()
                            .copied()
                            .filter(|&t| t.floor == 0 && tile_inside_fort(config, t))
                            .min_by(|a, b| {
                                a.center()
                                    .distance(human.pose.position)
                                    .total_cmp(&b.center().distance(human.pose.position))
                            });
                        if let Some(breach) = interior_breach {
                            desired_goal = pick_breach_rally_tile(
                                stage,
                                config,
                                human.pose.position,
                                breach,
                                hazards,
                            );
                        }
                    }
                }
                FortPostRole::KeepRampart => {
                    if keep_breach_responder_slot == Some(id.slot)
                        && let Some(breach) = keep_f0_threat
                    {
                        desired_goal = pick_keep_interior_rally_tile(
                            stage,
                            config,
                            keep_id,
                            human.pose.position,
                            breach,
                            hazards,
                        );
                    }
                }
            }
        }

        // Priority 3 — Hold assigned post.
        let goal = desired_goal.unwrap_or(post_tile);
        if at == goal && human.pose.position.distance(goal.center()) <= 0.35 {
            human.goal = None;
            human.route.clear();
            if goal == post_tile && human.firing_until <= tick && post_facing.length_squared() > 1e-4
            {
                human.pose.facing = post_facing.normalized();
            }
            return true;
        }

        if human.goal != Some(goal) {
            human.goal = Some(goal);
            human.route.clear();
            human.retry_at = tick;
        }

        if at == goal {
            // Settle onto the center of the goal tile without A* repathing.
            let delta = goal.center() - human.pose.position;
            let mut position = human.pose.position;
            stage.move_body(
                &mut position,
                human.pose.floor,
                delta.clamp_length(MOVE_SPEED * DT),
                0.25,
                false,
                false,
            );
            if !hazard_at_position(hazards, position, human.pose.floor)
                && position.distance(human.pose.position) >= 0.001
            {
                human.speed = position.distance(human.pose.position) / DT;
                human.pose.position = position;
                if human.firing_until <= tick {
                    human.pose.facing = delta.normalized();
                }
            }
            return true;
        }

        if human.route.is_empty()
            && tick >= human.retry_at
            && search_budget > 0
            && stage.contains_world_tile(at.pos())
            && stage.contains_world_tile(goal.pos())
        {
            search_budget -= 1;
            pathfinder.find_human_path(stage, at, goal, &mut human.route);
            human.retry_at = tick + 20;
        }

        if human
            .route
            .first()
            .is_some_and(|next| hazards.contains(next))
        {
            human.route.clear();
            human.retry_at = tick + 20;
        }

        if let Some(next) = human.route.first().copied() {
            if at.manhattan_2d(next) > 1 {
                human.route.clear();
                human.retry_at = tick;
                return true;
            }
            if next.floor != human.pose.floor {
                if local_stair_transition(stage, &mut human.pose, next) {
                    human.route.remove(0);
                } else {
                    human.route.clear();
                    human.retry_at = tick + 20;
                }
                return true;
            }
            if tick < human.door_wait_until {
                return true;
            }
            if stage.contains_world_tile(next.pos())
                && stage.obstruction(next) == TileObstruction::DoorClosed
                && at.manhattan_2d(next) <= 1
            {
                // Never open the fort's outer perimeter gates from inside.
                if tile_on_fort_perimeter(config, next) {
                    human.route.clear();
                    human.retry_at = tick + 20;
                    return true;
                }
                if stage.open_scavenger_door(next) {
                    human.door_wait_until = tick + 20;
                    human.door_to_close = Some(next);
                    door_events.push(next);
                } else {
                    human.route.clear();
                    human.retry_at = tick + 20;
                }
                return true;
            }
            let delta = next.center() - human.pose.position;
            let movement = delta.clamp_length(MOVE_SPEED * DT);
            let mut position = human.pose.position;
            if stage.contains_world_tile(at.pos()) && stage.contains_world_tile(next.pos()) {
                stage.move_body(
                    &mut position,
                    human.pose.floor,
                    movement,
                    0.25,
                    false,
                    false,
                );
            }
            if hazard_at_position(hazards, position, human.pose.floor) {
                position = human.pose.position;
            }
            if position.distance(human.pose.position) < 0.001 {
                human.route.clear();
                human.retry_at = tick + 20;
            } else {
                human.speed = position.distance(human.pose.position) / DT;
                human.pose.position = position;
                if human.firing_until <= tick {
                    human.pose.facing = delta.normalized();
                }
            }
            if human.pose.position.distance(next.center()) < 0.08 && !human.route.is_empty() {
                human.route.remove(0);
            }
        }
        true
    });
}

fn select_discovered_cache(
    stage: &CountyStage,
    world: &World,
    region: RegionKey,
    site: &SitePlan,
    at: Tile3D,
    home: Tile3D,
    depleted: &BTreeSet<CacheId>,
    hazards: &BTreeSet<Tile3D>,
    found: Vec<(CacheId, Tile3D)>,
) -> Option<(
    CacheId,
    Tile3D,
    crate::world::scavengers::TripRoute,
    Vec<Tile3D>,
)> {
    found.into_iter().find_map(|(id, tile)| {
        if depleted.contains(&id)
            || hazards.contains(&tile)
            || stage.preview_scavenger_cache(id).is_none()
        {
            return None;
        }
        let route = site_route(site, at, tile)
            .or_else(|| search_route(world, region, at, tile))
            .filter(|route| {
                route.waypoints.len() <= 3
                    && route.waypoints.iter().all(|point| !hazards.contains(point))
            })?;
        let home_route = route_to_home(world, region, site, tile, home)
            .or_else(|| search_route(world, region, tile, home).map(|route| route.waypoints))?;
        Some((id, tile, route, home_route))
    })
}

fn hazard_at_position(hazards: &BTreeSet<Tile3D>, position: Vec2, floor: u8) -> bool {
    let center = Tile3D::from_vec2(position, floor);
    for dy in -1..=1 {
        for dx in -1..=1 {
            let tile = Tile3D::new(center.x + dx, center.y + dy, floor);
            if !hazards.contains(&tile) {
                continue;
            }
            let offset = tile.center() - position;
            let x = (offset.x.abs() - 0.5).max(0.0);
            let y = (offset.y.abs() - 0.5).max(0.0);
            if x * x + y * y <= 0.25 * 0.25 {
                return true;
            }
        }
    }
    false
}

fn route_to_home(
    world: &World,
    region: RegionKey,
    site: &SitePlan,
    start: Tile3D,
    home: Tile3D,
) -> Option<Vec<Tile3D>> {
    let mut inside = site_route(site, start, site.entrance)?.waypoints;
    let outside = search_route(world, region, site.entrance, home)?.waypoints;
    inside.extend(outside.into_iter().skip(1));
    Some(inside)
}

/// Only change floors through a currently valid stair link and supported landing.
fn local_stair_transition(stage: &CountyStage, pose: &mut Pose, next: Tile3D) -> bool {
    let here = Tile3D::from_vec2(pose.position, pose.floor);
    let (links, count) = stage.stair_links(here);
    let Some((_, direction)) = links
        .into_iter()
        .take(count)
        .flatten()
        .find(|(tile, _)| *tile == next)
    else {
        return false;
    };
    if !stage.is_walkable(next, false) {
        return false;
    }
    let body = crate::action::ai::actor_stair_landing(stage, next, direction, pose.facing, false);
    pose.position = body.position.xy();
    pose.floor = next.floor;
    true
}

impl CountyStage {
    /// Open an operable door using the live world state. Garage segments form
    /// one opening, just as in the player's interaction path.
    fn open_scavenger_door(&mut self, tile: Tile3D) -> bool {
        if self.obstruction(tile) != TileObstruction::DoorClosed { return false; }
        let mut parts = vec![tile];
        if matches!(self.tile_kind(tile), crate::action::TileKind::GarageDoor { .. }) {
            let center = [tile, Tile3D::new(tile.x - 1, tile.y, tile.floor), Tile3D::new(tile.x + 1, tile.y, tile.floor), Tile3D::new(tile.x, tile.y - 1, tile.floor), Tile3D::new(tile.x, tile.y + 1, tile.floor)]
                .into_iter().find(|t| matches!(self.tile_kind(*t), crate::action::TileKind::GarageDoor { segment: 1, .. }));
            if let Some(center) = center {
                for (dx, dy) in [(1, 0), (0, 1)] {
                    let group: Vec<_> = (-1..=1).map(|i| Tile3D::new(center.x + i*dx, center.y + i*dy, center.floor)).collect();
                    if group.iter().all(|t| matches!(self.tile_kind(*t), crate::action::TileKind::GarageDoor { open: false, .. })) { parts = group; break; }
                }
            }
        }
        let mut opened = false;
        for part in parts { opened |= self.toggle_door(part) == Some(true); }
        opened
    }

    fn materialize_scavenger_doors(&mut self) {
        let doors: Vec<_> = self
            .scavenger_remote_doors
            .iter()
            .copied()
            .filter(|tile| self.contains_world_tile(tile.pos()))
            .collect();
        for tile in doors {
            if self.obstruction(tile) == TileObstruction::DoorClosed {
                self.toggle_door(tile);
            }
            self.scavenger_remote_doors.remove(&tile);
        }
    }
    fn cache_tile_by_id(&self, id: CacheId) -> Option<Tile3D> {
        self.cache_index_by_id
            .get(&id)
            .and_then(|&index| self.caches.get(index))
            .map(|cache| cache.pos)
    }

    pub(in crate::action) fn install_scavengers(&mut self, world: &World, focus: Position) {
        let mut population = Population::default();
        population.activate(world, focus, 0);
        population.select_detailed(focus);
        self.scavengers = Some(population);
    }

    pub(in crate::action) fn install_fort_defenders(
        &mut self,
        region: RegionKey,
        home: SitePlan,
        specs: &[DefenderSpec],
        config: DefenseConfig,
        auto_activate_regions: bool,
    ) {
        let population = self
            .scavengers
            .get_or_insert_with(|| Population::new(auto_activate_regions));
        population.auto_activate_regions = auto_activate_regions;
        population.install_fort_defenders(region, home, specs, config);
    }

    pub(in crate::action) fn update_fort_defense_context(
        &mut self,
        breather_active: bool,
        threats: &[Tile3D],
    ) {
        let Some(population) = &mut self.scavengers else {
            return;
        };
        for group in population.groups.values_mut() {
            if let GroupDuty::Defend(ref mut config) = group.duty {
                config.breather_active = breather_active;
                config.active_threats.clear();
                config.active_threats.extend_from_slice(threats);
            }
        }
    }

    pub(in crate::action) fn fort_defender_counts(&self) -> (u8, u8) {
        let Some(population) = &self.scavengers else {
            return (0, 0);
        };
        let mut alive = 0usize;
        let mut total = 0usize;
        for group in population.groups.values() {
            if matches!(group.duty, GroupDuty::Defend(_)) {
                alive += group.roster.iter().filter(|(_, human)| human.hp > 0).count();
                total += group.roster.total_slots();
            }
        }
        (
            alive.min(usize::from(u8::MAX)) as u8,
            total.min(usize::from(u8::MAX)) as u8,
        )
    }

    pub(in crate::action) fn activate_scavengers(
        &mut self,
        world: &World,
        focus: Position,
        tick: u64,
    ) {
        self.materialize_scavenger_doors();
        if let Some(population) = &mut self.scavengers {
            if population.auto_activate_regions {
                population.activate(world, focus, tick);
            }
            population.select_detailed(focus);
        }
    }
    #[cfg(test)]
    fn step_scavengers(&mut self, world: &World, focus: Position, tick: u64) {
        let _ = self.step_scavengers_avoiding(world, focus, tick, &BTreeSet::new());
    }
    pub(in crate::action) fn step_scavengers_avoiding(
        &mut self,
        world: &World,
        focus: Position,
        tick: u64,
        hazards: &BTreeSet<Tile3D>,
    ) -> (Vec<Tile3D>, Vec<Tile3D>) {
        self.materialize_scavenger_doors();
        if let Some(mut population) = self.scavengers.take() {
            population.step(self, world, focus, tick, hazards);
            let events = std::mem::take(&mut population.door_events);
            let close = std::mem::take(&mut population.door_close_requests);
            self.scavengers = Some(population);
            (events, close)
        } else { (Vec::new(), Vec::new()) }
    }
    pub(in crate::action) fn local_scavenger_poses(&self) -> Vec<Pose> {
        let Some(population) = &self.scavengers else {
            return Vec::new();
        };
        population
            .groups
            .values()
            .flat_map(|group| {
                let is_defender = matches!(group.duty, GroupDuty::Defend(_));
                group
                    .roster
                    .iter()
                    .map(move |(id, human)| (is_defender, id, human))
            })
            .filter_map(|(is_defender, id, human)| {
                if human.hp == 0 || !population.detailed.contains(&id) {
                    return None;
                }
                if !is_defender
                    && !self.contains_world_tile(
                        Tile3D::from_vec2(human.pose.position, human.pose.floor).pos(),
                    )
                {
                    return None;
                }
                Some(human.pose)
            })
            .collect()
    }
    pub(in crate::action) fn local_scavengers(&self, _listener: Vec2) -> Vec<ScavengerTarget> {
        let Some(population) = &self.scavengers else {
            return Vec::new();
        };
        population
            .groups
            .values()
            .flat_map(|group| group.roster.iter())
            .filter_map(|(id, human)| {
                if human.hp == 0
                    || !population.detailed.contains(&id)
                    || !self.contains_world_tile(
                        Tile3D::from_vec2(human.pose.position, human.pose.floor).pos(),
                    )
                {
                    return None;
                }
                let (base_z, _, _) =
                    resolve_actor_support(self, human.pose.position, human.pose.floor);
                Some(ScavengerTarget {
                    id,
                    pose: human.pose,
                    base_z,
                    hp: human.hp,
                    inventory: human.inventory.clone(),
                    last_flame: human.last_flame,
                })
            })
            .collect()
    }
    pub(in crate::action) fn damage_scavenger(&mut self, id: GroupMemberId, damage: u8) {
        let GroupId::Scavengers(region) = id.group else {
            return;
        };
        let Some(group) = self
            .scavengers
            .as_mut()
            .and_then(|p| p.groups.get_mut(&region))
        else {
            return;
        };
        let mut died = false;
        group.roster.retain_mut(|member_id, human| {
            if member_id != id {
                return true;
            }
            human.hp = human.hp.saturating_sub(damage);
            if human.hp == 0 {
                group.lost.deposit(&mut human.cargo);
                group.lost.absorb_inventory(&mut human.inventory);
                died = true;
                false
            } else {
                true
            }
        });
        if died && id.slot == group.collector_slot {
            group.target = None;
            group.escort_slot = None;
            group.next_decision = 0;
        } else if died && group.escort_slot == Some(id.slot) {
            group.escort_slot = None;
        }
    }

    pub(in crate::action) fn mark_scavenger_firing(
        &mut self,
        id: GroupMemberId,
        tick: u64,
        facing: Vec2,
    ) {
        let GroupId::Scavengers(region) = id.group else {
            return;
        };
        if let Some(human) = self
            .scavengers
            .as_mut()
            .and_then(|p| p.groups.get_mut(&region))
            .and_then(|g| g.roster.get_mut(id))
        {
            human.last_tick = tick;
            human.firing_until = tick + 6;
            human.pose.facing = facing;
        }
    }
    pub(in crate::action) fn mark_scavenger_flame(&mut self, id: GroupMemberId, tick: u64) {
        let GroupId::Scavengers(region) = id.group else {
            return;
        };
        if let Some(human) = self
            .scavengers
            .as_mut()
            .and_then(|p| p.groups.get_mut(&region))
            .and_then(|g| g.roster.get_mut(id))
        {
            human.last_flame = Some(tick);
        }
    }
    pub(in crate::action) fn with_scavenger_state<R>(
        &mut self,
        id: GroupMemberId,
        f: impl FnOnce(&mut u8, &mut Inventory) -> R,
    ) -> Option<R> {
        let GroupId::Scavengers(region) = id.group else {
            return None;
        };
        let human = self
            .scavengers
            .as_mut()?
            .groups
            .get_mut(&region)?
            .roster
            .get_mut(id)?;
        (human.hp > 0).then(|| f(&mut human.hp, &mut human.inventory))
    }
    pub(in crate::action) fn with_scavenger_inventory<R>(
        &mut self,
        id: GroupMemberId,
        f: impl FnOnce(&mut Inventory) -> R,
    ) -> Option<R> {
        let GroupId::Scavengers(region) = id.group else {
            return None;
        };
        let human = self
            .scavengers
            .as_mut()?
            .groups
            .get_mut(&region)?
            .roster
            .get_mut(id)?;
        (human.hp > 0).then(|| f(&mut human.inventory))
    }
    pub(in crate::action) fn scavenger_atlas_json(&self) -> String {
        use std::fmt::Write;
        let mut json = String::from("{\"members\":[");
        if let Some(population) = &self.scavengers {
            let mut first = true;
            for group in population.groups.values() {
                for (id, human) in group.roster.iter() {
                    if !first {
                        json.push(',');
                    }
                    first = false;
                    let _ = write!(
                        json,
                        "{{\"id\":\"{}\",\"x\":{},\"y\":{},\"floor\":{}}}",
                        id.view_id().unwrap_or(0),
                        human.pose.position.x,
                        human.pose.position.y,
                        human.pose.floor
                    );
                }
            }
            json.push_str("],\"homes\":[");
            for (i, group) in population.groups.values().enumerate() {
                if i > 0 {
                    json.push(',');
                }
                let tile = group.home.entrance;
                let _ = write!(
                    json,
                    "{{\"x\":{},\"y\":{},\"floor\":{}}}",
                    tile.x, tile.y, tile.floor
                );
            }
        } else {
            json.push_str("],\"homes\":[");
        }
        json.push_str("]}");
        json
    }

    pub(in crate::action) fn scavenger_views(&self) -> Vec<SurvivorView> {
        let Some(population) = &self.scavengers else {
            return Vec::new();
        };
        population
            .groups
            .values()
            .flat_map(|group| {
                group
                    .roster
                    .iter()
                    .map(move |(id, human)| (group, id, human))
            })
            .filter_map(|(group, id, human)| {
                if human.hp == 0
                    || !population.detailed.contains(&id)
                    || !self.contains_world_tile(
                        Tile3D::from_vec2(human.pose.position, human.pose.floor).pos(),
                    )
                {
                    return None;
                }
                let (base_z, _, _) =
                    resolve_actor_support(self, human.pose.position, human.pose.floor);
                Some(SurvivorView {
                    id: id.view_id()?,
                    pose: human.pose,
                    hp: human.hp,
                    max_hp: 6,
                    variant: id.slot,
                    base_z,
                    firing: human.firing_until > population.now,
                    speed: human.speed,
                    equipped: human.inventory.equipped,
                    activity: if human.search_at.is_some() {
                        super::super::SurvivorActivity::Searching
                    } else if human.goal.is_some() {
                        super::super::SurvivorActivity::Traveling
                    } else if matches!(group.duty, GroupDuty::Defend(_)) || group.target.is_some() {
                        super::super::SurvivorActivity::Holding
                    } else {
                        super::super::SurvivorActivity::Resting
                    },
                    group_tint: match id.group {
                        GroupId::Scavengers(region) => crate::action::mix64(
                            (region.x as u32 as u64) << 32 | region.y as u32 as u64,
                        ) as u8,
                        _ => 0,
                    },
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod integration_tests {
    use crate::action::{ActionGame, ActionInput, Stage};
    #[test]
    fn county_population_has_stable_holders_and_a_moving_expedition() {
        let mut game = ActionGame::county(42);
        let Stage::County(county) = &game.stage else {
            panic!("county");
        };
        let population = county.scavengers.as_ref().unwrap();
        let group = population.groups.values().next().expect("seed 42 group");
        let home = group.home.shelter_slots[1];
        assert!(game.teleport(home).is_some());
        let initial = game.survivor_views();
        assert!(initial.len() >= 3);
        for _ in 0..300 {
            game.step(ActionInput::default());
        }
        let after = game.survivor_views();
        assert!(
            initial
                .iter()
                .filter(|first| after.iter().any(|second| second.id == first.id
                    && second.pose.position.distance(first.pose.position) > 0.1))
                .count()
                >= 2,
            "collector and escort should move"
        );
        assert!(
            initial.iter().any(|first| {
                after.iter().any(|second| {
                    second.id == first.id && second.pose.position == first.pose.position
                })
            }),
            "holder should stay"
        );
    }
    #[test]
    fn expedition_claims_once_and_returns_without_the_player() {
        let world = crate::World::new(42);
        let (mut stage, spawn, mut monsters) = super::CountyStage::new(&world, 42);
        stage.install_scavengers(&world, spawn.pos());
        let home = stage
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .values()
            .next()
            .expect("group")
            .home
            .shelter_slots[0];
        stage.sync_active_window(&world, home.pos(), &mut monsters);
        for tick in 1..30000 {
            stage.step_scavengers(&world, home.pos(), tick);
        }
        let group = stage
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .values()
            .next()
            .unwrap();
        assert!(
            !stage.opened_cache_ids.is_empty(),
            "an expedition must complete a real cache transaction"
        );
        assert!(group.completed_trips > 0, "the collector must return home");
    }
    #[test]
    fn player_wins_claim_and_group_marks_it_depleted() {
        let world = crate::World::new(42);
        let (mut stage, spawn, mut monsters) = super::CountyStage::new(&world, 42);
        stage.install_scavengers(&world, spawn.pos());
        let home = stage
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .values()
            .next()
            .unwrap()
            .home
            .shelter_slots[0];
        stage.sync_active_window(&world, home.pos(), &mut monsters);
        stage.step_scavengers(&world, home.pos(), 1);
        assert!(stage.opened_cache_ids.is_empty());
        assert!(
            stage
                .scavengers
                .as_ref()
                .unwrap()
                .groups
                .values()
                .filter_map(|group| group.target)
                .all(|target| target.0 == 0),
            "dispatch must target search points, not caches"
        );
        let mut discovered = None;
        for tick in 2..30000 {
            stage.step_scavengers(&world, home.pos(), tick);
            discovered =
                stage
                    .scavengers
                    .as_ref()
                    .unwrap()
                    .groups
                    .iter()
                    .find_map(|(region, group)| {
                        group
                            .target
                            .filter(|target| target.0 != 0)
                            .map(|target| (*region, target, tick))
                    });
            if discovered.is_some() {
                break;
            }
        }
        let (region, target, found_at) = discovered.expect("squad discovers a cache");
        assert!(
            stage
                .try_take_county_cache(target.0, super::CacheClaimant::Player, found_at)
                .is_some()
        );
        for tick in found_at + 1..found_at + 10000 {
            stage.step_scavengers(&world, home.pos(), tick);
        }
        let group = &stage.scavengers.as_ref().unwrap().groups[&region];
        assert!(group.depleted.contains(&target.0));
        assert!(group.completed_trips > 0);
    }

    #[test]
    fn atlas_snapshot_uses_retained_living_member_positions_and_homes() {
        let mut game = ActionGame::county(42);
        let Stage::County(county) = &mut game.stage else {
            panic!("county")
        };
        let population = county.scavengers.as_mut().unwrap();
        let group = population.groups.values_mut().next().unwrap();
        let home = group.home.entrance;
        let id = group.roster.iter().next().unwrap().0;
        let human = group.roster.get_mut(id).unwrap();
        human.pose.position = crate::Vec2::new(-123.25, 456.5);
        let json = county.scavenger_atlas_json();
        assert!(json.contains("\"x\":-123.25,\"y\":456.5"));
        assert!(json.contains(&format!("\"x\":{},\"y\":{}", home.x, home.y)));
        county.damage_scavenger(id, 255);
        assert!(
            !county
                .scavenger_atlas_json()
                .contains("\"x\":-123.25,\"y\":456.5")
        );
    }

    #[test]
    fn holder_recoil_expires_and_keeps_committed_facing() {
        let mut game = ActionGame::county(42);
        let Stage::County(county) = &game.stage else {
            panic!("county")
        };
        let home = county
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .values()
            .next()
            .unwrap()
            .home
            .shelter_slots[0];
        assert!(game.teleport(home).is_some());
        let Stage::County(county) = &mut game.stage else {
            panic!("county")
        };
        let id = county
            .scavengers
            .as_ref()
            .unwrap()
            .detailed
            .iter()
            .copied()
            .next()
            .unwrap();
        county.mark_scavenger_firing(id, 10, crate::Vec2::new(1.0, 0.0));
        county.scavengers.as_mut().unwrap().now = 12;
        let shot = county
            .scavenger_views()
            .into_iter()
            .find(|view| view.id == id.view_id().unwrap())
            .unwrap();
        assert!(shot.firing);
        assert_eq!(shot.pose.facing, crate::Vec2::new(1.0, 0.0));
        county.scavengers.as_mut().unwrap().now = 16;
        assert!(
            !county
                .scavenger_views()
                .into_iter()
                .find(|view| view.id == id.view_id().unwrap())
                .unwrap()
                .firing
        );
    }

    #[test]
    fn atlas_revisit_preserves_member_ids_and_health() {
        let mut game = ActionGame::county(42);
        let Stage::County(county) = &game.stage else {
            panic!("county");
        };
        let home = county
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .values()
            .next()
            .unwrap()
            .home
            .shelter_slots[0];
        assert!(game.teleport(home).is_some());
        let before = game.survivor_views();
        assert!(!before.is_empty());
        let away = crate::action::Tile3D::new(400, 400, 0);
        assert!(game.teleport(away).is_some());
        assert!(game.teleport(home).is_some());
        let after = game.survivor_views();
        for actor in before {
            assert!(
                after
                    .iter()
                    .any(|other| other.id == actor.id && other.hp == actor.hp)
            );
        }
    }
}

#[cfg(test)]
#[path = "scavengers/combat_tests.rs"]
mod combat_tests;

#[cfg(test)]
#[path = "scavengers/door_tests.rs"]
mod door_tests;
