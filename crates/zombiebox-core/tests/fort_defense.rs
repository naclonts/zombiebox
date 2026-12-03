use std::collections::{HashMap, HashSet};

use zombiebox_core::spatial::collision::sweep_circle_rect_2d;
use zombiebox_core::{
    Aabb3, ActionEvent, ActionGame, ActionInput, ActionMode, ActionOutcome, CacheId, CardinalSide,
    ColliderKind, DoorAxis, EnvironmentLighting, FLOOR_H, FORT_DEFENSE_WAVES, FORT_SIZE,
    InteractPrompt, KEEP_OFFSET, KEEP_SIZE, MAX_CONCURRENT_SIEGE_MONSTERS, MonsterId, MonsterKind,
    LightKind, ObjectiveKind, PLAYER_HEIGHT, PLAYER_RADIUS, Position, RobotBehavior,
    RobotCommand, SiegeHud, SpatialWorld, Surface, SurvivorActivity, Tile3D, TileKind, Vec2,
    Vec3, Weapon,
};

fn classify_cardinal_side(center: Position, pos: Position) -> CardinalSide {
    let dx = pos.x - center.x;
    let dy = pos.y - center.y;
    if dy.abs() >= dx.abs() {
        if dy < 0 {
            CardinalSide::North
        } else {
            CardinalSide::South
        }
    } else if dx >= 0 {
        CardinalSide::East
    } else {
        CardinalSide::West
    }
}

fn assert_bilateral_capsule_sweep(
    game: &mut ActionGame,
    door: Tile3D,
    axis: DoorAxis,
    base_z: f32,
    starts_closed: bool,
    seed: u64,
) {
    let normal = axis.normal();
    let direction = Vec2::new(normal.0 as f32, normal.1 as f32);
    let center = door.center();
    let states = if starts_closed {
        [false, true]
    } else {
        [true, false]
    };

    for (step, expected_open) in states.into_iter().enumerate() {
        if step == 1 {
            assert_eq!(
                game.toggle_door(door),
                Some(expected_open),
                "seed {seed} door {door:?} toggle"
            );
        }
        let query = Aabb3::new(
            center.extend(base_z) - Vec3::new(1.5, 1.5, 0.01),
            center.extend(base_z + PLAYER_HEIGHT) + Vec3::new(1.5, 1.5, 0.01),
        );
        let mut colliders = Vec::new();
        game.spatial().colliders_in(query, &mut colliders);
        for sign in [-1.0_f32, 1.0_f32] {
            let start = center - direction * (sign * 0.8);
            let delta = direction * (sign * 1.6);
            let hit = colliders.iter().find(|c| {
                c.bounds.max.z > base_z + 0.001
                    && c.bounds.min.z < base_z + PLAYER_HEIGHT - 0.001
                    && sweep_circle_rect_2d(
                        start,
                        delta,
                        PLAYER_RADIUS,
                        c.bounds.min.xy(),
                        c.bounds.max.xy(),
                    )
                    .is_some()
            });
            if expected_open {
                assert!(
                    hit.is_none(),
                    "seed {seed} open door {door:?} {axis:?} dir={sign} blocked by {hit:?}"
                );
            } else {
                assert!(
                    hit.is_some_and(
                        |c| matches!(c.kind, ColliderKind::ClosedDoor { tile } if tile == door)
                    ),
                    "seed {seed} closed door {door:?} {axis:?} dir={sign} unexpected hit {hit:?}"
                );
            }
        }
    }

    // Restore original door state.
    assert_eq!(
        game.toggle_door(door),
        Some(!starts_closed),
        "seed {seed} door {door:?} restore"
    );
}

fn walk_to_tile(game: &mut ActionGame, target: Tile3D, max_ticks: usize) {
    walk_until(game, target, max_ticks, |game| {
        let body = game.player_body();
        game.player_pose().floor == target.floor
            && body.position.xy().distance(target.center()) <= 0.18
            && body.velocity.xy().length() <= 0.4
    });
}

fn walk_until(
    game: &mut ActionGame,
    target: Tile3D,
    max_ticks: usize,
    arrived: impl Fn(&ActionGame) -> bool,
) {
    for _ in 0..max_ticks {
        if arrived(game) {
            return;
        }
        let delta = target.center() - game.player_body().position.xy();
        let dist = delta.length();
        let movement = if dist > 0.12 {
            let scale = (dist * 1.5).clamp(0.2, 1.0);
            delta.normalized() * scale
        } else {
            Vec2::ZERO
        };
        game.step(ActionInput {
            movement,
            ..ActionInput::default()
        });
    }
    panic!(
        "player failed to walk to {target:?}; ended at {:?} floor {}",
        game.player_body().position,
        game.player_pose().floor
    );
}

