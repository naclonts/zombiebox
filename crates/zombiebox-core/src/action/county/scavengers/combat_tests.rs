use super::*;
use crate::action::{ActionEvent, ActionGame, CacheKind, MonsterId, MonsterKind, Stage, Surface};
use crate::spatial::{BodyState, Ray3, SpatialWorld, Vec3};

fn setup() -> (ActionGame, GroupMemberId, Vec2, f32) {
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
    let population = county.scavengers.as_mut().unwrap();
    let id = population
        .groups
        .values()
        .next()
        .unwrap()
        .roster
        .iter()
        .next()
        .unwrap()
        .0;
    population.detailed.clear();
    population.detailed.insert(id);
    // Find an unobstructed horizontal lane within the materialized county.
    let mut lane = None;
    'outer: for y in home.y - 40..home.y + 40 {
        for x in home.x - 40..home.x + 40 {
            let p = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
            let (z, _, _) = crate::action::resolve_actor_support(&game.stage, p, 0);
            let (end_z, _, _) =
                crate::action::resolve_actor_support(&game.stage, p + Vec2::new(8.0, 0.0), 0);
            if (z - end_z).abs() > 0.1 {
                continue;
            }
            let muzzle = p.extend(z + crate::action::WEAPON_MUZZLE_HEIGHT);
            if game
                .stage
                .raycast(Ray3::new(muzzle, Vec3::X), 8.0)
                .is_none()
            {
                lane = Some((p, z));
                break 'outer;
            }
        }
    }
    let (pos, z) = lane.expect("open lane near home");
    let Stage::County(county) = &mut game.stage else {
        unreachable!()
    };
    let human = county
        .scavengers
        .as_mut()
        .unwrap()
        .groups
        .get_mut(&match id.group {
            GroupId::Scavengers(r) => r,
            _ => unreachable!(),
        })
        .unwrap()
        .roster
        .get_mut(id)
        .unwrap();
    human.pose.position = pos;
    human.pose.floor = 0;
    human.pose.facing = Vec2::new(1.0, 0.0);
    // Move the player well away from the line without moving the active window.
    game.player.position = pos + Vec2::new(0.0, 15.0);
    game.player_body.position = game.player.position.extend(z);
    (game, id, pos, z)
}

#[test]
fn real_member_fires_each_weapon_and_spends_ammunition() {
    for weapon in Weapon::ALL {
        let (mut game, id, pos, z) = setup();
        let distance = match weapon {
            Weapon::Axe => 0.8,
            Weapon::RocketLauncher => 7.0,
            _ => 3.0,
        };
        let target = pos + Vec2::new(distance, 0.0);
        let mut infected = crate::action::Monster::new(
            MonsterId(99999),
            MonsterKind::Shambler,
            0,
            Tile3D::from_vec2(target, 0),
        );
        infected.pos = target;
        infected.body = BodyState::from_pose_2d(
            target,
            Vec2::new(-1.0, 0.0),
            z,
            crate::spatial::SupportId::Terrain,
        );
        game.monsters = vec![infected];
        let Stage::County(county) = &mut game.stage else {
            unreachable!()
        };
        county.with_scavenger_state(id, |_, inv| {
            *inv = Inventory::new();
            inv.owned_mask = weapon.bit();
            inv.equipped = Some(weapon);
            inv.mag[weapon.slot()] = if weapon == Weapon::Axe { 0 } else { 4 };
        });
        game.events.clear();
        game.step_scavenger_combat();
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        let person = county
            .local_scavengers(pos)
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        assert!(
            person.inventory.fire_cooldown > 0,
            "{weapon:?} did not fire: {:?}",
            game.events
        );
        if weapon != Weapon::Axe {
            assert_eq!(person.inventory.mag[weapon.slot()], 3, "{weapon:?}");
        }
        match weapon {
            Weapon::Axe => assert!(game.events.iter().any(
                |e| matches!(e, ActionEvent::ScavengerCue { id: source, .. } if *source == id)
            )),
            Weapon::Flamethrower => assert!(game.events.iter().any(
                |e| matches!(e, ActionEvent::ScavengerFlame { id: source, .. } if *source == id)
            )),
            _ => assert!(game.events.iter().any(
                |e| matches!(e, ActionEvent::ScavengerShot { id: source, .. } if *source == id)
            )),
        }
        if weapon == Weapon::RocketLauncher {
            assert_eq!(game.projectiles.len(), 1);
        }
    }
}

fn set_target(game: &mut ActionGame, pos: Vec2, z: f32, distance: f32) {
    let target = pos + Vec2::new(distance, 0.0);
    let mut monster = crate::action::Monster::new(
        MonsterId(99999),
        MonsterKind::Shambler,
        0,
        Tile3D::from_vec2(target, 0),
    );
    monster.pos = target;
    monster.body = BodyState::from_pose_2d(
        target,
        Vec2::new(-1.0, 0.0),
        z,
        crate::spatial::SupportId::Terrain,
    );
    game.monsters = vec![monster];
}

#[test]
fn scavenger_turns_before_firing_at_a_target_to_the_side() {
    let (mut game, id, pos, z) = setup();
    set_target(&mut game, pos, z, 3.0);
    let Stage::County(county) = &mut game.stage else {
        unreachable!()
    };
    let GroupId::Scavengers(region) = id.group else {
        unreachable!()
    };
    let human = county
        .scavengers
        .as_mut()
        .unwrap()
        .groups
        .get_mut(&region)
        .unwrap()
        .roster
        .get_mut(id)
        .unwrap();
    human.pose.facing = Vec2::new(0.0, 1.0);
    human.inventory = Inventory::new();
    human.inventory.accept_loot(CacheLoot {
        weapon: Some(Weapon::Pistol),
        pistol_ammo: 8,
        ..CacheLoot::default()
    });

    let mut facing = human.pose.facing;
    for tick in 1..=15 {
        game.tick = tick;
        game.step_scavenger_combat();
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        let current = county
            .local_scavengers(pos)
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        let turn = facing
            .perp_dot(current.pose.facing)
            .atan2(facing.dot(current.pose.facing));
        assert!(turn.abs() <= TURN_RATE * DT + 0.001);
        facing = current.pose.facing;
        if current.inventory.fire_cooldown > 0 {
            assert!(tick > 1 && facing.x >= AIM_FACING_COS);
            return;
        }
    }
    panic!("scavenger should fire once facing the target");
}

