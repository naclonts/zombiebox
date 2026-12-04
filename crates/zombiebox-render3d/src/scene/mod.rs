pub mod cache;
pub mod snapshot;

use std::collections::HashMap;
use zombiebox_core::spatial::SpatialWorld;

use zombiebox_core::{
    ActionEvent, ActionGame, ActionMode, BuildingId, BuildingInfo, MonsterView, Position, Tile3D,
    TileKind, VISIBILITY_RANGE, Vec2 as SimVec2, Vec3 as SimVec3,
};

use crate::camera::CameraFrame;
use crate::coords::{ChunkCoord, render_to_sim_point};

pub use cache::{
    CacheSyncMode, CacheSyncResult, CachedChunk, DirtyChunkDelta, SceneCache, halo_affected_chunks,
};
pub use snapshot::{
    BlastSnapshot, BlastSnapshotKind, BuildingCutawayState, BuildingSnapshot, CHUNK_HALO_LEN,
    CHUNK_HALO_SIDE, CacheSnapshot, ChunkSnapshot, ChunkTerrainSnapshot,
    DEFAULT_VISIBILITY_HALF_EXTENT, DynamicSceneState, FlashSnapshot, FloorCellSnapshot,
    FrameSnapshot, HeatedTileSnapshot, LightSnapshot, LocalVisibilityGrid, MAX_SNAPSHOT_FLOORS,
    PlayerSnapshot, TileSnapshot, VisibilityCell, build_chunk_snapshot,
    compute_chunk_fingerprint_from_game, hash_chunk_static_state,
};

pub const CUTAWAY_FADE_S: f32 = 0.16;

const ACTOR_CHEST_HEIGHT: f32 = 0.55;
const ACTOR_HEAD_HEIGHT: f32 = 0.85;
const ACTOR_SHOULDER_OFFSET: f32 = 0.20;

/// Unified 3D geometric line-of-sight check from the player's eye to a world point,
/// capped at [`VISIBILITY_RANGE`] and shared across all camera modes.
pub(crate) fn point_has_line_of_sight(game: &ActionGame, point: SimVec3) -> bool {
    let viewer = game.player_eye_position();
    let horiz = point.xy() - viewer.xy();
    if horiz.length_squared() > VISIBILITY_RANGE * VISIBILITY_RANGE {
        return false;
    }
    game.has_line_of_sight_to_point(point)
}

