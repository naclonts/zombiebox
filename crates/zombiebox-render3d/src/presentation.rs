mod mech;

use crate::mesh::spot::{self, SpotMeshes};
use glam::{Mat4, UVec2, Vec3};
use std::time::Instant;
use zombiebox_core::{ActionEvent, ActionGame, FLOOR_H, SpatialWorld, TileKind};

use crate::animation::ActorAnimator;
use crate::animation::zombie::{
    ZombieArchetype, ZombieDrawRecord, ZombieSkeleton, living_zombie_root, zombie_archetype,
};
use crate::coords::{render_to_sim_point, render_to_sim_vec};
use crate::effects::Effects;
use crate::gpu::{
    FrameStats, GpuContext, GpuError, GpuRenderer, InstanceBatch, InstanceRaw, PrototypeMeshId,
    RenderPipelineConfig, SceneLightingUniforms, SkinnedActorDraw, SkinnedPrototypeMeshId,
    SurfaceFrameOutcome,
};
use crate::mesh::actors::{ActorMeshLibrary, ActorPart};
use crate::mesh::buildings::build_chunk_building_shell;
use crate::mesh::doors::{AnimatedDoor, door_leaf_mesh, door_leaves, garage_door_mesh};
use crate::mesh::library::PropMeshLibrary;
use crate::mesh::motorcycle::{
    MotorcycleLocator, MotorcyclePart, motorcycle_locator, motorcycle_part_mesh_with_appearance,
};
use crate::mesh::motorcycle_appearance::{
    MOTORCYCLE_SLOT_COUNT, MotorcycleVisualKey, motorcycle_slot, visual_key,
};
use crate::mesh::props::{build_chunk_props_mesh, cache_instances, cache_mesh};
use crate::mesh::vehicles::{MOTORCYCLE_SCALE, MotorcycleTransforms};
use crate::mesh::zombie_asset::{SkinnedZombieMesh, bundled_zombie_lod};
use crate::telemetry::{FramePercentiles, FrameTelemetry, FrameTiming};
use crate::{
    CameraFrame, CameraMode, CameraRig, CameraTarget, ChunkCoord, FrameSnapshot, RgbaImage,
    SceneConfig, SceneManager, build_chunk_terrain_mesh, weapon_look_ahead_distance,
};
use std::collections::BTreeMap;
use zombiebox_core::VehicleView;

fn chase_sweep_radius(rig: &CameraRig) -> f32 {
    let config = rig.config();
    let aspect = rig.internal_size().x as f32 / rig.internal_size().y as f32;
    let half_height = config.perspective_near * (config.chase_fov_y * 0.5).tan();
    (config.perspective_near.powi(2) + half_height.powi(2) * (1.0 + aspect * aspect)).sqrt() + 0.04
}

/// Two-stage indoor obstruction solver for Chase:
/// Stage 1 sweeps laterally from `anchor_center` to the desired right-shoulder focus;
/// Stage 2 sweeps backward along the boom from the clamped shoulder focus to the eye.
fn resolve_chase_obstruction(
    world: &impl SpatialWorld,
    rig: &mut CameraRig,
    unobstructed: &CameraFrame,
    dt: f32,
) -> CameraFrame {
    let radius = chase_sweep_radius(rig);
    let anchor_center = render_to_sim_point(rig.chase_anchor_center());
    let right = render_to_sim_vec(unobstructed.right);
    let desired_shoulder = rig.chase_desired_shoulder_offset();
    let shoulder_limit = if desired_shoulder > 1e-5 {
        world
            .sphere_cast(anchor_center, anchor_center + right * desired_shoulder, radius)
            .map_or(desired_shoulder, |hit| (hit.distance - 0.04).max(0.0))
    } else {
        0.0
    };
    let eff_shoulder = rig.update_chase_shoulder_obstruction(shoulder_limit, dt);

    let clamped_focus = anchor_center + right * eff_shoulder;
    let forward = render_to_sim_vec(unobstructed.forward);
    let desired_boom = rig.chase_desired_distance();
    let boom_limit = world
        .sphere_cast(clamped_focus, clamped_focus - forward * desired_boom, radius)
        .map_or(desired_boom, |hit| (hit.distance - 0.04).max(0.0));
    rig.update_chase_obstruction(boom_limit, dt);
    rig.current_frame()
}

/// Shared camera, scene, and rendering state for a single action run.
pub struct Presentation {
    camera: CameraRig,
    scene: SceneManager,
    renderer: GpuRenderer,
    actors: ActorAnimator,
    actor_prototypes: [PrototypeMeshId; ActorPart::MESH_COUNT],
    zombie_prototypes: [[SkinnedPrototypeMeshId; 4]; 5],
    zombie_skeletons: Vec<(ZombieArchetype, ZombieSkeleton)>,
    zombie_bounds: [crate::RenderAabb; 5],
    last_zombie_lod_counts: [u32; 4],
    cache_prototypes: [PrototypeMeshId; 2],
    prop_library: &'static PropMeshLibrary,
    prop_prototypes: Vec<(String, PrototypeMeshId)>,
    motorcycle_prototypes: [Option<MotorcyclePrototypeSet>; MOTORCYCLE_SLOT_COUNT],
    mechs: mech::MechPresentation,
    spot_prototypes: [PrototypeMeshId; spot::PARTS],
    spot_pivots: [Vec3; spot::PARTS],
    spot_feet: [Vec<Vec3>; 4],
    spot_attack_weight: f32,
    spot_phase: f32,
    door_prototype: PrototypeMeshId,
    garage_door_prototype: PrototypeMeshId,
    doors: BTreeMap<ChunkCoord, Vec<AnimatedDoor>>,
    motorcycle_wheel_phase: BTreeMap<zombiebox_core::VehicleId, f32>,
    mounted_camera_preference_isometric: bool,
    effects: Effects,
    telemetry: FrameTelemetry,
    adaptive_resolution: bool,
}

const MOTORCYCLE_PARTS: [MotorcyclePart; 4] = [
    MotorcyclePart::Body,
    MotorcyclePart::Steering,
    MotorcyclePart::FrontWheel,
    MotorcyclePart::RearWheel,
];

/// Four GPU prototype IDs reused for one live motorcycle slot.
#[derive(Clone, Copy)]
struct MotorcyclePrototypeSet {
    key: MotorcycleVisualKey,
    ids: [PrototypeMeshId; 4],
}

