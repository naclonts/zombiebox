use super::*;
use crate::action::{ActionEvent, ActionGame, ActionInput, Stage};

#[test]
fn scavenger_opens_a_real_door_before_crossing() {
    let mut game = ActionGame::county(42);
    let Stage::County(stage) = &game.stage else { unreachable!() };
    let home = stage.scavengers.as_ref().unwrap().groups.values().next().unwrap().home.shelter_slots[0];
    assert!(game.teleport(home).is_some());
    let mut previous = game.survivor_views();
    for _ in 0..5000 {
        game.step(ActionInput::default());
        let events: Vec<_> = game.events().iter().filter_map(|event| match event {
            ActionEvent::ScavengerDoorToggled { at, opened: true, .. } => Some(*at), _ => None,
        }).collect();
        if let Some(door) = events.first().copied() {
            let Stage::County(stage) = &game.stage else { unreachable!() };
            assert_ne!(stage.obstruction(door), TileObstruction::DoorClosed);
            let current = game.survivor_views();
            assert!(current.iter().any(|actor| previous.iter().any(|before| before.id == actor.id
                && before.pose.position == actor.pose.position
                && actor.pose.floor == door.floor
                && actor.pose.position.distance(door.center()) <= 1.5)), "opener should wait while door opens");
            return;
        }
        previous = game.survivor_views();
    }
    panic!("no scavenger opened a door during seed-42 trip");
}

#[test]
fn scavenger_closes_door_after_clear_passage() {
    let mut game = ActionGame::county(42);
    let Stage::County(stage) = &game.stage else { unreachable!() };
    let home = stage.scavengers.as_ref().unwrap().groups.values().next().unwrap().home.shelter_slots[0];
    assert!(game.teleport(home).is_some());
    // Leave the squad's home doorway clear for the close interaction.
    game.player.position += Vec2::new(10.0, 10.0);
    game.player_body.position.x = game.player.position.x;
    game.player_body.position.y = game.player.position.y;
    for _ in 0..5000 {
        game.step(ActionInput::default());
        if game.events().iter().any(|event| matches!(event, ActionEvent::ScavengerDoorToggled { opened: false, .. })) { return; }
    }
    panic!("no scavenger closed a door after clearing it");
}
