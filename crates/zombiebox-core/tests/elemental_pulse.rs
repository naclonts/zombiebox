use zombiebox_core::{
    ActionEvent, ActionGame, ActionInput, BuildingKind, ELEMENT_MAX_ACTIVE_CELLS,
    ELEMENT_MAX_VALUE, ElementSample, ROCKET_HEAT_PULSE, Tile3D, Vec2, Weapon, heat_cooling_step,
};

#[test]
fn elemental_field_cancels_cools_is_floor_scoped_and_bounds_capacity() {
    let seed = (0..1000)
        .find(|&seed| {
            matches!(
                zombiebox_core::sample_county_environment(seed, 0).weather,
                zombiebox_core::WeatherKind::Sunny
                    | zombiebox_core::WeatherKind::PartlyCloudy
                    | zombiebox_core::WeatherKind::Fog
            )
        })
        .unwrap();
    let mut game = ActionGame::new(seed);
    assert!(!game.rain_active());
    let tile = Tile3D::new(10_000, -3, 0);
    let upper = Tile3D::new(10_000, -3, 1);
    let reverse_order = Tile3D::new(10_001, -3, 0);

    assert!(game.deposit_heat(reverse_order, 5));
    assert!(game.deposit_water(reverse_order, 7));
    assert_eq!(
        game.element_sample(reverse_order),
        ElementSample {
            heat: 0,
            wetness: 2
        }
    );

    assert!(game.deposit_water(tile, 7));
    assert!(game.deposit_heat(tile, 5));
    assert_eq!(
        game.element_sample(tile),
        ElementSample {
            heat: 0,
            wetness: 2
        }
    );
    assert_eq!(game.element_sample(upper), ElementSample::default());

    assert!(game.deposit_heat(upper, 9));
    assert_eq!(game.element_sample(upper).heat, 9);
    assert!(game.deposit_heat(tile, ELEMENT_MAX_VALUE));
    assert_eq!(game.element_sample(tile).heat, ELEMENT_MAX_VALUE - 2);

    let puddle = Tile3D::new(10_002, -3, 0);
    assert!(game.deposit_heat(puddle, 4));
    assert!(game.deposit_water(puddle, 7));
    assert_eq!(
        game.element_sample(puddle),
        ElementSample {
            heat: 0,
            wetness: 3
        }
    );
    assert!(game.deposit_water(puddle, u16::MAX));
    assert_eq!(game.element_sample(puddle).wetness, ELEMENT_MAX_VALUE);

    // Advance one relaxation pulse on the synthetic field entries.
    for _ in 0..6 {
        game.step(ActionInput::default());
    }
    let initial_tile_heat = ELEMENT_MAX_VALUE - 2;
    assert_eq!(
        game.element_sample(tile).heat,
        initial_tile_heat - heat_cooling_step(initial_tile_heat)
    );
    assert_eq!(game.element_sample(tile).wetness, 0);
    assert_eq!(game.element_sample(upper).heat, 9);
    assert_eq!(game.element_sample(puddle).wetness, ELEMENT_MAX_VALUE - 1);
    let active = game.player_tile();
    assert!(game.deposit_heat(active, 1));

    // Capacity overflow deterministically refuses a new key while existing keys remain writable.
    for i in 0..ELEMENT_MAX_ACTIVE_CELLS {
        let pos = Tile3D::new(1000 + i as i32, 0, 0);
        let _ = game.deposit_heat(pos, 1);
    }
    let overflow = Tile3D::new(-100_000, 100_000, 0);
    assert!(!game.deposit_heat(overflow, 1));
    assert_eq!(game.element_sample(overflow), ElementSample::default());
    assert!(game.deposit_heat(tile, 1));
    // Once a loaded nonzero entry relaxes to ambient, its slot is available again.
    for _ in 0..6 {
        game.step(ActionInput::default());
    }
    assert!(game.deposit_heat(overflow, 1));
}

#[test]
fn rocket_blast_event_deposits_heat_on_its_center_tile_and_floor() {
    let mut game = ActionGame::county(42);
    let world = game.world().clone();
    let sites = world.sites().expect("county sites");

    // Collect the authored launcher from the county's military/police cache.
    let mut got_rocket = game.inventory().has_weapon(Weapon::RocketLauncher);
    if !got_rocket {
        for building in &sites.buildings {
            if matches!(
                building.kind,
                BuildingKind::ArmyBase | BuildingKind::Precinct
            ) {
                let _ = game.teleport(Tile3D::from_pos(building.entry, 0));
                if let Some(cache) = game
                    .caches()
                    .iter()
                    .find(|cache| {
                        !cache.opened && cache.loot.weapon == Some(Weapon::RocketLauncher)
                    })
                    .copied()
                {
                    assert!(game.teleport(cache.pos).is_some());
                    game.step(ActionInput {
                        interact: true,
                        ..ActionInput::default()
                    });
                    got_rocket = game.inventory().has_weapon(Weapon::RocketLauncher);
                    if got_rocket {
                        break;
                    }
                }
            }
        }
    }
    assert!(got_rocket, "seed 42 should provide a rocket launcher cache");

    // Fire across open ground; the normal projectile path emits the blast event.
    let aim = Vec2::new(1.0, 0.0);
    game.step(ActionInput {
        select_weapon: Some(Weapon::RocketLauncher),
        aim: Some(aim),
        ..ActionInput::default()
    });
    game.step(ActionInput {
        aim: Some(aim),
        fire: true,
        ..ActionInput::default()
    });
    let mut blast = None;
    for _ in 0..240 {
        if let Some(found) = game.events().iter().find_map(|event| match *event {
            ActionEvent::RocketBlast { at, floor, .. } => Some((at, floor)),
            _ => None,
        }) {
            blast = Some(found);
            break;
        }
        game.step(ActionInput::default());
    }
    let (at, floor) = blast.expect("rocket should detonate through ActionGame delivery");
    let center = Tile3D::from_vec2(at.xy(), floor);
    assert_eq!(game.element_sample(center).heat, ROCKET_HEAT_PULSE);
    assert_eq!(
        game.element_sample(Tile3D::new(center.x, center.y, floor.saturating_add(1)))
            .heat,
        0
    );
}