#[test]
fn multi_seed_fort_placement_doorway_sweeps_stairs_courtyard_and_spot_disabled() {
    for seed in [42u64, 7, 99, 1337, 2026] {
        let mut game = ActionGame::fort_defense(seed)
            .unwrap_or_else(|err| panic!("seed {seed} fort_defense failed: {err}"));

        assert!(game.is_fort_defense(), "seed {seed}");
        assert!(!game.is_rain_trial(), "seed {seed}");
        assert_eq!(game.mode(), ActionMode::County, "seed {seed}");

        let layout = game.fort_layout().expect("fort layout").clone();
        let ox = layout.origin.x;
        let oy = layout.origin.y;
        assert_ne!(layout.perimeter_id, 0, "seed {seed}");
        assert_ne!(layout.keep_id, 0, "seed {seed}");
        assert_ne!(layout.perimeter_id, layout.keep_id, "seed {seed}");

        // 1. Terrain relief across fort footprint + gate aprons is within tolerance.
        let mut min_z = f32::INFINITY;
        let mut max_z = f32::NEG_INFINITY;
        for wy in (oy - 1)..=(oy + FORT_SIZE) {
            for wx in (ox - 1)..=(ox + FORT_SIZE) {
                let z = game
                    .spatial()
                    .terrain_at(Vec2::new(wx as f32, wy as f32))
                    .expect("fort terrain sample")
                    .z;
                min_z = min_z.min(z);
                max_z = max_z.max(z);
            }
        }
        assert!(
            max_z - min_z <= 0.42 + 1e-4,
            "seed {seed} fort terrain span {:.3}m exceeds tolerance",
            max_z - min_z
        );

        // 2. All 4 outer gates and 4 Keep doors pass bilateral 0.23m capsule sweeps.
        assert_eq!(layout.gates.len(), 4);
        for gate in &layout.gates {
            let outside_z = game
                .spatial()
                .terrain_at(gate.outside_apron.center())
                .expect("outside gate apron terrain")
                .z;
            assert!(
                (layout.foundation_z - outside_z).abs() <= 0.22,
                "seed {seed} {:?} gate vertical step {:.3}m exceeds 0.22m",
                gate.side,
                (layout.foundation_z - outside_z).abs()
            );
            let axis = match gate.side {
                CardinalSide::North | CardinalSide::South => DoorAxis::AlongX,
                CardinalSide::East | CardinalSide::West => DoorAxis::AlongY,
            };
            assert_bilateral_capsule_sweep(
                &mut game,
                gate.door,
                axis,
                layout.foundation_z,
                true,
                seed,
            );
        }

        assert_eq!(layout.keep_doors.len(), 4);
        for (idx, &door) in layout.keep_doors.iter().enumerate() {
            let axis = match idx {
                0 | 2 => DoorAxis::AlongX,
                _ => DoorAxis::AlongY,
            };
            assert_bilateral_capsule_sweep(&mut game, door, axis, layout.foundation_z, false, seed);
        }

        // 3. Courtyard is open-sky (building_id == 0, rain-exposed, zero roof colliders);
        //    Keep interior is sheltered beneath F1/roof.
        for dy in 1..=(FORT_SIZE - 2) {
            for dx in 1..=(FORT_SIZE - 2) {
                let in_keep = (KEEP_OFFSET..KEEP_OFFSET + KEEP_SIZE).contains(&dx)
                    && (KEEP_OFFSET..KEEP_OFFSET + KEEP_SIZE).contains(&dy);
                if in_keep {
                    continue;
                }
                let tile = Tile3D::new(ox + dx, oy + dy, 0);
                let info = game
                    .tile_render_info(tile.pos(), 0)
                    .expect("courtyard tile render info");
                assert_eq!(info.building_id, 0, "seed {seed} courtyard {tile:?}");
                assert_eq!(
                    info.surface,
                    Surface::Gravel,
                    "seed {seed} courtyard {tile:?}"
                );
                let expected_kind = if layout.streetlights.contains(&tile) {
                    TileKind::Streetlight
                } else {
                    TileKind::Empty
                };
                assert_eq!(
                    info.kind, expected_kind,
                    "seed {seed} courtyard {tile:?}"
                );
                assert!(
                    game.deposit_rain(tile, 5),
                    "seed {seed} courtyard tile {tile:?} must be open-sky (rain-exposed)"
                );

                let xy = tile.center();
                let column = Aabb3::new(
                    xy.extend(layout.foundation_z + 0.05),
                    xy.extend(layout.foundation_z + FLOOR_H * 4.0),
                );
                let mut colliders = Vec::new();
                game.spatial().colliders_in(column, &mut colliders);
                assert!(
                    !colliders.iter().any(|c| matches!(
                        c.kind,
                        ColliderKind::BuildingSlab { is_roof: true, .. }
                    )),
                    "seed {seed} courtyard tile {tile:?} must have no roof slab"
                );
            }
        }
        let sheltered_keep_tile = Tile3D::new(ox + 9, oy + 9, 0);
        assert!(
            !game.deposit_rain(sheltered_keep_tile, 5),
            "seed {seed} Keep F0 interior must remain sheltered from rain"
        );

        // 3b. Streetlights stand at the four courtyard corners as open-sky,
        //     destructible, active light sources.
        assert_eq!(layout.streetlights.len(), 4);
        let lights = game.light_sources();
        for &lamp in &layout.streetlights {
            let info = game
                .tile_render_info(lamp.pos(), 0)
                .expect("streetlight render info");
            assert_eq!(info.kind, TileKind::Streetlight, "seed {seed} {lamp:?}");
            assert!(
                lights.iter().any(|l| l.kind == LightKind::Streetlight
                    && l.active
                    && (l.position.x - lamp.center().x).abs() < 1e-4
                    && (l.position.y - lamp.center().y).abs() < 1e-4),
                "seed {seed} missing active streetlight source at {lamp:?}"
            );
        }

        // 4. Stairs connect F0 <-> F1 cleanly with clear landings and F1 support.
        assert_eq!(
            game.tile_render_info(layout.stairs_bottom.pos(), 0)
                .unwrap()
                .kind,
            TileKind::StairsUp,
            "seed {seed}"
        );
        assert_eq!(
            game.tile_render_info(layout.stairs_top.pos(), 1)
                .unwrap()
                .kind,
            TileKind::StairsDown,
            "seed {seed}"
        );
        let bottom_approach = Tile3D::new(ox + 7, oy + 8, 0);
        let top_landing = Tile3D::new(ox + 9, oy + 8, 1);
        assert_eq!(
            game.tile_render_info(bottom_approach.pos(), 0)
                .unwrap()
                .kind,
            TileKind::Empty,
            "seed {seed}"
        );
        assert_eq!(
            game.tile_render_info(top_landing.pos(), 1).unwrap().kind,
            TileKind::Empty,
            "seed {seed}"
        );
        let mut f1_supports = Vec::new();
        game.spatial()
            .supports_at(top_landing.center(), &mut f1_supports);
        assert!(
            f1_supports.iter().any(|s| s.floor == 1),
            "seed {seed} Keep F1 top landing must have F1 support"
        );

        // 5. Spot is completely disabled and ignores commands across ticks.
        let robot = game.robot();
        assert!(!robot.active, "seed {seed}");
        assert_eq!(robot.health, 0, "seed {seed}");
        assert_eq!(robot.behavior, RobotBehavior::Inactive, "seed {seed}");
        assert_eq!(game.robot_status()[0], 0, "seed {seed}");
        assert_eq!(
            game.robot_status()[2],
            RobotBehavior::Inactive as u8,
            "seed {seed}"
        );
        assert_eq!(game.robot_status()[3] & 1, 0, "seed {seed}");
        assert!(!game.command_robot(RobotCommand::Recall), "seed {seed}");
        assert!(!game.command_robot(RobotCommand::Offensive), "seed {seed}");
        assert!(!game.command_robot_scout(), "seed {seed}");
        for _ in 0..10 {
            game.step(ActionInput::default());
        }
        assert!(!game.robot().active, "seed {seed}");
        assert_eq!(game.robot().health, 0, "seed {seed}");
    }
}

