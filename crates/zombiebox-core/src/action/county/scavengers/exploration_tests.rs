//! Runtime regressions for knowledge acquired during a real expedition.
use super::*;

#[test]
fn distant_escort_reuses_unreachable_route_until_endpoints_change() {
    let world = World::new(42);
    let (mut stage, spawn, _) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let group = stage
        .scavengers
        .as_mut()
        .unwrap()
        .groups
        .values_mut()
        .next()
        .unwrap();
    let (id, _) = group.roster.iter().next().unwrap();
    let escort = group.roster.get_mut(id).unwrap();
    let start = Tile3D::from_vec2(escort.pose.position, escort.pose.floor);
    let goal = Tile3D::new(start.x + 1, start.y, start.floor);

    escort.plan_remote_escort(start, goal, false, || None);
    escort.plan_remote_escort(start, goal, false, || {
        panic!("unchanged, unreachable route should not be searched again")
    });
    assert!(escort.route.is_empty());

    let new_goal = Tile3D::new(start.x, start.y + 1, start.floor);
    escort.plan_remote_escort(start, new_goal, false, || Some(vec![start, new_goal]));
    assert_eq!(escort.route, [new_goal]);
}

#[test]
fn search_progresses_through_building_before_discovery() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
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
    let mut advanced = false;
    let mut discovered_after_advance = false;
    for tick in 1..30000 {
        stage.step_scavengers(&world, home.pos(), tick);
        for group in stage.scavengers.as_ref().unwrap().groups.values() {
            if group.scouting_site.is_some() && group.search_index > 0 {
                advanced = true;
            }
            if group.target.is_some_and(|target| target.0 != 0) && group.search_index > 0 {
                discovered_after_advance = true;
            }
        }
        if discovered_after_advance {
            break;
        }
    }
    assert!(
        advanced,
        "a squad must visit an interior point beyond the entrance"
    );
    assert!(
        discovered_after_advance,
        "a squad must discover a cache after progressing through a building"
    );
}

#[test]
fn human_replans_in_execution_order_in_seed_42() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let group = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .values()
        .next()
        .unwrap();
    let start = group.home.shelter_slots[0];
    let goal = *group.site_routes.values().next().unwrap().last().unwrap();
    stage.sync_active_window(&world, start.pos(), &mut monsters);
    let mut pathfinder = Pathfinder::new();
    let mut path = Vec::new();
    assert!(pathfinder.find_human_path(&stage, start, goal, &mut path));
    let mut previous = start;
    for next in path {
        if next.floor == previous.floor {
            assert_eq!(
                previous.manhattan_2d(next),
                1,
                "human waypoints must be executed in cardinal order"
            );
        } else {
            let (links, count) = stage.stair_links(previous);
            assert!(
                links
                    .into_iter()
                    .take(count)
                    .flatten()
                    .any(|(tile, _)| tile == next)
            );
        }
        previous = next;
    }
}

#[test]
fn seed_42_live_action_squad_trip() {
    let mut game = crate::action::ActionGame::county(42);
    // Hold the conditions for the full expedition so mech combat cannot end the run early.
    game.mechs = Default::default();
    let crate::action::Stage::County(stage) = &game.stage else {
        unreachable!()
    };
    let (_, group) = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .iter()
        .next()
        .unwrap();
    let home = group.home.shelter_slots[0];
    assert!(game.teleport(home).is_some());
    let mut claimed = BTreeMap::new();
    let mut seen_cargo = BTreeSet::new();
    let mut finished = None;
    for tick in 1..12001 {
        game.step(crate::action::ActionInput::default());
        let crate::action::Stage::County(stage) = &game.stage else {
            unreachable!()
        };
        for (region, group) in &stage.scavengers.as_ref().unwrap().groups {
            if !group.successes.is_empty() {
                if group
                    .roster
                    .iter()
                    .any(|(_, h)| h.cargo != Supplies::default())
                {
                    seen_cargo.insert(*region);
                }
                let before = *claimed.entry(*region).or_insert(group.completed_trips);
                if group.completed_trips > before && seen_cargo.contains(region) {
                    finished = Some((*region, group.home.shelter_slots[0], tick));
                    break;
                }
            }
        }
        if finished.is_some() {
            break;
        }
    }
    let (region, returned_home, tick) =
        finished.expect("a squad picks up a cache and returns to its base");
    eprintln!(
        "seed 42 observed from {home:?}; squad {region:?} returned to {returned_home:?} at tick {tick}"
    );
}