#[test]
fn real_member_holds_rifle_and_flame_then_releases_when_target_lost() {
    for weapon in [Weapon::AssaultRifle, Weapon::Flamethrower] {
        let (mut game, id, pos, z) = setup();
        let Stage::County(county) = &mut game.stage else {
            unreachable!()
        };
        county.with_scavenger_state(id, |_, inv| {
            *inv = Inventory::new();
            inv.owned_mask = weapon.bit();
            inv.equipped = Some(weapon);
            inv.mag[weapon.slot()] = 20;
        });
        for _ in 0..25 {
            set_target(&mut game, pos, z, 3.0);
            game.step_scavenger_combat();
            game.tick += 1;
        }
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        let before = county
            .local_scavengers(pos)
            .into_iter()
            .find(|p| p.id == id)
            .unwrap()
            .inventory
            .mag[weapon.slot()];
        assert!(before < 19, "{weapon:?} did not sustain fire");
        game.monsters.clear();
        for _ in 0..25 {
            game.step_scavenger_combat();
            game.tick += 1;
        }
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        assert_eq!(
            county
                .local_scavengers(pos)
                .into_iter()
                .find(|p| p.id == id)
                .unwrap()
                .inventory
                .mag[weapon.slot()],
            before
        );
    }
}

#[test]
fn real_member_reloads_shotgun_and_interrupts_to_fire() {
    let (mut game, id, pos, z) = setup();
    let Stage::County(county) = &mut game.stage else {
        unreachable!()
    };
    county.with_scavenger_state(id, |_, inv| {
        *inv = Inventory::new();
        inv.owned_mask = Weapon::Shotgun.bit();
        inv.equipped = Some(Weapon::Shotgun);
        inv.reserve[Weapon::Shotgun.slot()] = 3;
    });
    for _ in 0..24 {
        set_target(&mut game, pos, z, 3.0);
        game.step_scavenger_combat();
        game.tick += 1;
    }
    let Stage::County(county) = &game.stage else {
        unreachable!()
    };
    let inventory = county
        .local_scavengers(pos)
        .into_iter()
        .find(|p| p.id == id)
        .unwrap()
        .inventory;
    assert_eq!(inventory.reserve[Weapon::Shotgun.slot()], 2);
    assert_eq!(inventory.mag[Weapon::Shotgun.slot()], 0);
    assert!(inventory.fire_cooldown > 0);
    assert!(game.events.iter().any(|e| matches!(e, ActionEvent::ScavengerShot { id: source, weapon: Weapon::Shotgun, .. } if *source == id)));
}

#[test]
fn real_member_heals_and_falls_back_when_ammunition_is_empty() {
    let (mut game, id, pos, z) = setup();
    let Stage::County(county) = &mut game.stage else {
        unreachable!()
    };
    county.with_scavenger_state(id, |hp, inv| {
        *hp = 2;
        *inv = Inventory::new();
        inv.owned_mask = Weapon::Axe.bit() | Weapon::Pistol.bit();
        inv.equipped = Some(Weapon::Pistol);
        inv.medkits = 1;
    });
    set_target(&mut game, pos, z, 0.8);
    game.step_scavenger_combat();
    let Stage::County(county) = &game.stage else {
        unreachable!()
    };
    let person = county
        .local_scavengers(pos)
        .into_iter()
        .find(|p| p.id == id)
        .unwrap();
    assert_eq!(person.hp, 5);
    assert_eq!(person.inventory.medkits, 0);
    assert_eq!(person.inventory.equipped, Some(Weapon::Axe));
    assert!(game.events.iter().any(|e| matches!(e, ActionEvent::ScavengerCue { id: source, kind: crate::action::ScavengerCueKind::Heal, .. } if *source == id)));
}

#[test]
fn real_member_reloads_without_a_nearby_target() {
    let (mut game, id, pos, _) = setup();
    let Stage::County(county) = &mut game.stage else {
        unreachable!()
    };
    county.with_scavenger_state(id, |_, inv| {
        *inv = Inventory::new();
        inv.owned_mask = Weapon::Pistol.bit();
        inv.equipped = Some(Weapon::Pistol);
        inv.reserve[Weapon::Pistol.slot()] = 3;
    });
    game.monsters.clear();
    for _ in 0..54 {
        game.step_scavenger_combat();
        game.tick += 1;
    }
    let Stage::County(county) = &game.stage else {
        unreachable!()
    };
    let inventory = county
        .local_scavengers(pos)
        .into_iter()
        .find(|p| p.id == id)
        .unwrap()
        .inventory;
    assert_eq!(inventory.mag[Weapon::Pistol.slot()], 3);
    assert_eq!(inventory.reserve[Weapon::Pistol.slot()], 0);
}