const CACHE_BATCH_COUNT: usize = 2;
const MOTORCYCLE_BATCH_COUNT: usize = MOTORCYCLE_SLOT_COUNT * MOTORCYCLE_PARTS.len();
const SPOT_BATCH: usize = ActorPart::MESH_COUNT + CACHE_BATCH_COUNT + MOTORCYCLE_BATCH_COUNT;
const DOOR_BATCH: usize = SPOT_BATCH + spot::PARTS;
const GARAGE_DOOR_BATCH: usize = DOOR_BATCH + 1;
const PROP_BATCH_BASE: usize = GARAGE_DOOR_BATCH + 1;
const BATCH_COUNT: usize = PROP_BATCH_BASE + 64;

struct PreparedZombie {
    mesh: SkinnedPrototypeMeshId,
    record: ZombieDrawRecord,
}

const ZOMBIE_ARCHETYPES: [ZombieArchetype; 5] = [
    ZombieArchetype::Walker,
    ZombieArchetype::Woman,
    ZombieArchetype::Runner,
    ZombieArchetype::Bloated,
    ZombieArchetype::Soldier,
];

fn zombie_archetype_index(archetype: ZombieArchetype) -> usize {
    ZOMBIE_ARCHETYPES
        .iter()
        .position(|item| *item == archetype)
        .unwrap()
}

fn spot_instances(
    robot: zombiebox_core::RobotView,
    dt: f32,
    phase: &mut f32,
    attack_weight: &mut f32,
    pivots: &[Vec3; spot::PARTS],
    feet: &[Vec<Vec3>; 4],
) -> [Vec<InstanceRaw>; spot::PARTS] {
    let mut instances: [Vec<InstanceRaw>; spot::PARTS] = std::array::from_fn(|_| Vec::new());
    if robot.active {
        let disabled = robot.health == 0;
        let speed = if disabled {
            0.0
        } else {
            (robot.velocity.x * robot.velocity.x + robot.velocity.y * robot.velocity.y).sqrt()
        };
        if dt.is_finite() {
            *phase += speed * dt.clamp(0.0, 0.1) * 7.0;
        }
        // The asset faces local -Z. Rotate it to the simulation facing vector.
        let attack = !disabled && robot.behavior == zombiebox_core::RobotBehavior::Attack;
        let elapsed = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let target = if attack { 1.0 } else { 0.0 };
        *attack_weight += (target - *attack_weight) * (1.0 - (-12.0 * elapsed).exp());
        let heading = robot.facing.x.atan2(robot.facing.y);
        let root = Mat4::from_translation(Vec3::new(
            robot.pose.position.x,
            robot.base_z,
            robot.pose.position.y,
        )) * Mat4::from_rotation_y(heading + std::f32::consts::PI)
            * Mat4::from_scale(Vec3::new(
                spot::SCALE,
                spot::SCALE
                    * if disabled {
                        0.65
                    } else {
                        1.0 - 0.12 * *attack_weight
                    },
                spot::SCALE,
            ));
        let meta = crate::mesh::VertexMeta::DEFAULT
            .with_tag(crate::mesh::GeometryTag::Actor)
            .with_floor(robot.pose.floor)
            .with_flags(
                crate::mesh::MaterialFlags::ACTOR_MIN_LIGHT
                    | crate::mesh::MaterialFlags::CUTAWAY_EXEMPT,
            );
        for (i, transform) in spot::transforms(root, pivots, feet, *phase, speed / 2.0)
            .into_iter()
            .enumerate()
        {
            let mut instance = InstanceRaw::from_transform(transform).with_meta_override(meta);
            if disabled {
                instance = instance.with_tint([0.55, 0.55, 0.55, 1.0]);
            }
            instances[i].push(instance);
        }
    }
    instances
}

impl Presentation {
    pub fn new(ctx: &GpuContext, width: u32, height: u32) -> Self {
        let mut renderer = GpuRenderer::new(ctx, RenderPipelineConfig::default());
        let actors = ActorMeshLibrary::new();
        let actor_prototypes = std::array::from_fn(|index| {
            let part = ActorPart::MESH_PARTS[index];
            let label = format!("actor_mesh_{index}");
            renderer.register_prototype(ctx, &label, actors.mesh(part))
        });
        let zombie_prototypes = std::array::from_fn(|archetype_index| {
            let archetype = ZOMBIE_ARCHETYPES[archetype_index];
            std::array::from_fn(|lod| {
                let bytes = bundled_zombie_lod(archetype, lod as u8);
                let mesh = SkinnedZombieMesh::from_bytes(bytes).unwrap_or_else(|error| {
                    panic!("invalid bundled {archetype:?} LOD {lod}: {error:?}")
                });
                renderer.register_skinned_prototype(
                    ctx,
                    &format!("zombie_{archetype:?}_lod{lod}"),
                    &mesh,
                )
            })
        });
        let zombie_bounds = std::array::from_fn(|archetype_index| {
            let bytes = bundled_zombie_lod(ZOMBIE_ARCHETYPES[archetype_index], 0);
            SkinnedZombieMesh::from_bytes(bytes)
                .expect("valid bundled zombie LOD 0")
                .compute_aabb()
                .expect("non-empty bundled zombie LOD 0")
        });
        let zombie_skeletons = crate::mesh::zombie_skeletons::all_zombie_skeletons()
            .into_iter()
            .map(|(name, skeleton)| {
                let archetype = match name {
                    "walker" => ZombieArchetype::Walker,
                    "woman" => ZombieArchetype::Woman,
                    "runner" => ZombieArchetype::Runner,
                    "bloated" => ZombieArchetype::Bloated,
                    "soldier" => ZombieArchetype::Soldier,
                    _ => unreachable!("unknown bundled zombie archetype"),
                };
                (archetype, skeleton)
            })
            .collect();
        let cache_prototypes = [
            renderer.register_prototype(ctx, "closed_cache", cache_mesh(false)),
            renderer.register_prototype(ctx, "open_cache", cache_mesh(true)),
        ];
        let door_prototype = renderer.register_prototype(ctx, "door_leaf", &door_leaf_mesh());
        let garage_door_prototype =
            renderer.register_prototype(ctx, "garage_door", &garage_door_mesh());
        let prop_library = PropMeshLibrary::shared();
        let prop_prototypes = prop_library
            .iter()
            .map(|(name, prototype)| {
                (
                    name.to_owned(),
                    renderer.register_prototype(ctx, name, &prototype.mesh),
                )
            })
            .collect();
        let motorcycle_prototypes = [None; MOTORCYCLE_SLOT_COUNT];
        let mechs = mech::MechPresentation::register(ctx, &mut renderer);
        let spot = SpotMeshes::load();
        let spot_prototypes = std::array::from_fn(|i| {
            renderer.register_prototype(ctx, &format!("spot_{i}"), &spot.meshes[i])
        });
        Self {
            camera: CameraRig::new(width, height),
            scene: SceneManager::with_config(SceneConfig {
                active_chunk_radius: 8,
                // World::contains_chunk is authoritative here: expanding
                // County accepts signed chunks while authored fixtures retain
                // their bounded extents.
                clamp_to_world_bounds: true,
                sync_mode: crate::CacheSyncMode::EventDriven,
                ..SceneConfig::default()
            }),
            renderer,
            actors: ActorAnimator::new(),
            actor_prototypes,
            zombie_prototypes,
            zombie_skeletons,
            zombie_bounds,
            last_zombie_lod_counts: [0; 4],
            cache_prototypes,
            prop_library,
            prop_prototypes,
            motorcycle_prototypes,
            mechs,
            spot_prototypes,
            spot_pivots: spot.pivots,
            spot_feet: spot.feet,
            spot_attack_weight: 0.0,
            spot_phase: 0.0,
            door_prototype,
            garage_door_prototype,
            doors: BTreeMap::new(),
            motorcycle_wheel_phase: BTreeMap::new(),
            mounted_camera_preference_isometric: false,
            effects: Effects::new(),
            telemetry: FrameTelemetry::default(),
            adaptive_resolution: false,
        }
    }