#[test]
fn determinism_and_county_calendar_weather_across_seeds() {
    let mut a = ActionGame::fort_defense(42).expect("seed 42 run A");
    let mut b = ActionGame::fort_defense(42).expect("seed 42 run B");

    let la = a.fort_layout().unwrap().clone();
    let lb = b.fort_layout().unwrap().clone();
    assert_eq!(la.origin, lb.origin);
    assert_eq!(la.center, lb.center);
    assert_eq!(la.bounds, lb.bounds);
    assert_eq!(la.foundation_z, lb.foundation_z);
    assert_eq!(la.gates, lb.gates);
    assert_eq!(la.keep_doors, lb.keep_doors);
    assert_eq!(la.stairs_bottom, lb.stairs_bottom);
    assert_eq!(la.stairs_top, lb.stairs_top);
    assert_eq!(la.player_spawn, lb.player_spawn);
    assert_eq!(la.defender_posts, lb.defender_posts);
    assert_eq!(la.caches, lb.caches);
    assert_eq!(la.streetlights, lb.streetlights);

    // Defender posts/gear and cache placements match identically.
    let survivors_a: Vec<_> = a
        .survivor_views()
        .into_iter()
        .map(|s| {
            (
                s.id,
                s.pose.floor,
                s.pose.position,
                s.hp,
                s.equipped,
                s.activity,
            )
        })
        .collect();
    let survivors_b: Vec<_> = b
        .survivor_views()
        .into_iter()
        .map(|s| {
            (
                s.id,
                s.pose.floor,
                s.pose.position,
                s.hp,
                s.equipped,
                s.activity,
            )
        })
        .collect();
    assert_eq!(survivors_a.len(), 6);
    assert_eq!(survivors_a, survivors_b);

    let caches_a: Vec<_> = a
        .caches()
        .into_iter()
        .map(|c| (c.id, c.pos, c.kind, c.opened))
        .collect();
    let caches_b: Vec<_> = b
        .caches()
        .into_iter()
        .map(|c| (c.id, c.pos, c.kind, c.opened))
        .collect();
    assert_eq!(caches_a, caches_b);

    // Real seed-driven county calendar and seasonal weather (not authored dusk/daylight).
    let env_a = a.environment();
    let env_b = b.environment();
    assert_eq!(env_a.lighting, EnvironmentLighting::County);
    assert!(env_a.date.is_some());
    assert_eq!(env_a, env_b);

    // Advance both runs through prep and the opening of Wave 1.
    let mut seen_a = HashSet::new();
    let mut seen_b = HashSet::new();
    let mut seq_a: Vec<(MonsterId, MonsterKind, Tile3D)> = Vec::new();
    let mut seq_b: Vec<(MonsterId, MonsterKind, Tile3D)> = Vec::new();
    for _ in 0..600 {
        a.step(ActionInput::default());
        b.step(ActionInput::default());
        for m in a.monster_views() {
            if seen_a.insert(m.id) {
                seq_a.push((m.id, m.kind, Tile3D::from_vec2(m.pos, m.floor)));
            }
        }
        for m in b.monster_views() {
            if seen_b.insert(m.id) {
                seq_b.push((m.id, m.kind, Tile3D::from_vec2(m.pos, m.floor)));
            }
        }
    }
    assert_eq!(a.hud().zombies_total, FORT_DEFENSE_WAVES[0].total_count());
    assert!(!seq_a.is_empty());
    assert_eq!(
        seq_a, seq_b,
        "identical seeds must produce identical wave spawn sequence"
    );
    assert_eq!(a.siege_status(), b.siege_status());
    assert_eq!(a.environment(), b.environment());

    // Different seeds pick different county terrain and fort sites.
    let c = ActionGame::fort_defense(7).expect("seed 7 fort");
    let lc = c.fort_layout().unwrap();
    assert_ne!(
        la.origin, lc.origin,
        "seeds 42 and 7 should select distinct fort sites"
    );
    assert_ne!(a.world().landmarks(), c.world().landmarks());
}