#[test]
fn fort_defenders_spawn_at_posts_without_ambient_factions() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().expect("fort layout").clone();
    assert_eq!(game.fort_defender_counts(), (6, 6));

    {
        let Stage::County(county) = &game.stage else {
            panic!("county");
        };
        let pop = county.scavengers.as_ref().expect("fort scavengers");
        assert!(
            !pop.auto_activate_regions,
            "Fort Defense must disable ambient county scavenger activation"
        );
        assert_eq!(
            pop.groups.len(),
            1,
            "only the fort defender garrison exists"
        );
        assert_eq!(county.fort_defender_counts(), (6, 6));
    }

    let views = game.survivor_views();
    assert_eq!(views.len(), 6);
    assert_eq!(
        views.iter().filter(|v| v.pose.floor == 0).count(),
        3,
        "3 ground F0 defenders"
    );
    assert_eq!(
        views.iter().filter(|v| v.pose.floor == 1).count(),
        3,
        "3 rampart F1 defenders"
    );
    for post in &layout.defender_posts {
        assert!(
            views.iter().any(|v| {
                v.pose.floor == post.tile.floor
                    && v.pose.position.distance(post.tile.center()) < 0.05
                    && v.activity == crate::action::SurvivorActivity::Holding
            }),
            "expected defender holding post {:?}",
            post.tile
        );
    }

    // Stepping ticks must not spawn ambient county factions.
    for _ in 0..30 {
        game.step(crate::action::ActionInput::default());
    }
    assert_eq!(game.fort_defender_counts(), (6, 6));
    {
        let Stage::County(county) = &game.stage else {
            panic!("county");
        };
        assert_eq!(county.scavengers.as_ref().unwrap().groups.len(), 1);
    }

    // Casualty updates alive count while preserving total slot count.
    let casualty_id = {
        let Stage::County(county) = &game.stage else {
            panic!("county");
        };
        county
            .local_scavengers(layout.player_spawn.center())
            .first()
            .expect("living defender")
            .id
    };
    if let Stage::County(county) = &mut game.stage {
        county.damage_scavenger(casualty_id, 255);
    }
    assert_eq!(game.fort_defender_counts(), (5, 6));
}

#[test]
fn rampart_defender_shoots_f0_courtyard_through_embrasure_respecting_cover_and_friendlies() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().expect("fort layout").clone();
    let ox = layout.origin.x;
    let oy = layout.origin.y;

    // Isolate slot 3: F1 North Overlook at (ox + 9, oy + 7, 1) facing North through embrasure (ox + 9, oy + 6, 1).
    let rampart_id = {
        let Stage::County(county) = &mut game.stage else {
            panic!("county");
        };
        let pop = county.scavengers.as_mut().unwrap();
        let region = *pop.groups.keys().next().unwrap();
        let id = GroupMemberId {
            group: GroupId::Scavengers(region),
            slot: 3,
        };
        pop.detailed.clear();
        pop.detailed.insert(id);
        id
    };

    // Park the player safely inside Keep F0 out of the North firing corridor.
    let safe_player = Tile3D::new(ox + 10, oy + 10, 0);
    game.player.position = safe_player.center();
    game.player.floor = 0;
    let (pz, _, _) = crate::action::resolve_actor_support(&game.stage, game.player.position, 0);
    game.player_body.position = game.player.position.extend(pz);

    // Subcheck A: Occluded F0 zombie directly beneath F1 floor slab + visible F0 zombie at North gate apron.
    let under_slab_tile = Tile3D::new(ox + 9, oy + 7, 0);
    let courtyard_tile = Tile3D::new(ox + 9, oy + 1, 0);
    let mut occluded = crate::action::Monster::new_in_world(
        MonsterId(50001),
        MonsterKind::Shambler,
        0,
        under_slab_tile,
        &game.stage,
    );
    let mut visible = crate::action::Monster::new_in_world(
        MonsterId(50002),
        MonsterKind::Shambler,
        0,
        courtyard_tile,
        &game.stage,
    );
    occluded.hp = 10;
    visible.hp = 10;
    game.monsters = vec![occluded, visible];
    game.events.clear();
    game.step_scavenger_combat();

    assert_eq!(
        game.monsters[0].hp, 10,
        "F0 zombie beneath Keep F1 floor slab must be occluded by BuildingSlab"
    );
    assert!(
        game.monsters[1].hp < 10,
        "F1 rampart defender must skip occluded nearer zombie and hit F0 courtyard target through embrasure"
    );
    assert!(
        game.events.iter().any(|e| matches!(
            e,
            ActionEvent::ScavengerShot { id, .. } if *id == rampart_id
        )),
        "expected ScavengerShot from F1 rampart defender"
    );

    // Reset fire cooldown on slot 3.
    if let Stage::County(county) = &mut game.stage {
        county.with_scavenger_state(rampart_id, |_, inv| {
            inv.fire_cooldown = 0;
        });
    }

    // Subcheck B: Solid cover (closed North gate + masonry curtain wall) blocks shots to F0 outside.
    let outside_gate = Tile3D::new(ox + 9, oy - 1, 0);
    let mut behind_gate = crate::action::Monster::new_in_world(
        MonsterId(50003),
        MonsterKind::Shambler,
        0,
        outside_gate,
        &game.stage,
    );
    behind_gate.hp = 10;
    game.monsters = vec![behind_gate];
    game.events.clear();
    game.step_scavenger_combat();
    assert_eq!(
        game.monsters[0].hp, 10,
        "closed gate and curtain wall must block F1 shots to occluded exterior target"
    );
    assert!(
        !game
            .events
            .iter()
            .any(|e| matches!(e, ActionEvent::ScavengerShot { .. })),
        "defender must not fire into solid cover"
    );

    // Subcheck C: Friendly in the 3D shot corridor prevents firing.
    let mut visible2 = crate::action::Monster::new_in_world(
        MonsterId(50004),
        MonsterKind::Shambler,
        0,
        courtyard_tile,
        &game.stage,
    );
    visible2.hp = 10;
    game.monsters = vec![visible2];
    // Stand player on F0 directly between (ox+9.5, oy+7.5, z+2.59) and (ox+9.5, oy+1.5, z+0.55):
    // at y = oy + 2.0, ray z is ~0.72 above foundation_z, intersecting player capsule [0.0, 1.05].
    let blocking_player_xy = Vec2::new((ox + 9) as f32 + 0.5, (oy + 2) as f32);
    let (bpz, _, _) = crate::action::resolve_actor_support(&game.stage, blocking_player_xy, 0);
    game.player.position = blocking_player_xy;
    game.player.floor = 0;
    game.player_body.position = blocking_player_xy.extend(bpz);
    game.events.clear();
    game.step_scavenger_combat();
    assert_eq!(
        game.monsters[0].hp, 10,
        "defender must hold fire when friendly stands in 3D shot corridor"
    );
    assert!(
        !game
            .events
            .iter()
            .any(|e| matches!(e, ActionEvent::ScavengerShot { .. })),
        "no shot should fire across a friendly"
    );

    // Subcheck D: Vertical band limits prevent Axe and Flamethrower from engaging across floors.
    game.player.position = safe_player.center();
    game.player_body.position = safe_player.center().extend(pz);
    let below_close = Tile3D::new(ox + 9, oy + 6, 0);
    for weapon in [Weapon::Axe, Weapon::Flamethrower] {
        if let Stage::County(county) = &mut game.stage {
            county.with_scavenger_state(rampart_id, |_, inv| {
                *inv = Inventory::new();
                inv.owned_mask = weapon.bit();
                inv.equipped = Some(weapon);
                inv.mag[weapon.slot()] = if weapon == Weapon::Axe { 0 } else { 50 };
            });
        }
        let mut lower = crate::action::Monster::new_in_world(
            MonsterId(50005),
            MonsterKind::Shambler,
            0,
            below_close,
            &game.stage,
        );
        lower.hp = 10;
        game.monsters = vec![lower];
        game.events.clear();
        game.step_scavenger_combat();
        assert_eq!(
            game.monsters[0].hp, 10,
            "{weapon:?} must not engage across floor elevation band"
        );
        assert!(
            !game.events.iter().any(|e| matches!(
                e,
                ActionEvent::ScavengerFlame { .. } | ActionEvent::ScavengerCue { .. }
            )),
            "{weapon:?} must not trigger against lower-floor target"
        );
    }
}

