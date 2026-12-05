use std::collections::{HashSet, VecDeque};

use zombiebox_core::{
    ActionGame, ActionInput, ControlMode, Ground, InteractPrompt, LandmarkKind, MotorcycleInput,
    Position, RideInput, RoadClass, Tile3D, TownMorphology, Vec2, VehicleId, VehicleView, WORLD_SIZE,
    World, world_to_tile_coord,
};

const REVIEW_SEEDS: [u64; 8] = [0, 1, 2, 7, 42, 641, 93513, u64::MAX];
const MORPHOLOGY_FIXTURES: [(u64, TownMorphology); 4] = [
    (7, TownMorphology::HighwayRibbon),
    (1, TownMorphology::Crossroads),
    (2, TownMorphology::SplitBank),
    (0, TownMorphology::Lakeshore),
];

fn is_public_road(world: &World, p: Position) -> bool {
    world.tile_at(p).is_some_and(|tile| tile.ground.is_road())
}

fn road_component(world: &World, start: Position) -> HashSet<Position> {
    assert!(
        is_public_road(world, start),
        "BFS start {start:?} is not road"
    );
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(p) = queue.pop_front() {
        for (dx, dy) in [(0, 1), (0, -1), (1, 0), (-1, 0)] {
            let q = Position::new(p.x + dx, p.y + dy);
            if (0..WORLD_SIZE).contains(&q.x)
                && (0..WORLD_SIZE).contains(&q.y)
                && is_public_road(world, q)
                && seen.insert(q)
            {
                queue.push_back(q);
            }
        }
    }
    seen
}

fn center_height(world: &World, p: Position) -> f32 {
    road_height(world, Vec2::new(p.x as f32, p.y as f32))
}

fn road_height(world: &World, point: Vec2) -> f32 {
    world.bridge_deck_at(point).map_or_else(
        || world.elevation_at(point).expect("in-bounds road sample"),
        |deck| deck.z,
    )
}

#[test]
fn fixed_morphology_seeds_keep_distinct_road_shapes() {
    let mut hashes = HashSet::new();
    for (seed, expected) in MORPHOLOGY_FIXTURES {
        let world = World::new(seed);
        let plan = world.town_plan().unwrap();
        assert_eq!(plan.morphology, expected, "review seed {seed}");
        assert!(
            hashes.insert(plan.road_hash()),
            "review seed {seed} road hash"
        );
    }
}

#[test]
fn default_world_has_repeatable_town_topology() {
    let mut morphologies = Vec::new();
    for seed in (0..64).chain([u64::MAX]) {
        let world = World::new(seed);
        let replay = World::new(seed);
        let plan = world.town_plan().expect("default world has a town plan");
        let replay_plan = replay.town_plan().expect("replayed default town plan");
        assert_eq!(world.landmarks(), replay.landmarks(), "seed {seed}");
        assert_eq!(
            plan.canonical_hash(),
            replay_plan.canonical_hash(),
            "seed {seed}"
        );
        assert_eq!(plan.road_hash(), replay_plan.road_hash(), "seed {seed}");
        let seen = road_component(&world, world.wake_position());
        for road in &plan.roads {
            for sample in &road.centerline {
                assert!(
                    seen.contains(sample),
                    "seed {seed}: disconnected road at {sample:?}"
                );
            }
            if let Some(turnaround) = road.turnaround {
                assert_eq!(
                    road.centerline.last(),
                    Some(&turnaround),
                    "seed {seed}: turnaround"
                );
            }
        }
        for junction in &plan.junctions {
            assert!(
                junction.parent_road < junction.road,
                "seed {seed}: junction order"
            );
            assert_eq!(
                plan.roads[junction.road].centerline[junction.sample],
                plan.roads[junction.parent_road].centerline[junction.parent_sample],
                "seed {seed}: junction must meet at a shared centerline sample"
            );
        }
        let arterials = plan
            .roads
            .iter()
            .filter(|road| road.class == RoadClass::Arterial)
            .count();
        let bridges = plan
            .roads
            .iter()
            .filter(|road| road.bridge.is_some())
            .count();
        match plan.morphology {
            TownMorphology::HighwayRibbon => {
                assert!(plan.roads.len() >= 4, "seed {seed}");
                assert_eq!(plan.roads[0].class, RoadClass::Arterial, "seed {seed}");
                assert_eq!(plan.roads[1].class, RoadClass::Collector, "seed {seed}");
                assert_eq!(plan.roads[2].class, RoadClass::Local, "seed {seed}");
            }
            TownMorphology::Crossroads => {
                assert!(arterials >= 2, "seed {seed}: crossing arterials")
            }
            TownMorphology::SplitBank => assert!(bridges >= 1, "seed {seed}: crossing span"),
            TownMorphology::Lakeshore => assert!(
                plan.roads[3].bridge.is_none(),
                "seed {seed}: dry shore road"
            ),
        }
        if !morphologies.contains(&plan.morphology) {
            morphologies.push(plan.morphology);
        }
        assert!(plan.frontages.len() >= 4, "seed {seed}: frontage slots");
    }
    assert_eq!(
        morphologies.len(),
        4,
        "observed town morphologies: {morphologies:?}"
    );
}

