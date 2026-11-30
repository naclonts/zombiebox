use zombiebox_core::{
    ActionGame, Ground, LandmarkKind, MoveParams, Position, SpatialWorld, SupportId, Surface,
    Tile3D, Vec2, World, select_grounded_support,
};

fn terrain_slope(world: &World, p: Position) -> f32 {
    let sample = world
        .terrain_at(Vec2::new(p.x as f32, p.y as f32))
        .expect("in-world terrain sample");
    sample.normal.xy().length() / sample.normal.z.max(1e-6)
}

fn terrain_support(game: &ActionGame, p: Position) -> Vec<zombiebox_core::SupportSurface> {
    let mut supports = Vec::new();
    game.spatial()
        .supports_at(Vec2::new(p.x as f32, p.y as f32), &mut supports);
    supports
}

#[test]
fn gentle_snow_at_seed_42_pass_is_walkable_but_steep_mountain_is_not() {
    let world = World::new(42);
    let pass = world
        .landmarks()
        .iter()
        .find(|landmark| landmark.kind == LandmarkKind::Mountain)
        .expect("seed 42 has a mountain pass")
        .entrance;

    let mut gentle = None;
    let mut steep = None;
    for dy in -32..=32 {
        for dx in -32..=32 {
            let p = Position::new(pass.x + dx, pass.y + dy);
            if world
                .tile_at(p)
                .is_none_or(|tile| tile.ground != Ground::Mountain)
            {
                continue;
            }
            let slope = terrain_slope(&world, p);
            if slope <= 0.25 {
                gentle = Some(p);
            } else if slope >= 2.0 {
                steep = Some(p);
            }
        }
    }
    let gentle = gentle.expect("mountain pass has nearly-flat snow");
    let steep = steep.expect("mountain pass has a steep face");

    let game = ActionGame::county(42);
    let params = MoveParams::default();

    let supports = terrain_support(&game, gentle);
    let snow = supports
        .iter()
        .find(|s| s.id == SupportId::Terrain)
        .expect("gentle mountain has terrain support");
    assert_eq!(snow.surface, Surface::Mountain);
    assert!(snow.walkable, "gentle mountain terrain should be walkable");
    assert!(
        select_grounded_support(
            &supports,
            snow.z,
            Some(SupportId::Terrain),
            params.max_step_up,
            params.max_step_down,
            params.max_walkable_slope,
            true,
        )
        .is_some(),
        "the survivor should be able to stand on gentle snow"
    );

    let supports = terrain_support(&game, steep);
    let cliff = supports
        .iter()
        .find(|s| s.id == SupportId::Terrain)
        .expect("steep mountain has terrain support");
    assert!(
        select_grounded_support(
            &supports,
            cliff.z,
            Some(SupportId::Terrain),
            params.max_step_up,
            params.max_step_down,
            params.max_walkable_slope,
            true,
        )
        .is_none(),
        "steep mountain faces should still block movement"
    );

    let mut game = game;
    let snow_tile = Tile3D::from_pos(gentle, 0);
    assert_eq!(
        game.teleport(snow_tile),
        Some(snow_tile),
        "atlas/deploy teleport should accept gentle snow"
    );
}