#[test]
fn defender_resupplies_from_shared_cache_and_leaves_protected_caches_untouched() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().expect("fort layout").clone();
    let protected_ids: Vec<CacheId> = layout
        .caches
        .iter()
        .filter(|c| c.protected)
        .map(|c| c.id)
        .collect();
    assert_eq!(protected_ids.len(), 4);

    // Slot 0 holds North Gate (ox + 9, oy + 2, 0), adjacent to shared Courtyard N cache (ox + 9, oy + 3, 0).
    let slot0_id = {
        let Stage::County(county) = &mut game.stage else {
            panic!("county");
        };
        let region = *county
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .keys()
            .next()
            .unwrap();
        let id = GroupMemberId {
            group: GroupId::Scavengers(region),
            slot: 0,
        };
        county.with_scavenger_state(id, |hp, inv| {
            *hp = 3;
            inv.medkits = 0;
            inv.mag = [0; Weapon::COUNT];
            inv.reserve = [0; Weapon::COUNT];
        });
        county.update_fort_defense_context(true, &[]);
        id
    };

    for _ in 0..240 {
        game.step(crate::action::ActionInput::default());
    }

    let Stage::County(county) = &game.stage else {
        panic!("county");
    };
    let defender = county
        .local_scavengers(layout.player_spawn.center())
        .into_iter()
        .find(|p| p.id == slot0_id)
        .expect("slot 0 defender alive");
    let ammo_total = u16::from(defender.inventory.mag[Weapon::Shotgun.slot()])
        + defender.inventory.reserve[Weapon::Shotgun.slot()]
        + u16::from(defender.inventory.mag[Weapon::Pistol.slot()])
        + defender.inventory.reserve[Weapon::Pistol.slot()];
    assert!(
        ammo_total > 0,
        "low-ammo defender must resupply ammo from a shared fort cache during breather"
    );
    assert!(
        defender.hp > 3 || defender.inventory.medkits > 0,
        "wounded defender must obtain/use medkit from shared fort cache"
    );
    let post0 = layout.defender_posts[0].tile;
    assert!(
        defender.pose.floor == post0.floor
            && defender.pose.position.distance(post0.center()) <= 0.5,
        "defender should return to assigned post after resupplying; got {:?} vs {:?}",
        defender.pose.position,
        post0.center()
    );

    // Every protected player weapon cache must remain unopened!
    for cid in protected_ids {
        assert!(
            !county.opened_cache_ids.contains(&cid),
            "protected player weapon cache {cid:#x} must never be claimed by scavengers"
        );
    }
}

fn isolate_empty_fort_defender(game: &mut ActionGame, caches: Vec<CacheId>) -> GroupMemberId {
    game.siege = None;
    let Stage::County(county) = &mut game.stage else {
        panic!("county");
    };
    // Exhaust the reserves outside the test's selected crates.
    let others: Vec<_> = county
        .caches()
        .iter()
        .filter(|cache| {
            !caches.contains(&cache.id) && !county.protected_cache_ids.contains(&cache.id)
        })
        .map(|cache| cache.id)
        .collect();
    for id in others {
        county.take_cache(id);
    }
    let group = county
        .scavengers
        .as_mut()
        .unwrap()
        .groups
        .values_mut()
        .next()
        .unwrap();
    let GroupDuty::Defend(config) = &mut group.duty else {
        panic!("fort defenders");
    };
    config.resupply_caches = caches;
    config.breather_active = false;
    let id = group.roster.iter().next().unwrap().0;
    group.roster.retain_mut(|member, human| {
        human.inventory.mag.fill(0);
        human.inventory.reserve.fill(0);
        member == id
    });
    id
}

fn add_pistol_drop(county: &mut CountyStage, tile: Tile3D) -> CacheId {
    let seed = 42;
    let id = (0..1000)
        .map(MonsterId)
        .find(|&id| {
            super::super::roll_infected_ammo_drop(seed, id).is_some_and(|loot| loot.pistol_ammo > 0)
        })
        .unwrap();
    let monster = Monster::new_in_world(id, MonsterKind::Shambler, 0, tile, county);
    county.drop_infected_ammo(seed, &monster, |_| false);
    let drop = county
        .ammo_drops()
        .find(|drop| drop.pos == tile)
        .expect("pistol ammo drop");
    drop.id
}