#[test]
fn scavenger_replans_around_a_burning_waypoint() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let (&key, group) = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .iter()
        .next()
        .unwrap();
    let home = group.home.shelter_slots[0];
    stage.sync_active_window(&world, home.pos(), &mut monsters);
    stage.step_scavengers(&world, home.pos(), 1);
    let group = &stage.scavengers.as_ref().unwrap().groups[&key];
    let collector_id = GroupMemberId {
        group: GroupId::Scavengers(key),
        slot: group.collector_slot,
    };
    let human = group
        .roster
        .iter()
        .find(|(id, _)| *id == collector_id)
        .unwrap()
        .1;
    let hazardous = *human
        .route
        .iter()
        .find(|tile| **tile != Tile3D::from_vec2(human.pose.position, human.pose.floor))
        .unwrap();
    let hazards = BTreeSet::from([hazardous]);
    for tick in 2..400 {
        stage.step_scavengers_avoiding(&world, home.pos(), tick, &hazards);
        let human = stage.scavengers.as_ref().unwrap().groups[&key]
            .roster
            .iter()
            .find(|(id, _)| *id == collector_id)
            .unwrap()
            .1;
        assert_ne!(
            Tile3D::from_vec2(human.pose.position, human.pose.floor),
            hazardous
        );
    }
}

#[test]
fn resting_holder_escapes_new_fire() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let (&key, group) = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .iter()
        .next()
        .unwrap();
    let home = group.home.shelter_slots[0];
    stage.sync_active_window(&world, home.pos(), &mut monsters);
    let id = GroupMemberId {
        group: GroupId::Scavengers(key),
        slot: 0,
    };
    let initial = stage.scavengers.as_ref().unwrap().groups[&key]
        .roster
        .iter()
        .find(|(member, _)| *member == id)
        .unwrap()
        .1
        .pose;
    let here = Tile3D::from_vec2(initial.position, initial.floor);
    assert!(
        [(0, -1), (-1, 0), (1, 0), (0, 1)]
            .into_iter()
            .map(|(x, y)| Tile3D::new(here.x + x, here.y + y, here.floor))
            .any(|p| stage.is_walkable(p, false) && stage.obstruction(p) == TileObstruction::Open)
    );
    let hazards = BTreeSet::from([here]);
    for tick in 1..30 {
        stage.step_scavengers_avoiding(&world, home.pos(), tick, &hazards);
    }
    let after = stage.scavengers.as_ref().unwrap().groups[&key]
        .roster
        .iter()
        .find(|(member, _)| *member == id)
        .unwrap()
        .1
        .pose;
    assert_ne!(
        Tile3D::from_vec2(after.position, after.floor),
        here,
        "holder should leave the heated tile"
    );
}

#[test]
fn action_game_wakes_holder_when_fire_starts() {
    let mut game = crate::action::ActionGame::county(42);
    let crate::action::Stage::County(stage) = &game.stage else {
        unreachable!()
    };
    let (&region, group) = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .iter()
        .next()
        .unwrap();
    let home = group.home.shelter_slots[0];
    let id = GroupMemberId {
        group: GroupId::Scavengers(region),
        slot: 0,
    };
    assert!(game.teleport(home).is_some());
    let crate::action::Stage::County(stage) = &game.stage else {
        unreachable!()
    };
    let human = stage.scavengers.as_ref().unwrap().groups[&region]
        .roster
        .iter()
        .find(|(member, _)| *member == id)
        .unwrap()
        .1;
    let here = Tile3D::from_vec2(human.pose.position, human.pose.floor);
    assert!(game.deposit_heat(here, 160));
    for _ in 0..24 {
        game.step(crate::action::ActionInput::default());
    }
    let crate::action::Stage::County(stage) = &game.stage else {
        unreachable!()
    };
    let human = stage.scavengers.as_ref().unwrap().groups[&region]
        .roster
        .iter()
        .find(|(member, _)| *member == id)
        .expect("holder survives immediate escape")
        .1;
    assert_ne!(
        Tile3D::from_vec2(human.pose.position, human.pose.floor),
        here
    );
}