#[test]
fn public_road_raster_is_dry_connected_and_reaches_town_anchors() {
    for seed in REVIEW_SEEDS {
        let world = World::new(seed);
        let plan = world.town_plan().unwrap();
        let spawn = world.wake_position();
        // The residential entrance is the paved 5x5 turnaround at the local tip.
        assert_eq!(spawn, plan.local_junction, "seed {seed}");
        assert!(
            is_public_road(&world, spawn),
            "seed {seed}: spawn road tile"
        );
        let seen = road_component(&world, spawn);
        let arterial_mid = plan.roads[0].centerline[plan.roads[0].centerline.len() / 2];
        for target in [
            plan.collector_junction,
            plan.local_junction,
            plan.turnaround,
            arterial_mid,
        ] {
            assert!(
                seen.contains(&target),
                "seed {seed}: road route misses {target:?}"
            );
        }
        for landmark in world.landmarks() {
            if matches!(
                landmark.kind,
                LandmarkKind::Residential
                    | LandmarkKind::Downtown
                    | LandmarkKind::Hospital
                    | LandmarkKind::Police
            ) {
                assert!(
                    seen.contains(&landmark.entrance),
                    "seed {seed}: {:?} is off the connected road raster",
                    landmark.kind
                );
            }
        }
        for p in seen {
            let tile = world.tile_at(p).expect("connected road within starter valley");
            assert!(
                tile.water.is_none() || tile.ground == Ground::Bridge,
                "seed {seed}: wet road lacks a bridge at {p:?}"
            );
        }
    }
}

#[test]
fn road_grades_meet_class_caps_at_full_and_half_steps() {
    for seed in REVIEW_SEEDS {
        let world = World::new(seed);
        let plan = world.town_plan().unwrap();
        for road in &plan.roads {
            let limit = match road.class as u8 {
                0 => 0.09,
                _ => 0.12,
            };
            for (segment, pair) in road.centerline.windows(2).enumerate() {
                let a = pair[0];
                let b = pair[1];
                let dx = (b.x - a.x) as f32;
                let dy = (b.y - a.y) as f32;
                let length = dx.hypot(dy);
                let za = center_height(&world, a);
                let zb = center_height(&world, b);
                assert!(
                    (zb - za).abs() / length <= limit + 0.002,
                    "seed {seed} {:?} segment {segment}: full-step grade {:.4} > {limit}",
                    road.class,
                    (zb - za).abs() / length
                );
                let midpoint = Vec2::new(a.x as f32 + dx * 0.5, a.y as f32 + dy * 0.5);
                let zm = road_height(&world, midpoint);
                let half_length = length * 0.5;
                for grade in [(zm - za).abs() / half_length, (zb - zm).abs() / half_length] {
                    assert!(
                        grade <= limit + 0.003,
                        "seed {seed} {:?} segment {segment}: half-step grade {grade:.4} > {limit}",
                        road.class
                    );
                }
            }
        }
    }
}