#[test]
fn county_scavenger_diverts_for_nearby_crate_and_drop_only_on_critical_ammo() {
    let (mut game, id, origin, _) = setup();
    let Stage::County(county) = &mut game.stage else {
        panic!("county");
    };
    let at = Tile3D::from_vec2(origin, 0);
    let crate_tile = Tile3D::new(at.x + 2, at.y, 0);
    let drop_tile = Tile3D::new(at.x + 5, at.y, 0);
    county.clear_outdoor_rect(
        &game.world,
        at.pos(),
        drop_tile.pos(),
        Some(Surface::Gravel),
    );
    let crate_id = 0x8002_0000_0000_0010;
    county.add_custom_cache(
        crate_id,
        crate_tile,
        CacheKind::Ammo,
        CacheLoot {
            pistol_ammo: 20,
            ..CacheLoot::default()
        },
        false,
    );
    let drop_id = add_pistol_drop(county, drop_tile);
    let population = county.scavengers.as_mut().unwrap();
    population.auto_activate_regions = false;
    for group in population.groups.values_mut() {
        group.roster.retain_mut(|member, human| {
            human.inventory.owned_mask = Weapon::Pistol.bit();
            human.inventory.mag.fill(0);
            human.inventory.reserve[Weapon::Pistol.slot()] = 3;
            member == id
        });
    }
    for tick in 1..=60 {
        county.step_scavengers(&game.world, at.pos(), tick);
    }
    assert!(county.preview_scavenger_cache(crate_id).is_some());
    assert!(county.ammo_drop_by_id(drop_id).is_some());

    county.with_scavenger_state(id, |_, inventory| {
        inventory.reserve[Weapon::Pistol.slot()] = 2;
    });
    for tick in 61..=180 {
        county.step_scavengers(&game.world, at.pos(), tick);
    }
    assert!(county.opened_cache_ids.contains(&crate_id));
    assert!(county.ammo_drop_by_id(drop_id).is_some());
    let defender = county.local_scavengers(origin).remove(0);
    assert_eq!(defender.inventory.reserve[Weapon::Pistol.slot()], 22);

    county.with_scavenger_state(id, |_, inventory| {
        inventory.reserve[Weapon::Pistol.slot()] = 0;
    });
    for tick in 181..=300 {
        county.step_scavengers(&game.world, at.pos(), tick);
    }
    let defender = county.local_scavengers(origin).remove(0);
    assert_eq!(defender.inventory.reserve[Weapon::Pistol.slot()], 20);
    assert!(county.take_cache(drop_id).is_none());
    assert!(!county.opened_cache_ids.contains(&drop_id));
}

#[test]
fn empty_fort_defender_collects_drop_outside_open_gate_then_returns() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().unwrap().clone();
    let id = isolate_empty_fort_defender(&mut game, Vec::new());
    let post = layout.defender_posts[0].tile;
    let gate = layout.gates[0].door;
    let tile = Tile3D::new(gate.x, gate.y - 2, 0);
    assert!(!layout.contains(tile.pos()));
    let Stage::County(county) = &mut game.stage else {
        panic!("county");
    };
    county.clear_outdoor_rect(
        &game.world,
        tile.pos(),
        Position::new(gate.x, gate.y - 1),
        Some(Surface::Gravel),
    );
    let drop_id = add_pistol_drop(county, tile);
    for tick in 1..=60 {
        county.step_scavengers(&game.world, layout.center, tick);
    }
    assert_eq!(county.obstruction(gate), TileObstruction::DoorClosed);
    assert!(county.ammo_drop_by_id(drop_id).is_some());
    assert_eq!(county.toggle_door(gate), Some(true));
    for tick in 61..=420 {
        county.step_scavengers(&game.world, layout.center, tick);
    }
    let defender = county.local_scavengers(post.center()).remove(0);
    assert_eq!(defender.id, id);
    assert_eq!(defender.inventory.reserve[Weapon::Pistol.slot()], 20);
    assert!(county.ammo_drop_by_id(drop_id).is_none());
    assert!(defender.pose.position.distance(post.center()) < 0.5);
}

#[test]
fn empty_ground_defender_skips_unreachable_ammo_and_resupplies_upstairs() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().unwrap().clone();
    let upper = layout
        .caches
        .iter()
        .find(|cache| !cache.protected && cache.tile.floor == 1 && cache.loot.pistol_ammo > 0)
        .unwrap();
    let sealed = layout
        .caches
        .iter()
        .find(|cache| !cache.protected && cache.tile.y == layout.origin.y + 15)
        .unwrap();
    let id = isolate_empty_fort_defender(&mut game, vec![sealed.id, upper.id]);
    let hazards = CARDINAL_STEPS
        .into_iter()
        .map(|(dx, dy)| Tile3D::new(sealed.tile.x + dx, sealed.tile.y + dy, sealed.tile.floor))
        .collect();
    let Stage::County(county) = &mut game.stage else {
        panic!("county");
    };

    let mut went_upstairs = false;
    for tick in 1..=840 {
        county.step_scavengers_avoiding(&game.world, layout.center, tick, &hazards);
        let defender = county
            .local_scavengers(layout.player_spawn.center())
            .remove(0);
        assert_eq!(defender.id, id);
        went_upstairs |= defender.pose.floor == 1;
    }
    let defender = county
        .local_scavengers(layout.player_spawn.center())
        .remove(0);
    let post = layout.defender_posts[0].tile;
    assert!(
        went_upstairs,
        "a ground defender must climb the Keep stairs"
    );
    assert!(county.opened_cache_ids.contains(&upper.id));
    assert!(!county.opened_cache_ids.contains(&sealed.id));
    assert!(has_firearm_ammo(&defender.inventory));
    assert_eq!(defender.pose.floor, post.floor);
    assert!(defender.pose.position.distance(post.center()) < 0.5);
}