    pub fn camera(&self) -> &CameraRig {
        &self.camera
    }

    pub fn camera_mut(&mut self) -> &mut CameraRig {
        &mut self.camera
    }

    /// Select the fixed isometric mounted view (`true`) or heading-following chase view (`false`).
    pub fn set_mounted_camera_preference(&mut self, isometric: bool) {
        self.mounted_camera_preference_isometric = isometric;
    }

    pub fn observe_tick(&mut self, game: &ActionGame) {
        self.scene.observe_tick(game);
    }

    pub fn reset(&mut self) {
        self.motorcycle_wheel_phase.clear();
        self.mechs.reset();
        self.spot_phase = 0.0;
        self.spot_attack_weight = 0.0;
        self.doors.clear();
        self.scene.reset();
        self.renderer.chunks_mut().clear();
        self.actors = ActorAnimator::new();
        self.effects = Effects::new();
        self.telemetry = FrameTelemetry::default();
        self.camera.notify_teleport();
        // Prototype slots are intentionally retained: the renderer's prototype
        // Vec never shrinks, so re-registering would leak slots across runs.
    }

    /// Uploads (or refreshes in place) the four part meshes for one motorcycle slot.
    fn ensure_motorcycle_prototypes(
        &mut self,
        ctx: &GpuContext,
        slot: usize,
        key: MotorcycleVisualKey,
    ) {
        let Some(existing) = self.motorcycle_prototypes.get(slot).copied() else {
            return;
        };
        if let Some(set) = existing {
            if set.key == key {
                return;
            }
        }

        let meshes = MOTORCYCLE_PARTS.map(|part| motorcycle_part_mesh_with_appearance(part, key));
        let ids = match existing {
            Some(set) => {
                for (index, part) in MOTORCYCLE_PARTS.into_iter().enumerate() {
                    let label = format!("motorcycle_{slot}_{part:?}");
                    self.renderer
                        .update_prototype(ctx, set.ids[index], &label, &meshes[index]);
                }
                set.ids
            }
            None => std::array::from_fn(|index| {
                let label = format!("motorcycle_{slot}_{:?}", MOTORCYCLE_PARTS[index]);
                self.renderer
                    .register_prototype(ctx, &label, &meshes[index])
            }),
        };
        self.motorcycle_prototypes[slot] = Some(MotorcyclePrototypeSet { key, ids });
    }

    pub fn notify_teleport(&mut self) {
        self.scene.notify_teleport();
        self.actors.notify_teleport();
        self.effects = Effects::new();
        self.camera.notify_teleport();
    }

    pub fn last_frame_stats(&self) -> FrameStats {
        self.renderer.last_frame_stats()
    }

    /// Visible zombie instance counts by LOD for the most recently prepared frame.
    #[must_use]
    pub fn last_zombie_lod_counts(&self) -> [u32; 4] {
        self.last_zombie_lod_counts
    }

    pub fn set_adaptive_resolution(&mut self, enabled: bool) {
        if self.adaptive_resolution != enabled {
            self.telemetry = FrameTelemetry::default();
            self.adaptive_resolution = enabled;
        }
    }

    pub fn latest_frame_timing(&self) -> Option<FrameTiming> {
        self.telemetry.latest()
    }

    pub fn frame_percentiles(&self) -> FramePercentiles {
        self.telemetry.percentiles(120)
    }

    /// Exclude a known suspend/reset gap from the next frame timing interval.
    pub fn interrupt_frame_timing(&mut self) {
        self.telemetry.interrupt();
    }

    fn update_camera(camera: &mut CameraRig, game: &ActionGame, dt: f32) -> CameraFrame {
        if matches!(camera.mode(), CameraMode::FirstPerson | CameraMode::Chase) {
            let (yaw, pitch) = game.view_angles();
            camera.set_authoritative_look(yaw + std::f32::consts::PI, -pitch);
        }
        let mounted_id = game.mounted_vehicle();
        let mounted_view = mounted_id.and_then(|id| {
            game.vehicle_views()
                .find_map(|(candidate, view)| (candidate == id).then_some(view))
        });
        let body = match mounted_view {
            Some(VehicleView::Motorcycle(m)) => m.body,
            None => game.player_body(),
        };
        let mut position = body.position;
        if let (Some(VehicleView::Motorcycle(_)), CameraMode::FirstPerson) =
            (mounted_view, camera.mode())
        {
            let (_, seat) = motorcycle_locator(MotorcycleLocator::Seat);
            let (sin, cos) = body.heading.sin_cos();
            let seat_offset = seat.z * MOTORCYCLE_SCALE;
            position.x += cos * seat_offset;
            position.y += sin * seat_offset;
            // Give the seated view clearance over the handlebars and mirrors.
            position.z += 0.10;
        }
        let target = CameraTarget {
            position,
            velocity: body.velocity,
            aim: game.player_pose().facing,
            heading: body.heading,
            look_ahead_distance: if mounted_id.is_some() {
                0.0
            } else {
                weapon_look_ahead_distance(game.inventory().equipped)
            },
        };
        camera.set_obstruction_distance(None);
        camera.set_shoulder_obstruction_distance(None);
        if mounted_view.is_some() {
            camera.update_mounted(target, dt)
        } else {
            camera.update(target, dt)
        }
    }

