use zombiebox_core::{ActionGame, ActionInput, DamageKind, PropId, Weapon};

#[test]
fn rain_trial_compares_crates_and_tracks_roof_collapse() {
    let (mut game, trial) = ActionGame::rain_trial(42).unwrap();
    let slot = Weapon::Flamethrower.slot();
    assert_eq!(game.inventory().equipped, Some(Weapon::Flamethrower));
    assert_eq!(game.inventory().mag[slot], 10);
    assert_eq!(game.inventory().reserve[slot], 90);
    for tile in [trial.sheltered, trial.exposed] {
        assert_eq!(game.prop_anchor_at(tile).unwrap().id, PropId::Crate);
    }
    assert!(!game.deposit_rain(trial.sheltered, 20));
    assert!(game.deposit_rain(trial.exposed, 20));
    assert_eq!(game.element_sample(trial.sheltered).wetness, 0);
    assert_eq!(game.element_sample(trial.exposed).wetness, 20);
    game.step(ActionInput {
        reload: true,
        ..ActionInput::default()
    });
    for _ in 0..90 {
        game.step(ActionInput::default());
    }
    assert_eq!(game.inventory().mag[slot], 100);
    assert_eq!(game.inventory().reserve[slot], 0);
    let result = game
        .damage_tile(trial.support, DamageKind::RocketBlast)
        .unwrap();
    assert!(result.destroyed && result.collapsed_cells > 0, "{result:?}");
    assert!(game.deposit_rain(trial.sheltered, 20));
    assert_eq!(game.element_sample(trial.sheltered).wetness, 20);
}
