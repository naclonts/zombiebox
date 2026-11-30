use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use zombiebox_core::{ActionGame, ActionInput};
use zombiebox_core::{Position, Tile3D, Vec2, World};

#[test]
fn debug_reference_street_walk() {
    let total = Instant::now();
    for seed in [42, u64::MAX] {
        let t0 = Instant::now();
        let world = World::new(seed);
        let plans: Vec<_> = world
            .fixture_plans()
            .into_iter()
            .filter(|plan| {
                let family = plan.structures[0].archetype;
                ["craftsman_", "ranch_", "colonial_"]
                    .iter()
                    .any(|prefix| family.starts_with(prefix))
            })
            .collect();
        assert_eq!(plans.len(), 3);
        let spawn = ActionGame::county_with_world(world.clone())
            .player_tile()
            .pos();
        eprintln!("seed {seed}: world {:.2}s spawn {spawn:?}", t0.elapsed().as_secs_f32());
        let t1 = Instant::now();
        let mut previous = HashMap::from([(spawn, spawn)]);
        let mut queue = VecDeque::from([spawn]);
        while let Some(pos) = queue.pop_front() {
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                let next = Position::new(pos.x + dx, pos.y + dy);
                if let std::collections::hash_map::Entry::Vacant(entry) = previous.entry(next)
                    && world
                        .tile_at(next)
                        .is_some_and(|tile| tile.ground.is_road() && tile.walkable())
                {
                    entry.insert(pos);
                    queue.push_back(next);
                }
            }
        }
        eprintln!(
            "seed {seed}: bfs {:.2}s visited {}",
            t1.elapsed().as_secs_f32(),
            previous.len()
        );
        for plan in plans {
            let access = plan.frontage.access;
            let (dx, dy) = plan.frontage.side.inward();
            let mut pos = Position::new(access.x - dx, access.y - dy);
            let mut route = Vec::new();
            while pos != spawn {
                route.push(pos);
                pos = *previous.get(&pos).expect("street connects to spawn");
            }
            route.reverse();
            route.push(access);
            let name = plan.structures[0].name;
            let door = plan.structures[0].front_door;
            for &(mut start, end) in &plan.outdoor.paths {
                assert_eq!(route.last(), Some(&start));
                assert!(start.x == end.x || start.y == end.y);
                while start != end {
                    start.x += (end.x - start.x).signum();
                    start.y += (end.y - start.y).signum();
                    route.push(start);
                }
            }
            assert_eq!(route.last(), Some(&door));
            route.push(Position::new(door.x + dx, door.y + dy));
            eprintln!("seed {seed}: plan {name} route len {}", route.len());
            let route_len = route.len();

            let t2 = Instant::now();
            let mut game = ActionGame::county_with_world(world.clone());
            let create = t2.elapsed().as_secs_f32();
            let t3 = Instant::now();
            let mut steps = 0usize;
            for (i, pos) in route.into_iter().enumerate() {
                let destination = Tile3D::from_pos(pos, 0).center();
                let mut opened = false;
                for _ in 0..90 {
                    let delta = destination - game.player_pose().position;
                    if delta.length() < 0.22 {
                        break;
                    }
                    let interact = pos == door && !opened && delta.length() < 0.9;
                    opened |= interact;
                    game.step(ActionInput {
                        interact,
                        movement: if interact {
                            Vec2::ZERO
                        } else {
                            delta.normalized()
                        },
                        ..ActionInput::default()
                    });
                    steps += 1;
                }
                if i % 50 == 0 {
                    eprintln!(
                        "seed {seed}: plan {name} tile {i}/{route_len} elapsed {:.2}s steps {steps}",
                        t3.elapsed().as_secs_f32()
                    );
                }
            }
            eprintln!(
                "seed {seed}: plan {name} create {create:.2}s walk {:.2}s steps {steps}",
                t3.elapsed().as_secs_f32()
            );
        }
    }
    eprintln!("TOTAL {:.2}s", total.elapsed().as_secs_f32());
}
