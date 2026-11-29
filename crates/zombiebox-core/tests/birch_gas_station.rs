use zombiebox_core::{ActionGame, ActionInput, PropId};

#[test]
fn birch_station_has_catalog_props_real_shelter_and_operable_indoor_sprinkler() {
    let mut game = ActionGame::residential(42);
    assert!(game.rain_active());
    let pumps: Vec<_> = game
        .prop_anchors()
        .iter()
        .filter(|anchor| anchor.id == PropId::FuelPump)
        .copied()
        .collect();
    assert_eq!(pumps.len(), 2);
    assert_eq!(
        game.prop_anchors()
            .iter()
            .filter(|a| a.id == PropId::FuelPylon)
            .count(),
        1
    );
    for pump in &pumps {
        assert!(
            !game.rain_exposed(pump.tile),
            "pump should sit under the canopy"
        );
    }
    assert!(
        game.buildings()
            .iter()
            .any(|b| b.name == "Birch Street Fuel")
    );
    assert!(
        game.buildings()
            .iter()
            .any(|b| b.name == "Birch Street Fuel Service")
    );

    let route = game.sprinkler_tiles();
    assert!(route.len() >= 4);
    for tile in route.iter().take(4) {
        assert!(
            game.tile_render_info(tile.pos(), tile.floor)
                .unwrap()
                .indoor
        );
    }
    assert!(!game.sprinkler_active());
    game.toggle_sprinkler();
    assert!(game.sprinkler_active());
    for _ in 0..6 {
        game.step(ActionInput::default());
    }
    assert!(
        route
            .iter()
            .take(4)
            .any(|tile| game.element_sample(*tile).wetness > 0)
    );
    game.toggle_sprinkler();
    assert!(!game.sprinkler_active());
}