    fn prepare(
        &mut self,
        ctx: &GpuContext,
        game: &ActionGame,
        dt: f32,
    ) -> (
        CameraFrame,
        FrameSnapshot,
        SceneLightingUniforms,
        [Vec<InstanceRaw>; BATCH_COUNT],
        Vec<PreparedZombie>,
    ) {
        let mut camera = Self::update_camera(&mut self.camera, game, dt);
        match camera.mode {
            CameraMode::Chase => {
                // Two-stage sweep (lateral shoulder + boom) enclosing the near-plane corners
                // so walls, door jambs, and ceilings stay clear of the lens.
                camera = resolve_chase_obstruction(&game.spatial(), &mut self.camera, &camera, dt);
            }
            CameraMode::Orbit => {
                let start = render_to_sim_point(camera.focus);
                let end = render_to_sim_point(camera.eye);
                if let Some(hit) = game.spatial().sphere_cast(start, end, 0.08) {
                    self.camera
                        .set_obstruction_distance(Some((hit.distance - 0.04).max(0.0)));
                    camera = self.camera.current_frame();
                }
            }
            _ => {}
        }
        let zombie_bounds = &self.zombie_bounds;
        // Reject living zombies with the same bounds as the draw pass before
        // paying for exact line of sight or posing the skeleton.
        let frame = self.scene.prepare_filtering_monsters(game, &camera, dt, |monster| {
            let archetype = zombie_archetype(monster.kind, monster.id);
            let bounds = zombie_bounds[zombie_archetype_index(archetype)];
            let (root, _) = living_zombie_root(monster);
            camera
                .frustum
                .intersects_aabb(crate::lod::transformed_actor_bounds(root, bounds))
        });
        let is_active = |coord: ChunkCoord| {
            frame
                .active_chunks
                .binary_search_by_key(&(coord.cy, coord.cx), |c| (c.cy, c.cx))
                .is_ok()
        };
        self.renderer
            .chunks_mut()
            .retain_chunks(|coord, _| is_active(coord));
        self.doors.retain(|coord, _| is_active(*coord));
        for delta in &frame.dirty_chunks {
            let doors = self.doors.entry(delta.coord).or_default();
            let previous = std::mem::take(doors);
            doors.extend(door_leaves(&delta.snapshot).map(|leaf| {
                let matching = previous.iter().find(|door| door.leaf.tile == leaf.tile);
                let toggled = frame.events.iter().any(
                    |event| matches!(event, ActionEvent::DoorToggled { at, .. } | ActionEvent::ScavengerDoorToggled { at, .. } if *at == leaf.tile),
                );
                AnimatedDoor::new(leaf, matching, toggled)
            }));
            let mut mesh = build_chunk_terrain_mesh(&delta.snapshot);
            mesh.append(&build_chunk_building_shell(&delta.snapshot));
            mesh.append(&build_chunk_props_mesh(&delta.snapshot));
            let bounds = mesh
                .compute_aabb()
                .unwrap_or_else(|| delta.snapshot.bounds_render_aabb());
            self.renderer
                .upload_chunk(ctx, delta.coord, delta.revision, bounds, &mesh);
        }
        self.renderer.update_visibility(ctx, &frame.dynamic);
        let lighting = SceneLightingUniforms::for_scene(&frame.dynamic, &camera);
        self.actors.set_player_camera(camera);
        self.actors
            .observe_events_with_ground(&frame.events, |xy, floor| {
                game.ground_normal_at(xy, floor)
            });
        let mut instances: [Vec<InstanceRaw>; BATCH_COUNT] = std::array::from_fn(|_| Vec::new());
        let actors = self.actors.prepare_with_openings(
            &frame.dynamic,
            dt,
            |tile, player: Vec3| {
                self.doors
                    .get(&ChunkCoord::from_pos(tile.pos()))?
                    .iter()
                    .find(|door| door.leaf.tile == tile)
                    .map(|door| door.leaf.handle(door.openness(), player))
            },
            |tile| {
                let info = game.tile_render_info(tile.pos(), tile.floor)?;
                if info.kind != TileKind::BrokenWindow {
                    return None;
                }
                let building = game.buildings().iter().find(|b| b.id == info.building_id)?;
                Some((
                    info.orientation,
                    building.foundation_z + f32::from(tile.floor) * FLOOR_H,
                ))
            },
        );
        // Keep the view clear when the boom puts the lens close to the survivor.
        let survivor_opacity =
            if camera.mode == CameraMode::Chase && game.mounted_vehicle().is_none() {
                let anchor_center = self.camera.chase_anchor_center();
                let distance = camera
                    .eye
                    .distance(anchor_center)
                    .min(camera.eye.distance(camera.focus));
                (255.0 * ((distance - 0.55) / 0.70).clamp(0.0, 1.0)).round() as u8
            } else {
                255
            };
        for (part, part_instances) in actors {
            if matches!(
                part,
                ActorPart::ZombieBody
                    | ActorPart::ZombieHead
                    | ActorPart::ZombieArmL
                    | ActorPart::ZombieArmR
                    | ActorPart::ZombieLegL
                    | ActorPart::ZombieLegR
                    | ActorPart::BoltLauncher
            ) {
                continue;
            }
            instances[part.mesh_index()].extend(part_instances.into_iter().map(|actor| {
                let mut instance =
                    InstanceRaw::from_transform(Mat4::from_cols_array_2d(&actor.model))
                        .with_tint(actor.color_tint)
                        .with_dither_opacity(actor.opacity(survivor_opacity))
                        .with_hit_flash_and_emissive(
                            (actor.emissive_flash[0] * 255.0) as u8,
                            (actor.emissive_flash[1] * 255.0) as u8,
                        );
                instance.instance_meta[..2].copy_from_slice(&actor.meta_override);
                instance
            }));
        }
        let mut zombies = Vec::new();
        self.last_zombie_lod_counts = [0; 4];
        for record in self
            .actors
            .prepare_zombie_records(&frame.dynamic, &self.zombie_skeletons, game)
        {
            let archetype_index = zombie_archetype_index(record.archetype);
            let local_bounds = self.zombie_bounds[archetype_index];
            let world_bounds = crate::lod::transformed_actor_bounds(record.root, local_bounds);
            if !camera.frustum.intersects_aabb(world_bounds) {
                continue;
            }
            // In-frustum actors crossing the perspective near plane stay at full detail.
            let lod = crate::lod::projected_actor_height_px(&camera, record.root, local_bounds)
                .map_or(0, crate::lod::zombie_lod_for_pixel_height);
            self.last_zombie_lod_counts[lod as usize] += 1;
            if let Some(weapon) = record.shooter_weapon {
                instances[ActorPart::BoltLauncher.mesh_index()].push(
                    // BoltLauncher shares the assault-rifle prototype; the record
                    // already scales and orients the mesh in the Shooter's hand.
                    InstanceRaw::from_transform(weapon)
                        .with_hit_flash_and_emissive(
                            0,
                            (record.telegraph_progress.clamp(0.0, 1.0) * 180.0) as u8,
                        )
                        .with_meta_override(
                            crate::mesh::VertexMeta::DEFAULT
                                .with_tag(crate::mesh::GeometryTag::Actor)
                                .with_floor((record.meta_override[0] >> 8) as u8)
                                .with_flags(
                                    crate::mesh::MaterialFlags::ACTOR_MIN_LIGHT
                                        | crate::mesh::MaterialFlags::CUTAWAY_EXEMPT,
                                ),
                        ),
                );
            }
            zombies.push(PreparedZombie {
                mesh: self.zombie_prototypes[archetype_index][lod as usize],
                record,
            });
        }
        for cache in cache_instances(&frame.dynamic.caches) {
            instances[ActorPart::MESH_COUNT + usize::from(cache.opened)]
                .push(InstanceRaw::from_transform(cache.transform).with_tint(cache.tint));
        }
        // Furnishing and retail props are dynamic instances. Their state and
        // shroud visibility can change without touching resident chunk meshes.
        for view in &frame.dynamic.props {
            // Non-container furnishing is resident in the static chunk mesh;
            // only searchable props are emitted as dynamic batches.
            if view.id.def().loot.is_none() {
                continue;
            }
            let Some(_) = self.prop_library.get(view.id, view.state) else {
                continue;
            };
            let transform = PropMeshLibrary::transform(view);
            let key = PropMeshLibrary::asset_key(view.id, view.state);
            let Some(index) = self
                .prop_prototypes
                .iter()
                .position(|(name, _)| name == &key)
            else {
                continue;
            };
            let batch = PROP_BATCH_BASE + index;
            if batch < BATCH_COUNT {
                let mut instance = InstanceRaw::from_transform(transform);
                if let Some(info) = game.tile_render_info(view.anchor.tile.pos(), view.floor) {
                    let cutaway = game
                        .buildings()
                        .iter()
                        .find(|b| b.id == info.building_id)
                        .map_or(info.building_id, |b| {
                            b.cutaway_slot_at(view.anchor.tile.pos(), view.floor)
                        });
                    let mut meta = crate::mesh::VertexMeta::DEFAULT
                        .with_floor(view.floor)
                        .with_building(cutaway, 0);
                    if info.indoor {
                        meta = meta.with_flags(crate::mesh::MaterialFlags::INDOOR_AMBIENT);
                    }
                    instance = instance.with_meta_override(meta);
                }
                instances[batch].push(instance);
            }
        }
        let door_dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        for door in self.doors.values_mut().flatten() {
            let batch = if door.leaf.garage {
                GARAGE_DOOR_BATCH
            } else {
                DOOR_BATCH
            };
            instances[batch].push(
                InstanceRaw::from_transform(door.leaf.model(door.openness()))
                    .with_tint(door.leaf.tint())
                    .with_meta_override(door.leaf.meta),
            );
            door.advance(door_dt);
        }
        self.motorcycle_wheel_phase.retain(|id, _| {
            frame
                .dynamic
                .vehicles
                .iter()
                .any(|(vehicle_id, _)| vehicle_id == id)
        });
        let vehicle_base = ActorPart::MESH_COUNT + CACHE_BATCH_COUNT;
        for (id, view) in &frame.dynamic.vehicles {
            let VehicleView::Motorcycle(moto) = *view;
            let Some(slot) = motorcycle_slot(*id) else {
                debug_assert!(false, "unexpected motorcycle slot for vehicle {id:?}");
                continue;
            };
            self.ensure_motorcycle_prototypes(ctx, slot, visual_key(*id, moto.condition));
            let forward = moto.body.facing_xy();
            let signed_speed = moto.body.velocity.xy().dot(forward);
            let wheel_direction = if signed_speed < -0.05 { -1.0 } else { 1.0 };
            let speed = moto.speed.abs() * wheel_direction;
            let phase = self.motorcycle_wheel_phase.entry(*id).or_default();
            if dt.is_finite() {
                *phase += speed * dt.clamp(0.0, 0.1) / (0.21 * 2.0);
            }
            let transforms = MotorcycleTransforms::from_view(moto, *phase);
            let slot_base = vehicle_base + slot * MOTORCYCLE_PARTS.len();
            for (index, part) in MOTORCYCLE_PARTS.into_iter().enumerate() {
                // Wear (and not pose) carries damage into the baked vertex colors.
                instances[slot_base + index]
                    .push(InstanceRaw::from_transform(transforms.part_transform(part)));
            }
        }
        for (index, part) in spot_instances(
            game.robot(),
            dt,
            &mut self.spot_phase,
            &mut self.spot_attack_weight,
            &self.spot_pivots,
            &self.spot_feet,
        )
        .into_iter()
        .enumerate()
        {
            instances[SPOT_BATCH + index] = part;
        }
        self.mechs.prepare(game, &camera);
        (camera, frame, lighting, instances, zombies)
    }

