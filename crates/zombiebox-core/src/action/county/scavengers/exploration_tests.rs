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