#[test]
fn frontage_slots_are_dry_disjoint_and_connected_by_short_aprons() {
    for seed in REVIEW_SEEDS {
        let world = World::new(seed);
        let plan = world.town_plan().unwrap();
        for (i, slot) in plan.frontages.iter().enumerate() {
            assert!(
                slot.suitability.is_finite() && slot.suitability > 0.0,
                "seed {seed}"
            );
            assert!(slot.foundation_z.is_finite(), "seed {seed}");
            assert!(
                slot.bounds.width() >= 12 && slot.bounds.height() >= 12,
                "seed {seed}"
            );
            for y in slot.bounds.min.y..=slot.bounds.max.y {
                for x in slot.bounds.min.x..=slot.bounds.max.x {
                    let p = Position::new(x, y);
                    let tile = world.tile_at(p).unwrap();
                    assert!(tile.water.is_none(), "seed {seed}: wet slot tile {p:?}");
                    assert!(
                        !tile.ground.is_road(),
                        "seed {seed}: slot overlaps road at {p:?}"
                    );
                }
            }
            assert!(plan.road_at(slot.connector.road).is_some(), "seed {seed}");
            let distance = (slot.connector.road.x - slot.connector.frontage.x).abs()
                + (slot.connector.road.y - slot.connector.frontage.y).abs();
            assert!(
                (1..=4).contains(&distance),
                "seed {seed}: connector length {distance}"
            );
            assert!(slot.bounds.contains(slot.connector.frontage), "seed {seed}");
            let road_z = center_height(&world, slot.connector.road);
            assert!(
                (slot.foundation_z - road_z).abs() <= 0.12 * distance as f32 + 0.01,
                "seed {seed}: frontage/road grade exceeds driveway tolerance"
            );
            for other in plan.frontages.iter().skip(i + 1) {
                assert!(
                    !slot.bounds.intersects(other.bounds),
                    "seed {seed}: slot overlap"
                );
                let steps = distance;
                let dx = (slot.connector.frontage.x - slot.connector.road.x).signum();
                let dy = (slot.connector.frontage.y - slot.connector.road.y).signum();
                for step in 1..steps {
                    let apron = Position::new(
                        slot.connector.road.x + dx * step,
                        slot.connector.road.y + dy * step,
                    );
                    assert!(
                        !other.bounds.contains(apron),
                        "seed {seed}: connector for frontage {} crosses slot {}",
                        slot.id,
                        other.id
                    );
                }
            }
        }
    }
}

#[test]
fn arterial_is_sweeping_and_keeps_a_motorcycle_width() {
    for seed in REVIEW_SEEDS {
        let world = World::new(seed);
        let plan = world.town_plan().unwrap();
        let arterial = &plan.roads[0];
        let mut maximum_curvature = 0.0f32;
        for triple in arterial.continuous_centerline.windows(3) {
            let [a, b, c] = [triple[0], triple[1], triple[2]];
            let ab = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
            let bc = ((c[0] - b[0]).powi(2) + (c[1] - b[1]).powi(2)).sqrt();
            let ca = ((a[0] - c[0]).powi(2) + (a[1] - c[1]).powi(2)).sqrt();
            let twice_area = ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs();
            if twice_area > 1.0e-5 {
                let radius = ab * bc * ca / (2.0 * twice_area);
                maximum_curvature = maximum_curvature.max(1.0 / radius);
            }
        }
        assert!(
            maximum_curvature <= 1.0 / 18.0 + 0.002,
            "seed {seed}: R_min {:.2}",
            1.0 / maximum_curvature.max(1e-6)
        );

        for pair in arterial.centerline.windows(2) {
            let a = pair[0];
            let b = pair[1];
            let dx = (b.x - a.x) as f32;
            let dy = (b.y - a.y) as f32;
            let length = dx.hypot(dy).max(1e-4);
            let nx = -dy / length;
            let ny = dx / length;
            for side in [-2.0, -1.0, 0.0, 1.0, 2.0] {
                let p = Position::new(
                    (a.x as f32 + dx * 0.5 + nx * side).round() as i32,
                    (a.y as f32 + dy * 0.5 + ny * side).round() as i32,
                );
                assert!(
                    plan.road_at(p)
                        .is_some_and(|cell| { plan.roads[cell.road_index].class as u8 == 0 }),
                    "seed {seed}: arterial raster width pinches near {p:?}"
                );
                assert!(
                    world.tile_at(p).unwrap().ground.is_road(),
                    "seed {seed}: arterial width pinches near {p:?}"
                );
            }
        }
    }
}