/// Unified 3D geometric line-of-sight check for an actor standing at `foot` (`+z` up).
///
/// Samples torso, head, and left/right shoulder offsets in priority order so narrow
/// window jambs, Keep embrasure piers, or thin birch tree trunks do not falsely hide
/// a visibly peeking actor while solid walls, closed doors, and floor slabs still occlude.
pub(crate) fn actor_has_line_of_sight(game: &ActionGame, foot: SimVec3) -> bool {
    let viewer = game.player_eye_position();
    let horiz = foot.xy() - viewer.xy();
    let horiz_sq = horiz.length_squared();
    if horiz_sq > VISIBILITY_RANGE * VISIBILITY_RANGE {
        return false;
    }

    let chest = foot.with_z(foot.z + ACTOR_CHEST_HEIGHT);
    if game.has_line_of_sight_to_point(chest) {
        return true;
    }

    let head = foot.with_z(foot.z + ACTOR_HEAD_HEIGHT);
    if game.has_line_of_sight_to_point(head) {
        return true;
    }

    if horiz_sq > 1e-6 {
        let inv_len = horiz_sq.sqrt().recip();
        let perp = SimVec2::new(-horiz.y * inv_len, horiz.x * inv_len) * ACTOR_SHOULDER_OFFSET;
        let left_shoulder = SimVec3::new(chest.x + perp.x, chest.y + perp.y, chest.z);
        if game.has_line_of_sight_to_point(left_shoulder) {
            return true;
        }
        let right_shoulder = SimVec3::new(chest.x - perp.x, chest.y - perp.y, chest.z);
        if game.has_line_of_sight_to_point(right_shoulder) {
            return true;
        }
    }

    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneConfig {
    pub active_chunk_radius: i32,
    pub clamp_to_world_bounds: bool,
    pub sync_mode: CacheSyncMode,
    pub visibility_half_extent: i32,
}

impl Default for SceneConfig {
    fn default() -> Self {
        Self {
            active_chunk_radius: 3,
            clamp_to_world_bounds: false,
            sync_mode: CacheSyncMode::VerifyWindow,
            visibility_half_extent: DEFAULT_VISIBILITY_HALF_EXTENT,
        }
    }
}

#[derive(Debug)]
pub struct SceneManager {
    config: SceneConfig,
    cache: SceneCache,
    last_world_identity: Option<(ActionMode, u64)>,
    last_observed_tick: Option<u64>,
    last_prop_revision: Option<u64>,
    static_prop_owners: HashMap<u64, ChunkCoord>,
    pending_events: Vec<ActionEvent>,
    cutaways: HashMap<BuildingId, f32>,
    snap_cutaways_next_frame: bool,
    rain_cache: Option<(
        (ActionMode, u64, Tile3D, u64),
        Vec<(Tile3D, zombiebox_core::Vec3)>,
    )>,
}

impl Default for SceneManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneManager {
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(SceneConfig::default())
    }

    #[must_use]
    pub fn with_config(config: SceneConfig) -> Self {
        let cache = SceneCache::new(
            config.active_chunk_radius,
            config.clamp_to_world_bounds,
            config.sync_mode,
        );
        Self {
            config,
            cache,
            last_world_identity: None,
            last_observed_tick: None,
            last_prop_revision: None,
            static_prop_owners: HashMap::new(),
            pending_events: Vec::new(),
            cutaways: HashMap::new(),
            snap_cutaways_next_frame: true,
            rain_cache: None,
        }
    }

    #[must_use]
    pub const fn cache(&self) -> &SceneCache {
        &self.cache
    }

    pub fn cache_mut(&mut self) -> &mut SceneCache {
        &mut self.cache
    }

    pub fn reset(&mut self) {
        self.cache.clear();
        self.pending_events.clear();
        self.cutaways.clear();
        self.last_world_identity = None;
        self.last_observed_tick = None;
        self.last_prop_revision = None;
        self.static_prop_owners.clear();
        self.snap_cutaways_next_frame = true;
        self.rain_cache = None;
    }

    pub fn notify_teleport(&mut self) {
        self.cutaways.clear();
        self.snap_cutaways_next_frame = true;
    }

    pub fn observe_tick(&mut self, game: &ActionGame) -> bool {
        let tick = game.tick_count();
        let world_id = (game.mode(), game.seed());

        if self
            .last_world_identity
            .is_some_and(|prev| prev != world_id)
            || self
                .last_observed_tick
                .is_some_and(|prev| tick < prev || (tick == 0 && prev > 0))
        {
            self.reset();
        }

        // Static prop mutations have their own revision: a fixture can be
        // inserted for a reference scene without advancing simulation time,
        // and destroyed props must disappear in EventDriven mode.  Compare
        // owner chunks rather than invalidating halo duplicates.
        if self.last_prop_revision != Some(game.prop_revision()) {
            let owners: HashMap<_, _> = game
                .prop_views()
                .into_iter()
                .filter(|prop| prop.id.def().loot.is_none())
                .map(|prop| {
                    (
                        prop.anchor_uid,
                        ChunkCoord::from_pos(prop.anchor.tile.pos()),
                    )
                })
                .collect();
            // Initial cache construction already dirties every active chunk;
            // only later mutations need an EventDriven invalidation.
            if self.last_prop_revision.is_some() {
                for (uid, owner) in &self.static_prop_owners {
                    if owners.get(uid) == Some(owner) {
                        continue;
                    }
                    self.cache.invalidate_chunk(*owner);
                }
                for (uid, owner) in &owners {
                    if self.static_prop_owners.get(uid) == Some(owner) {
                        continue;
                    }
                    self.cache.invalidate_chunk(*owner);
                }
            }
            self.static_prop_owners = owners;
            self.last_prop_revision = Some(game.prop_revision());
        }

        if self.last_observed_tick == Some(tick) {
            return false;
        }

        for ev in game.events() {
            self.pending_events.push(*ev);
            match ev {
                ActionEvent::DoorToggled { at, .. }
                | ActionEvent::ScavengerDoorToggled { at, .. }
                | ActionEvent::MaterialHit { at, .. }
                | ActionEvent::StructuralCollapse { at, .. } => {
                    self.cache.invalidate_tile3d_with_halo(*at);
                }
                _ => {}
            }
        }

        self.last_world_identity = Some(world_id);
        self.last_observed_tick = Some(tick);
        true
    }

    #[must_use]
    pub fn prepare(&mut self, game: &ActionGame, camera: &CameraFrame, dt: f32) -> FrameSnapshot {
        self.prepare_filtering_monsters(game, camera, dt, |_| true)
    }

    /// The presentation can skip visibility rays for actors it cannot draw.
    pub(crate) fn prepare_filtering_monsters(
        &mut self,
        game: &ActionGame,
        camera: &CameraFrame,
        dt: f32,
        can_render: impl Fn(&MonsterView) -> bool,
    ) -> FrameSnapshot {
        let focus_sim = render_to_sim_point(camera.focus);
        let focus_pos = Position::new(focus_sim.x.round() as i32, focus_sim.y.round() as i32);
        self.prepare_at_focus_filtering_monsters(game, focus_pos, dt, can_render)
    }

    #[must_use]
    pub fn prepare_at_focus(
        &mut self,
        game: &ActionGame,
        focus_pos: Position,
        dt: f32,
    ) -> FrameSnapshot {
        self.prepare_at_focus_filtering_monsters(game, focus_pos, dt, |_| true)
    }

    fn prepare_at_focus_filtering_monsters(
        &mut self,
        game: &ActionGame,
        focus_pos: Position,
        dt: f32,
        can_render: impl Fn(&MonsterView) -> bool,
    ) -> FrameSnapshot {
        let _ = self.observe_tick(game);
        let tick = game.tick_count();
        let focus_chunk = ChunkCoord::from_pos(focus_pos);

        let sync = self.cache.sync_window(game, focus_chunk);

        // Build local visibility grid
        let half = self.config.visibility_half_extent;
        let side = (half * 2 + 1) as usize;
        let origin = Position::new(focus_pos.x - half, focus_pos.y - half);
        let floor_count = game.window_max_floors().min(MAX_SNAPSHOT_FLOORS as u8);

        let local_visibility = LocalVisibilityGrid {
            origin,
            side,
            floor_count,
            cells: game
                .tile_visibility_grid(origin, side, floor_count)
                .into_iter()
                .map(|visibility| VisibilityCell { visibility })
                .collect(),
        };

        let ps = game.player_render_state();
        let player_pos = ps.pose.position;
        let player_tile = game.player_tile().pos();
        let floor = ps.pose.floor;
        let player_building_id = game
            .tile_render_info(player_tile, floor)
            .map_or(0, |ti| ti.building_id);

        // Cutaways
        let active_buildings = game.buildings();
        if self.cutaways.len() > 128 {
            self.cutaways.retain(|id, _| {
                active_buildings
                    .iter()
                    .any(|b| (0..b.effective_wing_count()).any(|i| b.cutaway_slot(i) == *id))
            });
        }

        let mut building_cutaways = Vec::with_capacity(active_buildings.len());
        let dt_clamped = dt.clamp(0.0, 0.1);
        let mut nearby_openings = Vec::new();
        for dy in -2..=2 {
            for dx in -2..=2 {
                if let Some(tile) = game
                    .tile_render_info(Position::new(player_tile.x + dx, player_tile.y + dy), floor)
                    && matches!(
                        tile.kind,
                        TileKind::Window
                            | TileKind::BrokenWindow
                            | TileKind::Door { .. }
                            | TileKind::GarageDoor { .. }
                    )
                {
                    nearby_openings.push((
                        tile.building_id,
                        Position::new(player_tile.x + dx, player_tile.y + dy),
                    ));
                }
            }
        }
        for b in active_buildings {
            for wing_index in 0..b.effective_wing_count() {
                let wing = b.wing_at(wing_index);
                let slot = b.cutaway_slot(wing_index);
                let inside =
                    player_building_id == b.id && b.wing_index_at(player_tile, floor) == wing_index;
                let wants = building_wants_cutaway(
                    b,
                    wing_index,
                    player_pos,
                    floor,
                    inside,
                    &nearby_openings,
                );
                let target_openness = if wants { 1.0 } else { 0.0 };
                let current = self.cutaways.entry(slot).or_insert(target_openness);
                if self.snap_cutaways_next_frame {
                    *current = target_openness;
                } else if *current != target_openness {
                    let step = dt_clamped / CUTAWAY_FADE_S;
                    if target_openness > *current {
                        *current = (*current + step).min(1.0);
                    } else {
                        *current = (*current - step).max(0.0);
                    }
                }

                let openness = *current;
                let stipple_step = ((1.0 - openness) * 4.0).round().clamp(0.0, 4.0) as u8;
                let dither_opacity_u8 = ((1.0 - openness) * 255.0).round().clamp(0.0, 255.0) as u8;

                building_cutaways.push(BuildingCutawayState {
                    building_id: slot,
                    floors: wing.floors,
                    foundation_z: b.foundation_z,
                    player_inside: inside,
                    wants_cutaway: wants,
                    openness,
                    stipple_step,
                    dither_opacity_u8,
                });
            }
        }
        building_cutaways.sort_by_key(|c| c.building_id);

        let player = PlayerSnapshot {
            render: ps,
            foot_pos: ps.body.position,
            aim_dir3: ps.aim_dir,
            muzzle_pos3: ps.muzzle_pos,
        };

        let caches = game
            .caches()
            .iter()
            .map(|c| CacheSnapshot {
                view: *c,
                world_pos: c.world_pos,
                ground_normal: game.ground_normal_at(c.world_pos.xy(), c.pos.floor),
                visibility: local_visibility.visibility_at(c.pos),
            })
            .collect();
        let props = game.prop_views();

        let lights = game
            .light_sources()
            .iter()
            .map(|l| LightSnapshot {
                view: *l,
                position: l.position,
            })
            .collect();

        let dynamic_flashes = game
            .dynamic_flashes()
            .iter()
            .map(|f| FlashSnapshot {
                position: f.position,
                floor: f.floor,
                radius: f.radius,
                intensity: f.intensity,
                ttl_ticks: f.ttl_ticks,
            })
            .collect();

        let blasts = game
            .blasts()
            .iter()
            .map(|b| {
                let kind = match b.kind {
                    zombiebox_core::BlastKind::Rocket => BlastSnapshotKind::Rocket,
                    zombiebox_core::BlastKind::BloaterCaustic => BlastSnapshotKind::BloaterCaustic,
                };
                BlastSnapshot {
                    id: b.id,
                    kind,
                    position: b.position,
                    floor: b.floor,
                    radius: b.radius,
                    progress: b.progress,
                }
            })
            .collect();

        let rain = if game.precipitation_kind().is_some() {
            let center = game.player_tile();
            let key = (game.mode(), game.seed(), center, game.prop_revision());
            if !sync.dirty_chunks.is_empty() {
                self.rain_cache = None;
            }
            if self
                .rain_cache
                .as_ref()
                .is_none_or(|(cached, _)| *cached != key)
            {
                let positions = (-7..=7)
                    .flat_map(|y| {
                        (-7..=7).map(move |x| Tile3D::new(center.x + x, center.y + y, center.floor))
                    })
                    .filter(|tile| (tile.x + tile.y).rem_euclid(2) == 0 && game.rain_exposed(*tile))
                    .filter_map(|tile| {
                        let mut supports = Vec::new();
                        game.spatial().supports_at(tile.center(), &mut supports);
                        let z = supports
                            .iter()
                            .filter(|s| s.floor == tile.floor)
                            .map(|s| s.z)
                            .max_by(f32::total_cmp)?;
                        Some((
                            tile,
                            zombiebox_core::Vec3::new(tile.x as f32, tile.y as f32, z),
                        ))
                    })
                    .collect();
                self.rain_cache = Some((key, positions));
            }
            self.rain_cache.as_ref().unwrap().1.clone()
        } else {
            self.rain_cache = None;
            Vec::new()
        };

        let monsters = game.monster_views();
        let visible_monsters = monsters
            .iter()
            .filter(|monster| {
                can_render(monster) && actor_has_line_of_sight(game, monster.body.position)
            })
            .map(|monster| monster.id)
            .collect();
        let survivors = game.survivor_views();
        let visible_survivors = survivors
            .iter()
            .filter(|survivor| {
                actor_has_line_of_sight(game, survivor.pose.position.extend(survivor.base_z))
            })
            .map(|survivor| survivor.id)
            .collect();

        let mut heated_supports = Vec::new();
        let heated = game
            .heated_tiles(zombiebox_core::MIN_GLOW_HEAT)
            .into_iter()
            .filter_map(|(tile, heat)| {
                local_visibility.sample(tile)?;
                heated_supports.clear();
                game.spatial()
                    .supports_at(tile.center(), &mut heated_supports);
                let support = heated_supports
                    .iter()
                    .filter(|s| s.floor == tile.floor)
                    .max_by(|a, b| a.z.total_cmp(&b.z))?;
                Some(HeatedTileSnapshot {
                    tile,
                    position: SimVec3::new(tile.x as f32, tile.y as f32, support.z),
                    normal: support.normal,
                    heat,
                })
            })
            .collect();

        let dynamic = DynamicSceneState {
            sim_tick: tick,
            mode: game.mode(),
            seed: game.seed(),
            outcome: game.outcome(),
            dusk_level: game.dusk_level(),
            clear_day: game.is_county() && !game.is_rain_trial(),
            environment: game.environment(),
            district: game
                .world()
                .district_at(focus_pos)
                .unwrap_or(zombiebox_core::District::Residential),
            active_floor: floor,
            player_building_id,
            player,
            vehicles: game.vehicle_views().collect(),
            mounted_vehicle: game.mounted_vehicle(),
            monsters,
            visible_monsters,
            survivors,
            visible_survivors,
            projectiles: game.projectiles(),
            caches,
            props,
            lights,
            dynamic_flashes,
            blasts,
            burning: game
                .burning_tiles()
                .into_iter()
                .filter_map(|tile| {
                    let mut supports = Vec::new();
                    game.spatial().supports_at(tile.center(), &mut supports);
                    let z = supports
                        .iter()
                        .filter(|s| s.floor == tile.floor)
                        .map(|s| s.z)
                        .max_by(f32::total_cmp)?;
                    Some((
                        tile,
                        zombiebox_core::Vec3::new(tile.x as f32, tile.y as f32, z),
                    ))
                })
                .collect(),
            heated,
            rain,
            sprinkler: if game.sprinkler_active() {
                game.sprinkler_tiles()
                    .into_iter()
                    .filter_map(|tile| {
                        let mut supports = Vec::new();
                        game.spatial().supports_at(tile.center(), &mut supports);
                        let z = supports
                            .iter()
                            .filter(|s| s.floor == tile.floor)
                            .map(|s| s.z)
                            .max_by(f32::total_cmp)?;
                        Some((
                            tile,
                            zombiebox_core::Vec3::new(tile.x as f32, tile.y as f32, z),
                        ))
                    })
                    .collect()
            } else {
                Vec::new()
            },
            building_cutaways,
            local_visibility,
        };

        let events = std::mem::take(&mut self.pending_events);
        self.snap_cutaways_next_frame = false;

        FrameSnapshot {
            sim_tick: tick,
            focus_chunk,
            active_chunks: sync.active_chunks,
            dirty_chunks: sync.dirty_chunks,
            evicted_chunks: sync.evicted_chunks,
            dynamic,
            events,
        }
    }
}

