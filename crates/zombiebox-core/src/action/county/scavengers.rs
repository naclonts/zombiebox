//! Run-owned scavenger population and supply accounting.
mod economy;
#[cfg(test)]
mod exploration_tests;
mod schedule;

use super::{CacheClaimant, CountyStage};
use crate::action::ai::Pathfinder;
use crate::action::fort::{CountyFortSite, FortLayout, FortPostRole, plan_county_forts};
use crate::action::groups::{GroupId, GroupMemberId, GroupRoster, RegionKey};
use crate::action::weapons::{Inventory, weapon_spec};
use crate::action::{
    BuildingId, CacheId, CacheLoot, CombatWorld, DT, FixtureColliders, Monster, PLAYER_SHAPE, Pose,
    SurvivorView, Tile3D, TileObstruction, Vec2, Weapon,
};
use crate::spatial::kinematics::{BodyObstacle, slide_actor_step};
use crate::spatial::{Collider, QueryFilter, Ray3, SpatialWorld, Vec3, resolve_actor_support};
use crate::world::scavengers::{
    SiteKey, SitePlan, describe_region, search_route, site_route, site_stair_link,
};
use crate::{CHUNK_SIZE, Position, World};
use economy::Supplies;
use std::collections::{BTreeMap, BTreeSet};

const MOVE_SPEED: f32 = 4.16;
const TURN_RATE: f32 = 8.0;
const AIM_FACING_COS: f32 = 0.9925; // cos(7°)
const CACHE_SEARCH_REACH: f32 = 0.95;
const CACHE_APPROACH_DISTANCE: f32 = 0.80;
const SEARCH_TICKS: u64 = 120;
const RESUPPLY_SEARCH_TICKS: u64 = SEARCH_TICKS / 4;
const RESUPPLY_RETRY_TICKS: u64 = SEARCH_TICKS;
const RESUPPLY_SCAN_TICKS: u64 = 20;
const RESUPPLY_RADIUS: i32 = 8;
const RESUPPLY_MAX_STEPS: usize = 16;
const DEFEND_SEARCH_BUDGET: usize = 2;
const DEFEND_MELEE_RANGE: f32 = 16.0;
const DEFEND_MELEE_TARGETS: usize = 6;
const DEFEND_MELEE_REPLAN_TICKS: u64 = 30;
const COUNTY_MELEE_RANGE: f32 = 8.5;
const COUNTY_CACHE_RETRY_TICKS: u64 = DECISION_TICKS * 8;
const CARDINAL_STEPS: [(i32, i32); 4] = [(0, -1), (-1, 0), (1, 0), (0, 1)];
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
    pub gates: [Tile3D; 4],
    pub posts: Vec<(Tile3D, Vec2, FortPostRole)>,
    pub resupply_caches: Vec<CacheId>,
    pub breather_active: bool,
    pub rallying: bool,
    pub active_threats: Vec<Tile3D>,
}

pub(super) enum GroupDuty {
    Scavenge,
    Defend(DefenseConfig),
}

#[derive(Clone)]
struct Human {
    pose: Pose,
    fort_post: Option<(RegionKey, usize)>,
    hp: u8,
    inventory: Inventory,
    cargo: Supplies,
    route: Vec<Tile3D>,
    goal: Option<Tile3D>,
    remote_escort_route: Option<RemoteEscortRoute>,
    resupply_cache: Option<CacheId>,
    resupply_scan_at: u64,
    resupply_retry: BTreeMap<CacheId, u64>,
    melee_goal: Option<Tile3D>,
    melee_retry_at: u64,
    melee_cover_pending: bool,
    skirmish_origin: Option<(Vec2, u64)>,
    retry_at: u64,
    search_at: Option<u64>,
    firing_until: u64,
    last_flame: Option<u64>,
    speed: f32,
    last_tick: u64,
    turn_start: Option<(u64, Vec2)>,
    door_wait_until: u64,
    door_to_close: Option<Tile3D>,
}

#[derive(Clone)]
struct RemoteEscortRoute {
    start: Tile3D,
    goal: Tile3D,
    returning: bool,
    waypoints: Vec<Tile3D>,
}

impl Human {
    fn plan_remote_escort(
        &mut self,
        start: Tile3D,
        goal: Tile3D,
        returning: bool,
        plan: impl FnOnce() -> Option<Vec<Tile3D>>,
    ) {
        // Baseline geometry is immutable. Cache unreachable routes too, and
        // leave all live obstacle and movement checks to the caller.
        if let Some(route) = self.remote_escort_route.as_ref().filter(|route| {
            route.start == start && route.goal == goal && route.returning == returning
        }) {
            self.route.clone_from(&route.waypoints);
        } else {
            let mut waypoints = plan().unwrap_or_default();
            if waypoints.first() == Some(&start) {
                waypoints.remove(0);
            }
            self.route.clone_from(&waypoints);
            self.remote_escort_route = Some(RemoteEscortRoute {
                start,
                goal,
                returning,
                waypoints,
            });
        }
        self.goal = Some(goal);
    }

    fn turn_toward(&mut self, direction: Vec2, tick: u64) {
        // Combat aim can override movement later in the same tick. Both use
        // the start-of-tick facing so the override cannot spend a second turn.
        let start = match self.turn_start {
            Some((start_tick, facing)) if start_tick == tick => facing,
            _ => {
                self.turn_start = Some((tick, self.pose.facing));
                self.pose.facing
            }
        };
        self.pose.facing = start.turn_toward(direction, TURN_RATE * DT);
    }
}

struct Group {
    duty: GroupDuty,
    fort_sites: Vec<CountyFortSite>,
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

impl Group {
    fn advance_scouting(&mut self, world: &World, key: RegionKey, id: GroupMemberId, at: Tile3D) {
        let site_key = self.scouting_site.expect("the collector is scouting a site");
        let site = &self.sites[&site_key];
        let human = self.roster.get_mut(id).expect("the collector is present");
        human.goal = None;
        human.search_at = None;
        while self.search_index + 1 < site.search_points.len() {
            self.search_index += 1;
            let point = site.search_points[self.search_index];
            if let Some(route) = site_route(site, at, point) {
                human.route = route.waypoints.into_iter().skip(1).collect();
                self.target = Some((0, point));
                return;
            }
        }
        self.scouting_site = None;
        self.searched_sites.insert(site_key);
        self.site_progress.remove(&site_key);
        self.returning = true;
        human.route = route_to_home(world, key, site, at, self.home.shelter_slots[0])
            .unwrap_or_default()
            .into_iter()
            .skip(1)
            .collect();
    }
}

pub(super) struct Population {
    now: u64,
    auto_activate_regions: bool,
    groups: BTreeMap<RegionKey, Group>,
    activated: BTreeSet<RegionKey>,
    county_defense: Option<(RegionKey, DefenseConfig)>,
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

struct ScavengerMovement<'a> {
    external: &'a [BodyObstacle],
    fixtures: Option<FixtureColliders<'a>>,
    humans: BTreeMap<GroupMemberId, BodyObstacle>,
    nearby: Vec<BodyObstacle>,
    props: Vec<Collider>,
}

impl ScavengerMovement<'_> {
    fn collect_nearby(&mut self, moving: GroupMemberId, at: Vec2) {
        let nearby = |body: &BodyObstacle| (body.foot.xy() - at).length_squared() < 9.0;
        self.nearby.clear();
        self.nearby
            .extend(self.external.iter().copied().filter(nearby));
        self.nearby.extend(
            self.humans
                .iter()
                .filter_map(|(&id, &body)| (id != moving && nearby(&body)).then_some(body)),
        );
    }

    fn set_position(&mut self, stage: &CountyStage, moving: GroupMemberId, pose: Pose) {
        let (z, _, _) = resolve_actor_support(stage, pose.position, pose.floor);
        self.humans.insert(
            moving,
            BodyObstacle {
                foot: pose.position.extend(z),
                shape: PLAYER_SHAPE,
            },
        );
    }

