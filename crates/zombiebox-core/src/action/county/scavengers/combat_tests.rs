use super::*;
use crate::action::{ActionEvent, ActionGame, MonsterId, MonsterKind, Stage};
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