#[test]
fn unavailable_first_crate_does_not_hide_a_reachable_crate() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let (&region, group) = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .iter()
        .next()
        .unwrap();
    let home = group.home.shelter_slots[0];
    stage.sync_active_window(&world, home.pos(), &mut monsters);
    let group = &stage.scavengers.as_ref().unwrap().groups[&region];
    let mut fixture = None;
    'sites: for site in group.sites.values() {
        for &at in &site.search_points {
            let cx = at.x.div_euclid(CHUNK_SIZE);
            let cy = at.y.div_euclid(CHUNK_SIZE);
            for y in cy - 1..=cy + 1 {
                for x in cx - 1..=cx + 1 {
                    for spec in super::super::county_cache_specs(&world, x, y) {
                        if spec.pos.floor != at.floor
                            || spec.pos.center().distance(at.center()) > 2.0
                        {
                            continue;
                        }
                        let valid = select_discovered_cache(
                            &stage,
                            &world,
                            region,
                            site,
                            at,
                            home,
                            &BTreeSet::new(),
                            &BTreeSet::new(),
                            vec![(spec.id, spec.pos)],
                        );
                        if valid.is_some() {
                            fixture = Some((site, at, spec.id, spec.pos));
                            break 'sites;
                        }
                    }
                }
            }
        }
    }
    let (site, at, viable_id, tile) = fixture.expect("seed 42 has a reachable ordinary cache");
    let missing_id = u64::MAX;
    let selected = select_discovered_cache(
        &stage,
        &world,
        region,
        site,
        at,
        home,
        &BTreeSet::new(),
        &BTreeSet::new(),
        vec![(missing_id, tile), (viable_id, tile)],
    )
    .unwrap();
    assert_eq!(selected.0, viable_id);
    let unreachable = Tile3D::new(at.x + 5, at.y, at.floor);
    let selected = select_discovered_cache(
        &stage,
        &world,
        region,
        site,
        at,
        home,
        &BTreeSet::new(),
        &BTreeSet::new(),
        vec![(viable_id, unreachable), (viable_id, tile)],
    )
    .unwrap();
    assert_eq!(
        selected.1, tile,
        "an unreachable earlier candidate must not mask a reachable one"
    );
}

#[test]
fn squad_resumes_building_after_first_pickup() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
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
    let mut previous = BTreeMap::new();
    let mut picked = BTreeMap::<(RegionKey, SiteKey), usize>::new();
    for tick in 1..60001 {
        stage.step_scavengers(&world, home.pos(), tick);
        for (&region, group) in &stage.scavengers.as_ref().unwrap().groups {
            let count = group.successes.len();
            let old = previous.insert(region, count).unwrap_or(0);
            if count > old {
                for &site in group.site_progress.keys() {
                    let entry = picked.entry((region, site)).or_default();
                    *entry += 1;
                    if *entry >= 2 {
                        let entrance = group.sites[&site].entrance;
                        let cx = entrance.x.div_euclid(CHUNK_SIZE);
                        let cy = entrance.y.div_euclid(CHUNK_SIZE);
                        let kind = world.chunk_sites(cx, cy).and_then(|chunk| {
                            chunk
                                .buildings
                                .into_iter()
                                .find(|b| b.entry == entrance.pos())
                                .map(|b| b.kind)
                        });
                        assert_eq!(kind, Some(crate::world::BuildingKind::Precinct));
                        let positions: Vec<_> = group
                            .successes
                            .keys()
                            .filter_map(|id| {
                                let cx = ((id >> 39) as i32) - (1 << 23);
                                let cy = (((id >> 15) & 0xff_ffff) as i32) - (1 << 23);
                                super::super::county_cache_specs(&world, cx, cy)
                                    .into_iter()
                                    .find(|spec| spec.id == *id)
                                    .map(|spec| spec.pos)
                            })
                            .collect();
                        eprintln!(
                            "seed 42 precinct entrance {entrance:?}, picked caches {positions:?}, tick {tick}"
                        );
                        return;
                    }
                }
            }
        }
    }
    panic!(
        "seed 42 squads should collect two caches from the same explored building on repeat trips"
    );
}

#[test]
fn nearby_precinct_squad_collects_and_returns_on_repeat_trips() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let focus = Position::new(335, 247);
    stage.sync_active_window(&world, focus, &mut monsters);

    let region = RegionKey { x: 2, y: 1 };
    let crates = [
        Tile3D::new(334, 262, 0),
        Tile3D::new(334, 262, 1),
        Tile3D::new(331, 261, 1),
        Tile3D::new(329, 262, 1),
    ]
    .map(|tile| {
        super::super::county_cache_specs(
            &world,
            tile.x.div_euclid(CHUNK_SIZE),
            tile.y.div_euclid(CHUNK_SIZE),
        )
        .into_iter()
        .find(|spec| spec.pos == tile)
        .expect("seed 42 precinct cache")
        .id
    });

    let mut observed_local_pair = false;
    for tick in 1..27001 {
        stage.step_scavengers(&world, focus, tick);
        let population = stage.scavengers.as_ref().unwrap();
        let group = &population.groups[&region];
        if group
            .scouting_site
            .is_some_and(|site| group.sites[&site].entrance.pos() == focus)
        {
            observed_local_pair |= [Some(group.collector_slot), group.escort_slot]
                .into_iter()
                .all(|slot| {
                    slot.is_some_and(|slot| {
                        population.detailed.contains(&GroupMemberId {
                            group: GroupId::Scavengers(region),
                            slot,
                        })
                    })
                });
        }
        if group.target.is_none()
            && group.completed_trips >= crates.len() as u64
            && crates.iter().all(|id| group.successes.get(id) == Some(&1))
        {
            assert!(
                observed_local_pair,
                "both scavengers must use local movement"
            );
            return;
        }
    }
    let group = &stage.scavengers.as_ref().unwrap().groups[&region];
    panic!(
        "nearby precinct squad must collect ground-floor and upstairs caches and return: search point {}, target {:?}, claimed {:?}, completed trips {}, roster {:?}",
        group.search_index, group.target, group.successes, group.completed_trips,
        group.roster.iter().map(|(id, human)| (id.slot, human.pose, human.route.first())).collect::<Vec<_>>(),
    );
}