    fn step_local(
        &mut self,
        stage: &CountyStage,
        moving: GroupMemberId,
        pose: Pose,
        delta: Vec2,
    ) -> Vec2 {
        self.collect_nearby(moving, pose.position);
        let mut position = pose.position;
        stage.move_body(
            &mut position,
            pose.floor,
            delta,
            PLAYER_SHAPE.radius,
            false,
            false,
        );
        let proposed = position - pose.position;
        if proposed.length_squared() < 1e-12 {
            return position;
        }
        let (z, _, _) = resolve_actor_support(stage, pose.position, pose.floor);
        let foot = pose.position.extend(z);
        let reach = proposed.length();
        let bounds = PLAYER_SHAPE
            .aabb_at(foot)
            .expand_vec(Vec3::new(reach, reach, 0.0));
        stage.colliders_in(bounds, &mut self.props);
        if let Some(fixtures) = self.fixtures {
            fixtures.append(stage, bounds, &mut self.props);
        }
        let mut allowed = slide_actor_step(foot, PLAYER_SHAPE, proposed, &self.nearby, &self.props);
        if allowed.length_squared() < proposed.length_squared() * 0.06
            && self
                .nearby
                .iter()
                .any(|body| body.overlaps(foot + proposed.extend(0.0), PLAYER_SHAPE))
        {
            let lateral = Vec2::new(-proposed.y, proposed.x);
            for direction in [lateral, -lateral] {
                let mut sidestep_position = pose.position;
                stage.move_body(
                    &mut sidestep_position,
                    pose.floor,
                    direction,
                    PLAYER_SHAPE.radius,
                    false,
                    false,
                );
                let sidestep = slide_actor_step(
                    foot,
                    PLAYER_SHAPE,
                    sidestep_position - pose.position,
                    &self.nearby,
                    &self.props,
                );
                if sidestep.length_squared() > allowed.length_squared() {
                    allowed = sidestep;
                    break;
                }
            }
        }
        if (allowed - proposed).length_squared() > 1e-10 {
            position = pose.position;
            stage.move_body(
                &mut position,
                pose.floor,
                allowed,
                PLAYER_SHAPE.radius,
                false,
                false,
            );
        }
        position
    }
}