#[test]
fn empty_defender_takes_cover_then_attacks_when_gate_opens() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    let layout = game.fort_layout().unwrap().clone();
    let id = isolate_empty_fort_defender(&mut game, Vec::new());
    let north_gate = layout.gates[0].door;
    let x = layout.origin.x + 4;
    let y = layout.origin.y;
    let exposed = Tile3D::new(x, y + 4, 0);
    let threat = Tile3D::new(x, y - 3, 0);
    let Stage::County(county) = &mut game.stage else {
        panic!("county");
    };
    county.clear_outdoor_rect(
        &game.world,
        Position::new(x, y - 4),
        Position::new(x, y - 1),
        Some(crate::action::Surface::Gravel),
    );
    county
        .scavengers
        .as_mut()
        .unwrap()
        .groups
        .values_mut()
        .next()
        .unwrap()
        .roster
        .get_mut(id)
        .unwrap()
        .pose
        .position = exposed.center();
    county.update_fort_defense_context(false, &[threat]);
    let mut shooter = crate::action::Monster::new_in_world(
        MonsterId(50100),
        MonsterKind::Shooter,
        0,
        threat,
        &game.stage,
    );
    let shooter_hp = shooter.hp;
    shooter.hitstun_ticks = u8::MAX;
    let muzzle = shooter.muzzle_pos();
    let has_cover = |world: &dyn SpatialWorld, position: Vec2| {
        let (z, _, _) = resolve_actor_support(world, position, 0);
        let chest = position.extend(z + crate::action::WEAPON_MUZZLE_HEIGHT);
        let (ray, distance) = Ray3::from_points(muzzle, chest).unwrap();
        world
            .raycast_filtered(ray, distance, QueryFilter::LINE_OF_SIGHT)
            .is_some()
    };
    assert!(!has_cover(&game.stage, exposed.center()));
    game.monsters = vec![shooter];

    for _ in 0..90 {
        game.step(crate::action::ActionInput::default());
    }
    let Stage::County(county) = &mut game.stage else {
        panic!("county");
    };
    let defender = county
        .local_scavengers(layout.player_spawn.center())
        .remove(0);
    let covered = Tile3D::from_vec2(defender.pose.position, defender.pose.floor);
    assert_ne!(
        covered, exposed,
        "the defender should leave the open window sightline"
    );
    assert!(has_cover(county.as_ref(), defender.pose.position));
    assert!(layout.contains(covered.pos()));
    assert_eq!(county.obstruction(north_gate), TileObstruction::DoorClosed);
    assert_eq!(county.toggle_door(north_gate), Some(true));

    game.monsters[0].hitstun_ticks = u8::MAX;
    for _ in 0..300 {
        game.step(crate::action::ActionInput::default());
        if game.monsters[0].hp < shooter_hp {
            return;
        }
    }
    panic!("the defender should approach and hit the shooter after the gate opens");
}

#[test]
fn empty_local_county_scavenger_advances_with_axe_and_returns_home() {
    let (mut game, id, origin, _) = setup();
    let target = Tile3D::from_vec2(origin + Vec2::new(4.0, 0.0), 0);
    let mut shooter = crate::action::Monster::new_in_world(
        MonsterId(50101),
        MonsterKind::Shooter,
        0,
        target,
        &game.stage,
    );
    shooter.hitstun_ticks = u8::MAX;
    let shooter_hp = shooter.hp;
    game.monsters = vec![shooter];
    let Stage::County(county) = &mut game.stage else {
        panic!("county");
    };
    let population = county.scavengers.as_mut().unwrap();
    population.auto_activate_regions = false;
    for group in population.groups.values_mut() {
        group.roster.retain_mut(|member, human| {
            human.inventory = Inventory::new();
            human.inventory.accept_loot(CacheLoot {
                weapon: Some(Weapon::Axe),
                ..CacheLoot::default()
            });
            member == id
        });
    }

    for _ in 0..150 {
        game.step(crate::action::ActionInput::default());
        if game.monsters[0].hp < shooter_hp {
            break;
        }
    }
    assert!(
        game.monsters[0].hp < shooter_hp,
        "the county scavenger should close the gap and attack"
    );
    game.monsters.clear();
    for _ in 0..120 {
        game.step(crate::action::ActionInput::default());
    }
    let Stage::County(county) = &game.stage else {
        panic!("county");
    };
    let defender = county.local_scavengers(game.player.position).remove(0);
    assert_eq!(defender.id, id);
    assert!(defender.pose.position.distance(origin) < 0.1);
}

#[test]
fn ground_defender_responds_to_courtyard_breach_and_returns_to_post() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    // Isolate defender breach-response logic from the siege wave controller.
    game.siege = None;
    let layout = game.fort_layout().expect("fort layout").clone();
    let ox = layout.origin.x;
    let oy = layout.origin.y;
    let post0 = layout.defender_posts[0].tile; // North Gate (ox + 9, oy + 2, 0)
    let breach_tile = Tile3D::new(ox + 16, oy + 9, 0); // East Gate interior apron

    let slot0_id = {
        let Stage::County(county) = &mut game.stage else {
            panic!("county");
        };
        let region = *county
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .keys()
            .next()
            .unwrap();
        county.update_fort_defense_context(false, &[breach_tile]);
        GroupMemberId {
            group: GroupId::Scavengers(region),
            slot: 0,
        }
    };

    for _ in 0..180 {
        game.step(crate::action::ActionInput::default());
    }

    let moved_pos = {
        let Stage::County(county) = &game.stage else {
            panic!("county");
        };
        county
            .local_scavengers(layout.player_spawn.center())
            .into_iter()
            .find(|p| p.id == slot0_id)
            .expect("slot 0")
            .pose
            .position
    };
    assert!(
        moved_pos.distance(breach_tile.center())
            < post0.center().distance(breach_tile.center()) - 2.0,
        "ground defender should reposition toward interior breach: start={:?} moved={:?} breach={:?}",
        post0.center(),
        moved_pos,
        breach_tile.center()
    );

    // Clearing the breach returns slot 0 to its assigned North Gate post.
    if let Stage::County(county) = &mut game.stage {
        county.update_fort_defense_context(false, &[]);
    }
    for _ in 0..300 {
        game.step(crate::action::ActionInput::default());
    }
    let returned_pos = {
        let Stage::County(county) = &game.stage else {
            panic!("county");
        };
        county
            .local_scavengers(layout.player_spawn.center())
            .into_iter()
            .find(|p| p.id == slot0_id)
            .expect("slot 0")
            .pose
            .position
    };
    assert!(
        returned_pos.distance(post0.center()) <= 0.5,
        "ground defender should return to post after breach clears: pos={:?} post={:?}",
        returned_pos,
        post0.center()
    );
}

