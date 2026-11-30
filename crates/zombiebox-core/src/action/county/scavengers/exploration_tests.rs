//! Runtime regressions for knowledge acquired during a real expedition.
use super::*;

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