#[test]
fn split_bank_bridge_connects_live_foot_approaches() {
    let world = World::new(2);
    let plan = world.town_plan().unwrap();
    assert_eq!(plan.morphology, TownMorphology::SplitBank);
    let (road, span) = plan
        .roads
        .iter()
        .find_map(|road| road.bridge.map(|span| (road, span)))
        .expect("split bank has a planned bridge");
    let first = span.first_sample.saturating_sub(4);
    let last = (span.last_sample + 4).min(road.centerline.len() - 1);
    let route = road.centerline[first..=last].to_vec();
    for &bank in &[route[0], *route.last().unwrap()] {
        let tile = world.tile_at(bank).unwrap();
        assert!(
            tile.ground.is_road() && tile.water.is_none(),
            "dry bank {bank:?}"
        );
    }
    assert!(route.iter().any(|&point| {
        let tile = world.tile_at(point).unwrap();
        tile.ground == Ground::Bridge && tile.water.is_some()
    }));

    let mut game = ActionGame::county_with_world(world);
    let start = Tile3D::from_pos(route[0], 0);
    assert_eq!(game.teleport(start), Some(start));
    for point in route.into_iter().skip(1) {
        let target = Tile3D::from_pos(point, 0).center();
        for _ in 0..90 {
            let difference = target - game.player_pose().position;
            if difference.length() < 0.2 {
                break;
            }
            game.step(ActionInput {
                movement: difference.normalized(),
                ..Default::default()
            });
        }
        assert!(
            game.player_pose().position.distance(target) < 0.2,
            "bridge foot approach blocked at {point:?}, player {:?}",
            game.player_pose().position
        );
    }
}

fn starter_bike(game: &ActionGame) -> (VehicleId, Vec2) {
    game.vehicle_views()
        .find_map(|(id, view)| match view {
            VehicleView::Motorcycle(bike) if id.0 & 0xff == 0 => {
                Some((id, bike.body.position.xy()))
            }
            _ => None,
        })
        .expect("active run has its nearby starter motorcycle")
}