#[test]
fn player_starter_kit_and_fort_caches_reachable_on_foot() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().unwrap().clone();
    let ox = layout.origin.x;
    let oy = layout.origin.y;

    // Player starts inside the fort on F0 with Pistol + Axe (+ 1 medkit).
    assert!(layout.contains(game.player_tile().pos()));
    assert_eq!(game.player_tile(), layout.player_spawn);
    let inv0 = game.inventory();
    assert!(inv0.has_weapon(Weapon::Pistol));
    assert!(inv0.has_weapon(Weapon::Axe));
    assert!(inv0.medkits >= 1);
    if option_env!("ZOMBIEBOX_DEBUG_LOADOUT") != Some("1") {
        assert_eq!(inv0.equipped, Some(Weapon::Pistol));
        assert_eq!(inv0.owned_mask, Weapon::Axe.bit() | Weapon::Pistol.bit());
        assert_eq!(inv0.mag[Weapon::Pistol.slot()], 8);
        assert_eq!(inv0.reserve[Weapon::Pistol.slot()], 24);
        assert_eq!(inv0.medkits, 1);
    }

    // Verify the four protected weapons and the shared stock on both floors.
    assert_eq!(layout.caches.len(), 20);
    let protected_weapons: HashSet<Weapon> = layout
        .caches
        .iter()
        .filter(|c| c.protected)
        .filter_map(|c| c.loot.weapon)
        .collect();
    assert_eq!(
        protected_weapons,
        HashSet::from([
            Weapon::Shotgun,
            Weapon::AssaultRifle,
            Weapon::Flamethrower,
            Weapon::RocketLauncher,
        ])
    );
    assert_eq!(
        layout
            .caches
            .iter()
            .filter(|c| !c.protected && c.loot.medkits > 0 && c.loot.pistol_ammo > 0)
            .count(),
        16
    );
    let courtyard_rows: Vec<_> = layout.caches[8..].iter().map(|cache| cache.loot).collect();
    assert_eq!(
        courtyard_rows
            .iter()
            .map(|loot| loot.pistol_ammo)
            .sum::<u16>(),
        480
    );
    assert_eq!(
        courtyard_rows
            .iter()
            .map(|loot| loot.shotgun_ammo)
            .sum::<u16>(),
        168
    );
    assert_eq!(
        courtyard_rows
            .iter()
            .map(|loot| loot.rifle_ammo)
            .sum::<u16>(),
        864
    );
    assert_eq!(
        courtyard_rows.iter().map(|loot| loot.rockets).sum::<u16>(),
        36
    );
    assert_eq!(
        courtyard_rows
            .iter()
            .map(|loot| loot.flame_fuel)
            .sum::<u16>(),
        1200
    );

    // Walk through the courtyard and up the Keep stairs to search every fort cache.
    let loot_at = |game: &mut ActionGame, target: Tile3D| {
        walk_until(game, target, 400, |game| {
            let player = game.player_render_state();
            player.interact_prompt == InteractPrompt::Search
                && player.near_interact_tile == Some(target)
        });
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
    };

    // Keep F0 caches
    loot_at(&mut game, Tile3D::new(ox + 10, oy + 10, 0)); // Shotgun
    loot_at(&mut game, Tile3D::new(ox + 10, oy + 8, 0)); // Assault Rifle
    loot_at(&mut game, Tile3D::new(ox + 7, oy + 11, 0)); // Keep F0 Mixed

    // Walk out North Keep door (starts open) to Courtyard N cache, then back into Keep
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 9, 0), 200);
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 6, 0), 200);
    loot_at(&mut game, Tile3D::new(ox + 9, oy + 3, 0)); // Courtyard N Mixed
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 6, 0), 200);
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 10, 0), 200);

    // Walk out South Keep door (starts open) to Courtyard S cache and the courtyard racks.
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 12, 0), 200);
    loot_at(&mut game, Tile3D::new(ox + 9, oy + 15, 0)); // Courtyard S Mixed
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 13, 0), 200);
    for (x, approach_x, rows) in [
        (2, 3, [[13, 14, 15], [5, 4, 3]]),
        (16, 15, [[3, 4, 5], [13, 14, 15]]),
    ] {
        for row in rows {
            for y in row {
                let approach = Tile3D::new(ox + approach_x, oy + y, 0);
                walk_to_tile(&mut game, approach, 350);
                loot_at(&mut game, Tile3D::new(ox + x, oy + y, 0));
                walk_to_tile(&mut game, approach, 150);
            }
        }
        // Cross the north courtyard between racks, and reach the Keep via the south door.
        let cross_y = if x == 2 { 5 } else { 13 };
        walk_to_tile(
            &mut game,
            Tile3D::new(ox + approach_x, oy + cross_y, 0),
            200,
        );
        if x == 2 {
            walk_to_tile(&mut game, Tile3D::new(ox + 15, oy + cross_y, 0), 400);
        }
    }
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 13, 0), 350);
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 10, 0), 200);
    walk_to_tile(&mut game, Tile3D::new(ox + 7, oy + 9, 0), 250);

    // Climb Keep interior stairs from West approach (ox+7, oy+8, 0) East onto F1 (ox+9, oy+8, 1).
    let bottom_approach = Tile3D::new(ox + 7, oy + 8, 0);
    let top_landing = Tile3D::new(ox + 9, oy + 8, 1);
    walk_to_tile(&mut game, bottom_approach, 300);
    for _ in 0..240 {
        if game.player_pose().floor == 1 {
            break;
        }
        let delta = top_landing.center() - game.player_pose().position;
        game.step(ActionInput {
            movement: delta.normalized(),
            ..ActionInput::default()
        });
    }
    assert_eq!(
        game.player_pose().floor,
        1,
        "player must be able to climb Keep stairs from F0 to F1 on foot (ended at {:?})",
        game.player_body().position
    );

    // Loot all 3 Keep F1 caches on foot
    walk_to_tile(&mut game, Tile3D::new(ox + 10, oy + 8, 1), 300);
    loot_at(&mut game, Tile3D::new(ox + 11, oy + 7, 1)); // Flamethrower
    walk_to_tile(&mut game, Tile3D::new(ox + 10, oy + 10, 1), 300);
    loot_at(&mut game, Tile3D::new(ox + 11, oy + 11, 1)); // Keep F1 Mixed
    walk_to_tile(&mut game, Tile3D::new(ox + 9, oy + 10, 1), 300);
    loot_at(&mut game, Tile3D::new(ox + 7, oy + 11, 1)); // Rocket Launcher

    // Walk back down stairs from East top landing (ox+9, oy+8, 1) West to F0
    walk_to_tile(&mut game, top_landing, 300);
    for _ in 0..240 {
        if game.player_pose().floor == 0 {
            break;
        }
        let delta = bottom_approach.center() - game.player_pose().position;
        game.step(ActionInput {
            movement: delta.normalized(),
            ..ActionInput::default()
        });
    }
    assert_eq!(
        game.player_pose().floor,
        0,
        "player must be able to descend Keep stairs from F1 back to F0 on foot (ended at {:?})",
        game.player_body().position
    );

    // Verify all caches were opened and the player acquired all six weapons, ammo, and medkits.
    let hud = game.hud();
    assert_eq!(hud.caches_total, 20);
    assert_eq!(hud.caches_found, 20);
    let inv = game.inventory();
    for weapon in Weapon::ALL {
        assert!(inv.has_weapon(weapon), "expected player to own {weapon:?}");
    }
    assert!(inv.reserve[Weapon::Pistol.slot()] > 24);
    assert!(inv.mag[Weapon::Shotgun.slot()] + inv.reserve[Weapon::Shotgun.slot()] as u8 > 0);
    assert!(inv.reserve[Weapon::AssaultRifle.slot()] > 0);
    assert!(inv.reserve[Weapon::Flamethrower.slot()] > 0);
    assert!(
        u16::from(inv.mag[Weapon::RocketLauncher.slot()])
            + inv.reserve[Weapon::RocketLauncher.slot()]
            >= 5
    );
    assert!(inv.medkits >= 5);
}