impl Population {
    pub(super) fn new(auto_activate_regions: bool) -> Self {
        Self {
            now: 0,
            auto_activate_regions,
            groups: BTreeMap::new(),
            activated: BTreeSet::new(),
            county_defense: None,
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
                fort_post: None,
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
                remote_escort_route: None,
                resupply_cache: None,
                resupply_scan_at: tick,
                resupply_retry: BTreeMap::new(),
                melee_goal: None,
                melee_retry_at: tick,
                melee_cover_pending: false,
                skirmish_origin: None,
                retry_at: tick,
                search_at: None,
                firing_until: 0,
                last_flame: None,
                speed: 0.0,
                last_tick: tick,
                turn_start: None,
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
                fort_sites: Vec::new(),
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

    fn detailed_members(&self) -> impl Iterator<Item = (&Group, GroupMemberId, &Human)> {
        self.detailed.iter().filter_map(|&id| {
            let GroupId::Scavengers(region) = id.group else {
                return None;
            };
            let group = self.groups.get(&region)?;
            let human = group.roster.get(id)?;
            (human.hp > 0).then_some((group, id, human))
        })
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
                if is_defender || self.county_defense.as_ref().is_some_and(|(region, config)| {
                    super::super::county_forts::within_siege_range(
                        Tile3D::from_vec2(focus, 0).pos(), config.fort_min,
                    ) && defense_post(human, id.slot, Some(*region)).is_some()
                }) {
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
        let group_seed = region.scavenger_seed(world.seed());
        let roster_size = (3 + (group_seed % 4) as usize).min(home.shelter_slots.len());
        let fort_sites = plan_county_forts(world, region, || Some(home.shelter_slots[0]));
        let fort_site = fort_sites.first().copied();
        let roster = GroupRoster::new(id, roster_size, |id| {
            let slot = if let Some(site) = fort_site
                && (id.slot == 0 || id.slot >= 3 || id.slot == 2 && roster_size == 3)
            {
                site.resident_tile(if id.slot == 2 { 1 } else { usize::from(id.slot).saturating_sub(2) })
            } else { home.shelter_slots[if id.slot == 1 {
                0
            } else {
                home.shelter_slots.len() - 1 - usize::from(id.slot.saturating_sub(1))
            }] };
            let mut inventory = Inventory::new();
            // Every member has a melee fallback and a starter medkit; a small
            // deterministic share carry a firearm and finite ammunition.
            inventory.accept_loot(crate::action::CacheLoot {
                weapon: Some(Weapon::Axe),
                medkits: 1,
                ..Default::default()
            });
            let kit = crate::action::mix64(group_seed ^ u64::from(id.slot));
            if id.slot == 1 || kit % 3 == 0 || fort_site.is_some() && id.slot == 0 {
                inventory.accept_loot(crate::action::CacheLoot {
                    weapon: Some(Weapon::Pistol),
                    pistol_ammo: 8 + (kit % 9) as u16,
                    ..Default::default()
                });
            }
            Human {
                fort_post: None,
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
                remote_escort_route: None,
                resupply_cache: None,
                resupply_scan_at: tick,
                resupply_retry: BTreeMap::new(),
                melee_goal: None,
                melee_retry_at: tick,
                melee_cover_pending: false,
                skirmish_origin: None,
                retry_at: tick,
                search_at: None,
                firing_until: 0,
                last_flame: None,
                speed: 0.0,
                last_tick: tick,
                turn_start: None,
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
                fort_sites,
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
                escort_slot: (fort_site.is_none() || roster_size > 3).then_some(2),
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
        external: &[BodyObstacle],
        monsters: &[Monster],
        fixtures: Option<FixtureColliders<'_>>,
    ) {
        self.now = tick;
        if self.auto_activate_regions {
            self.activate(world, focus, tick);
        }
        self.select_detailed(focus);
        let mut route_obstacles = hazards.clone();
        if let Some(fixtures) = fixtures {
            let (min, max, _) = stage.bounds();
            fixtures.for_each_active(min, max, |anchor| {
                if !matches!(anchor.id.def().cover, crate::action::PropCover::None) {
                    route_obstacles.extend(anchor.span.covered_tiles(anchor.tile));
                }
            });
        }
        self.pathfinder.set_human_hazards(route_obstacles);
        let mut movement = ScavengerMovement {
            external,
            fixtures,
            humans: BTreeMap::new(),
            nearby: Vec::new(),
            props: Vec::new(),
        };
        let mut claimed_targets = BTreeMap::new();
        for (_, id, human) in self.detailed_members() {
            let tile = Tile3D::from_vec2(human.pose.position, human.pose.floor);
            if stage.contains_world_tile(tile.pos()) {
                if let Some(cache) = human.resupply_cache {
                    claimed_targets.insert(cache, id);
                }
                movement.set_position(stage, id, human.pose);
            }
        }
        if let Some((region, config)) = &self.county_defense
            && super::super::county_forts::within_siege_range(focus, config.fort_min)
        {
            for group in self.groups.values_mut() {
                if group.roster.iter().any(|(_, human)| defense_post(human, 0, Some(*region)).is_some()) {
                    step_defend_group(
                        stage,
                        &mut self.pathfinder,
                        &self.detailed,
                        &mut self.door_events,
                        group,
                        config,
                        Some(*region),
                        tick,
                        hazards,
                        &BTreeSet::new(),
                        &mut claimed_targets,
                        &mut movement,
                    );
                }
            }
        }
        let mut local_actions = BTreeSet::new();
        let mut resupply_budget = DEFEND_SEARCH_BUDGET;
        // Local combat and immediate resupply run between expedition deadlines.
        for group in self.groups.values_mut() {
            if !matches!(group.duty, GroupDuty::Scavenge) {
                continue;
            }
            let mut healed_offscreen = false;
            group.roster.retain_mut(|id, human| {
                if human.hp == 0 || human.fort_post.is_some() {
                    return true;
                }
                let local = movement.humans.contains_key(&id);
                if !local && is_at_home(&group.home, human) {
                    healed_offscreen |= heal_offscreen_member(human);
                }
                let hazardous = hazard_at_position(hazards, human.pose.position, human.pose.floor);
                if !local || hazardous {
                    release_resupply(human, id, &mut claimed_targets, None);
                }
                if hazardous {
                    return true;
                }
                let resupplying = local
                    && step_resupply(
                        stage,
                        &mut self.pathfinder,
                        &mut self.door_events,
                        human,
                        id,
                        tick,
                        hazards,
                        &mut resupply_budget,
                        &mut claimed_targets,
                        &mut group.stock,
                        None,
                        &[],
                        &mut movement,
                    );
                let active_monsters = if local { monsters } else { &[] };
                if resupplying
                    || ((!active_monsters.is_empty() || human.skirmish_origin.is_some())
                        && step_county_skirmish(
                            stage,
                            human,
                            id,
                            tick,
                            hazards,
                            active_monsters,
                            &mut movement,
                        ))
                {
                    local_actions.insert(id);
                }
                true
            });
            if healed_offscreen && group.target.is_none() && group.stock.medkits > 0 {
                distribute_home_medkits(group);
            }
        }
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
                if human.fort_post.is_some() {
                    return true;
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
                        let position = movement.step_local(
                            stage,
                            id,
                            human.pose,
                            delta.clamp_length(MOVE_SPEED * DT),
                        );
                        human.speed = position.distance(human.pose.position) / DT;
                        human.pose.position = position;
                        human.turn_toward(delta, tick);
                    }
                }
                true
            });
            if let GroupDuty::Defend(config) = &group.duty {
                let config = config.clone();
                step_defend_group(
                    stage,
                    &mut self.pathfinder,
                    &self.detailed,
                    &mut self.door_events,
                    group,
                    &config,
                    None,
                    tick,
                    hazards,
                    &fleeing,
                    &mut claimed_targets,
                    &mut movement,
                );
                continue;
            }
            if group.target.is_none() && tick >= group.next_decision {
                // Select from living members on each dispatch. Reserve the first
                // survivor as a holder, including after casualties.
                let living: Vec<_> = group.roster.iter()
                    .filter_map(|(id, human)| human.fort_post.is_none().then_some(id.slot))
                    .collect();
                let has_committed = group.roster.iter().any(|(_, human)| human.fort_post.is_some());
                let Some(&collector) = living.get(1).or_else(|| has_committed.then(|| living.first()).flatten())
                else {
                    group.next_decision = tick + DECISION_TICKS;
                    continue;
                };
                group.collector_slot = collector;
                group.escort_slot = living.get(2).copied().filter(|&slot| {
                    group.fort_sites.is_empty() || slot == 2 && group.roster.total_slots() > 3
                });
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
                        group: GroupId::Scavengers(key),
                        slot: group.collector_slot,
                    };
                    if let Some(human) = group.roster.get_mut(id)
                        && !local_actions.contains(&id)
                    {
                        human.route = group.routes.get(&cache_id).cloned().unwrap_or_default();
                        let at = Tile3D::from_vec2(human.pose.position, human.pose.floor);
                        if !human.route.is_empty() && (group.fort_sites.is_empty() || human.route.first() == Some(&at)) {
                            human.route.remove(0);
                        } else {
                            // A reassigned collector can be mid-expedition.
                            human.route.clear();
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
                .find(|(id, human)| *id == collector_id && human.fort_post.is_none())
                .map(|(_, human)| (human.pose, human.route.first().copied()));
            let follower_id = group.escort_slot.map(|slot| GroupMemberId {
                group: GroupId::Scavengers(key),
                slot,
            });
            if let (Some((leader, leader_next)), Some(follower_id), Some(follower)) = (
                leader,
                follower_id,
                follower_id
                    .filter(|id| !fleeing.contains(id) && !local_actions.contains(id))
                    .and_then(|id| group.roster.get_mut(id))
                    .filter(|human| human.fort_post.is_none()),
            ) {
                follower.speed = 0.0;
                follower.last_tick = tick;
                let here = Tile3D::from_vec2(follower.pose.position, follower.pose.floor);
                let destination = Tile3D::from_vec2(leader.position, leader.floor);
                let separated = follower.pose.floor != leader.floor
                    || follower.pose.position.distance(leader.position) > 1.5;
                let local = self.detailed.contains(&follower_id)
                    && stage.contains_world_tile(here.pos())
                    && stage.contains_world_tile(destination.pos());
                if follower.hp > 0 && local && !separated {
                    follower.route.clear();
                    follower.goal = None;
                    if let Some(next) = leader_next.filter(|next| next.floor == here.floor) {
                        yield_to_collector(
                            stage, follower, follower_id, leader, next, tick, hazards, &mut movement,
                        );
                    }
                } else if follower.hp > 0 && local {
                    if follower.goal.is_some_and(|goal| {
                        goal.floor != destination.floor || goal.manhattan_2d(destination) > 2
                    }) {
                        follower.route.clear();
                    }
                    if follower.route.is_empty() && tick >= follower.retry_at && search_budget > 0 {
                        search_budget -= 1;
                        self.pathfinder.find_human_path(
                            stage,
                            here,
                            destination,
                            &mut follower.route,
                        );
                        follower.goal = Some(destination);
                        follower.retry_at = tick + 30;
                    }
                    step_local_route(
                        stage,
                        &mut self.door_events,
                        follower,
                        follower_id,
                        here,
                        tick,
                        MOVE_SPEED,
                        hazards,
                        None,
                        &mut movement,
                    );
                } else if follower.hp > 0 && separated {
                    let route_goal = if group.returning {
                        group.home.shelter_slots[0]
                    } else {
                        cache_tile
                    };
                    if follower.goal != Some(route_goal) || follower.route.is_empty() {
                        // Plan from this member's actual committed position; projecting
                        // to an unrelated route segment can cross walls or floors.
                        follower.plan_remote_escort(here, route_goal, group.returning, || {
                            group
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
                                })
                        });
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
                                let mut position = follower.pose.position + delta.clamp_length(MOVE_SPEED * DT);
                                let local = self.detailed.contains(&follower_id)
                                    && stage.contains_world_tile(here.pos())
                                    && stage.contains_world_tile(next.pos());
                                if local {
                                    position = movement.step_local(stage, follower_id, follower.pose, position - follower.pose.position);
                                }
                                if hazard_at_position(
                                    hazards,
                                    position,
                                    follower.pose.floor,
                                ) {
                                    follower.route.clear();
                                    follower.retry_at = tick + 30;
                                    position = follower.pose.position;
                                }
                                follower.speed = position.distance(follower.pose.position) / DT;
                                follower.pose.position = position;
                                if local {
                                    movement.set_position(stage, follower_id, follower.pose);
                                }
                                if follower.speed > 0.0 {
                                    follower.turn_toward(delta, tick);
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
                group: GroupId::Scavengers(key),
                slot: group.collector_slot,
            };
            if fleeing.contains(&id) || local_actions.contains(&id) {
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
            let seeking_crate = !group.returning
                && (cache_id != 0 || (local && stage.has_supply_crate(goal)));
            let reached_cache =
                local && seeking_crate && can_reach_supply_crate(stage, human.pose, goal);
            let reached_home = group.returning
                && at.floor == goal.floor
                && human.pose.position.distance(goal.center()) <= 0.8;
            if reached_cache
                || reached_home
                || (at == goal && human.pose.position.distance(goal.center()) < 0.2)
            {
                if group.returning {
                    group.stock.deposit(&mut human.cargo);
                    group.completed_trips += 1;
                    group.fatigue = group.fatigue.saturating_add(1).min(5);
                    group.stock.equip_armaments(&mut human.inventory);
                    group.target = None;
                    group.next_decision = tick + DECISION_TICKS * (1 + u64::from(group.fatigue));
                    human.goal = None;
                    human.search_at = None;
                    distribute_home_medkits(group);
                    if heal_offscreen_at_base(group, stage, &self.detailed) {
                        distribute_home_medkits(group);
                    }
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
                            found.retain(|(id, _)| {
                                human
                                    .resupply_retry
                                    .get(id)
                                    .is_none_or(|&retry| tick >= retry)
                            });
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
                            group.advance_scouting(world, key, id, at);
                            continue;
                        }
                        let preview = stage.preview_scavenger_cache(cache_id);
                        let fits = preview.is_some_and(|loot| {
                            let (_, cargo_loot) =
                                split_collector_medkits(human.inventory.medkits, loot);
                            human.cargo.can_carry(cargo_loot)
                        });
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
                            let (take_medkits, mut cargo_loot) =
                                split_collector_medkits(human.inventory.medkits, loot);
                            if take_medkits > 0 {
                                let rem = human.inventory.accept_loot(CacheLoot {
                                    medkits: take_medkits,
                                    ..CacheLoot::default()
                                });
                                cargo_loot.medkits += rem.medkits;
                            }
                            // Keep remaining pickup in cargo until the collector reaches
                            // home; equipment and surplus medkits are shared on deposit.
                            human.cargo.add_loot(cargo_loot);
                        } else if preview.is_none() {
                            group.depleted.insert(cache_id);
                        }
                        group.returning = true;
                        // A local pickup can finish on a different side of
                        // the crate from the baseline return path.
                        human.route = group
                            .routes
                            .get(&cache_id)
                            .filter(|route| route.last() == Some(&at))
                            .map(|route| route.iter().rev().skip(1).copied().collect())
                            .or_else(|| {
                                group.site_progress.keys().find_map(|site| {
                                    route_to_home(world, key, &group.sites[site], at, home_tile)
                                        .map(|route| route.into_iter().skip(1).collect())
                                })
                            })
                            .unwrap_or_default();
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
                human.retry_at = tick + 30;
                if !group.returning && group.scouting_site.is_some() && hazards.contains(&goal) {
                    continue;
                }
                search_budget -= 1;
                if seeking_crate {
                    let approaches = supply_approach_tiles(stage, hazards, goal);
                    if self
                        .pathfinder
                        .find_human_path_to_any(stage, at, &approaches, &[], &mut human.route)
                        .is_some()
                    {
                        // The last waypoint steers into search range from the open side.
                        human.route.push(goal);
                    } else if cache_id != 0 {
                        human
                            .resupply_retry
                            .insert(cache_id, tick + COUNTY_CACHE_RETRY_TICKS);
                        human.goal = None;
                        human.search_at = None;
                        group.returning = true;
                        continue;
                    } else if group.scouting_site.is_some() {
                        group.advance_scouting(world, key, id, at);
                        continue;
                    }
                } else if !group.returning && group.scouting_site.is_some() {
                    if at == goal {
                        // A detour can leave the scout on the tile, short of its center.
                        human.route.push(goal);
                    } else if self
                        .pathfinder
                        .find_human_path_to_any(stage, at, &[goal], &[], &mut human.route)
                        .is_none()
                    {
                        // Baseline geometry includes checkpoints cut off by live
                        // crates, furnishings or damage. Keep searching the site.
                        group.advance_scouting(world, key, id, at);
                        continue;
                    }
                } else {
                    // A partial route toward a distant base can stop at the
                    // wrong end of an upstairs hallway. Aim for the descent.
                    let route_goal = if group.returning && at.floor > goal.floor {
                        group
                            .sites
                            .values()
                            .find_map(|site| {
                                site_route(site, at, site.entrance)?
                                    .waypoints
                                    .into_iter()
                                    .find(|tile| tile.floor < at.floor)
                            })
                            .unwrap_or(goal)
                    } else {
                        goal
                    };
                    self.pathfinder
                        .find_human_path(stage, at, route_goal, &mut human.route);
                }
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
                if next.floor == human.pose.floor && at.manhattan_2d(next) > 1 {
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
                    if (local
                        && local_stair_transition(stage, &mut human.pose, next, id, &mut movement))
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
                let step = delta.clamp_length(MOVE_SPEED * DT);
                let mut position = human.pose.position;
                if local && next_local {
                    if stage.has_supply_crate(next) && next != goal {
                        human.route.clear();
                        human.retry_at = tick;
                        continue;
                    }
                    position = movement.step_local(stage, id, human.pose, step);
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
                    position += step;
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
                    if local && next_local {
                        movement.set_position(stage, id, human.pose);
                    }
                    human.turn_toward(delta, tick);
                }
                if human.pose.position.distance(next.center()) < 0.08 {
                    human.route.remove(0);
                }
            }
        }
    }
}

fn yield_to_collector(
    stage: &CountyStage,
    follower: &mut Human,
    id: GroupMemberId,
    leader: Pose,
    next: Tile3D,
    tick: u64,
    hazards: &BTreeSet<Tile3D>,
    movement: &mut ScavengerMovement<'_>,
) {
    // An escort can stop too close to a collector who turns back in a hall.
    // Make room along the collector's next step while keeping body collision.
    let from = leader.position;
    let segment = next.center() - from;
    let clearance = |position: Vec2| {
        let offset = position - from;
        let projection = offset.dot(segment) / segment.length_squared().max(1e-6);
        (offset - segment * projection.clamp(0.0, 1.0)).length_squared()
    };
    let current = clearance(follower.pose.position);
    if current >= (2.0 * PLAYER_SHAPE.radius + 0.08).powi(2) {
        return;
    }
    let here = Tile3D::from_vec2(follower.pose.position, follower.pose.floor);
    let mut candidates: Vec<_> = std::iter::once(here)
        .chain(CARDINAL_STEPS.map(|(dx, dy)| Tile3D::new(here.x + dx, here.y + dy, here.floor)))
        .filter(|&tile| defender_destination_open(stage, hazards, tile))
        .map(|tile| (tile.center(), clearance(tile.center())))
        .filter(|&(_, distance)| distance > current)
        .collect();
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (target, _) in candidates {
        let delta = target - follower.pose.position;
        let position =
            movement.step_local(stage, id, follower.pose, delta.clamp_length(MOVE_SPEED * DT));
        if clearance(position) <= current || hazard_at_position(hazards, position, here.floor) {
            continue;
        }
        follower.speed = position.distance(follower.pose.position) / DT;
        follower.pose.position = position;
        movement.set_position(stage, id, follower.pose);
        follower.turn_toward(delta, tick);
        break;
    }
}

#[inline]
fn split_collector_medkits(held_medkits: u8, loot: CacheLoot) -> (u8, CacheLoot) {
    let take_medkits = loot
        .medkits
        .min(economy::SCAVENGER_MEDKIT_CAP.saturating_sub(held_medkits));
    let mut cargo_loot = loot;
    cargo_loot.medkits = loot.medkits - take_medkits;
    (take_medkits, cargo_loot)
}

fn is_at_home(home: &SitePlan, human: &Human) -> bool {
    let home_tile = home.shelter_slots[0];
    let at = Tile3D::from_vec2(human.pose.position, human.pose.floor);
    home.shelter_slots.contains(&at)
        || (human.pose.floor == home_tile.floor
            && human.pose.position.distance(home_tile.center()) <= 8.0)
}

fn distribute_home_medkits(group: &mut Group) {
    let home = &group.home;
    let mut inventories: Vec<&mut Inventory> = group
        .roster
        .iter_mut()
        .filter(|(_, human)| human.hp > 0 && human.fort_post.is_none() && is_at_home(home, human))
        .map(|(_, human)| &mut human.inventory)
        .collect();
    group.stock.distribute_medkits(&mut inventories);
}

fn heal_offscreen_member(human: &mut Human) -> bool {
    human.inventory.tick_timers(&mut Vec::new());
    if human.hp > crate::action::SCAVENGER_HEAL_HP_THRESHOLD {
        return false;
    }
    human.inventory.try_use_medkit_3d(
        &mut human.hp,
        6,
        human.pose.position.extend(0.0),
        human.pose.floor,
        &mut Vec::new(),
        &mut Vec::new(),
    )
}

fn heal_offscreen_at_base(
    group: &mut Group,
    stage: &CountyStage,
    detailed: &BTreeSet<GroupMemberId>,
) -> bool {
    let home = &group.home;
    let mut any_healed = false;
    group.roster.retain_mut(|id, human| {
        let is_local = detailed.contains(&id)
            && stage.contains_world_tile(
                Tile3D::from_vec2(human.pose.position, human.pose.floor).pos(),
            );
        if human.hp > 0 && human.fort_post.is_none() && !is_local && is_at_home(home, human) {
            any_healed |= heal_offscreen_member(human);
        }
        true
    });
    any_healed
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

fn needs_ammo(inventory: &Inventory) -> bool {
    let mut firearms = Weapon::ALL
        .into_iter()
        .filter(|&weapon| weapon != Weapon::Axe && inventory.has_weapon(weapon))
        .peekable();
    firearms.peek().is_some()
        && firearms.all(|weapon| {
            let slot = weapon.slot();
            let total = u16::from(inventory.mag[slot]).saturating_add(inventory.reserve[slot]);
            total <= u16::from(weapon_spec(weapon).mag_capacity / 4)
        })
}

fn compatible_ammo(inventory: &Inventory, loot: CacheLoot) -> bool {
    Weapon::ALL
        .into_iter()
        .any(|weapon| inventory.has_weapon(weapon) && loot_ammo_for(loot, weapon) > 0)
}

fn has_firearm_ammo(inventory: &Inventory) -> bool {
    Weapon::ALL.into_iter().any(|weapon| {
        let slot = weapon.slot();
        weapon != Weapon::Axe
            && inventory.has_weapon(weapon)
            && (inventory.mag[slot] > 0 || inventory.reserve[slot] > 0)
    })
}

fn step_county_skirmish(
    stage: &CountyStage,
    human: &mut Human,
    id: GroupMemberId,
    tick: u64,
    hazards: &BTreeSet<Tile3D>,
    monsters: &[Monster],
    movement: &mut ScavengerMovement<'_>,
) -> bool {
    let pos = human.pose.position;
    let home = human.skirmish_origin.map_or(pos, |(origin, _)| origin);
    let threat = if !monsters.is_empty() && !has_firearm_ammo(&human.inventory) {
        let (z, _, _) = resolve_actor_support(stage, pos, human.pose.floor);
        let muzzle = pos.extend(z + crate::action::WEAPON_MUZZLE_HEIGHT);
        monsters
            .iter()
            .filter(|m| {
                m.is_targetable()
                    && m.floor == human.pose.floor
                    && m.pos.distance(pos) <= COUNTY_MELEE_RANGE
                    && m.pos.distance(home) <= COUNTY_MELEE_RANGE
            })
            .filter(|m| {
                let foot = m.resolved_body(stage).position;
                let target = foot + Vec3::Z * (m.spec().height * 0.5);
                Ray3::from_points(muzzle, target).is_some_and(|(ray, distance)| {
                    stage
                        .raycast(ray, (distance - m.radius()).max(0.02))
                        .is_none()
                })
            })
            .min_by(|a, b| a.pos.distance(pos).total_cmp(&b.pos.distance(pos)))
            .map(|m| m.pos)
    } else {
        None
    };
    let (destination, stop_distance) = if let Some(target) = threat {
        (target, 0.75)
    } else if let Some((home, _)) = human.skirmish_origin {
        (home, 0.08)
    } else {
        return false;
    };
    human.speed = 0.0;
    human.last_tick = tick;
    let delta = destination - pos;
    if delta.length() <= stop_distance {
        if threat.is_none() {
            human.skirmish_origin = None;
            return false;
        }
    } else {
        let step = delta.clamp_length(MOVE_SPEED * DT);
        let local = stage.contains_world_tile(Tile3D::from_vec2(pos, human.pose.floor).pos());
        let position = if local {
            movement.step_local(stage, id, human.pose, step)
        } else {
            let next = Tile3D::from_vec2(pos + step, human.pose.floor);
            if stage.cell_at_world(next).is_none() || stage.is_walkable_world(next, false) {
                pos + step
            } else {
                pos
            }
        };
        let moved_closer = position.distance(destination) + 0.001 < delta.length()
            && !hazard_at_position(hazards, position, human.pose.floor);
        if moved_closer {
            human.skirmish_origin = Some((home, tick));
            human.speed = position.distance(pos) / DT;
            human.pose.position = position;
            if local && movement.humans.contains_key(&id) {
                movement.set_position(stage, id, human.pose);
            }
        } else if human
            .skirmish_origin
            .is_none_or(|(_, last_move)| tick >= last_move + 20)
        {
            if human.skirmish_origin.take().is_some() {
                human.route.clear();
                human.retry_at = tick;
            }
            return false;
        }
    }
    if human.firing_until <= tick {
        human.turn_toward(delta, tick);
    }
    true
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

fn defender_destination_open(
    stage: &CountyStage,
    hazards: &BTreeSet<Tile3D>,
    tile: Tile3D,
) -> bool {
    !hazards.contains(&tile)
        && stage.obstruction(tile) == TileObstruction::Open
        && stage.is_walkable(tile, false)
        && !stage.has_supply_crate(tile)
}

fn supply_approach_tiles(
    stage: &CountyStage,
    hazards: &BTreeSet<Tile3D>,
    cache: Tile3D,
) -> Vec<Tile3D> {
    CARDINAL_STEPS
        .into_iter()
        .map(|(dx, dy)| Tile3D::new(cache.x + dx, cache.y + dy, cache.floor))
        .filter(|&tile| defender_destination_open(stage, hazards, tile))
        .collect()
}

fn release_resupply(
    human: &mut Human,
    id: GroupMemberId,
    claimed: &mut BTreeMap<CacheId, GroupMemberId>,
    retry_at: Option<u64>,
) {
    if let Some(cid) = human.resupply_cache.take() {
        if claimed.get(&cid) == Some(&id) {
            claimed.remove(&cid);
        }
        if let Some(tick) = retry_at {
            human.resupply_retry.insert(cid, tick);
        }
        human.search_at = None;
        human.goal = None;
        human.route.clear();
    }
}

#[allow(clippy::too_many_arguments)]
fn step_resupply(
    stage: &mut CountyStage,
    pathfinder: &mut Pathfinder,
    door_events: &mut Vec<Tile3D>,
    human: &mut Human,
    id: GroupMemberId,
    tick: u64,
    hazards: &BTreeSet<Tile3D>,
    search_budget: &mut usize,
    claimed: &mut BTreeMap<CacheId, GroupMemberId>,
    stock: &mut Supplies,
    defense: Option<&DefenseConfig>,
    blocked_gates: &[Tile3D],
    movement: &mut ScavengerMovement<'_>,
) -> bool {
    let ammo = needs_ammo(&human.inventory);
    let medkit = human.inventory.medkits == 0
        && defense.is_some_and(|config| config.breather_active || human.hp <= 3);
    let at = Tile3D::from_vec2(human.pose.position, human.pose.floor);
    if !(ammo || medkit)
        || defense.is_some_and(|config| config.rallying)
        || !stage.contains_world_tile(at.pos())
    {
        release_resupply(human, id, claimed, None);
        return false;
    }

    let assigned = defense.map_or(&[][..], |config| config.resupply_caches.as_slice());
    let needs_assigned_medkit =
        |id: CacheId, loot: CacheLoot| medkit && loot.medkits > 0 && assigned.contains(&id);
    if let Some(cid) = human.resupply_cache {
        let valid = stage.preview_scavenger_cache(cid).is_some_and(|loot| {
            (ammo && compatible_ammo(&human.inventory, loot)) || needs_assigned_medkit(cid, loot)
        }) && stage
            .cache_tile_by_id(cid)
            .is_some_and(|tile| stage.contains_world_tile(tile.pos()) && !hazards.contains(&tile));
        if !valid
            || claimed.get(&cid) != Some(&id)
            || (human.goal != Some(at) && human.route.is_empty())
        {
            release_resupply(human, id, claimed, Some(tick + RESUPPLY_RETRY_TICKS));
        }
    }

    if human.resupply_cache.is_none() && tick >= human.resupply_scan_at {
        human.resupply_retry.retain(|_, retry| tick < *retry);
        let nearby = ammo
            .then(|| nearby_resupply_tiles(stage, at))
            .into_iter()
            .flatten();
        let candidate = assigned
            .iter()
            .filter_map(|&id| stage.cache_tile_by_id(id).map(|tile| (id, tile)))
            .chain(nearby)
            .filter_map(|(id, tile)| {
                if claimed.contains_key(&id) || human.resupply_retry.contains_key(&id) {
                    return None;
                }
                let distance = human.pose.position.distance(tile.center());
                if !stage.contains_world_tile(tile.pos())
                    || stage.obstruction(tile) != TileObstruction::Open
                    || hazards.contains(&tile)
                    || (distance > RESUPPLY_RADIUS as f32 && !assigned.contains(&id))
                {
                    return None;
                }
                let loot = stage.preview_scavenger_cache(id)?;
                let matching_ammo = ammo && compatible_ammo(&human.inventory, loot);
                (matching_ammo || needs_assigned_medkit(id, loot)).then_some((
                    (ammo && !matching_ammo, tile.floor != at.floor),
                    distance,
                    id,
                    tile,
                ))
            })
            .min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2)));

        if let Some((_, _, cid, tile)) = candidate {
            if *search_budget == 0 && !can_reach_resupply(stage, human.pose, tile) {
                return false;
            }
            let mut route = Vec::new();
            let approach = if can_reach_resupply(stage, human.pose, tile) {
                Some(at)
            } else {
                *search_budget -= 1;
                let mut goals = supply_approach_tiles(stage, hazards, tile);
                if defender_destination_open(stage, hazards, tile) {
                    goals.push(tile);
                }
                pathfinder
                    .find_human_path_to_any(stage, at, &goals, blocked_gates, &mut route)
                    .filter(|_| route.len() <= RESUPPLY_MAX_STEPS || assigned.contains(&cid))
            };
            if let Some(goal) = approach {
                human.resupply_cache = Some(cid);
                human.goal = Some(goal);
                human.route = route;
                human.search_at = None;
                human.skirmish_origin = None;
                claimed.insert(cid, id);
            } else {
                human
                    .resupply_retry
                    .insert(cid, tick + RESUPPLY_RETRY_TICKS);
            }
        }
        human.resupply_scan_at = tick + RESUPPLY_SCAN_TICKS;
    }

    let (Some(cid), Some(approach)) = (human.resupply_cache, human.goal) else {
        return false;
    };
    let Some(cache_tile) = stage.cache_tile_by_id(cid) else {
        release_resupply(human, id, claimed, None);
        return false;
    };
    human.speed = 0.0;
    human.last_tick = tick;
    if can_reach_resupply(stage, human.pose, cache_tile) {
        let start = *human.search_at.get_or_insert(tick);
        let search_ticks = if stage.has_supply_crate(cache_tile) {
            RESUPPLY_SEARCH_TICKS
        } else {
            0
        };
        if tick >= start + search_ticks {
            if let Some(loot) = stage.try_take_county_cache(cid, CacheClaimant::Scavenger, tick) {
                let remaining = human.inventory.accept_loot(loot);
                stock.add_loot(remaining);
            }
            release_resupply(human, id, claimed, None);
        }
    } else if at == approach {
        human.search_at = None;
        let toward = (cache_tile.center() - approach.center()).normalized();
        let target = cache_tile.center() - toward * CACHE_APPROACH_DISTANCE;
        let delta = target - human.pose.position;
        let position =
            movement.step_local(stage, id, human.pose, delta.clamp_length(MOVE_SPEED * DT));
        if hazard_at_position(hazards, position, human.pose.floor)
            || position.distance(human.pose.position) < 0.001
        {
            release_resupply(human, id, claimed, Some(tick + RESUPPLY_RETRY_TICKS));
        } else {
            human.speed = position.distance(human.pose.position) / DT;
            human.pose.position = position;
            movement.set_position(stage, id, human.pose);
            if human.firing_until <= tick {
                human.turn_toward(delta, tick);
            }
        }
    } else {
        human.search_at = None;
        step_local_route(
            stage,
            door_events,
            human,
            id,
            at,
            tick,
            MOVE_SPEED,
            hazards,
            defense,
            movement,
        );
    }
    true
}

fn can_reach_resupply(stage: &CountyStage, pose: Pose, tile: Tile3D) -> bool {
    Tile3D::from_vec2(pose.position, pose.floor).manhattan_2d(tile) <= 1
        && stage.obstruction(tile) == TileObstruction::Open
        && can_reach_supply_crate(stage, pose, tile)
}

fn nearby_resupply_tiles(
    stage: &CountyStage,
    at: Tile3D,
) -> impl Iterator<Item = (CacheId, Tile3D)> + '_ {
    let crates = (0..stage.window_max_floors())
        .flat_map(move |floor| {
            (at.y - RESUPPLY_RADIUS..=at.y + RESUPPLY_RADIUS).flat_map(move |y| {
                (at.x - RESUPPLY_RADIUS..=at.x + RESUPPLY_RADIUS)
                    .map(move |x| Tile3D::new(x, y, floor))
            })
        })
        .flat_map(|tile| {
            stage
                .cache_ids_by_tile
                .get(&tile)
                .into_iter()
                .flatten()
                .map(move |&id| (id, tile))
        });
    crates.chain(stage.ammo_drops().map(|drop| (drop.id, drop.pos)))
}

fn covered_defender_tiles(
    stage: &CountyStage,
    config: &DefenseConfig,
    at: Tile3D,
    threat: Tile3D,
    hazards: &BTreeSet<Tile3D>,
) -> Vec<Tile3D> {
    use crate::action::WEAPON_MUZZLE_HEIGHT;

    let (threat_z, _, _) = resolve_actor_support(stage, threat.center(), threat.floor);
    let origin = threat.center().extend(threat_z + WEAPON_MUZZLE_HEIGHT);
    let mut covered = Vec::new();
    for dy in -3i32..=3 {
        for dx in -(3 - dy.abs())..=(3 - dy.abs()) {
            let tile = Tile3D::new(at.x + dx, at.y + dy, at.floor);
            if (tile_inside_fort(config, at) && !tile_inside_fort(config, tile))
                || !defender_destination_open(stage, hazards, tile)
            {
                continue;
            }
            let (z, _, _) = resolve_actor_support(stage, tile.center(), tile.floor);
            let offset = tile.center().extend(z + WEAPON_MUZZLE_HEIGHT) - origin;
            let distance = offset.length();
            if distance > 0.05
                && stage
                    .raycast_filtered(
                        Ray3::new(origin, offset),
                        distance,
                        QueryFilter::LINE_OF_SIGHT,
                    )
                    .is_some()
            {
                covered.push(tile);
            }
        }
    }
    covered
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
fn clear_fort_orders(human: &mut Human) {
    human.route.clear();
    human.goal = None;
    human.search_at = None;
    human.resupply_cache = None;
    human.resupply_scan_at = 0;
    human.resupply_retry.clear();
    human.melee_goal = None;
    human.melee_retry_at = 0;
    human.melee_cover_pending = false;
    human.skirmish_origin = None;
    human.retry_at = 0;
    human.speed = 0.0;
    human.door_wait_until = 0;
}

fn defense_post(human: &Human, slot: u8, county: Option<RegionKey>) -> Option<usize> {
    match county {
        Some(region) => human.fort_post.filter(|(site, _)| *site == region).map(|(_, post)| post),
        None => Some(usize::from(slot)),
    }
}

#[allow(clippy::too_many_arguments)]
fn step_defend_group(
    stage: &mut CountyStage,
    pathfinder: &mut Pathfinder,
    detailed: &BTreeSet<GroupMemberId>,
    door_events: &mut Vec<Tile3D>,
    group: &mut Group,
    config: &DefenseConfig,
    county: Option<RegionKey>,
    tick: u64,
    hazards: &BTreeSet<Tile3D>,
    fleeing: &BTreeSet<GroupMemberId>,
    claimed_targets: &mut BTreeMap<CacheId, GroupMemberId>,
    movement: &mut ScavengerMovement<'_>,
) {
    let move_speed = if config.rallying { 5.2 } else { MOVE_SPEED };
    let mut search_budget = DEFEND_SEARCH_BUDGET;
    let blocked_gates: Vec<_> = config
        .gates
        .into_iter()
        .filter(|&tile| !config.rallying && stage.obstruction(tile) == TileObstruction::DoorClosed)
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
                let (_, _, role) = *config.posts.get(defense_post(human, id.slot, county)?)?;
                (role == FortPostRole::KeepRampart).then_some(id.slot)
            })
            .max()
    } else {
        None
    };

    group.roster.retain_mut(|id, human| {
        let Some(post) = defense_post(human, id.slot, county) else {
            return true;
        };
        if human.hp == 0 {
            return false;
        }
        if fleeing.contains(&id) {
            return true;
        }
        human.speed = 0.0;
        human.last_tick = tick;
        let Some(&(post_tile, post_facing, floor_role)) = config.posts.get(post) else {
            return true;
        };
        if !detailed.contains(&id) {
            return true;
        }

        let at = Tile3D::from_vec2(human.pose.position, human.pose.floor);

        let mut desired_goal: Option<Tile3D> = None;
        let needs_medkit =
            human.inventory.medkits == 0 && (config.breather_active || human.hp <= 3);
        if !config.rallying && (needs_ammo(&human.inventory) || needs_medkit) {
            group.stock.equip(&mut human.inventory);
        }
        if step_resupply(
            stage,
            pathfinder,
            door_events,
            human,
            id,
            tick,
            hazards,
            &mut search_budget,
            claimed_targets,
            &mut group.stock,
            Some(config),
            &blocked_gates,
            movement,
        ) {
            return true;
        }

        // An empty firearm sends defenders toward reachable infected. Solid
        // fortifications remain closed; if the approach fails, use nearby cover.
        if desired_goal.is_none() {
            let threat = (!has_firearm_ammo(&human.inventory) && !config.breather_active)
                .then(|| {
                    config
                        .active_threats
                        .iter()
                        .copied()
                        .filter(|t| {
                            t.center().distance(post_tile.center()) <= DEFEND_MELEE_RANGE
                                && stage.contains_world_tile(t.pos())
                        })
                        .min_by_key(|t| {
                            (
                                at.manhattan_2d(*t) + 4 * u32::from(at.floor.abs_diff(t.floor)),
                                *t,
                            )
                        })
                })
                .flatten();
            if let Some(threat) = threat {
                if tick >= human.melee_retry_at && search_budget > 0 {
                    search_budget -= 1;
                    let mut route = Vec::new();
                    let mut approach: Vec<_> = config
                        .active_threats
                        .iter()
                        .copied()
                        .filter(|&tile| {
                            tile.center().distance(post_tile.center()) <= DEFEND_MELEE_RANGE
                                && defender_destination_open(stage, hazards, tile)
                        })
                        .collect();
                    approach.sort_unstable_by_key(|&tile| {
                        (
                            !tile_inside_fort(config, tile),
                            at.manhattan_2d(tile) + 4 * u32::from(at.floor.abs_diff(tile.floor)),
                            tile,
                        )
                    });
                    approach.dedup();
                    approach.truncate(DEFEND_MELEE_TARGETS);
                    let mut goal = if human.melee_cover_pending {
                        None
                    } else {
                        pathfinder.find_human_path_to_any(
                            stage,
                            at,
                            &approach,
                            &blocked_gates,
                            &mut route,
                        )
                    };
                    if goal.is_none() && (search_budget > 0 || human.melee_cover_pending) {
                        if !human.melee_cover_pending {
                            search_budget -= 1;
                        }
                        let cover = covered_defender_tiles(stage, config, at, threat, hazards);
                        goal = pathfinder.find_human_path_to_any(
                            stage,
                            at,
                            &cover,
                            &blocked_gates,
                            &mut route,
                        );
                        human.melee_cover_pending = false;
                    } else if goal.is_none() {
                        human.melee_cover_pending = true;
                    }
                    if human.melee_cover_pending {
                        human.melee_retry_at = tick + 1;
                    } else {
                        human.melee_retry_at = tick + DEFEND_MELEE_REPLAN_TICKS;
                        if let Some(goal) = goal {
                            human.goal = Some(goal);
                            human.route = route;
                            human.retry_at = tick;
                        }
                        human.melee_goal = goal;
                    }
                }
                desired_goal = human.melee_goal;
            } else {
                human.melee_goal = None;
                human.melee_retry_at = tick;
                human.melee_cover_pending = false;
            }
        }

        // Armed defenders respond to breaches from their firing positions.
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
        let arrival_radius = if human.melee_goal == desired_goal && desired_goal.is_some() {
            0.08
        } else {
            0.35
        };
        if at == goal && human.pose.position.distance(goal.center()) <= arrival_radius {
            human.goal = None;
            human.route.clear();
            if goal == post_tile && human.firing_until <= tick && post_facing.length_squared() > 1e-4
            {
                human.turn_toward(post_facing, tick);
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
            let position = movement.step_local(
                stage, id, human.pose, delta.clamp_length(move_speed * DT),
            );
            if !hazard_at_position(hazards, position, human.pose.floor)
                && position.distance(human.pose.position) >= 0.001
            {
                human.speed = position.distance(human.pose.position) / DT;
                human.pose.position = position;
                movement.set_position(stage, id, human.pose);
                if human.firing_until <= tick {
                    human.turn_toward(delta, tick);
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
            pathfinder.find_human_path_to_any(stage, at, &[goal], &blocked_gates, &mut human.route);
            human.retry_at = tick + 20;
        }

        step_local_route(
            stage,
            door_events,
            human,
            id,
            at,
            tick,
            move_speed,
            hazards,
            Some(config),
            movement,
        );
        true
    });
}

#[allow(clippy::too_many_arguments)]
fn step_local_route(
    stage: &mut CountyStage,
    door_events: &mut Vec<Tile3D>,
    human: &mut Human,
    id: GroupMemberId,
    at: Tile3D,
    tick: u64,
    move_speed: f32,
    hazards: &BTreeSet<Tile3D>,
    defense: Option<&DefenseConfig>,
    movement: &mut ScavengerMovement<'_>,
) {
    if human
        .route
        .first()
        .is_some_and(|next| hazards.contains(next))
    {
        human.route.clear();
        human.retry_at = tick + 20;
    }

    if let Some(next) = human.route.first().copied() {
        if next.floor == human.pose.floor && at.manhattan_2d(next) > 1 {
            human.route.clear();
            human.retry_at = tick;
            return;
        }
        if next.floor != human.pose.floor {
            if local_stair_transition(stage, &mut human.pose, next, id, movement) {
                human.route.remove(0);
            } else {
                human.route.clear();
                human.retry_at = tick + 20;
            }
            return;
        }
        if tick < human.door_wait_until {
            return;
        }
        if stage.contains_world_tile(next.pos())
            && stage.obstruction(next) == TileObstruction::DoorClosed
            && at.manhattan_2d(next) <= 1
        {
            // Never open the fort's outer perimeter gates from inside.
            if defense
                .is_some_and(|config| !config.rallying && tile_on_fort_perimeter(config, next))
            {
                human.route.clear();
                human.retry_at = tick + 20;
                return;
            }
            if stage.open_scavenger_door(next) {
                human.door_wait_until = tick + 20;
                human.door_to_close = Some(next);
                door_events.push(next);
            } else {
                human.route.clear();
                human.retry_at = tick + 20;
            }
            return;
        }
        let delta = next.center() - human.pose.position;
        let mut position = human.pose.position;
        if stage.contains_world_tile(at.pos()) && stage.contains_world_tile(next.pos()) {
            position =
                movement.step_local(stage, id, human.pose, delta.clamp_length(move_speed * DT));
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
            movement.set_position(stage, id, human.pose);
            if human.firing_until <= tick {
                human.turn_toward(delta, tick);
            }
        }
        if human.pose.position.distance(next.center()) < 0.08 && !human.route.is_empty() {
            human.route.remove(0);
        }
    }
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

fn can_reach_supply_crate(stage: &CountyStage, pose: Pose, crate_tile: Tile3D) -> bool {
    if pose.floor != crate_tile.floor
        || pose.position.distance(crate_tile.center()) > CACHE_SEARCH_REACH
    {
        return false;
    }
    let from = Tile3D::from_vec2(pose.position, pose.floor);
    from == crate_tile || stage.obstruction(from) == TileObstruction::Open
}

/// Only change floors through a currently valid stair link and supported landing.
fn local_stair_transition(
    stage: &CountyStage,
    pose: &mut Pose,
    next: Tile3D,
    moving: GroupMemberId,
    movement: &mut ScavengerMovement<'_>,
) -> bool {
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
    movement.collect_nearby(moving, body.position.xy());
    if movement
        .nearby
        .iter()
        .any(|obstacle| obstacle.overlaps(body.position, PLAYER_SHAPE))
    {
        return false;
    }
    pose.position = body.position.xy();
    pose.floor = next.floor;
    movement.set_position(stage, moving, *pose);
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
            .or_else(|| self.ammo_drop_by_id(id))
            .map(|cache| cache.pos)
    }

    pub(in crate::action) fn install_scavengers(&mut self, world: &World, focus: Position) {
        let mut population = Population::default();
        population.activate(world, focus, 0);
        population.select_detailed(focus);
        self.scavengers = Some(population);
    }

    pub(in crate::action) fn active_county_defense_region(&self) -> Option<RegionKey> {
        self.scavengers.as_ref()?.county_defense.as_ref().map(|(region, _)| *region)
    }

    pub(in crate::action) fn county_talkers(
        &self,
    ) -> impl Iterator<Item = (GroupMemberId, Pose)> + '_ {
        self.scavengers
            .iter()
            .flat_map(Population::detailed_members)
            .filter_map(|(_, id, human)| human.fort_post.is_none().then_some((id, human.pose)))
    }

    pub(in crate::action) fn county_fort_sites(
        &self,
    ) -> impl Iterator<Item = ((RegionKey, u8), CountyFortSite)> + '_ {
        self.scavengers.iter().flat_map(|population| {
            population.groups.iter().flat_map(|(&region, group)| {
                group
                    .fort_sites
                    .iter()
                    .enumerate()
                    .map(move |(idx, &site)| ((region, idx as u8), site))
            })
        })
    }

    pub(in crate::action) fn enroll_county_defenders(
        &mut self,
        region: RegionKey,
        layout: &FortLayout,
    ) -> Vec<GroupMemberId> {
        let Some(population) = &mut self.scavengers else {
            return Vec::new();
        };
        let mut enrolled = Vec::new();
        for group in population.groups.values_mut() {
            if !matches!(group.duty, GroupDuty::Scavenge) {
                continue;
            }
            group.roster.retain_mut(|id, human| {
                if human.hp > 0 && human.fort_post.is_none()
                    && layout.near(Tile3D::from_vec2(human.pose.position, human.pose.floor).pos())
                {
                    human.fort_post = Some((region, enrolled.len()));
                    clear_fort_orders(human);
                    enrolled.push(id);
                }
                true
            });
            if group.escort_slot.is_some_and(|slot| {
                group.roster.iter().any(|(id, human)| id.slot == slot && human.fort_post.is_some())
            }) {
                // Leave the collector's target, path, and progress intact.
                group.escort_slot = None;
            }
            if group.target.is_some()
                && group.roster.iter().any(|(id, human)| {
                    id.slot == group.collector_slot && human.fort_post.is_some()
                })
            {
                // A nearby collector may volunteer. Hand off the expedition
                // to their escort or another member still out scavenging.
                let replacement = group.escort_slot.or_else(|| {
                    group.roster.iter().filter(|(_, human)| human.fort_post.is_none())
                        .min_by(|(_, a), (_, b)| {
                            let target = group.target.unwrap().1.center();
                            target.distance(a.pose.position).total_cmp(&target.distance(b.pose.position))
                        })
                        .map(|(id, _)| id.slot)
                });
                group.escort_slot = None;
                if let Some(slot) = replacement {
                    group.collector_slot = slot;
                    group.roster.retain_mut(|id, human| {
                        if id.slot == slot {
                            clear_fort_orders(human);
                        }
                        true
                    });
                } else {
                    group.target = None;
                    group.next_decision = population.now;
                }
            }
        }
        enrolled
    }

    pub(in crate::action) fn set_county_defense(&mut self, defense: Option<(RegionKey, DefenseConfig)>) {
        if let Some(population) = &mut self.scavengers {
            population.county_defense = defense;
        }
    }

    pub(in crate::action) fn release_county_defenders(&mut self, region: RegionKey) {
        if let Some(population) = &mut self.scavengers {
            for group in population.groups.values_mut() {
                group.roster.retain_mut(|_, human| {
                    if defense_post(human, 0, Some(region)).is_some() {
                        human.fort_post = None;
                        clear_fort_orders(human);
                    }
                    true
                });
            }
        }
    }

    pub(in crate::action) fn county_defender_poses(
        &self,
        region: RegionKey,
    ) -> impl Iterator<Item = Pose> + '_ {
        self.scavengers.iter().flat_map(move |population| {
            population.groups.values().flat_map(move |group| {
                group.roster.iter().filter_map(move |(_, human)| {
                    (human.hp > 0 && defense_post(human, 0, Some(region)).is_some()).then_some(human.pose)
                })
            })
        })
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
        if let Some((_, config)) = &mut population.county_defense {
            config.rallying &= breather_active;
            config.breather_active = breather_active;
            config.active_threats.clear();
            config.active_threats.extend_from_slice(threats);
        }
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
    #[cfg(test)]
    fn step_scavengers_avoiding(
        &mut self,
        world: &World,
        focus: Position,
        tick: u64,
        hazards: &BTreeSet<Tile3D>,
    ) -> (Vec<Tile3D>, Vec<Tile3D>) {
        self.step_scavengers_with_bodies(world, focus, tick, hazards, &[], &[], None)
    }

    pub(in crate::action) fn step_scavengers_with_bodies(
        &mut self,
        world: &World,
        focus: Position,
        tick: u64,
        hazards: &BTreeSet<Tile3D>,
        external: &[BodyObstacle],
        monsters: &[Monster],
        fixtures: Option<FixtureColliders<'_>>,
    ) -> (Vec<Tile3D>, Vec<Tile3D>) {
        self.materialize_scavenger_doors();
        if let Some(mut population) = self.scavengers.take() {
            population.step(
                self, world, focus, tick, hazards, external, monsters, fixtures,
            );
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
            .detailed_members()
            .filter_map(|(group, _, human)| {
                if !matches!(group.duty, GroupDuty::Defend(_))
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
            .detailed_members()
            .filter_map(|(_, id, human)| {
                let tile = Tile3D::from_vec2(human.pose.position, human.pose.floor);
                if !self.contains_world_tile(tile.pos()) {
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

    pub(in crate::action) fn turn_scavenger_to_aim(
        &mut self,
        id: GroupMemberId,
        tick: u64,
        facing: Vec2,
    ) -> bool {
        let GroupId::Scavengers(region) = id.group else {
            return false;
        };
        let Some(human) = self
            .scavengers
            .as_mut()
            .and_then(|p| p.groups.get_mut(&region))
            .and_then(|g| g.roster.get_mut(id))
        else {
            return false;
        };
        human.turn_toward(facing, tick);
        human.pose.facing.dot(facing) >= AIM_FACING_COS
    }

    pub(in crate::action) fn mark_scavenger_firing(&mut self, id: GroupMemberId, tick: u64) {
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
            .detailed_members()
            .filter_map(|(group, id, human)| {
                let tile = Tile3D::from_vec2(human.pose.position, human.pose.floor);
                if !self.contains_world_tile(tile.pos()) {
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
                    } else if matches!(group.duty, GroupDuty::Defend(_)) || human.fort_post.is_some() || group.target.is_some() {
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
        assert!(
            group.completed_trips > 0,
            "the collector must return home: home={:?}, target={:?}, returning={}, roster={:?}",
            home,
            group.target,
            group.returning,
            group
                .roster
                .iter()
                .map(|(id, human)| (id.slot, human.pose, human.route.first().copied()))
                .collect::<Vec<_>>(),
        );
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
        let firing_direction = crate::Vec2::new(1.0, 0.0);
        let aim_tick = (1..=30)
            .find(|&tick| county.turn_scavenger_to_aim(id, tick, firing_direction))
            .expect("holder turns toward the target");
        county.mark_scavenger_firing(id, aim_tick);
        county.scavengers.as_mut().unwrap().now = aim_tick + 2;
        let member = |stage: &super::CountyStage| {
            stage
                .scavenger_views()
                .into_iter()
                .find(|view| view.id == id.view_id().unwrap())
                .unwrap()
        };
        let shot = member(county);
        assert!(shot.firing);
        assert!(shot.pose.facing.dot(firing_direction) >= super::AIM_FACING_COS);
        county.scavengers.as_mut().unwrap().now = aim_tick + 6;
        let recovered = member(county);
        assert!(!recovered.firing);
        assert_eq!(recovered.pose.facing, shot.pose.facing);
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
