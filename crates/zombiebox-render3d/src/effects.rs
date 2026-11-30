//! Transient, visibility-gated CPU effect geometry.
use crate::{
    FrameSnapshot,
    mesh::{
        FaceMask, GeometryTag, MaterialFlags, MeshBuffer, MeshBuilder, VertexMeta, emit_box_min_max,
    },
};
use glam::Vec3;
use zombiebox_core::{
    ActionEvent, Floor, MotorcyclePhase, ProjectileKind, TileVisibility, Vec3 as SimVec3,
    VehicleView,
};

#[derive(Clone, Copy)]
struct Spark {
    at: SimVec3,
    floor: Floor,
    color: [f32; 4],
    life: f32,
    duration: f32,
    size: f32,
}
#[derive(Clone, Copy)]
struct Flame {
    from: SimVec3,
    to: SimVec3,
    floor: Floor,
    life: f32,
    duration: f32,
    width: f32,
    molten: bool,
}
#[derive(Clone, Copy)]
struct Trace {
    from: SimVec3,
    to: SimVec3,
    floor: Floor,
    life: f32,
}
/// Effects are retained for a short, bounded interval and never mutate the simulation.
#[derive(Default)]
pub struct Effects {
    sparks: Vec<Spark>,
    traces: Vec<Trace>,
    flames: Vec<Flame>,
}
impl Effects {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn prepare(&mut self, frame: &FrameSnapshot, dt: f32) -> MeshBuffer {
        self.prepare_with_muzzles(frame, dt, None, &[])
    }
    pub(crate) fn prepare_with_muzzles(
        &mut self,
        frame: &FrameSnapshot,
        dt: f32,
        muzzle: Option<SimVec3>,
        scavenger_muzzles: &[(u64, SimVec3)],
    ) -> MeshBuffer {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        for s in &mut self.sparks {
            s.life -= dt
        }
        self.sparks.retain(|s| s.life > 0.0);
        for f in &mut self.flames {
            f.life -= dt;
        }
        self.flames.retain(|f| f.life > 0.0);
        for t in &mut self.traces {
            t.life -= dt
        }
        self.traces.retain(|t| t.life > 0.0);
        for event in &frame.events {
            match *event {
                ActionEvent::ShotFired { muzzle, floor, .. }
                | ActionEvent::SurvivorShot { muzzle, floor }
                | ActionEvent::ScavengerShot { muzzle, floor, .. } => {
                    self.add(muzzle, floor, [1.0, 0.73, 0.25, 1.0], 0.08, 0.13)
                }
                ActionEvent::Flame { from, to, floor }
                | ActionEvent::ScavengerFlame {
                    from, to, floor, ..
                } => {
                    // Each emitter uses its own posed socket, never the player socket.
                    let socket = match *event {
                        ActionEvent::Flame { .. } => muzzle,
                        ActionEvent::ScavengerFlame { id, .. } => id.view_id().and_then(|id| {
                            scavenger_muzzles
                                .iter()
                                .find(|(key, _)| *key == id)
                                .map(|(_, p)| *p)
                        }),
                        _ => None,
                    };
                    let from = socket
                        .filter(|p| (*p - from).length() < 1.5 && (*p - to).length() > 0.01)
                        .unwrap_or(from);
                    // Segment at tile-scale so discovery gating cannot reveal a hidden room.
                    let delta = to - from;
                    let steps = ((delta.length() * 3.0).ceil() as usize).clamp(1, 24);
                    for i in 0..steps {
                        let a = i as f32 / steps as f32;
                        let b = (i + 1) as f32 / steps as f32;
                        self.flames.push(Flame {
                            from: from + delta * a,
                            to: from + delta * b,
                            floor,
                            life: 0.12,
                            duration: 0.12,
                            width: 0.07 + 0.19 * b,
                            molten: false,
                        });
                    }
                }
                ActionEvent::ThermalReaction { at, pos, melted } => {
                    self.flames.push(Flame {
                        from: pos,
                        to: pos + SimVec3::Z * if melted { -0.30 } else { 0.55 },
                        floor: at.floor,
                        life: 0.32,
                        duration: 0.32,
                        width: if melted { 0.07 } else { 0.22 },
                        molten: melted,
                    });
                }
                ActionEvent::ElectricShock { at, pos } => {
                    for i in 0..6 {
                        let angle = i as f32 * std::f32::consts::TAU / 6.0;
                        let offset = SimVec3::new(
                            angle.cos() * 0.24,
                            angle.sin() * 0.24,
                            0.08 + (i % 2) as f32 * 0.14,
                        );
                        self.add(pos + offset, at.floor, [0.48, 0.85, 1.0, 1.0], 0.18, 0.055);
                    }
                    self.add(pos, at.floor, [0.88, 0.98, 1.0, 1.0], 0.12, 0.11);
                }
                ActionEvent::BulletTrace { from, to, .. } => self.traces.push(Trace {
                    from,
                    to,
                    floor: frame.dynamic.active_floor,
                    life: 0.08,
                }),
                ActionEvent::MaterialHit {
                    at,
                    hit_pos,
                    destroyed,
                    ..
                } => self.add(
                    hit_pos,
                    at.floor,
                    [0.75, 0.60, 0.40, 1.0],
                    if destroyed { 0.32 } else { 0.18 },
                    if destroyed { 0.15 } else { 0.08 },
                ),
                ActionEvent::StructuralCollapse { at, pos } => {
                    self.add(pos, at.floor, [0.55, 0.48, 0.40, 1.0], 0.4, 0.22)
                }
                ActionEvent::MonsterHit { hit_pos, floor, .. } => {
                    self.add(hit_pos, floor, [0.65, 0.10, 0.08, 1.0], 0.25, 0.10)
                }
                ActionEvent::MonsterDown { at, floor, .. } => {
                    self.add(at, floor, [0.50, 0.07, 0.06, 1.0], 0.35, 0.17)
                }
                ActionEvent::RocketBlast { at, floor, radius }
                | ActionEvent::FuelPumpBlast { at, floor, radius } => {
                    self.add(
                        at,
                        floor,
                        [1.0, 0.65, 0.12, 1.0],
                        0.22,
                        (radius * 0.12).clamp(0.15, 0.5),
                    );
                    for i in 0..8 {
                        let angle = i as f32 * std::f32::consts::TAU / 8.0;
                        let reach = (radius * 0.45).clamp(0.3, 1.2);
                        self.flames.push(Flame {
                            from: at,
                            to: at
                                + SimVec3::new(
                                    angle.cos() * reach,
                                    angle.sin() * reach,
                                    0.25 + reach * 0.35,
                                ),
                            floor,
                            life: 0.27,
                            duration: 0.27,
                            width: 0.25,
                            molten: false,
                        });
                    }
                }
                ActionEvent::BloaterBurst {
                    at, floor, radius, ..
                } => self.add(
                    at,
                    floor,
                    [0.55, 0.73, 0.20, 1.0],
                    0.4,
                    (radius * 0.16).clamp(0.15, 0.6),
                ),
                _ => {}
            }
        }
        // Keep memory bounded even after a long catch-up frame with many events.
        if self.sparks.len() > 1024 {
            self.sparks.drain(..self.sparks.len() - 1024);
        }
        if self.flames.len() > 512 {
            self.flames.drain(..self.flames.len() - 512);
        }
        if self.traces.len() > 256 {
            self.traces.drain(..self.traces.len() - 256);
        }
        let mut mesh = MeshBuilder::new();
        for s in &self.sparks {
            // Impact sparks are local surface effects: keep them tied to tile discovery
            // so a hidden room does not leak its damage state through the shroud.
            if tile_visible(frame, s.at, s.floor) {
                let fraction = (s.life / s.duration).clamp(0.0, 1.0);
                cube(
                    &mut mesh,
                    s.at,
                    s.size * (0.5 + 0.5 * fraction),
                    s.color,
                    s.floor,
                );
            }
        }
        for flame in &self.flames {
            let midpoint = (flame.from + flame.to) * 0.5;
            if tile_visible(frame, midpoint, flame.floor) {
                emit_flame(&mut mesh, *flame);
            }
        }
        for &(tile, pos) in &frame.dynamic.rain {
            if tile_visible(frame, pos, tile.floor) {
                let env = frame.dynamic.environment;
                if env.weather == zombiebox_core::WeatherKind::LightRain
                    && frame.dynamic.clear_day
                    && (tile.x + tile.y).rem_euclid(4) != 0
                {
                    continue;
                }
                let snow =
                    frame.dynamic.clear_day && env.weather == zombiebox_core::WeatherKind::Snow;
                let phase = ((frame.dynamic.sim_tick as f32 * if snow { 0.025 } else { 0.17 }
                    + tile.x as f32 * 0.31
                    + tile.y as f32 * 0.53)
                    .sin()
                    * 437.0)
                    .fract()
                    .abs();
                let top = pos + SimVec3::new(0.14, 0.08, 0.2 + phase * 6.0);
                let wind = env.wind.direction;
                let drift =
                    f32::from(env.wind.speed_kmh) / 1000.0 * if snow { 0.008 } else { 0.003 };
                streak(
                    &mut mesh,
                    top,
                    top + SimVec3::new(
                        wind[0] as f32 * drift,
                        wind[1] as f32 * drift,
                        if snow { -0.07 } else { -0.24 },
                    ),
                    if snow { 0.025 } else { 0.012 },
                    if snow {
                        [0.88, 0.90, 0.91, 0.9]
                    } else {
                        [0.64, 0.67, 0.69, 0.8]
                    },
                    tile.floor,
                );
            }
        }
        for &(tile, pos) in &frame.dynamic.sprinkler {
            if tile_visible(frame, pos, tile.floor) {
                let phase = ((frame.dynamic.sim_tick as f32 * 0.13 + tile.x as f32 * 0.47).sin()
                    + 1.0)
                    * 0.5;
                for i in 0..3 {
                    let x = (i as f32 - 1.0) * 0.22;
                    let top = pos + SimVec3::new(x, 0.0, 0.55 + phase * 0.65);
                    streak(
                        &mut mesh,
                        top,
                        top + SimVec3::new(x * 0.25, 0.06, -0.28),
                        0.018,
                        [0.65, 0.86, 0.98, 1.0],
                        tile.floor,
                    );
                }
            }
        }
        for &(tile, pos) in &frame.dynamic.burning {
            if tile_visible(frame, pos, tile.floor) {
                let phase = (frame.dynamic.sim_tick % 30) as f32 / 30.0;
                for i in 0..3 {
                    let offset =
                        SimVec3::new((i as f32 - 1.0) * 0.19, (i as f32 * 2.0).sin() * 0.12, 0.02);
                    emit_flame(
                        &mut mesh,
                        Flame {
                            from: pos + offset,
                            to: pos
                                + offset
                                + SimVec3::Z * (0.48 + 0.13 * (phase * 6.28 + i as f32).sin()),
                            floor: tile.floor,
                            life: 1.0 - phase * 0.9,
                            duration: 1.0,
                            width: 0.15,
                            molten: false,
                        },
                    );
                }
            }
        }
        for trace in &self.traces {
            // Tracers always originate from an actor the player can see (shooters need
            // line of sight before firing; player shots start at the player), so the
            // depth buffer is the correct visibility policy. Floor-tile gating here
            // made tracers pop between visible/explored tiles mid-flight.
            let d = trace.to - trace.from;
            let len = (d.x * d.x + d.y * d.y + d.z * d.z).sqrt();
            let steps = ((len / 0.2).ceil() as usize).clamp(1, 512);
            for i in 0..steps {
                let a = i as f32 / steps as f32;
                let b = (i + 1) as f32 / steps as f32;
                let p = trace.from + d * ((a + b) * 0.5);
                cube(&mut mesh, p, 0.035, [1.0, 0.82, 0.45, 1.0], trace.floor);
            }
        }
        for p in &frame.dynamic.projectiles {
            // Projectiles are 3D actors: rely on the shared depth pass for world
            // occlusion and on the authoritative gameplay LOS flag for secrecy. The
            // floor tile under the projectile is deliberately irrelevant.
            if p.visible_to_player {
                let col = match p.kind {
                    ProjectileKind::Rocket => [1.0, 0.45, 0.12, 1.0],
                    ProjectileKind::ShooterBolt => [0.35, 0.90, 0.28, 1.0],
                };
                cube(&mut mesh, p.position, p.radius.max(0.07), col, p.floor);
            }
        }
        for blast in &frame.dynamic.blasts {
            if tile_visible(frame, blast.position, blast.floor) {
                let col = match blast.kind {
                    crate::scene::BlastSnapshotKind::Rocket => [1.0, 0.43, 0.12, 1.0],
                    crate::scene::BlastSnapshotKind::BloaterCaustic => [0.56, 0.75, 0.20, 1.0],
                };
                cube(
                    &mut mesh,
                    blast.position,
                    (blast.radius * 0.18 * (1.0 - blast.progress).max(0.1)).clamp(0.08, 0.6),
                    col,
                    blast.floor,
                );
            }
        }
        for (_, view) in &frame.dynamic.vehicles {
            let VehicleView::Motorcycle(bike) = *view;
            if bike.phase != MotorcyclePhase::Skidding || bike.speed.abs() < 0.5 {
                continue;
            }
            let h = bike.body.heading;
            let forward = Vec3::new(h.cos(), 0.0, h.sin());
            let side = Vec3::new(-h.sin(), 0.0, h.cos());
            let center = Vec3::new(
                bike.body.position.x,
                bike.body.position.z + 0.025,
                bike.body.position.y,
            ) - forward * 0.55;
            let half_len = 0.45;
            let half_w = 0.055;
            let a = center - forward * half_len - side * half_w;
            let b = center - forward * half_len + side * half_w;
            let c = center + forward * half_len + side * half_w;
            let d = center + forward * half_len - side * half_w;
            let meta = VertexMeta::DEFAULT
                .with_tag(GeometryTag::Effect)
                .with_flags(MaterialFlags::UNLIT);
            mesh.push_quad_with_normal(a, b, c, d, Vec3::Y, [0.12, 0.11, 0.10, 1.0], meta);
        }
        mesh.build()
    }
    fn add(&mut self, at: SimVec3, floor: Floor, color: [f32; 4], duration: f32, size: f32) {
        self.sparks.push(Spark {
            at,
            floor,
            color,
            life: duration,
            duration,
            size,
        });
    }
}
/// Local fog-of-war gate for surface-bound effects (impact sparks, blasts).
///
/// Projectiles and tracers intentionally do not use this: they carry authoritative
/// 3D positions and are resolved by depth testing (and, for projectiles, a 3D LOS
/// flag computed by the gameplay layer).
fn tile_visible(frame: &FrameSnapshot, p: SimVec3, floor: Floor) -> bool {
    frame
        .dynamic
        .local_visibility
        .visibility_at(zombiebox_core::Tile3D::from_vec2(p.xy(), floor))
        == TileVisibility::Visible
}
fn streak(
    mesh: &mut MeshBuilder,
    from: SimVec3,
    to: SimVec3,
    width: f32,
    color: [f32; 4],
    floor: Floor,
) {
    let a = Vec3::new(from.x, from.z, from.y);
    let b = Vec3::new(to.x, to.z, to.y);
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(floor)
        .with_flags(MaterialFlags::UNLIT);
    for side in [Vec3::X * width, Vec3::Z * width] {
        mesh.push_triangle(a - side, a + side, b, color, meta);
        mesh.push_triangle(b, a + side, a - side, color, meta);
    }
}
// Crossed, double-sided tapered tongues remain legible from all camera angles.
fn emit_flame(mesh: &mut MeshBuilder, flame: Flame) {
    let convert = |p: SimVec3| Vec3::new(p.x, p.z, p.y);
    let age = 1.0 - (flame.life / flame.duration).clamp(0.0, 1.0);
    let from = convert(flame.from);
    let to = convert(flame.to);
    let axis = to - from;
    if axis.length_squared() < 1e-8 {
        return;
    }
    let direction = axis.normalize();
    let side = direction.cross(Vec3::Y).normalize_or_zero();
    let side = if side.length_squared() < 0.01 {
        Vec3::X
    } else {
        side
    };
    let other = direction.cross(side).normalize_or_zero();
    let flicker = 0.78 + 0.22 * (age * 21.0 + from.x * 7.0 + from.z * 11.0).sin();
    let width = flame.width * flicker;
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(flame.floor)
        .with_flags(MaterialFlags::UNLIT);
    for side in [side, other] {
        // Tip stays on the simulated segment, including at a wall-clipped endpoint.
        for (scale, color) in [
            (1.0, [1.0, 0.30, 0.025, 1.0]),
            (0.48, [1.0, 0.82, 0.22, 1.0]),
        ] {
            let base = from + axis * if flame.molten { age * 0.45 } else { 0.0 };
            let mid = from + axis * (0.42 + 0.08 * (age * 17.0).sin());
            let w = width * scale;
            let left = mid - side * w;
            let right = mid + side * w;
            let root_l = base - side * w * 0.35;
            let root_r = base + side * w * 0.35;
            for (a, b, c) in [
                (root_l, left, to),
                (root_l, to, root_r),
                (root_r, to, right),
            ] {
                mesh.push_triangle(a, b, c, color, meta);
                mesh.push_triangle(c, b, a, color, meta);
            }
        }
    }
}
fn cube(mesh: &mut MeshBuilder, p: SimVec3, r: f32, color: [f32; 4], floor: Floor) {
    let center = Vec3::new(p.x, p.z, p.y);
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(floor)
        .with_flags(MaterialFlags::UNLIT);
    emit_box_min_max(
        mesh,
        center - Vec3::splat(r),
        center + Vec3::splat(r),
        FaceMask::ALL,
        color,
        meta,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SceneManager;
    use zombiebox_core::{ActionGame, ProjectileId, ProjectileView, Vec2, Weapon};

    #[test]
    fn effects_follow_visibility_and_expire() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new();
        let mut frame = scene.prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        let p = frame.dynamic.player.foot_pos;
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        frame.events.push(ActionEvent::ShotFired {
            weapon: Weapon::Pistol,
            from: p,
            muzzle: p,
            floor: 0,
            facing: Vec2::new(1.0, 0.0),
            dir: SimVec3::new(1.0, 0.0, 0.0),
        });
        let mut effects = Effects::new();
        let mesh = effects.prepare(&frame, 0.0);
        assert!(!mesh.is_empty());
        mesh.validate().unwrap();
        frame.events.clear();
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        assert!(effects.prepare(&frame, 0.01).is_empty());
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        assert!(effects.prepare(&frame, 0.1).is_empty());
    }

    #[test]
    fn flame_stream_and_target_reactions_produce_visible_geometry() {
        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        let from = frame.dynamic.player.foot_pos + SimVec3::Z;
        let to = from + SimVec3::X * 2.0;
        let tile = zombiebox_core::Tile3D::from_vec2(to.xy(), 0);
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        frame.events = vec![ActionEvent::Flame { from, to, floor: 0 }];
        let mut effects = Effects::new();
        let stream = effects.prepare(&frame, 0.0);
        stream.validate().unwrap();
        assert!(!stream.is_empty());
        assert_eq!(effects.flames.first().unwrap().from, from);
        assert_eq!(effects.flames.last().unwrap().to, to);
        let visual_muzzle = from + SimVec3::new(0.1, 0.1, 0.0);
        let mut aligned = Effects::new();
        aligned.prepare_with_muzzles(&frame, 0.0, Some(visual_muzzle), &[]);
        assert_eq!(aligned.flames.first().unwrap().from, visual_muzzle);
        assert_eq!(aligned.flames.last().unwrap().to, to);
        assert!(
            stream
                .vertices
                .iter()
                .all(|v| v.position[0] >= from.x - 0.001 && v.position[0] <= to.x + 0.001),
            "stream must stop at the simulated impact"
        );
        assert!(stream.vertices.iter().any(|v| v.color[1] > 0.7));
        assert!(stream.vertices.iter().any(|v| v.color[1] < 0.4));
        for melted in [false, true] {
            let mut effects = Effects::new();
            frame.events = vec![ActionEvent::ThermalReaction {
                at: tile,
                pos: to,
                melted,
            }];
            let mesh = effects.prepare(&frame, 0.0);
            mesh.validate().unwrap();
            assert!(!mesh.is_empty());
            let tip = effects.flames[0].to;
            assert_eq!(tip.z < to.z, melted);
            frame.events.clear();
            for _ in 0..4 {
                effects.prepare(&frame, 0.1);
            }
            assert!(effects.flames.is_empty());
        }
    }

    #[test]
    fn projectile_visibility_is_decoupled_from_floor_tiles() {
        let game = ActionGame::residential(42);
        let mut scene = SceneManager::new();
        let mut frame = scene.prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.events.clear();
        // Simulate the projectile crossing an explored/shrouded floor tile.
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        let p = frame.dynamic.player.foot_pos;
        let projectile_pos = SimVec3::new(p.x, p.y, p.z + 1.8);
        frame.dynamic.projectiles.push(ProjectileView {
            id: ProjectileId(7),
            kind: ProjectileKind::ShooterBolt,
            position: projectile_pos,
            velocity: SimVec3::new(1.0, 0.0, 0.0),
            radius: 0.12,
            pos: projectile_pos.xy(),
            dir: Vec2::new(1.0, 0.0),
            floor: 0,
            z: projectile_pos.z,
            visible_to_player: true,
        });

        let mut effects = Effects::new();
        let mesh = effects.prepare(&frame, 0.0);
        assert!(
            !mesh.is_empty(),
            "projectile with 3D LOS must render above a hidden floor tile"
        );
        mesh.validate().unwrap();

        frame.dynamic.projectiles[0].visible_to_player = false;
        assert!(
            effects.prepare(&frame, 0.0).is_empty(),
            "projectile without 3D LOS is culled even when floor tiles are visible"
        );
    }
}