#[test]
fn scavenger_rocket_launcher_holds_fire_through_intact_window_until_broken() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    game.siege = None;
    let layout = game.fort_layout().expect("fort layout").clone();
    let ox = layout.origin.x;
    let oy = layout.origin.y;

    // North curtain wall has an intact Window at (ox + 4, oy, 0).
    let window_tile = Tile3D::new(ox + 4, oy, 0);
    assert_eq!(
        game.spatial_cell(window_tile).unwrap().kind,
        crate::action::TileKind::Window
    );

    // Clear a narrow outdoor sightline strip north of the window and park player safely inside Keep.
    let shooter_tile = Tile3D::new(ox + 4, oy + 4, 0);
    let target_tile = Tile3D::new(ox + 4, oy - 3, 0);
    let slot0_id = {
        let Stage::County(county) = &mut game.stage else {
            panic!("county");
        };
        county.clear_outdoor_rect(
            &game.world,
            Position::new(ox + 4, oy - 4),
            Position::new(ox + 4, oy - 1),
            Some(crate::action::Surface::Gravel),
        );
        let pop = county.scavengers.as_mut().unwrap();
        let region = *pop.groups.keys().next().unwrap();
        let id = GroupMemberId {
            group: GroupId::Scavengers(region),
            slot: 0,
        };
        pop.detailed.clear();
        pop.detailed.insert(id);
        let human = pop
            .groups
            .get_mut(&region)
            .unwrap()
            .roster
            .get_mut(id)
            .unwrap();
        human.pose.position = shooter_tile.center();
        human.pose.floor = 0;
        human.pose.facing = Vec2::new(0.0, -1.0);
        human.inventory = Inventory::new();
        human.inventory.owned_mask = Weapon::RocketLauncher.bit();
        human.inventory.equipped = Some(Weapon::RocketLauncher);
        human.inventory.mag[Weapon::RocketLauncher.slot()] = 1;
        human.inventory.reserve[Weapon::RocketLauncher.slot()] = 3;
        id
    };

    let safe_player = Tile3D::new(ox + 10, oy + 10, 0);
    game.player.position = safe_player.center();
    game.player.floor = 0;
    let (pz, _, _) = crate::action::resolve_actor_support(&game.stage, game.player.position, 0);
    game.player_body.position = game.player.position.extend(pz);

    let mut target = crate::action::Monster::new_in_world(
        MonsterId(50010),
        MonsterKind::Shambler,
        0,
        target_tile,
        &game.stage,
    );
    target.hp = 10;
    game.monsters = vec![target];
    game.projectiles.clear();
    game.events.clear();

    // Intact window glass blocks ProjectileKind::Rocket (QueryFilter::DEFAULT), so scavenger must hold fire.
    game.step_scavenger_combat();
    assert!(
        game.projectiles.is_empty(),
        "scavenger holding RocketLauncher must not fire through an intact Window"
    );
    assert!(
        !game.events.iter().any(|e| matches!(
            e,
            ActionEvent::ScavengerShot { id, .. } if *id == slot0_id
        )),
        "expected no ScavengerShot through intact Window"
    );

    // Break the window to BrokenWindow -> rocket path is now clear and scavenger fires!
    let dmg = game
        .stage
        .damage_tile(window_tile, crate::action::DamageKind::Axe);
    assert!(dmg.is_some_and(|r| r.destroyed));
    assert_eq!(
        game.spatial_cell(window_tile).unwrap().kind,
        crate::action::TileKind::BrokenWindow
    );

    game.events.clear();
    game.step_scavenger_combat();
    assert!(
        game.projectiles
            .iter()
            .any(|p| p.kind == crate::action::ProjectileKind::Rocket),
        "scavenger holding RocketLauncher must fire once the Window is broken"
    );
    assert!(
        game.events.iter().any(|e| matches!(
            e,
            ActionEvent::ScavengerShot {
                id,
                weapon: Weapon::RocketLauncher,
                ..
            } if *id == slot0_id
        )),
        "expected ScavengerShot with RocketLauncher through BrokenWindow"
    );
}

#[test]
fn fort_defenders_remain_detailed_and_fight_when_player_is_over_60_tiles_away() {
    let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
    game.siege = None;
    let layout = game.fort_layout().expect("fort layout").clone();
    let ox = layout.origin.x;
    let oy = layout.origin.y;

    // Move player > 60 tiles away from the fort (beyond DETAIL_EXIT_DISTANCE = 52, inside active window).
    let distant_player = Tile3D::new(layout.center.x + 68, layout.center.y, 0);
    assert!(
        game.teleport(distant_player).is_some(),
        "teleport player >60 tiles from fort"
    );
    assert!(
        game.player
            .position
            .distance(Tile3D::from_pos(layout.center, 0).center())
            > 60.0,
        "player must be >60 tiles away from fort center"
    );

    // Step ticks so Population::select_detailed evaluates at the distant player focus.
    for _ in 0..5 {
        game.step(crate::action::ActionInput::default());
    }

    if let Stage::County(county) = &game.stage {
        let pop = county.scavengers.as_ref().unwrap();
        assert_eq!(
            pop.detailed.len(),
            6,
            "all 6 living fort defenders must remain detailed regardless of player distance"
        );
        assert_eq!(
            county.local_scavengers(game.player.position).len(),
            6,
            "all 6 fort defenders must remain active in local_scavengers when player is >60 tiles away"
        );
    }

    // Place a Shambler inside the North courtyard in clear view of North Gate & F1 North Overlook defenders.
    let courtyard_tile = Tile3D::new(ox + 9, oy + 1, 0);
    let mut intruder = crate::action::Monster::new_in_world(
        MonsterId(50020),
        MonsterKind::Shambler,
        0,
        courtyard_tile,
        &game.stage,
    );
    intruder.hp = 10;
    game.monsters = vec![intruder];

    let mut shot_seen = false;
    for _ in 0..10 {
        game.step(crate::action::ActionInput::default());
        if game
            .events()
            .iter()
            .any(|e| matches!(e, ActionEvent::ScavengerShot { .. }))
        {
            shot_seen = true;
        }
    }

    assert!(
        shot_seen,
        "fort defenders must keep firing at threats even when player is >60 tiles away"
    );
    assert!(
        game.monsters.is_empty() || game.monsters[0].hp < 10,
        "intruder must take damage from fort defenders while player is >60 tiles away"
    );
}