#[test]
fn scavenger_executes_live_generated_stairs() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let candidate = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .iter()
        .find_map(|(&region, group)| {
            group.sites.values().find_map(|site| {
                site.search_points
                    .iter()
                    .filter(|p| p.floor > 0)
                    .find_map(|point| {
                        let route = site_route(site, site.entrance, *point)?;
                        route
                            .waypoints
                            .windows(2)
                            .find(|pair| pair[0].floor != pair[1].floor)
                            .map(|pair| (region, pair[0], pair[1]))
                    })
            })
        })
        .expect("seed 42 has an upstairs route");
    let (region, lower, upper) = candidate;
    stage.sync_active_window(&world, lower.pos(), &mut monsters);
    let (links, count) = stage.stair_links(lower);
    assert!(
        links
            .into_iter()
            .take(count)
            .flatten()
            .any(|(to, _)| to == upper)
    );
    let group = stage
        .scavengers
        .as_mut()
        .unwrap()
        .groups
        .get_mut(&region)
        .unwrap();
    let id = GroupMemberId {
        group: GroupId::Scavengers(region),
        slot: group.collector_slot,
    };
    let human = group.roster.get_mut(id).unwrap();
    human.pose.position = lower.center();
    human.pose.floor = lower.floor;
    human.route = vec![upper];
    human.goal = Some(upper);
    group.target = Some((0, upper));
    group.returning = false;
    stage.step_scavengers(&world, lower.pos(), 1);
    let human = stage.scavengers.as_ref().unwrap().groups[&region]
        .roster
        .iter()
        .find(|(member, _)| *member == id)
        .unwrap()
        .1;
    assert_eq!(
        human.pose.floor, upper.floor,
        "collector must traverse the live generated stair link"
    );
    eprintln!("seed 42 scavenger stair transition: {lower:?} -> {upper:?}");
}

#[test]
fn scavenger_walks_from_room_to_upper_floor() {
    let world = World::new(42);
    let (mut stage, spawn, mut monsters) = CountyStage::new(&world, 42);
    stage.install_scavengers(&world, spawn.pos());
    let (region, start, goal, route) = stage
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .iter()
        .find_map(|(&region, group)| {
            group.sites.values().find_map(|site| {
                let start = site.shelter_slots[0];
                site.search_points
                    .iter()
                    .filter(|point| point.floor > 0)
                    .find_map(|goal| {
                        let route = site_route(site, start, *goal)?;
                        (route.waypoints.len() > 3).then_some((
                            region,
                            start,
                            *goal,
                            route.waypoints,
                        ))
                    })
            })
        })
        .expect("seed 42 has a reachable upstairs search point");
    stage.sync_active_window(&world, start.pos(), &mut monsters);
    let group = stage
        .scavengers
        .as_mut()
        .unwrap()
        .groups
        .get_mut(&region)
        .unwrap();
    let id = GroupMemberId {
        group: GroupId::Scavengers(region),
        slot: group.collector_slot,
    };
    let human = group.roster.get_mut(id).unwrap();
    human.pose.position = start.center();
    human.pose.floor = start.floor;
    human.route = route.into_iter().skip(1).collect();
    human.goal = Some(goal);
    group.target = Some((0, goal));
    group.returning = false;
    for tick in 1..3001 {
        stage.step_scavengers(&world, start.pos(), tick);
        let human = stage.scavengers.as_ref().unwrap().groups[&region]
            .roster
            .iter()
            .find(|(member, _)| *member == id)
            .unwrap()
            .1;
        if human.pose.floor == goal.floor {
            eprintln!(
                "seed 42 human walked from {start:?} to floor {} at tick {tick}",
                goal.floor
            );
            return;
        }
    }
    let group = &stage.scavengers.as_ref().unwrap().groups[&region];
    let (_, human) = group
        .roster
        .iter()
        .find(|(member, _)| *member == id)
        .unwrap();
    panic!(
        "collector did not walk from {start:?} onto {goal:?}: pose={:?}, next={:?}, bodies={:?}",
        human.pose,
        human.route.first(),
        group
            .roster
            .iter()
            .map(|(_, human)| human.pose.position)
            .collect::<Vec<_>>()
    );
}