#[test]
fn mounted_bike_can_enter_and_follow_the_seed_42_residential_road() {
    let mut game = ActionGame::county(42);
    let (id, bike) = starter_bike(&game);
    let world = World::new(42);
    assert!(game.teleport(Tile3D::from_vec2(bike, 0)).is_some());
    game.step(ActionInput {
        interact: true,
        ..ActionInput::default()
    });
    assert_eq!(game.control_mode(), ControlMode::Motorcycle);
    assert_eq!(game.mounted_vehicle(), Some(id));
    let start = game.player_pose().position;
    let before = game.hud().mounted.expect("mounted HUD");
    let mut paved_steps = 0;
    for _ in 0..100 {
        game.step(ActionInput {
            ride: Some(RideInput::Motorcycle(MotorcycleInput {
                throttle: 0.65,
                ..MotorcycleInput::default()
            })),
            ..ActionInput::default()
        });
        let p = game.player_pose().position;
        let tile = Position::new(world_to_tile_coord(p.x), world_to_tile_coord(p.y));
        if world.tile_at(tile).is_some_and(|t| t.ground.is_road()) {
            paved_steps += 1;
        }
    }
    assert_eq!(game.control_mode(), ControlMode::Motorcycle);
    assert!(
        game.player_pose().position.distance(start) > 3.0,
        "mounted bike should travel"
    );
    assert!(game.hud().mounted.unwrap().speed_mph_x10 > before.speed_mph_x10);
    assert!(
        paved_steps >= 80,
        "bike should follow the nearby paved road: {paved_steps}/100 road samples"
    );
    assert!(matches!(
        game.hud().interact_prompt,
        InteractPrompt::Dismount | InteractPrompt::None
    ));
}

#[test]
fn published_highway_geometry_has_four_lanes_and_continuous_bridge_approach() {
    for seed in [0, 1, 2, 7, 42] {
        let world = World::new(seed);
        let plan = world.town_plan().unwrap();
        let layout = world.road_layout().unwrap();
        let extension = plan
            .highway_extension
            .expect("surveyed highway continuation");
        for route_id in [0, extension as u64] {
            let profile = layout.route(route_id).unwrap().profile;
            assert_eq!((profile.lanes_forward, profile.lanes_reverse), (2, 2));
            assert_eq!(profile.lane_width * 4.0 + profile.shoulder_width * 2.0, 9.0);
        }
        for index in [0, extension] {
            let line = &plan.roads[index].continuous_centerline;
            for pair in line.windows(2).step_by(8) {
                let dx = pair[1][0] - pair[0][0];
                let dy = pair[1][1] - pair[0][1];
                let length = dx.hypot(dy);
                if length < 0.01 {
                    continue;
                }
                for side in [-1.0, 1.0] {
                    let p = Position::new(
                        ((pair[0][0] + pair[1][0]) * 0.5 - side * dy / length * 3.5).round() as i32,
                        ((pair[0][1] + pair[1][1]) * 0.5 + side * dx / length * 3.5).round() as i32,
                    );
                    assert!(
                        is_public_road(&world, p),
                        "seed {seed}: outer lane at {p:?}"
                    );
                }
            }
        }
        let west = plan
            .junctions
            .iter()
            .find(|j| {
                j.parent_road == 0
                    && j.parent_sample == 0
                    && plan.roads[j.road].class == RoadClass::Collector
            })
            .unwrap();
        for center in plan.roads[west.road].centerline.iter().step_by(5) {
            for y in center.y - 2..=center.y + 2 {
                for x in center.x - 2..=center.x + 2 {
                    let p = Position::new(x, y);
                    if world
                        .tile_at(p)
                        .is_some_and(|t| matches!(t.ground, Ground::Road | Ground::Bridge))
                    {
                        assert!(
                            layout.tile(p).is_some(),
                            "seed {seed}: unowned western pavement at {p:?}"
                        );
                    }
                }
            }
        }
        let road = &plan.roads[extension];
        let bridge = road.bridge.unwrap();
        assert!(
            (bridge.first_sample..=bridge.last_sample).any(|i| {
                layout
                    .tile(road.centerline[i])
                    .is_some_and(|t| t.bridge && t.route_id == extension as u64)
            }),
            "seed {seed}: highway bridge ownership"
        );
        let mut segments = Vec::new();
        for cy in 0..32 {
            for cx in 0..32 {
                if let Some(chunk) = layout.chunk(cx, cy) {
                    segments.extend(
                        chunk
                            .segments
                            .iter()
                            .filter(|s| s.route_id == extension as u64)
                            .copied(),
                    );
                }
            }
        }
        assert!(!segments.is_empty());
        for segment in segments {
            assert!(segment.end_distance > segment.start_distance);
        }
    }
}