#[test]
fn scavenger_defense_2f_combat_breach_response_and_breather_resupply() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().unwrap().clone();
    let protected_ids: HashSet<CacheId> = layout
        .caches
        .iter()
        .filter(|c| c.protected)
        .map(|c| c.id)
        .collect();
    let shared_ids: HashSet<CacheId> = layout
        .caches
        .iter()
        .filter(|c| !c.protected)
        .map(|c| c.id)
        .collect();

    // 1. 6 defenders spawn (3 F0, 3 F1), holding assigned posts, with zero ambient county factions.
    assert_eq!(game.fort_defender_counts(), (6, 6));
    let initial_survivors = game.survivor_views();
    assert_eq!(initial_survivors.len(), 6);
    assert_eq!(
        initial_survivors
            .iter()
            .filter(|s| s.pose.floor == 0)
            .count(),
        3
    );
    assert_eq!(
        initial_survivors
            .iter()
            .filter(|s| s.pose.floor == 1)
            .count(),
        3
    );
    for post in &layout.defender_posts {
        assert!(
            initial_survivors.iter().any(|s| {
                s.pose.floor == post.tile.floor
                    && s.pose.position.distance(post.tile.center()) < 0.1
                    && s.activity == SurvivorActivity::Holding
            }),
            "expected defender holding post {:?}",
            post.tile
        );
    }

    // Atlas debug JSON shows only the single fort garrison (1 home, 6 members).
    let atlas0 = game.scavenger_atlas_json();
    assert_eq!(
        atlas0.matches("\"home\"").count() + atlas0.matches("\"x\"").count(),
        7
    );

    // Record initial F0 defender positions by survivor ID for breach-response tracking.
    let initial_f0_positions: HashMap<u64, Vec2> = initial_survivors
        .iter()
        .filter(|s| s.pose.floor == 0)
        .map(|s| (s.id, s.pose.position))
        .collect();

    // 2. Breather resupply: wound the North Gate F0 defender briefly via thermal heat so they use
    //    their medkit and need resupply during the initial prep breather; verify they claim an
    //    unprotected shared fort cache while leaving all 4 protected player weapon caches untouched.
    let north_post = layout.defender_posts[0].tile;
    let north_defender_id = initial_survivors
        .iter()
        .find(|s| s.pose.floor == 0 && s.pose.position.distance(north_post.center()) < 0.2)
        .expect("North Gate F0 defender")
        .id;

    // Heat the North post briefly until the defender takes >= 3 damage (triggering self-heal so
    // medkits drop to 0 -> needs_top_off == true during breather).
    let mut damaged_once = false;
    for _ in 0..80 {
        if let Some(s) = game
            .survivor_views()
            .into_iter()
            .find(|s| s.id == north_defender_id)
        {
            if s.hp <= 4 {
                damaged_once = true;
                break;
            }
            let tile = Tile3D::from_vec2(s.pose.position, s.pose.floor);
            game.deposit_heat(tile, 400);
        }
        game.step(ActionInput::default());
    }
    assert!(
        damaged_once,
        "expected North Gate defender to take heat damage for resupply test"
    );
    // Quench any lingering heat on the North post & surrounding tiles so the defender can resupply cleanly.
    for dy in -2..=2 {
        for dx in -2..=2 {
            game.deposit_water(Tile3D::new(north_post.x + dx, north_post.y + dy, 0), 1000);
        }
    }

    // Step through the remainder of the initial breather (~280 ticks) and verify shared cache claim.
    let mut shared_claimed_in_breather = false;
    for _ in 0..240 {
        game.step(ActionInput::default());
        let caches = game.caches();
        for c in &caches {
            if protected_ids.contains(&c.id) {
                assert!(
                    !c.opened,
                    "protected player weapon cache {:#x} must never be claimed by scavengers",
                    c.id
                );
            }
            if shared_ids.contains(&c.id) && c.opened {
                shared_claimed_in_breather = true;
            }
        }
        if shared_claimed_in_breather {
            break;
        }
    }
    assert!(
        shared_claimed_in_breather,
        "wounded/low-medkit defender must resupply from a shared fort cache during breather"
    );

    // 3. Open ONLY the East outer gate (where no F0 ground defender is stationed) so East Wave 1
    //    zombies stream straight into the East courtyard while North/South/West gates hold briefly.
    //    Verify 2F rampart defenders fire down at F0 zombies, F0 ground defenders reposition to
    //    respond to the East courtyard breach, no ambient factions spawn, and protected caches stay untouched.
    let east_gate = layout.gate(CardinalSide::East);
    assert_eq!(game.toggle_door(east_gate.door), Some(true));

    let mut f1_rampart_shots = 0usize;
    let mut f0_breach_repositioned = false;
    let mut zombies_killed_by_defenders = 0usize;
    let mut saw_wave1_active = false;

    // Step across Wave 1 (and into Wave 2 if Wave 1 defenders drop East zombies before they step far
    // enough inside) so we observe 2F rampart fire, kills, and F0 courtyard breach response.
    for _ in 0..2400 {
        game.step(ActionInput::default());
        let in_wave = game.hud().objective_kind == ObjectiveKind::DefendFort;
        if in_wave {
            saw_wave1_active = true;
        }
        for ev in game.events() {
            match ev {
                ActionEvent::ScavengerShot { floor: 1, .. } => {
                    f1_rampart_shots += 1;
                }
                ActionEvent::MonsterDown { .. } => {
                    zombies_killed_by_defenders += 1;
                }
                _ => {}
            }
        }
        let views = game.survivor_views();
        assert!(
            views.len() <= 6,
            "no ambient county scavenger factions may spawn in Fort Defense; got {}",
            views.len()
        );
        if in_wave {
            for s in &views {
                if let Some(&start_pos) = initial_f0_positions.get(&s.id)
                    && (s.pose.position.distance(start_pos) >= 1.0
                        || s.activity == SurvivorActivity::Traveling)
                {
                    f0_breach_repositioned = true;
                }
            }
        }
        // Stop early once we observed 2F shots, breach response, kills, and a breather transition.
        if saw_wave1_active
            && f1_rampart_shots > 0
            && f0_breach_repositioned
            && zombies_killed_by_defenders >= 5
            && !in_wave
        {
            break;
        }
    }

    assert!(
        saw_wave1_active,
        "Wave 1 must become active after initial breather"
    );
    assert!(
        f1_rampart_shots > 0,
        "2F Keep rampart defenders must shoot incoming F0 zombies cleanly from floor 1"
    );
    assert!(
        f0_breach_repositioned,
        "F0 ground defenders must reposition to respond to courtyard breaches"
    );
    assert!(
        zombies_killed_by_defenders > 0,
        "allied defenders must eliminate incoming wave zombies"
    );

    // Protected weapon caches remain untouched after defender combat & breathers.
    for c in game.caches() {
        if protected_ids.contains(&c.id) {
            assert!(
                !c.opened,
                "protected player weapon cache {:#x} was unexpectedly opened",
                c.id
            );
        }
    }
}