fn building_wants_cutaway(
    b: &BuildingInfo,
    wing_index: usize,
    p: SimVec2,
    floor: u8,
    inside: bool,
    nearby_openings: &[(BuildingId, Position)],
) -> bool {
    let wing = b.wing_at(wing_index);
    if floor >= wing.floors {
        return false;
    }
    if inside {
        return true;
    }
    nearby_openings.iter().any(|&(id, pos)| {
        id == b.id
            && b.wing_index_at(pos, floor) == wing_index
            && p.distance(SimVec2::new(pos.x as f32, pos.y as f32)) <= 1.3
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{CameraMode, CameraRig, CameraTarget};
    use crate::coords::tile_local_in_chunk;
    use zombiebox_core::{ActionInput, DamageKind, InteractPrompt, MonsterView, Weapon};

    #[test]
    fn cutaways_follow_occupied_wings_and_floor_height() {
        let game = ActionGame::residential(42);
        let mut b = game.buildings()[0];
        b.x = 0;
        b.y = 0;
        b.width = 10;
        b.height = 10;
        b.floors = 6;
        b.wings[0] = zombiebox_core::WingRect::new(0, 0, 2, 9, 6);
        b.wings[1] = zombiebox_core::WingRect::new(7, 0, 9, 9, 2);
        b.wing_count = 2;
        assert!(!building_wants_cutaway(
            &b,
            0,
            SimVec2::new(5.0, 5.0),
            0,
            false,
            &[]
        ));
        assert!(!building_wants_cutaway(
            &b,
            1,
            SimVec2::new(5.0, 5.0),
            0,
            false,
            &[]
        ));
        assert!(building_wants_cutaway(
            &b,
            1,
            SimVec2::new(8.0, 5.0),
            1,
            true,
            &[]
        ));
        assert!(!building_wants_cutaway(
            &b,
            1,
            SimVec2::new(8.0, 5.0),
            2,
            false,
            &[]
        ));
        assert!(building_wants_cutaway(
            &b,
            0,
            SimVec2::new(1.0, 5.0),
            5,
            true,
            &[]
        ));
    }

    #[test]
    fn rain_cache_reuses_stable_origins_and_updates_after_roof_collapse() {
        let (mut game, trial) = ActionGame::rain_trial(42).unwrap();
        game.teleport(trial.exposed).unwrap();
        let mut scene = SceneManager::new();
        let initial = scene
            .prepare_at_focus(&game, trial.exposed.pos(), 0.0)
            .dynamic
            .rain;
        let cache_ptr = scene.rain_cache.as_ref().unwrap().1.as_ptr();
        let same = scene
            .prepare_at_focus(&game, trial.exposed.pos(), 0.0)
            .dynamic
            .rain;
        assert_eq!(initial, same);
        assert_eq!(cache_ptr, scene.rain_cache.as_ref().unwrap().1.as_ptr());
        game.damage_tile(trial.support, zombiebox_core::DamageKind::RocketBlast)
            .unwrap();
        let after = scene
            .prepare_at_focus(&game, trial.exposed.pos(), 0.0)
            .dynamic
            .rain;
        assert_ne!(
            initial, after,
            "collapsed shelter must refresh exposed rain positions"
        );
    }

    #[test]
    fn camera_only_movement_triggers_zero_rebuilds() {
        let game = ActionGame::residential(42);
        let mut manager = SceneManager::new();
        let mut rig = CameraRig::new(640, 360);
        let target = CameraTarget {
            position: game.player_body().position,
            ..Default::default()
        };

        let frame0 = rig.update(target, 0.016);
        let snap0 = manager.prepare(&game, &frame0, 0.016);
        assert!(!snap0.dirty_chunks.is_empty());

        for mode in [
            CameraMode::Isometric,
            CameraMode::Orbit,
            CameraMode::Chase,
            CameraMode::Overhead,
            CameraMode::FirstPerson,
        ] {
            rig.set_mode(mode);
            if mode == CameraMode::Orbit {
                rig.orbit_rotate(0.4, 0.1);
                rig.orbit_zoom_by(-0.2);
            }
            let cam_frame = rig.update(target, 0.016);
            let snap = manager.prepare(&game, &cam_frame, 0.016);
            assert!(
                snap.dirty_chunks.is_empty(),
                "mode {mode:?} unexpectedly rebuilt chunks"
            );
            assert!(
                snap.evicted_chunks.is_empty(),
                "mode {mode:?} unexpectedly evicted chunks"
            );
        }
    }

    #[test]
    fn door_toggle_and_wall_breach_dirty_only_affected_chunk_and_halo() {
        // 1. Birch Street interior door + wall breach
        let mut game = ActionGame::residential(42);
        let mut manager = SceneManager::new();
        let focus = game.player_tile().pos();
        let frame0 = manager.prepare_at_focus(&game, focus, 0.016);
        assert!(!frame0.dirty_chunks.is_empty());

        let (bmin, bmax) = game.block_bounds().unwrap();
        let mut interior_door = None;
        let mut interior_wall = None;
        for y in bmin.y..=bmax.y {
            for x in bmin.x..=bmax.x {
                let (lx, ly) = tile_local_in_chunk(x, y);
                if !(1..=14).contains(&lx) || !(1..=14).contains(&ly) {
                    continue;
                }
                let p = Position::new(x, y);
                if let Some(ti) = game.tile_render_info(p, 0) {
                    if interior_door.is_none() && matches!(ti.kind, TileKind::Door { .. }) {
                        interior_door = Some(Tile3D::from_pos(p, 0));
                    }
                    if interior_wall.is_none()
                        && matches!(ti.kind, TileKind::ExteriorWall | TileKind::InteriorWall)
                    {
                        interior_wall = Some(Tile3D::from_pos(p, 0));
                    }
                }
            }
        }

        let door_tile = interior_door.expect("starter block has an interior door");
        let door_chunk = ChunkCoord::from_pos(door_tile.pos());
        let before_revs: HashMap<ChunkCoord, u64> = frame0
            .active_chunks
            .iter()
            .map(|&c| (c, manager.cache().revision_of(c).unwrap()))
            .collect();

        assert!(game.toggle_door(door_tile).is_some());
        let frame_door = manager.prepare_at_focus(&game, focus, 0.016);
        assert_eq!(frame_door.dirty_chunks.len(), 1);
        assert_eq!(frame_door.dirty_chunks[0].coord, door_chunk);
        for (&c, &rev) in &before_revs {
            if c != door_chunk {
                assert_eq!(manager.cache().revision_of(c), Some(rev));
            }
        }

        let wall_tile = interior_wall.expect("starter block has an interior wall");
        let revs_before_wall: HashMap<ChunkCoord, u64> = frame_door
            .active_chunks
            .iter()
            .map(|&c| (c, manager.cache().revision_of(c).unwrap()))
            .collect();
        let dmg = game
            .damage_tile(wall_tile, DamageKind::RocketBlast)
            .expect("wall is damageable");
        assert!(dmg.damaged);
        let frame_wall = manager.prepare_at_focus(&game, focus, 0.016);
        assert!(!frame_wall.dirty_chunks.is_empty());
        let wall_chunk = ChunkCoord::from_pos(wall_tile.pos());
        assert!(
            frame_wall
                .dirty_chunks
                .iter()
                .any(|d| d.coord == wall_chunk)
        );
        for d in &frame_wall.dirty_chunks {
            assert!(
                (d.coord.cx - wall_chunk.cx).abs() <= 1 && (d.coord.cy - wall_chunk.cy).abs() <= 1
            );
        }
        for (&c, &rev) in &revs_before_wall {
            if !frame_wall.dirty_chunks.iter().any(|d| d.coord == c) {
                assert_eq!(manager.cache().revision_of(c), Some(rev));
            }
        }

        // 2. County boundary tile test (or chunk-edge door/wall)
        let mut county = ActionGame::county(42);
        let mut c_mgr = SceneManager::new();
        let c_focus = county.player_tile().pos();
        let c_frame0 = c_mgr.prepare_at_focus(&county, c_focus, 0.016);

        let mut edge_target: Option<Tile3D> = None;
        for &chunk in &c_frame0.active_chunks {
            let min = chunk.min_tile();
            for ly in 0..zombiebox_core::CHUNK_SIZE {
                for lx in 0..zombiebox_core::CHUNK_SIZE {
                    if lx != 0
                        && lx != zombiebox_core::CHUNK_SIZE - 1
                        && ly != 0
                        && ly != zombiebox_core::CHUNK_SIZE - 1
                    {
                        continue;
                    }
                    let p = Position::new(min.x + lx, min.y + ly);
                    if let Some(ti) = county.tile_render_info(p, 0)
                        && matches!(
                            ti.kind,
                            TileKind::Door { .. }
                                | TileKind::ExteriorWall
                                | TileKind::InteriorWall
                                | TileKind::Prop(_)
                        )
                    {
                        edge_target = Some(Tile3D::from_pos(p, 0));
                        break;
                    }
                }
                if edge_target.is_some() {
                    break;
                }
            }
            if edge_target.is_some() {
                break;
            }
        }
        let target =
            edge_target.expect("county window has a destructible/toggleable chunk-edge tile");
        let (expected_chunks, expected_count) = halo_affected_chunks(target.pos());
        assert!(expected_count >= 2);
        let c_revs_before: HashMap<ChunkCoord, u64> = c_frame0
            .active_chunks
            .iter()
            .map(|&c| (c, c_mgr.cache().revision_of(c).unwrap()))
            .collect();

        if matches!(
            county.tile_render_info(target.pos(), 0).unwrap().kind,
            TileKind::Door { .. }
        ) {
            county.toggle_door(target);
        } else {
            county.damage_tile(target, DamageKind::RocketBlast);
        }
        let c_frame1 = c_mgr.prepare_at_focus(&county, c_focus, 0.016);
        assert!(!c_frame1.dirty_chunks.is_empty());
        for d in &c_frame1.dirty_chunks {
            assert!(
                expected_chunks[..expected_count].contains(&d.coord)
                    || (d.coord.cx - expected_chunks[0].cx).abs() <= 1
                        && (d.coord.cy - expected_chunks[0].cy).abs() <= 1,
                "unrelated chunk {:?} dirtied for edge tile {:?}",
                d.coord,
                target
            );
        }
        for (&c, &rev) in &c_revs_before {
            if !c_frame1.dirty_chunks.iter().any(|d| d.coord == c) {
                assert_eq!(c_mgr.cache().revision_of(c), Some(rev));
            }
        }
    }

    #[test]
    fn cache_opening_and_walking_visibility_trigger_zero_chunk_rebuilds() {
        let mut game = ActionGame::residential(42);
        let mut manager = SceneManager::new();
        let focus = game.player_tile().pos();
        let frame0 = manager.prepare_at_focus(&game, focus, 0.016);
        assert!(!frame0.dirty_chunks.is_empty());

        let starter_cache = game
            .caches()
            .into_iter()
            .find(|c| !c.opened)
            .expect("residential has an unopened cache");

        // Approach the solid crate until it is within interaction reach.
        for _ in 0..90 {
            let p = game.player_body().position.xy();
            let delta = starter_cache.pos.center() - p;
            game.step(ActionInput {
                movement: delta.normalized(),
                ..Default::default()
            });
            manager.observe_tick(&game);
            let frame = manager.prepare_at_focus(&game, focus, 0.016);
            assert!(
                frame.dirty_chunks.is_empty(),
                "walking visibility/cutaway caused rebuilds"
            );
            let player = frame.dynamic.player.render;
            if player.interact_prompt == InteractPrompt::Search
                && player.near_interact_tile == Some(starter_cache.pos)
            {
                break;
            }
        }

        // Interact to loot the cache
        game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        manager.observe_tick(&game);
        let frame_loot = manager.prepare_at_focus(&game, focus, 0.016);
        assert!(frame_loot.dirty_chunks.is_empty());
        let looted = frame_loot
            .dynamic
            .caches
            .iter()
            .find(|c| c.view.id == starter_cache.id)
            .expect("starter cache present in dynamic state");
        assert!(looted.view.opened);
    }

    #[test]
    fn observe_tick_handles_zero_tick_and_multi_tick_catchup_without_duplication() {
        let mut game = ActionGame::residential(42);
        let mut manager = SceneManager::new();
        let focus = game.player_tile().pos();

        assert!(manager.observe_tick(&game));
        assert!(!manager.observe_tick(&game)); // 0-tick dedup

        let _ = manager.prepare_at_focus(&game, focus, 0.016);

        // Tick 1
        game.step(ActionInput {
            select_weapon: Some(Weapon::Axe),
            fire: true,
            movement: SimVec2::new(1.0, 0.0),
            ..Default::default()
        });
        let ev_t1 = game.events().len();
        assert!(ev_t1 > 0);
        assert!(manager.observe_tick(&game));

        // Tick 2 (no prepare in between)
        game.step(ActionInput {
            movement: SimVec2::new(1.0, 0.0),
            fire: true,
            ..Default::default()
        });
        let ev_t2 = game.events().len();
        assert!(manager.observe_tick(&game));

        let snap = manager.prepare_at_focus(&game, focus, 0.016);
        assert_eq!(snap.events.len(), ev_t1 + ev_t2);

        // 0-tick follow-up
        assert!(!manager.observe_tick(&game));
        let snap_idle = manager.prepare_at_focus(&game, focus, 0.016);
        assert!(snap_idle.events.is_empty());

        // Restart resets cleanly
        let fresh = ActionGame::residential(99);
        assert!(manager.observe_tick(&fresh));
        let snap_fresh = manager.prepare_at_focus(&fresh, fresh.player_tile().pos(), 0.016);
        assert!(!snap_fresh.dirty_chunks.is_empty());
        assert_eq!(snap_fresh.dynamic.seed, 99);
    }

    #[test]
    fn fort_stair_opening_reveals_climbing_zombie_without_revealing_below_slab() {
        use crate::animation::zombie::{ZombieSkeleton, visible_zombie_records, zombie_archetype};
        use zombiebox_core::MonsterId;

        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().expect("fort layout");
        let stair = layout.stairs_bottom;
        let landing = Tile3D::new(stair.x + 1, stair.y, 1);
        let foundation_z = layout.foundation_z;
        assert_eq!(game.teleport(landing), Some(landing));

        let mut climbing = ActionGame::residential(42).monster_views()[0];
        let eye_height = climbing.eye_pos.z - climbing.body.position.z;
        let rig = [(
            zombie_archetype(climbing.kind, climbing.id),
            ZombieSkeleton { joints: Vec::new() },
        )];
        let place = |monster: &mut MonsterView, pos: SimVec2, z: f32| {
            monster.floor = 0;
            monster.pos = pos;
            monster.body.position = pos.extend(z);
            monster.elevation = z;
            monster.eye_pos = pos.extend(z + eye_height);
        };
        let mut blocked = climbing;
        blocked.id = MonsterId(climbing.id.0 + 2);
        place(&mut blocked, landing.center(), foundation_z);

        let mut manager = SceneManager::new();
        let mut scene = manager.prepare_at_focus(&game, landing.pos(), 0.0).dynamic;
        assert!(!actor_has_line_of_sight(&game, blocked.body.position));

        // These points lie on the same flight while the zombie's semantic floor is still F0.
        for x in [-0.3, 0.0, 0.3] {
            let pos = stair.center() + SimVec2::new(x, 0.0);
            let mut supports = Vec::new();
            game.spatial().supports_at(pos, &mut supports);
            let z = supports
                .iter()
                .find(|support| support.is_stair)
                .expect("support on Keep stairs")
                .z;
            place(&mut climbing, pos, z);
            assert!(actor_has_line_of_sight(&game, climbing.body.position));

            scene.monsters = vec![climbing, blocked];
            scene.visible_monsters = scene
                .monsters
                .iter()
                .filter(|monster| actor_has_line_of_sight(&game, monster.body.position))
                .map(|monster| monster.id)
                .collect();
            let records = visible_zombie_records(&scene, &rig);
            assert_eq!(
                records.iter().map(|record| record.id).collect::<Vec<_>>(),
                vec![climbing.id],
                "the zombie must be visible at offset {x}, while the slab hides the other one"
            );
        }
    }

    #[test]
    fn fort_defense_scene_meshes_survivors_spot_absent_and_camera_modes() {
        use crate::mesh::GeometryTag;
        use crate::mesh::buildings::build_chunk_buildings_mesh;
        use crate::mesh::terrain::build_chunk_terrain_mesh;
        use zombiebox_core::{EnvironmentLighting, RobotBehavior};

        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().expect("fort layout").clone();
        let mut manager = SceneManager::new();
        let mut rig = CameraRig::new(640, 360);

        // 1. Spot is disabled in Fort Defense (never spawned or active).
        let robot = game.robot();
        assert!(!robot.active);
        assert_eq!(robot.health, 0);
        assert_eq!(robot.behavior, RobotBehavior::Inactive);

        // 2. Scene extraction works cleanly across all camera modes on F0 with 6 defender rigs.
        let target_f0 = CameraTarget {
            position: game.player_body().position,
            ..Default::default()
        };
        for mode in CameraMode::ALL {
            rig.set_mode(mode);
            let cam_frame = rig.update(target_f0, 0.016);
            assert_eq!(cam_frame.mode, mode);
            let snap = manager.prepare(&game, &cam_frame, 0.016);
            assert_eq!(
                snap.dynamic.survivors.len(),
                6,
                "mode {mode:?} must publish all 6 fort defender survivor rigs"
            );
            assert_eq!(
                snap.dynamic
                    .survivors
                    .iter()
                    .filter(|s| s.pose.floor == 0)
                    .count(),
                3
            );
            assert_eq!(
                snap.dynamic
                    .survivors
                    .iter()
                    .filter(|s| s.pose.floor == 1)
                    .count(),
                3
            );
            assert!(snap.dynamic.caches.len() >= 8);
            assert_eq!(
                snap.dynamic.environment.lighting,
                EnvironmentLighting::County
            );
            assert!(snap.dynamic.environment.date.is_some());
        }

        // 3. Build and validate CPU terrain + building meshes across every chunk covering the fort.
        let min_chunk = ChunkCoord::from_pos(layout.bounds.0);
        let max_chunk = ChunkCoord::from_pos(layout.bounds.1);
        let mut total_building_verts = 0usize;
        let mut total_terrain_verts = 0usize;
        let mut saw_keep_roof = false;
        let mut saw_courtyard_interior_roof = false;

        // Open-sky courtyard sub-box well inside NW courtyard quadrant (dx, dy in 2..=4).
        let cy_min_x = (layout.origin.x + 2) as f32 - 0.35;
        let cy_max_x = (layout.origin.x + 4) as f32 + 0.35;
        let cy_min_z = (layout.origin.y + 2) as f32 - 0.35;
        let cy_max_z = (layout.origin.y + 4) as f32 + 0.35;

        for cy in min_chunk.cy..=max_chunk.cy {
            for cx in min_chunk.cx..=max_chunk.cx {
                let coord = ChunkCoord::new(cx, cy);
                let cached = manager
                    .cache()
                    .get(coord)
                    .unwrap_or_else(|| panic!("fort chunk {coord:?} missing from scene cache"));
                let terrain_mesh = build_chunk_terrain_mesh(&cached.snapshot);
                terrain_mesh.validate().unwrap();
                total_terrain_verts += terrain_mesh.vertices.len();

                let bldg_mesh = build_chunk_buildings_mesh(&cached.snapshot);
                bldg_mesh.validate().unwrap();
                total_building_verts += bldg_mesh.vertices.len();

                let origin_x = coord.min_tile().x as f32;
                let origin_z = coord.min_tile().y as f32;
                for v in &bldg_mesh.vertices {
                    let meta = v.unpacked_meta();
                    if meta.tag == GeometryTag::Roof {
                        saw_keep_roof = true;
                        let wx = origin_x + v.position[0];
                        let wz = origin_z + v.position[2];
                        if wx >= cy_min_x && wx <= cy_max_x && wz >= cy_min_z && wz <= cy_max_z {
                            saw_courtyard_interior_roof = true;
                        }
                    }
                }
            }
        }
        assert!(
            total_terrain_verts > 0,
            "fort terrain meshes must be non-empty"
        );
        assert!(
            total_building_verts > 0,
            "fort building meshes must be non-empty"
        );
        assert!(
            saw_keep_roof,
            "Keep / curtain wall should emit roof/coping geometry"
        );
        assert!(
            !saw_courtyard_interior_roof,
            "open-sky courtyard must not have overhead roof mesh geometry"
        );

        // 4. Verify Keep 2F view extraction across First Person, Chase, and Isometric modes.
        let keep_f1 = Tile3D::new(layout.origin.x + 9, layout.origin.y + 9, 1);
        assert!(game.teleport(keep_f1).is_some());
        let target_f1 = CameraTarget {
            position: game.player_body().position,
            ..Default::default()
        };
        for mode in [
            CameraMode::FirstPerson,
            CameraMode::Chase,
            CameraMode::Isometric,
        ] {
            rig.set_mode(mode);
            let cam_frame = rig.update(target_f1, 0.016);
            assert_eq!(cam_frame.mode, mode);
            let snap = manager.prepare(&game, &cam_frame, 0.016);
            assert_eq!(snap.dynamic.active_floor, 1);
            assert_eq!(snap.dynamic.survivors.len(), 6);
        }
    }

    #[test]
    fn fort_midrange_visibility_stays_continuous_across_all_cameras() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().expect("fort layout").clone();
        let ox = layout.origin.x;
        let oy = layout.origin.y;
        let foundation_z = layout.foundation_z;

        // Open the north perimeter gate so the north corridor from Keep 2F embrasure
        // and courtyard extends cleanly out through the north apron beyond 12 tiles.
        let north_gate = Tile3D::new(ox + 9, oy, 0);
        assert_eq!(game.toggle_door(north_gate), Some(true));

        let mut manager = SceneManager::new();
        let mut rig = CameraRig::new(640, 360);

        // 1. Standing on Keep F1 north embrasure looking out over F0 courtyard & north approach:
        //    continuous cross-floor 3D LOS at midrange (18 -> 14 -> 10 -> 6 tiles), with no
        //    12-tile cross-floor dropout, while a zombie under the F1 slab stays hidden.
        let f1_post = Tile3D::new(ox + 9, oy + 7, 1);
        assert_eq!(game.teleport(f1_post), Some(f1_post));

        for dist in [18, 14, 10, 6] {
            let pos = SimVec2::new((ox + 9) as f32, (oy + 7 - dist) as f32);
            let z = game
                .spatial()
                .terrain_at(pos)
                .map_or(foundation_z, |t| t.z);
            assert!(
                actor_has_line_of_sight(&game, pos.extend(z)),
                "F1 embrasure must keep clear 3D LOS to F0 actor at distance {dist}"
            );
        }
        // Directly beneath Keep F1 solid slab stays hidden.
        assert!(
            !actor_has_line_of_sight(
                &game,
                SimVec3::new((ox + 10) as f32, (oy + 10) as f32, foundation_z),
            ),
            "actor beneath intact Keep F1 slab must remain occluded"
        );

        // 2. Standing in F0 south courtyard looking north through the open Keep doors
        //    and open north gate to the cleared north outer apron: continuous same-floor
        //    3D LOS across 18 -> 14 -> 10 -> 2 tiles, while an actor behind the solid
        //    curtain wall stays hidden.
        let f0_courtyard = Tile3D::new(ox + 9, oy + 17, 0);
        assert_eq!(game.teleport(f0_courtyard), Some(f0_courtyard));
        for dist in [18, 14, 10, 2] {
            let pos = SimVec2::new((ox + 9) as f32, (oy + 17 - dist) as f32);
            let z = game
                .spatial()
                .terrain_at(pos)
                .map_or(foundation_z, |t| t.z);
            assert!(
                actor_has_line_of_sight(&game, pos.extend(z)),
                "F0 courtyard must keep clear 3D LOS to F0 actor at distance {dist}"
            );
        }
        let behind_wall = SimVec2::new((ox + 2) as f32, (oy + 20) as f32);
        let behind_wall_z = game
            .spatial()
            .terrain_at(behind_wall)
            .map_or(foundation_z, |t| t.z);
        assert!(
            !actor_has_line_of_sight(&game, behind_wall.extend(behind_wall_z)),
            "solid fort curtain wall must block 3D LOS"
        );

        // 3. All 5 camera modes share the exact same actor visibility sets.
        let target = CameraTarget {
            position: game.player_body().position,
            ..Default::default()
        };
        let mut baseline_monsters = None;
        let mut baseline_survivors = None;
        for mode in CameraMode::ALL {
            rig.set_mode(mode);
            let cam_frame = rig.update(target, 0.016);
            let snap = manager.prepare(&game, &cam_frame, 0.016);
            if let Some(ref expected) = baseline_monsters {
                assert_eq!(
                    &snap.dynamic.visible_monsters, expected,
                    "mode {mode:?} diverged on visible_monsters"
                );
            } else {
                baseline_monsters = Some(snap.dynamic.visible_monsters.clone());
            }
            if let Some(ref expected) = baseline_survivors {
                assert_eq!(
                    &snap.dynamic.visible_survivors, expected,
                    "mode {mode:?} diverged on visible_survivors"
                );
            } else {
                baseline_survivors = Some(snap.dynamic.visible_survivors.clone());
            }
        }
    }

    #[test]
    fn fort_2f_defender_visibility_follows_3d_los_across_all_cameras() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().expect("fort layout").clone();
        let ox = layout.origin.x;
        let oy = layout.origin.y;
        let mut manager = SceneManager::new();
        let mut rig = CameraRig::new(640, 360);

        let f1_north_defender_id = game
            .survivor_views()
            .into_iter()
            .find(|s| {
                s.pose.floor == 1
                    && Tile3D::from_vec2(s.pose.position, 1) == Tile3D::new(ox + 9, oy + 7, 1)
            })
            .expect("north 2F Keep defender at (ox+9, oy+7, 1)")
            .id;
        let f1_east_defender_id = game
            .survivor_views()
            .into_iter()
            .find(|s| {
                s.pose.floor == 1
                    && Tile3D::from_vec2(s.pose.position, 1) == Tile3D::new(ox + 11, oy + 9, 1)
            })
            .expect("east 2F Keep defender at (ox+11, oy+9, 1)")
            .id;

        // 1. From north courtyard F0 looking up through the Keep F1 north embrasure:
        //    the north 2F defender is visible across all 5 cameras, while the east 2F
        //    defender behind the Keep masonry corner stays occluded.
        let north_courtyard = Tile3D::new(ox + 9, oy + 1, 0);
        assert_eq!(game.teleport(north_courtyard), Some(north_courtyard));
        let target_f0 = CameraTarget {
            position: game.player_body().position,
            ..Default::default()
        };
        for mode in CameraMode::ALL {
            rig.set_mode(mode);
            let cam_frame = rig.update(target_f0, 0.016);
            let snap = manager.prepare(&game, &cam_frame, 0.016);
            assert!(
                snap.dynamic
                    .visible_survivors
                    .contains(&f1_north_defender_id),
                "mode {mode:?}: north 2F defender must be visible from north courtyard through embrasure"
            );
            assert!(
                !snap.dynamic.visible_survivors.contains(&f1_east_defender_id),
                "mode {mode:?}: east 2F defender behind Keep wall must remain occluded"
            );
        }

        // 2. Inside Keep F0 beneath the intact F1 slab: 2F defenders above the slab stay occluded.
        let keep_f0 = Tile3D::new(ox + 10, oy + 10, 0);
        assert_eq!(game.teleport(keep_f0), Some(keep_f0));
        let snap_f0 = manager.prepare_at_focus(&game, keep_f0.pos(), 0.016);
        assert!(
            !snap_f0
                .dynamic
                .visible_survivors
                .contains(&f1_north_defender_id),
            "intact Keep F1 floor slab must occlude 2F defenders from Keep F0 interior"
        );

        // 3. Standing on Keep F1: all 3 F1 Keep defenders are visible across all 5 cameras.
        let keep_f1 = Tile3D::new(ox + 9, oy + 9, 1);
        assert_eq!(game.teleport(keep_f1), Some(keep_f1));
        let f1_ids: Vec<u64> = game
            .survivor_views()
            .into_iter()
            .filter(|s| s.pose.floor == 1)
            .map(|s| s.id)
            .collect();
        assert_eq!(f1_ids.len(), 3);
        let target_f1 = CameraTarget {
            position: game.player_body().position,
            ..Default::default()
        };
        for mode in CameraMode::ALL {
            rig.set_mode(mode);
            let cam_frame = rig.update(target_f1, 0.016);
            let snap = manager.prepare(&game, &cam_frame, 0.016);
            for id in &f1_ids {
                assert!(
                    snap.dynamic.visible_survivors.contains(id),
                    "mode {mode:?}: F1 defender {id} must be visible from Keep F1 center"
                );
            }
        }
    }

    #[test]
    fn scene_snapshot_tracks_burning_and_cooling_heated_tiles_and_drops_below_glow_threshold() {
        let mut game = ActionGame::residential(42);
        let focus = game.player_tile();
        let burn_tile = (focus.y - 24..=focus.y + 24)
            .flat_map(|y| (focus.x - 24..=focus.x + 24).map(move |x| Tile3D::new(x, y, 0)))
            .find(|&t| {
                !game.rain_exposed(t)
                    && game.tile_render_info(t.pos(), t.floor).is_some_and(|info| {
                        matches!(
                            info.surface,
                            zombiebox_core::Surface::WoodFloor | zombiebox_core::Surface::Carpet
                        ) && info.kind == TileKind::Empty
                    })
            })
            .expect("sheltered combustible indoor tile");
        let cooling_tile = Tile3D::new(focus.x + 1, focus.y, focus.floor);
        assert!(game.deposit_heat(burn_tile, 500));
        assert!(game.deposit_heat(cooling_tile, zombiebox_core::MIN_GLOW_HEAT + 2));

        // Step one elemental pulse so burn_tile ignites and cooling_tile stays just above MIN_GLOW_HEAT.
        for _ in 0..6 {
            game.step(ActionInput::default());
        }
        let mut manager = SceneManager::new();
        let frame = manager.prepare_at_focus(&game, focus.pos(), 0.016);
        assert!(
            frame.dynamic.burning.iter().any(|(t, _)| *t == burn_tile),
            "burning tile should be present in burning"
        );
        let burn_snap = frame
            .dynamic
            .heated
            .iter()
            .find(|h| h.tile == burn_tile)
            .expect("burning tile should also appear in heated");
        assert!(burn_snap.heat >= zombiebox_core::MIN_REACTIVE_HEAT);
        assert!(burn_snap.normal.length() > 0.9);

        let cool_snap = frame
            .dynamic
            .heated
            .iter()
            .find(|h| h.tile == cooling_tile)
            .expect("non-burning cooling tile above MIN_GLOW_HEAT should appear in heated");
        assert!(cool_snap.heat >= zombiebox_core::MIN_GLOW_HEAT);
        assert!(
            !frame
                .dynamic
                .burning
                .iter()
                .any(|(t, _)| *t == cooling_tile)
        );

        // Step a few more pulses so cooling_tile drops below MIN_GLOW_HEAT while burn_tile remains.
        for _ in 0..4 {
            for _ in 0..6 {
                game.step(ActionInput::default());
            }
        }
        let later = manager.prepare_at_focus(&game, focus.pos(), 0.016);
        assert!(
            !later.dynamic.heated.iter().any(|h| h.tile == cooling_tile),
            "cooled tile below MIN_GLOW_HEAT must drop from dynamic.heated"
        );
        assert!(
            later.dynamic.heated.iter().any(|h| h.tile == burn_tile),
            "burning tile must remain in dynamic.heated"
        );
    }
}