    fn batches<'a>(
        actor_prototypes: [PrototypeMeshId; ActorPart::MESH_COUNT],
        cache_prototypes: [PrototypeMeshId; 2],
        motorcycle_prototypes: &[Option<MotorcyclePrototypeSet>; MOTORCYCLE_SLOT_COUNT],
        spot_prototypes: [PrototypeMeshId; spot::PARTS],
        door_prototype: PrototypeMeshId,
        garage_door_prototype: PrototypeMeshId,
        prop_prototypes: &[(String, PrototypeMeshId)],
        instances: &'a [Vec<InstanceRaw>; BATCH_COUNT],
    ) -> Vec<InstanceBatch<'a>> {
        let mut batches = Vec::with_capacity(BATCH_COUNT);
        for (index, mesh) in actor_prototypes.into_iter().enumerate() {
            batches.push(InstanceBatch {
                mesh,
                instances: &instances[index],
            });
        }
        for (index, mesh) in cache_prototypes.into_iter().enumerate() {
            batches.push(InstanceBatch {
                mesh,
                instances: &instances[ActorPart::MESH_COUNT + index],
            });
        }
        for (slot, set) in motorcycle_prototypes.iter().enumerate() {
            let Some(set) = set else {
                continue;
            };
            for (index, mesh) in set.ids.into_iter().enumerate() {
                let batch = ActorPart::MESH_COUNT
                    + CACHE_BATCH_COUNT
                    + slot * MOTORCYCLE_PARTS.len()
                    + index;
                if instances[batch].is_empty() {
                    continue;
                }
                batches.push(InstanceBatch {
                    mesh,
                    instances: &instances[batch],
                });
            }
        }
        for (index, mesh) in spot_prototypes.into_iter().enumerate() {
            batches.push(InstanceBatch {
                mesh,
                instances: &instances[SPOT_BATCH + index],
            });
        }
        batches.push(InstanceBatch {
            mesh: door_prototype,
            instances: &instances[DOOR_BATCH],
        });
        batches.push(InstanceBatch {
            mesh: garage_door_prototype,
            instances: &instances[GARAGE_DOOR_BATCH],
        });
        for (index, (_, mesh)) in prop_prototypes.iter().enumerate() {
            let batch = PROP_BATCH_BASE + index;
            if batch >= BATCH_COUNT || instances[batch].is_empty() {
                continue;
            }
            batches.push(InstanceBatch {
                mesh: *mesh,
                instances: &instances[batch],
            });
        }
        batches
    }

    pub fn render_offscreen(
        &mut self,
        ctx: &GpuContext,
        game: &ActionGame,
        dt: f32,
    ) -> Result<RgbaImage, GpuError> {
        let started = Instant::now();
        let (camera, frame, lighting, instances, zombies) = self.prepare(ctx, game, dt);
        let mut effects = self.effects.prepare_with_muzzles(
            &frame,
            dt,
            self.actors.player_muzzle,
            &self.actors.scavenger_muzzles,
            &self.mechs.muzzles,
            Some(game),
        );
        self.mechs.append_effects(&mut effects);
        let mut batches = Self::batches(
            self.actor_prototypes,
            self.cache_prototypes,
            &self.motorcycle_prototypes,
            self.spot_prototypes,
            self.door_prototype,
            self.garage_door_prototype,
            &self.prop_prototypes,
            &instances,
        );
        batches.extend(self.mechs.batches());
        let prepare_time = started.elapsed();
        let render_started = Instant::now();
        let skinned_draws = Self::skinned_draws(&zombies);
        let rendered = self.renderer.render_offscreen_rgba8_with_skinned(
            ctx,
            &camera,
            &lighting,
            &batches,
            Some(&effects),
            &skinned_draws,
        );
        if rendered.is_ok() {
            self.telemetry.record(
                started,
                prepare_time,
                render_started.elapsed(),
                self.last_frame_stats(),
                false,
            );
        }
        rendered
    }

    fn skinned_draws(zombies: &[PreparedZombie]) -> Vec<SkinnedActorDraw<'_>> {
        zombies
            .iter()
            .map(|zombie| {
                let record = &zombie.record;
                let mut instance = InstanceRaw::from_transform(record.root)
                    .with_tint(record.color_tint)
                    .with_hit_flash_and_emissive(
                        (record.emissive_flash[0].clamp(0.0, 1.0) * 255.0) as u8,
                        (record.emissive_flash[1].clamp(0.0, 1.0) * 255.0) as u8,
                    );
                instance.instance_meta[..2].copy_from_slice(&record.meta_override);
                SkinnedActorDraw {
                    mesh: zombie.mesh,
                    instance,
                    palette: &record.skin_palette,
                }
            })
            .collect()
    }

    pub fn render_to_surface(
        &mut self,
        ctx: &GpuContext,
        surface: &wgpu::Surface<'_>,
        config: &wgpu::SurfaceConfiguration,
        game: &ActionGame,
        dt: f32,
    ) -> Result<SurfaceFrameOutcome, GpuError> {
        let started = Instant::now();
        self.camera.set_display_surface(config.width, config.height);
        let reference_size = self.camera.internal_size();
        let scale = if self.adaptive_resolution {
            self.telemetry.resolution_percent()
        } else {
            100
        };
        let original_iso_scale = self.camera.config().iso_pixels_per_unit;
        if scale < 100 {
            self.camera.set_viewport_and_internal_size(
                self.camera.viewport_size(),
                (reference_size * scale / 100).max(UVec2::ONE),
            );
            let ratio = self.camera.internal_size().y as f32 / reference_size.y as f32;
            self.camera.config_mut().iso_pixels_per_unit *= ratio;
        }
        let (camera, frame, lighting, instances, zombies) = self.prepare(ctx, game, dt);
        self.camera.config_mut().iso_pixels_per_unit = original_iso_scale;
        self.camera.set_display_surface(config.width, config.height);
        let mut effects = self.effects.prepare_with_muzzles(
            &frame,
            dt,
            self.actors.player_muzzle,
            &self.actors.scavenger_muzzles,
            &self.mechs.muzzles,
            Some(game),
        );
        self.mechs.append_effects(&mut effects);
        let mut batches = Self::batches(
            self.actor_prototypes,
            self.cache_prototypes,
            &self.motorcycle_prototypes,
            self.spot_prototypes,
            self.door_prototype,
            self.garage_door_prototype,
            &self.prop_prototypes,
            &instances,
        );
        batches.extend(self.mechs.batches());
        let prepare_time = started.elapsed();
        let render_started = Instant::now();
        let skinned_draws = Self::skinned_draws(&zombies);
        let rendered = self.renderer.render_to_surface_with_skinned(
            ctx,
            surface,
            config,
            &camera,
            &lighting,
            &batches,
            Some(&effects),
            &skinned_draws,
        );
        if let Ok(SurfaceFrameOutcome::Presented { stats, .. }) = rendered {
            self.telemetry.record(
                started,
                prepare_time,
                render_started.elapsed(),
                stats,
                self.adaptive_resolution,
            );
        }
        rendered
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spot_visibility_floor_disabled_and_attack_appearance() {
        let model = super::SpotMeshes::load();
        let mut robot = zombiebox_core::ActionGame::residential(42).robot();
        robot.active = true;
        robot.pose.floor = 2;
        robot.base_z = 6.0;
        let mut phase = 0.0;
        let mut attack = 0.0;
        let healthy = super::spot_instances(
            robot,
            0.1,
            &mut phase,
            &mut attack,
            &model.pivots,
            &model.feet,
        );
        assert!(healthy.iter().all(|part| part.len() == 1));
        assert_eq!((healthy[0][0].instance_meta[0] >> 8) & 0xff, 2);
        assert_eq!(healthy[0][0].model_col3[1], 6.0);
        robot.health = 0;
        let disabled = super::spot_instances(
            robot,
            0.1,
            &mut phase,
            &mut attack,
            &model.pivots,
            &model.feet,
        );
        assert!(disabled.iter().all(|part| part.len() == 1));
        assert_eq!(disabled[0][0].color_tint, [0.55, 0.55, 0.55, 1.0]);
        assert!(disabled[0][0].model_col1[1] < healthy[0][0].model_col1[1]);
        robot.health = 6;
        robot.behavior = zombiebox_core::RobotBehavior::Attack;
        let _ = super::spot_instances(
            robot,
            0.1,
            &mut phase,
            &mut attack,
            &model.pivots,
            &model.feet,
        );
        assert!(attack > 0.0);
        robot.active = false;
        let unloaded = super::spot_instances(
            robot,
            0.1,
            &mut phase,
            &mut attack,
            &model.pivots,
            &model.feet,
        );
        assert!(unloaded.iter().all(Vec::is_empty));
    }

    use super::*;
    use zombiebox_core::{ActionGame, ActionInput, LookInput, Tile3D, Vec2 as SimVec2};

    #[test]
    fn chase_sweep_detects_walls_ceiling_and_near_plane_edges() {
        use zombiebox_core::{
            Aabb3, Collider, ColliderKind, Material, SupportSurface, TerrainSample,
            Vec2 as SimVec2, Vec3 as SimVec3,
        };
        struct BoxWorld(Option<Collider>);
        impl SpatialWorld for BoxWorld {
            fn terrain_at(&self, _: SimVec2) -> Option<TerrainSample> {
                None
            }
            fn supports_at(&self, _: SimVec2, out: &mut Vec<SupportSurface>) {
                out.clear();
            }
            fn colliders_in(&self, _: Aabb3, out: &mut Vec<Collider>) {
                out.clear();
                if let Some(collider) = self.0 {
                    out.push(collider);
                }
            }
        }
        let mut rig = CameraRig::new(1280, 720);
        rig.set_mode(CameraMode::Chase);
        let unobstructed = rig.update(CameraTarget::default(), 0.016);
        let start = render_to_sim_point(unobstructed.focus);
        let end = render_to_sim_point(unobstructed.eye);
        let middle = start + (end - start) * 0.5;
        let wall = ColliderKind::Wall {
            tile: Tile3D::new(0, 0, 0),
        };
        let slab = ColliderKind::BuildingSlab {
            building_id: 1,
            floor: 1,
            is_roof: false,
        };
        for (kind, center, half) in [
            (wall, middle, SimVec3::new(0.1, 1.0, 1.0)),
            (slab, middle, SimVec3::new(1.0, 1.0, 0.1)),
            (
                wall,
                middle + SimVec3::new(0.16, 0.0, 0.0),
                SimVec3::new(0.02, 0.05, 0.05),
            ),
        ] {
            let world = BoxWorld(Some(Collider {
                bounds: Aabb3::from_center_half_extents(center, half),
                kind,
                material: Material::None,
            }));
            let mut test_rig = rig.clone();
            let resolved = resolve_chase_obstruction(&world, &mut test_rig, &unobstructed, 0.016);
            assert!(resolved.eye.distance(resolved.focus) < test_rig.config().chase_distance);
        }

        // Stage 1: a wall beside the right shoulder retracts the lateral offset immediately
        // and eases back out once space returns.
        let anchor_center = render_to_sim_point(rig.chase_anchor_center());
        let right = render_to_sim_vec(unobstructed.right);
        let shoulder_wall = BoxWorld(Some(Collider {
            bounds: Aabb3::from_center_half_extents(
                anchor_center + right * 0.35,
                SimVec3::new(0.05, 1.0, 1.0),
            ),
            kind: wall,
            material: Material::None,
        }));
        let retracted = resolve_chase_obstruction(&shoulder_wall, &mut rig, &unobstructed, 0.016);
        let retracted_offset = retracted.focus.distance(rig.chase_anchor_center());
        assert!(
            retracted_offset < rig.config().chase_shoulder_offset * 0.5,
            "expected right-side wall to retract shoulder offset, got {retracted_offset}"
        );
        assert!((rig.direct_aim_origin_offset().x - retracted_offset).abs() < 1e-5);

        let clear = BoxWorld(None);
        let easing = resolve_chase_obstruction(&clear, &mut rig, &unobstructed, 0.016);
        let easing_offset = easing.focus.distance(rig.chase_anchor_center());
        assert!(
            easing_offset > retracted_offset && easing_offset < rig.config().chase_shoulder_offset,
            "expected shoulder offset to ease out smoothly: {retracted_offset} -> {easing_offset}"
        );
    }

    fn make_test_game() -> ActionGame {
        let mut game = ActionGame::county(42);
        let (_, bike_pos) = game
            .vehicle_views()
            .find_map(|(id, view)| {
                (id.0 & 0xff == 0).then(|| match view {
                    VehicleView::Motorcycle(bike) => (id, bike.body.position.xy()),
                })
            })
            .expect("seed 42 starter motorcycle");
        assert!(game.teleport(Tile3D::from_vec2(bike_pos, 0)).is_some());
        game
    }

    #[test]
    fn seed_42_mount_aligns_view_and_dismount_keeps_facing() {
        let mut game = make_test_game();
        let mut camera = CameraRig::new(320, 180);
        camera.set_mode(CameraMode::Chase);
        Presentation::update_camera(&mut camera, &game, 0.016);
        game.step(ActionInput {
            look: Some(LookInput {
                delta: SimVec2::new(1.0, 0.0),
                ..LookInput::default()
            }),
            ..ActionInput::default()
        });
        let before = Presentation::update_camera(&mut camera, &game, 0.016);

        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        let mounted_id = game.mounted_vehicle().expect("mounted starter bike");
        let heading = game
            .vehicle_views()
            .find_map(|(id, view)| {
                (id == mounted_id).then_some(match view {
                    VehicleView::Motorcycle(bike) => bike.body.heading,
                })
            })
            .unwrap();
        let mounted = Presentation::update_camera(&mut camera, &game, 0.016);
        let expected = heading + std::f32::consts::PI;
        assert!(crate::coords::shortest_angle_delta(expected, before.yaw).abs() > 0.5);
        assert!(crate::coords::shortest_angle_delta(expected, mounted.yaw).abs() < 1e-4);
        assert_eq!(mounted.mode, CameraMode::Chase);

        camera.set_mode(CameraMode::FirstPerson);
        let first_person = Presentation::update_camera(&mut camera, &game, 0.016);
        assert!(crate::coords::shortest_angle_delta(expected, first_person.yaw).abs() < 1e-4);
        game.step(ActionInput {
            interact: true,
            ..ActionInput::default()
        });
        assert!(game.mounted_vehicle().is_none());
        let dismounted = Presentation::update_camera(&mut camera, &game, 0.016);
        assert!(crate::coords::shortest_angle_delta(first_person.yaw, dismounted.yaw).abs() < 1e-4);
        game.step(ActionInput {
            look: Some(LookInput {
                delta: SimVec2::new(0.3, 0.0),
                ..LookInput::default()
            }),
            ..ActionInput::default()
        });
        let looked = Presentation::update_camera(&mut camera, &game, 0.016);
        assert!(crate::coords::shortest_angle_delta(dismounted.yaw, looked.yaw) > 0.29);
    }

    #[test]
    fn motorcycle_riding_preserves_selected_camera_modes() {
        let Ok(ctx) = GpuContext::new_headless() else {
            return;
        };

        let mut presentation = Presentation::new(&ctx, 320, 180);

        for mode in CameraMode::ALL {
            let mut game = make_test_game();
            presentation.camera_mut().set_mode(mode);
            assert_eq!(presentation.camera().mode(), mode);

            // Prepare on foot: camera mode unchanged
            let (frame, ..) = presentation.prepare(&ctx, &game, 0.016);
            assert_eq!(frame.mode, mode);
            assert_eq!(presentation.camera().mode(), mode);

            // Mount motorcycle
            game.step(ActionInput {
                interact: true,
                ..ActionInput::default()
            });
            assert!(game.mounted_vehicle().is_some());

            // Prepare while mounted: camera mode must stay the selected mode!
            let (frame, ..) = presentation.prepare(&ctx, &game, 0.016);
            assert_eq!(
                frame.mode, mode,
                "camera mode must be preserved while riding: expected {:?}, got {:?}",
                mode, frame.mode
            );
            assert_eq!(presentation.camera().mode(), mode);

            // Dismount motorcycle
            game.step(ActionInput {
                interact: true,
                ..ActionInput::default()
            });
            assert!(game.mounted_vehicle().is_none());

            // Prepare after dismount: camera mode still unchanged
            let (frame, ..) = presentation.prepare(&ctx, &game, 0.016);
            assert_eq!(frame.mode, mode);
            assert_eq!(presentation.camera().mode(), mode);
        }
    }

    #[test]
    fn batch_layout_keeps_motorcycle_slots_before_doors() {
        assert_eq!(MOTORCYCLE_BATCH_COUNT, 16);
        assert_eq!(
            DOOR_BATCH,
            ActorPart::MESH_COUNT + CACHE_BATCH_COUNT + MOTORCYCLE_BATCH_COUNT + spot::PARTS
        );
        for slot in 0..MOTORCYCLE_SLOT_COUNT {
            for part in 0..MOTORCYCLE_PARTS.len() {
                let index = ActorPart::MESH_COUNT + CACHE_BATCH_COUNT + slot * 4 + part;
                assert!(
                    index < DOOR_BATCH,
                    "vehicle batch {index} overlaps door batch"
                );
            }
        }
    }

    #[test]
    fn motorcycle_prototype_cache_is_bounded_reused_and_retained() {
        let Ok(ctx) = GpuContext::new_headless() else {
            return;
        };
        let mut presentation = Presentation::new(&ctx, 320, 180);
        let base = presentation.renderer.prototype_count();
        assert!(
            presentation
                .motorcycle_prototypes
                .iter()
                .all(Option::is_none)
        );

        let id0 = zombiebox_core::VehicleId(0xABCD_EF00);
        let pristine = visual_key(id0, 100);
        presentation.ensure_motorcycle_prototypes(&ctx, 0, pristine);
        let set0 = presentation.motorcycle_prototypes[0].expect("slot 0 uploaded");
        assert_eq!(set0.key, pristine);
        assert_eq!(presentation.renderer.prototype_count(), base + 4);

        // An unchanged key must reuse the same four IDs.
        presentation.ensure_motorcycle_prototypes(&ctx, 0, pristine);
        assert_eq!(presentation.renderer.prototype_count(), base + 4);
        assert_eq!(presentation.motorcycle_prototypes[0].unwrap().ids, set0.ids);

        // A new damage bucket updates the same IDs in place.
        let damaged = visual_key(id0, 19);
        assert_ne!(damaged, pristine);
        presentation.ensure_motorcycle_prototypes(&ctx, 0, damaged);
        assert_eq!(presentation.renderer.prototype_count(), base + 4);
        assert_eq!(presentation.motorcycle_prototypes[0].unwrap().ids, set0.ids);
        assert_eq!(presentation.motorcycle_prototypes[0].unwrap().key, damaged);

        // Every other slot gets its own distinct set.
        let mut ids = std::collections::HashSet::new();
        ids.extend(set0.ids);
        for slot in 1..MOTORCYCLE_SLOT_COUNT {
            let key = visual_key(zombiebox_core::VehicleId(0xABCD_EF00 | slot as u64), 100);
            presentation.ensure_motorcycle_prototypes(&ctx, slot, key);
            let set = presentation.motorcycle_prototypes[slot].expect("slot uploaded");
            assert_eq!(set.key, key);
            for id in set.ids {
                assert!(ids.insert(id), "prototype id reused across slots");
            }
        }
        assert_eq!(presentation.renderer.prototype_count(), base + 16);

        // Reset must not drop or reallocate prototype slots.
        presentation.reset();
        let retained: Vec<_> = presentation
            .motorcycle_prototypes
            .iter()
            .map(|set| set.expect("reset retains populated slots").key)
            .collect();
        for (slot, key) in retained.into_iter().enumerate() {
            presentation.ensure_motorcycle_prototypes(&ctx, slot, key);
        }
        assert_eq!(presentation.renderer.prototype_count(), base + 16);

        // The real render path updates an existing slot rather than growing the cache.
        let game = make_test_game();
        presentation
            .render_offscreen(&ctx, &game, 0.016)
            .expect("offscreen frame");
        let after_first = presentation.renderer.prototype_count();
        assert!(after_first <= base + 16);
        presentation
            .render_offscreen(&ctx, &game, 0.016)
            .expect("offscreen frame");
        assert_eq!(presentation.renderer.prototype_count(), after_first);
    }
}