#[test]
fn full_five_wave_siege_lifecycle_win_loss_and_ally_survival() {
    // --- Part A: Full 5-wave siege escalation -> Victory ---
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().unwrap().clone();

    // Initial prep breather check.
    assert_eq!(game.hud().objective_kind, ObjectiveKind::FortBreather);
    assert_eq!(
        game.siege_hud(),
        Some(SiegeHud {
            wave: 1,
            total_waves: 5,
            breather_secs: 6,
            defenders_alive: 6,
            defenders_total: 6,
            active_wave: false,
        })
    );
    assert_eq!(game.siege_status(), [1, 5, 6, 6, 6, 0x02]);

    let mut waves_seen: Vec<u8> = Vec::new();
    let mut breather_waves_seen: HashSet<u8> = HashSet::new();
    let mut seen_monsters: HashSet<MonsterId> = HashSet::new();
    let mut sides_by_wave: HashMap<u8, HashSet<CardinalSide>> = HashMap::new();
    let mut max_concurrent_observed = 0usize;
    let mut won_events = 0usize;

    // Clear attackers with heat to exercise the siege lifecycle independently of weapon balance.
    let scheduled_ticks: usize = FORT_DEFENSE_WAVES
        .iter()
        .map(|wave| {
            usize::from(wave.breather_before_ticks)
                + wave.total_count() * (usize::from(wave.spawn_interval_ticks) + 1)
        })
        .sum();
    // Allow time for occupied spawn tiles, the live cap, and the last infected to clear.
    for _tick in 0..(scheduled_ticks + scheduled_ticks / 3) {
        let status = game.siege_status();
        let hud = game.hud();

        if hud.objective_kind == ObjectiveKind::FortBreather {
            breather_waves_seen.insert(status[0]);
            assert_eq!(
                status[5] & 0x01,
                0,
                "active_wave bit must be clear during breather"
            );
            assert_eq!(
                status[5] & 0x02,
                0x02,
                "siege_active bit must be set during breather"
            );
        } else if hud.objective_kind == ObjectiveKind::DefendFort {
            if waves_seen.last().copied() != Some(status[0]) {
                waves_seen.push(status[0]);
                assert_eq!(
                    hud.zombies_total,
                    [160, 224, 288, 352, 448][usize::from(status[0] - 1)]
                );
            }
            assert_eq!(
                status[5] & 0x03,
                0x03,
                "active_wave | siege_active must be set in wave"
            );
        }

        let monsters = game.monster_views();
        max_concurrent_observed = max_concurrent_observed.max(monsters.len());
        assert!(
            monsters.len() <= MAX_CONCURRENT_SIEGE_MONSTERS,
            "live monster count {} exceeded concurrent cap {}",
            monsters.len(),
            MAX_CONCURRENT_SIEGE_MONSTERS
        );

        let current_wave = status[0];
        for m in &monsters {
            if seen_monsters.insert(m.id) {
                let side =
                    classify_cardinal_side(layout.center, Tile3D::from_vec2(m.pos, m.floor).pos());
                sides_by_wave.entry(current_wave).or_default().insert(side);
            }
        }

        for monster in monsters.iter().filter(|m| !m.swelling) {
            game.deposit_heat(Tile3D::from_vec2(monster.pos, monster.floor), 1000);
        }
        game.step(ActionInput::default());

        won_events += game
            .events()
            .iter()
            .filter(|e| matches!(e, ActionEvent::Won))
            .count();

        if game.outcome() != ActionOutcome::Playing {
            break;
        }
    }

    assert_eq!(
        game.outcome(),
        ActionOutcome::Won,
        "player should win after clearing Wave 5 (waves_seen={waves_seen:?}, status={:?}, hud={:?}, inv_meds={}, monsters={})",
        game.siege_status(),
        game.hud(),
        game.inventory().medkits,
        game.monster_views().len()
    );
    assert_eq!(game.hud().objective_kind, ObjectiveKind::Won);
    assert_eq!(won_events, 1, "ActionEvent::Won must fire exactly once");
    assert_eq!(
        waves_seen,
        vec![1, 2, 3, 4, 5],
        "must escalate through all 5 discrete waves"
    );
    for w in 1u8..=5u8 {
        assert!(
            breather_waves_seen.contains(&w),
            "expected breather before wave {w}, saw {breather_waves_seen:?}"
        );
        let sides = sides_by_wave.get(&w).expect("wave spawns recorded");
        assert_eq!(
            sides.len(),
            4,
            "Wave {w} must spawn from all 4 cardinal sides (N/E/S/W), got {sides:?}"
        );
    }
    let expected_total: usize = FORT_DEFENSE_WAVES.iter().map(|w| w.total_count()).sum();
    assert_eq!(
        seen_monsters.len(),
        expected_total,
        "all {} wave infected across 5 waves must spawn",
        expected_total
    );
    assert!(max_concurrent_observed <= MAX_CONCURRENT_SIEGE_MONSTERS);

    let final_status = game.siege_status();
    assert_eq!(final_status[0], 5); // wave 5
    assert_eq!(final_status[1], 5); // total_waves 5
    assert_eq!(final_status[2], 0); // breather_secs 0
    assert_eq!(final_status[4], 6); // defenders_total 6
    assert_eq!(final_status[5], 0x06); // siege_active (0x02) | victory (0x04), active_wave clear

    // --- Part B: Losing all 6 allies does not end run while player lives; player death -> Dead ---
    let mut lose_game = ActionGame::fort_defense(42).expect("seed 42 fort for loss test");
    for _ in 0..160 {
        let views = lose_game.survivor_views();
        if views.is_empty() {
            break;
        }
        for s in views {
            let tile = Tile3D::from_vec2(s.pose.position, s.pose.floor);
            lose_game.deposit_heat(tile, 1000);
        }
        lose_game.step(ActionInput::default());
    }
    assert_eq!(
        lose_game.fort_defender_counts(),
        (0, 6),
        "all 6 allies should be eliminated in ally-loss subcheck"
    );
    assert!(lose_game.survivor_views().is_empty());

    // Step additional ticks while player lives: run must continue normally!
    for _ in 0..30 {
        lose_game.step(ActionInput::default());
    }
    assert_eq!(
        lose_game.outcome(),
        ActionOutcome::Playing,
        "losing all 6 allies must NOT end the run while the player lives"
    );
    assert_ne!(lose_game.hud().objective_kind, ObjectiveKind::Dead);
    assert_eq!(lose_game.siege_status()[3], 0); // defenders_alive == 0
    assert_eq!(lose_game.siege_status()[4], 6); // defenders_total == 6

    // Now kill the player (via thermal hazard on the player's own tile) and verify Dead outcome.
    let mut died_events = 0usize;
    for _ in 0..200 {
        let ptile = lose_game.player_tile();
        lose_game.deposit_heat(ptile, 1000);
        lose_game.step(ActionInput::default());
        died_events += lose_game
            .events()
            .iter()
            .filter(|e| matches!(e, ActionEvent::Died))
            .count();
        if lose_game.outcome() == ActionOutcome::Dead {
            break;
        }
    }
    assert_eq!(lose_game.outcome(), ActionOutcome::Dead);
    assert_eq!(lose_game.hud().objective_kind, ObjectiveKind::Dead);
    assert_eq!(
        died_events, 1,
        "ActionEvent::Died must fire once on player death"
    );
    assert_eq!(
        lose_game.siege_status()[5] & 0x04,
        0,
        "victory flag must stay clear when player dies"
    );
}