#[test]
fn scavenger_retains_medkit_above_threshold_and_heals_at_or_below_three() {
    let (mut game, id, pos, _) = setup();
    game.monsters.clear();

    for light_hp in [5_u8, 4] {
        let Stage::County(county) = &mut game.stage else {
            unreachable!()
        };
        county.with_scavenger_state(id, |hp, inv| {
            *hp = light_hp;
            *inv = Inventory::new();
            inv.medkits = 1;
        });
        game.events.clear();
        game.noises.clear();
        game.step_scavenger_combat();
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        let person = county
            .local_scavengers(pos)
            .into_iter()
            .find(|p| p.id == id)
            .unwrap();
        assert_eq!(
            person.hp, light_hp,
            "scavenger at hp {light_hp} must not waste a medkit"
        );
        assert_eq!(person.inventory.medkits, 1);
        assert!(!game.events.iter().any(|e| matches!(
            e,
            ActionEvent::ScavengerCue {
                id: source,
                kind: crate::action::ScavengerCueKind::Heal,
                ..
            } if *source == id
        )));
    }

    let Stage::County(county) = &mut game.stage else {
        unreachable!()
    };
    county.with_scavenger_state(id, |hp, inv| {
        *hp = 3;
        inv.medkits = 1;
    });
    game.events.clear();
    game.step_scavenger_combat();
    let Stage::County(county) = &game.stage else {
        unreachable!()
    };
    let person = county
        .local_scavengers(pos)
        .into_iter()
        .find(|p| p.id == id)
        .unwrap();
    assert_eq!(person.hp, 6);
    assert_eq!(person.inventory.medkits, 0);
    assert!(game.events.iter().any(|e| matches!(
        e,
        ActionEvent::ScavengerCue {
            id: source,
            kind: crate::action::ScavengerCueKind::Heal,
            ..
        } if *source == id
    )));
}

#[test]
fn county_scavengers_spawn_with_medkit_and_heal_quietly_offscreen_at_base() {
    let mut game = ActionGame::county(42);
    let (region, id, home) = {
        let Stage::County(county) = &game.stage else {
            unreachable!()
        };
        let (&region, group) = county
            .scavengers
            .as_ref()
            .unwrap()
            .groups
            .iter()
            .next()
            .unwrap();
        for (member_id, human) in group.roster.iter() {
            assert_eq!(
                human.inventory.medkits, 1,
                "every county scavenger {member_id:?} must spawn with 1 medkit"
            );
        }
        let (id, _) = group.roster.iter().next().unwrap();
        (region, id, group.home.shelter_slots[0])
    };

    // Move the player far away so the group is offscreen and not detailed.
    let far = Tile3D::new(home.x + 120, home.y, 0);
    assert!(game.teleport(far).is_some());
    {
        let Stage::County(county) = &mut game.stage else {
            unreachable!()
        };
        county.with_scavenger_state(id, |hp, inv| {
            *hp = 2;
            inv.medkits = 1;
            inv.medkit_cooldown = 0;
        });
        let pop = county.scavengers.as_mut().unwrap();
        pop.detailed.remove(&id);
        let group = pop.groups.get_mut(&region).unwrap();
        let human = group.roster.get_mut(id).unwrap();
        human.pose.position = home.center();
        human.pose.floor = home.floor;
    }

    game.events.clear();
    game.noises.clear();
    game.step(crate::action::ActionInput::default());

    let Stage::County(county) = &game.stage else {
        unreachable!()
    };
    let human = county
        .scavengers
        .as_ref()
        .unwrap()
        .groups
        .get(&region)
        .unwrap()
        .roster
        .iter()
        .find(|(m, _)| *m == id)
        .unwrap()
        .1;
    assert_eq!(human.hp, 5);
    assert_eq!(human.inventory.medkits, 0);
    assert!(!game.events.iter().any(|e| matches!(
        e,
        ActionEvent::ScavengerCue {
            kind: crate::action::ScavengerCueKind::Heal,
            ..
        } | ActionEvent::Healed { .. }
    )));
    assert!(!game
        .noises
        .iter()
        .any(|n| matches!(n.kind, crate::action::NoiseKind::MedkitUse)));
}

#[test]
fn collector_loot_split_caps_personal_medkits_and_spills_excess_to_cargo() {
    let loot = crate::action::CacheLoot {
        medkits: 4,
        pistol_ammo: 10,
        ..Default::default()
    };
    let (take, cargo) = super::split_collector_medkits(1, loot);
    assert_eq!(take, 1);
    assert_eq!(cargo.medkits, 3);
    assert_eq!(cargo.pistol_ammo, 10);

    let (take_full, cargo_full) = super::split_collector_medkits(2, loot);
    assert_eq!(take_full, 0);
    assert_eq!(cargo_full.medkits, 4);
}
