//! Transient, visibility-gated CPU effect geometry.
use crate::{
    FrameSnapshot,
    animation::MuzzlePose,
    mesh::{
        FaceMask, GeometryTag, MaterialFlags, MeshBuffer, MeshBuilder, VertexMeta, emit_box_min_max,
    },
    scene::{BlastSnapshotKind, HeatedTileSnapshot, point_has_line_of_sight},
};
use glam::Vec3;
use zombiebox_core::{
    ActionEvent, ActionGame, FLOOR_H, Floor, MaterialCategory, MechWeapon, MotorcyclePhase,
    ProjectileKind, ScavengerCueKind, TileVisibility, Vec2 as SimVec2, Vec3 as SimVec3,
    VehicleView, Weapon,
};

#[derive(Clone, Copy)]
struct Spark {
    at: SimVec3,
    vel: SimVec3,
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
    age: f32,
    duration: f32,
    speed: f32,
    streak_len: f32,
    half_width: f32,
    total_len: f32,
    roll: f32,
}
#[derive(Clone, Copy)]
struct MuzzleFlash {
    pos: SimVec3,
    forward: SimVec3,
    floor: Floor,
    weapon: Weapon,
    age: f32,
    duration: f32,
    roll: f32,
    first_person: bool,
}
#[derive(Clone, Copy)]
struct SmokeWisp {
    pos: SimVec3,
    vel: SimVec3,
    floor: Floor,
    age: f32,
    duration: f32,
    start_radius: f32,
    end_radius: f32,
    color: [f32; 3],
    peak_alpha: f32,
    roll: f32,
}
#[derive(Clone, Copy)]
struct ImpactStreak {
    origin: SimVec3,
    vel: SimVec3,
    gravity: f32,
    floor: Floor,
    age: f32,
    duration: f32,
    half_width: f32,
    tail_dt: f32,
    head_color: [f32; 4],
    tail_color: [f32; 4],
    roll: f32,
}

const MAX_LIVE_BLASTS: usize = 16;
const MAX_LIVE_FLASHES: usize = 64;
const MAX_LIVE_WISPS: usize = 256;
const MAX_LIVE_IMPACT_STREAKS: usize = 512;
const MAX_FIRE_SMOKE_SOURCES: usize = 24;
const TRACER_INITIAL_ADVANCE: f32 = 0.012;
const TRACER_HEAD_COLOR: [f32; 4] = [1.0, 0.98, 0.88, 0.95];
const TRACER_BODY_COLOR: [f32; 4] = [1.0, 0.72, 0.28, 0.55];
const TRACER_TAIL_COLOR: [f32; 4] = [0.9, 0.5, 0.18, 0.0];
const MUZZLE_SANITY_DISTANCE: f32 = 2.0;

#[derive(Clone, Copy)]
struct Blast {
    at: SimVec3,
    floor: Floor,
    radius: f32,
    age: f32,
    kind: BlastSnapshotKind,
}

#[derive(Clone, Copy)]
struct RecentShot {
    sim_muzzle: SimVec3,
    weapon: Weapon,
    floor: Floor,
    pose: Option<MuzzlePose>,
}

/// Effects are retained for a short, bounded interval and never mutate the simulation.
#[derive(Default)]
pub struct Effects {
    sparks: Vec<Spark>,
    flashes: Vec<MuzzleFlash>,
    wisps: Vec<SmokeWisp>,
    impact_streaks: Vec<ImpactStreak>,
    traces: Vec<Trace>,
    flames: Vec<Flame>,
    blasts: Vec<Blast>,
    shot_seq: u32,
}
impl Effects {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    pub fn prepare(&mut self, frame: &FrameSnapshot, dt: f32) -> MeshBuffer {
        self.prepare_with_muzzles(frame, dt, None, &[], &[], None)
    }
    pub(crate) fn prepare_with_muzzles(
        &mut self,
        frame: &FrameSnapshot,
        dt: f32,
        muzzle: Option<MuzzlePose>,
        scavenger_muzzles: &[(u64, MuzzlePose)],
        mech_muzzles: &[(u64, MuzzlePose)],
        game: Option<&ActionGame>,
    ) -> MeshBuffer {
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        for s in &mut self.sparks {
            s.life -= dt;
            s.at += s.vel * dt;
        }
        self.sparks.retain(|s| s.life > 0.0);
        for flash in &mut self.flashes {
            flash.age += dt;
        }
        self.flashes.retain(|flash| flash.age < flash.duration);
        for wisp in &mut self.wisps {
            wisp.age += dt;
        }
        self.wisps.retain(|wisp| wisp.age < wisp.duration);
        for impact in &mut self.impact_streaks {
            impact.age += dt;
        }
        self.impact_streaks
            .retain(|impact| impact.age < impact.duration);
        for f in &mut self.flames {
            f.life -= dt;
        }
        self.flames.retain(|f| f.life > 0.0);
        for t in &mut self.traces {
            t.age += dt;
        }
        self.traces.retain(|t| t.age < t.duration);
        for blast in &mut self.blasts {
            blast.age += dt;
        }
        self.blasts
            .retain(|blast| blast.age < blast.kind.duration_seconds());

        let mut recent_shots: Vec<RecentShot> = Vec::new();
        for (event_index, event) in frame.events.iter().enumerate() {
            match *event {
                ActionEvent::ShotFired {
                    weapon,
                    muzzle: sim_muzzle,
                    floor,
                    facing,
                    dir,
                    ..
                } => {
                    let pose =
                        muzzle.filter(|p| (p.pos - sim_muzzle).length() < MUZZLE_SANITY_DISTANCE);
                    recent_shots.push(RecentShot {
                        sim_muzzle,
                        weapon,
                        floor,
                        pose,
                    });
                    if weapon != Weapon::Flamethrower {
                        let (pos, forward, first_person) = pose.map_or_else(
                            || (sim_muzzle, fallback_shot_dir(dir, facing), false),
                            |p| (p.pos, p.forward, p.is_first_person),
                        );
                        self.add_muzzle_flash_and_smoke(pos, forward, floor, weapon, first_person);
                    }
                }
                ActionEvent::ScavengerShot {
                    id,
                    weapon,
                    muzzle: sim_muzzle,
                    floor,
                } => {
                    let pose = id
                        .view_id()
                        .and_then(|key| {
                            scavenger_muzzles
                                .iter()
                                .find(|(k, _)| *k == key)
                                .map(|(_, p)| *p)
                        })
                        .filter(|p| (p.pos - sim_muzzle).length() < MUZZLE_SANITY_DISTANCE);
                    recent_shots.push(RecentShot {
                        sim_muzzle,
                        weapon,
                        floor,
                        pose,
                    });
                    if weapon != Weapon::Flamethrower {
                        let (pos, forward) = pose.map_or_else(
                            || {
                                let inferred = peek_trace_dir(
                                    &frame.events[event_index + 1..],
                                    weapon,
                                    sim_muzzle,
                                )
                                .unwrap_or(SimVec3::X);
                                (sim_muzzle, inferred)
                            },
                            |p| (p.pos, p.forward),
                        );
                        self.add_muzzle_flash_and_smoke(pos, forward, floor, weapon, false);
                    }
                }
                ActionEvent::SurvivorShot {
                    muzzle: sim_muzzle,
                    floor,
                } => {
                    let pose = scavenger_muzzles
                        .iter()
                        .map(|(_, p)| *p)
                        .filter(|p| (p.pos - sim_muzzle).length() < 1.5)
                        .min_by(|a, b| {
                            (a.pos - sim_muzzle)
                                .length_squared()
                                .total_cmp(&(b.pos - sim_muzzle).length_squared())
                        });
                    let (pos, forward) = pose.map_or((sim_muzzle, SimVec3::X), |p| (p.pos, p.forward));
                    self.add_muzzle_flash_and_smoke(pos, forward, floor, Weapon::Pistol, false);
                }
                ActionEvent::Flame { from, to, floor }
                | ActionEvent::ScavengerFlame {
                    from, to, floor, ..
                }
                | ActionEvent::MechShot {
                    weapon: MechWeapon::Flamethrower,
                    from,
                    to,
                    floor,
                    ..
                } => {
                    // Each emitter uses its own posed socket, never the player socket.
                    let socket = match *event {
                        ActionEvent::Flame { .. } => muzzle.map(|p| p.pos),
                        ActionEvent::ScavengerFlame { id, .. } => id.view_id().and_then(|id| {
                            scavenger_muzzles
                                .iter()
                                .find(|(key, _)| *key == id)
                                .map(|(_, p)| p.pos)
                        }),
                        ActionEvent::MechShot { id, .. } => mech_muzzles
                            .iter()
                            .find(|(key, _)| *key == id)
                            .map(|(_, pose)| pose.pos)
                            .filter(|p| (to - *p).dot(to - from) > 0.01),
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
                    let pos = from + delta * 0.85;
                    if effect_visible(frame, game, pos, floor) {
                        self.wisps.push(SmokeWisp {
                            pos,
                            vel: SimVec3::Z * 1.05 + smoke_wind(frame),
                            floor,
                            age: 0.0,
                            duration: 0.64,
                            start_radius: 0.09,
                            end_radius: 0.33,
                            color: [0.30, 0.28, 0.25],
                            peak_alpha: 0.25,
                            roll: pos.x * 0.63 + pos.y * 0.39,
                        });
                    }
                }
                ActionEvent::MechShot {
                    id,
                    weapon: MechWeapon::Gatling,
                    from,
                    floor,
                    ..
                } => {
                    let pose = mech_muzzles
                        .iter()
                        .find(|(key, _)| *key == id)
                        .map(|(_, pose)| *pose);
                    recent_shots.push(RecentShot {
                        sim_muzzle: from,
                        weapon: Weapon::AssaultRifle,
                        floor,
                        pose,
                    });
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
                ActionEvent::BulletTrace {
                    weapon,
                    from,
                    to,
                    hit_normal,
                    hit_material,
                } => {
                    let paired = recent_shots
                        .iter()
                        .rev()
                        .find(|s| s.weapon == weapon && (s.sim_muzzle - from).length_squared() < 0.01)
                        .or_else(|| recent_shots.iter().rev().find(|s| s.weapon == weapon));
                    let floor = paired.map_or(frame.dynamic.active_floor, |s| s.floor);
                    let pose = paired.and_then(|s| s.pose);
                    self.add_bullet_trace(weapon, from, to, floor, pose, hit_normal, hit_material);
                }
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
                ActionEvent::ScavengerCue {
                    id,
                    at,
                    kind: ScavengerCueKind::Heal,
                } => {
                    let floor = id
                        .view_id()
                        .and_then(|vid| {
                            frame
                                .dynamic
                                .survivors
                                .iter()
                                .find(|s| s.id == vid)
                                .map(|s| s.pose.floor)
                        })
                        .unwrap_or(frame.dynamic.active_floor);
                    const HEAL_SPARK_COUNT: usize = 6;
                    let center = at + SimVec3::Z * 0.65;
                    for i in 0..HEAL_SPARK_COUNT {
                        let angle = i as f32 * std::f32::consts::TAU / HEAL_SPARK_COUNT as f32;
                        let radial = 0.16 + (i % 2) as f32 * 0.08;
                        let z_off = (i as f32 - 2.5) * 0.05;
                        let offset = SimVec3::new(angle.cos() * radial, angle.sin() * radial, z_off);
                        let color = if i % 2 == 0 {
                            [0.18, 0.96, 0.45, 1.0]
                        } else {
                            [0.45, 1.0, 0.62, 1.0]
                        };
                        self.sparks.push(Spark {
                            at: center + offset,
                            vel: SimVec3::new(
                                angle.cos() * 0.08,
                                angle.sin() * 0.08,
                                0.75 + (i % 3) as f32 * 0.15,
                            ),
                            floor,
                            color,
                            life: 0.45,
                            duration: 0.45,
                            size: 0.042,
                        });
                    }
                }
                _ => {}
            }
            if let Some((kind, at, floor, radius)) = event.blast_visual() {
                self.blasts.push(Blast {
                    at,
                    floor,
                    radius,
                    age: 0.0,
                    kind,
                });
            }
        }
        // Keep memory bounded even after a long catch-up frame with many events.
        if self.sparks.len() > 1024 {
            self.sparks.drain(..self.sparks.len() - 1024);
        }
        if self.flashes.len() > MAX_LIVE_FLASHES {
            self.flashes.drain(..self.flashes.len() - MAX_LIVE_FLASHES);
        }
        if self.wisps.len() > MAX_LIVE_WISPS {
            self.wisps.drain(..self.wisps.len() - MAX_LIVE_WISPS);
        }
        if self.impact_streaks.len() > MAX_LIVE_IMPACT_STREAKS {
            self.impact_streaks
                .drain(..self.impact_streaks.len() - MAX_LIVE_IMPACT_STREAKS);
        }
        if self.flames.len() > 512 {
            self.flames.drain(..self.flames.len() - 512);
        }
        if self.traces.len() > 256 {
            self.traces.drain(..self.traces.len() - 256);
        }
        if self.blasts.len() > MAX_LIVE_BLASTS {
            self.blasts.drain(..self.blasts.len() - MAX_LIVE_BLASTS);
        }
        let mut mesh = MeshBuilder::new();
        for s in &self.sparks {
            if effect_visible(frame, game, s.at, s.floor) {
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
        for &flash in &self.flashes {
            if flash.first_person || effect_visible(frame, game, flash.pos, flash.floor) {
                emit_muzzle_flash(&mut mesh, flash);
            }
        }
        for &wisp in &self.wisps {
            let pos = wisp.pos + wisp.vel * wisp.age;
            if effect_visible(frame, game, pos, wisp.floor) {
                emit_smoke_wisp(&mut mesh, wisp, pos);
            }
        }
        for &impact in &self.impact_streaks {
            if effect_visible(frame, game, impact.origin, impact.floor) {
                emit_impact_streak(&mut mesh, impact);
            }
        }
        for flame in &self.flames {
            let midpoint = (flame.from + flame.to) * 0.5;
            if effect_visible(frame, game, midpoint, flame.floor) {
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
        for heated in &frame.dynamic.heated {
            if heated.heat >= zombiebox_core::MIN_GLOW_HEAT
                && tile_visible(frame, heated.position, heated.tile.floor)
            {
                emit_heated_ground(&mut mesh, *heated, frame.dynamic.sim_tick);
            }
        }
        let mut smoke_sources = 0;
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
                if smoke_sources < MAX_FIRE_SMOKE_SOURCES
                    && effect_visible(frame, game, pos + SimVec3::Z * 0.4, tile.floor)
                {
                    emit_fire_smoke(&mut mesh, frame, game, pos, tile.floor);
                    smoke_sources += 1;
                }
            }
        }
        for &trace in &self.traces {
            // Tracers always originate from an actor the player can see (shooters need
            // line of sight before firing; player shots start at the player), so the
            // depth buffer is the correct visibility policy. Floor-tile gating here
            // made tracers pop between visible/explored tiles mid-flight.
            emit_bullet_tracer(&mut mesh, trace);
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
        for &blast in &self.blasts {
            emit_blast(&mut mesh, frame, blast, game);
        }
        // Keep a short fallback for a presentation attached mid-blast. Observed events
        // already provide the full effect, including the smoke after the snapshot ends.
        let snapshots = frame.dynamic.blasts.iter().rev().filter(|snapshot| {
            !self.blasts.iter().any(|blast| {
                blast.at == snapshot.position
                    && blast.floor == snapshot.floor
                    && blast.kind == snapshot.kind
                    && blast.radius == snapshot.radius
            })
        });
        for snapshot in snapshots.take(MAX_LIVE_BLASTS - self.blasts.len()) {
            emit_blast(
                &mut mesh,
                frame,
                Blast {
                    at: snapshot.position,
                    floor: snapshot.floor,
                    radius: snapshot.radius,
                    age: snapshot.progress * snapshot.kind.duration_seconds(),
                    kind: snapshot.kind,
                },
                game,
            );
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
            vel: SimVec3::ZERO,
            floor,
            color,
            life: duration,
            duration,
            size,
        });
    }

    fn next_roll(&mut self) -> f32 {
        self.shot_seq = self.shot_seq.wrapping_add(1);
        (self.shot_seq as f32 * 2.399_963_2) % std::f32::consts::TAU
    }

    fn add_muzzle_flash_and_smoke(
        &mut self,
        pos: SimVec3,
        forward: SimVec3,
        floor: Floor,
        weapon: Weapon,
        first_person: bool,
    ) {
        let fwd = if forward.length_squared() > 1e-6 {
            forward.normalized()
        } else {
            SimVec3::X
        };
        let roll = self.next_roll();
        self.flashes.push(MuzzleFlash {
            pos,
            forward: fwd,
            floor,
            weapon,
            age: 0.0,
            duration: if first_person { 0.040 } else { 0.048 },
            roll,
            first_person,
        });

        let smoke_color = if weapon == Weapon::Shotgun {
            [0.74, 0.76, 0.79]
        } else {
            [0.78, 0.80, 0.82]
        };
        let lateral = SimVec3::new(-fwd.y, fwd.x, 0.0);
        let lateral = if lateral.length_squared() > 1e-4 {
            lateral.normalized()
        } else {
            SimVec3::Y
        };
        if first_person {
            // Keep 1P gunsmoke light and compact so rapid rifle fire stays clear of aim.
            let sway = roll.sin() * 0.08;
            self.wisps.push(SmokeWisp {
                pos: pos + fwd * 0.05,
                vel: fwd * 0.28 + SimVec3::Z * 0.40 + lateral * sway,
                floor,
                age: 0.0,
                duration: 0.22,
                start_radius: 0.020,
                end_radius: 0.052,
                color: smoke_color,
                peak_alpha: 0.14,
                roll,
            });
        } else {
            let scale = if weapon == Weapon::Shotgun { 1.25 } else { 1.0 };
            for i in 0..2 {
                let sign = if i == 0 { 1.0 } else { -1.0 };
                let sway = (roll + i as f32 * 1.7).sin() * 0.12 * sign;
                self.wisps.push(SmokeWisp {
                    pos: pos + fwd * (0.04 + 0.05 * i as f32),
                    vel: fwd * (0.34 - 0.08 * i as f32)
                        + SimVec3::Z * (0.42 + 0.14 * i as f32)
                        + lateral * sway,
                    floor,
                    age: 0.0,
                    duration: if i == 0 { 0.23 } else { 0.30 },
                    start_radius: (0.030 + 0.008 * i as f32) * scale,
                    end_radius: (0.082 + 0.018 * i as f32) * scale,
                    color: smoke_color,
                    peak_alpha: if i == 0 { 0.24 } else { 0.18 },
                    roll: roll + i as f32 * 1.1,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn add_bullet_trace(
        &mut self,
        weapon: Weapon,
        from: SimVec3,
        to: SimVec3,
        floor: Floor,
        pose: Option<MuzzlePose>,
        hit_normal: SimVec3,
        hit_material: MaterialCategory,
    ) {
        let sim_delta = to - from;
        let sim_len = sim_delta.length();
        let sim_dir = if sim_len > 1e-4 {
            sim_delta * (1.0 / sim_len)
        } else {
            pose.map_or(SimVec3::X, |p| p.forward)
        };
        let visual_from = if let Some(pose) = pose {
            let candidate = if pose.is_first_person {
                pose.pos + pose.forward * 0.03
            } else {
                pose.pos
            };
            let forward_proj = (to - candidate).dot(sim_dir);
            if forward_proj >= 0.08 {
                candidate
            } else {
                let pullback = (sim_len - 0.04).clamp(0.0, 0.45);
                let clamped = to - sim_dir * pullback;
                if (to - clamped).dot(sim_dir) > 0.02 {
                    clamped
                } else {
                    from
                }
            }
        } else {
            from
        };

        let seg_len = (to - visual_from).length();
        if seg_len >= 0.02 {
            let (speed, streak_len, half_width) = match weapon {
                Weapon::Pistol => (85.0, 1.8, 0.011),
                Weapon::AssaultRifle => (115.0, 2.4, 0.010),
                Weapon::Shotgun => (75.0, 1.0, 0.007),
                _ => (85.0, 1.6, 0.010),
            };
            let duration =
                ((seg_len + streak_len) / speed - TRACER_INITIAL_ADVANCE).clamp(0.028, 0.35);
            let roll = self.next_roll();
            self.traces.push(Trace {
                from: visual_from,
                to,
                floor,
                age: 0.0,
                duration,
                speed,
                streak_len,
                half_width,
                total_len: seg_len,
                roll,
            });
        }

        let impact_floor = infer_impact_floor(floor, from.z, to.z);
        self.add_bullet_impact(to, hit_normal, -sim_dir, hit_material, weapon, impact_floor);
    }

    fn add_bullet_impact(
        &mut self,
        at: SimVec3,
        hit_normal: SimVec3,
        fallback_normal: SimVec3,
        material: MaterialCategory,
        weapon: Weapon,
        floor: Floor,
    ) {
        if material == MaterialCategory::None {
            return;
        }
        let normal = if hit_normal.length_squared() > 1e-4 {
            hit_normal.normalized()
        } else if fallback_normal.length_squared() > 1e-4 {
            fallback_normal.normalized()
        } else {
            SimVec3::Z
        };
        let (tangent_u, tangent_v) = sim_orthonormal_basis(normal);
        let base_roll = self.next_roll();
        let pellet = weapon == Weapon::Shotgun;

        let (count, speed_base, spread, gravity, half_width, tail_dt, duration_base, head, tail) =
            match material {
                MaterialCategory::Metal => (
                    if pellet { 3 } else { 5 },
                    4.2,
                    0.78,
                    8.5,
                    0.009,
                    0.036,
                    0.15,
                    [1.0, 0.98, 0.86, 0.96],
                    [1.0, 0.52, 0.10, 0.0],
                ),
                MaterialCategory::Stone => (
                    if pellet { 2 } else { 4 },
                    3.4,
                    0.82,
                    9.0,
                    0.009,
                    0.032,
                    0.13,
                    [1.0, 0.92, 0.74, 0.92],
                    [0.95, 0.48, 0.14, 0.0],
                ),
                MaterialCategory::Wood => (
                    if pellet { 2 } else { 4 },
                    2.8,
                    0.76,
                    8.0,
                    0.011,
                    0.038,
                    0.17,
                    [0.86, 0.70, 0.46, 0.95],
                    [0.56, 0.38, 0.20, 0.05],
                ),
                MaterialCategory::Glass => (
                    if pellet { 2 } else { 4 },
                    3.3,
                    0.85,
                    8.5,
                    0.010,
                    0.035,
                    0.16,
                    [0.88, 0.99, 1.0, 0.96],
                    [0.46, 0.86, 0.96, 0.10],
                ),
                MaterialCategory::Flesh => (
                    if pellet { 2 } else { 4 },
                    2.6,
                    0.72,
                    9.2,
                    0.014,
                    0.038,
                    0.16,
                    [0.76, 0.09, 0.08, 0.95],
                    [0.42, 0.04, 0.04, 0.05],
                ),
                MaterialCategory::Caustic => (
                    if pellet { 2 } else { 3 },
                    2.6,
                    0.75,
                    8.5,
                    0.012,
                    0.036,
                    0.16,
                    [0.78, 1.0, 0.36, 0.94],
                    [0.34, 0.68, 0.10, 0.05],
                ),
                MaterialCategory::None => return,
            };

        for i in 0..count {
            let angle = base_roll + i as f32 * std::f32::consts::TAU / count as f32;
            let ring = spread * (0.45 + 0.55 * ((i % 3) as f32 / 2.0));
            let dir =
                (normal + (tangent_u * angle.cos() + tangent_v * angle.sin()) * ring).normalized();
            let speed = speed_base * (0.78 + 0.18 * (i % 3) as f32);
            self.impact_streaks.push(ImpactStreak {
                origin: at + normal * 0.012,
                vel: dir * speed + SimVec3::Z * (0.35 + 0.22 * (i % 2) as f32),
                gravity,
                floor,
                age: 0.0,
                duration: duration_base + 0.025 * (i % 3) as f32,
                half_width,
                tail_dt,
                head_color: head,
                tail_color: tail,
                roll: angle,
            });
        }

        if matches!(material, MaterialCategory::Stone | MaterialCategory::Wood) {
            let (color, peak_alpha, start_r, end_r) = if material == MaterialCategory::Stone {
                ([0.74, 0.72, 0.68], if pellet { 0.16 } else { 0.25 }, 0.034, 0.095)
            } else {
                ([0.74, 0.64, 0.50], if pellet { 0.14 } else { 0.21 }, 0.028, 0.080)
            };
            self.wisps.push(SmokeWisp {
                pos: at + normal * 0.025,
                vel: normal * 0.45 + SimVec3::Z * 0.32,
                floor,
                age: 0.0,
                duration: 0.23,
                start_radius: start_r,
                end_radius: end_r,
                color,
                peak_alpha,
                roll: base_roll,
            });
        }
    }
}

fn fallback_shot_dir(dir: SimVec3, facing: SimVec2) -> SimVec3 {
    if dir.length_squared() > 1e-6 {
        dir.normalized()
    } else if facing.length_squared() > 1e-6 {
        facing.normalized().extend(0.0)
    } else {
        SimVec3::X
    }
}

fn peek_trace_dir(events: &[ActionEvent], weapon: Weapon, sim_muzzle: SimVec3) -> Option<SimVec3> {
    for event in events {
        match *event {
            ActionEvent::BulletTrace {
                weapon: w,
                from,
                to,
                ..
            } if w == weapon && (from - sim_muzzle).length_squared() < 0.01 => {
                let d = to - from;
                if d.length_squared() > 1e-6 {
                    return Some(d.normalized());
                }
            }
            ActionEvent::ShotFired { .. } | ActionEvent::ScavengerShot { .. } => break,
            _ => {}
        }
    }
    None
}

fn infer_impact_floor(shot_floor: Floor, from_z: f32, to_z: f32) -> Floor {
    let delta = ((to_z - from_z) / FLOOR_H).round() as i32;
    (i32::from(shot_floor) + delta).clamp(0, 15) as Floor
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

fn effect_visible(
    frame: &FrameSnapshot,
    game: Option<&ActionGame>,
    at: SimVec3,
    floor: Floor,
) -> bool {
    match game {
        Some(game) => point_has_line_of_sight(game, at),
        None => tile_visible(frame, at, floor),
    }
}

fn smoke_wind(frame: &FrameSnapshot) -> SimVec3 {
    let wind = frame.dynamic.environment.wind;
    SimVec3::new(wind.direction[0] as f32, wind.direction[1] as f32, 0.0)
        * (f32::from(wind.speed_kmh) * -0.000_045)
}

fn emit_fire_smoke(
    mesh: &mut MeshBuilder,
    frame: &FrameSnapshot,
    game: Option<&ActionGame>,
    at: SimVec3,
    floor: Floor,
) {
    let wind = smoke_wind(frame);
    let phase = (frame.dynamic.sim_tick % 114) as f32 / 114.0 + at.x * 0.37 + at.y * 0.61;
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(floor)
        .with_flags(MaterialFlags::UNLIT);
    for i in 0..3 {
        let t = (phase + i as f32 / 3.0).rem_euclid(1.0);
        let sway = (t * 7.0 + i as f32 * 2.4).sin() * t * 0.28;
        let center = at + SimVec3::new(sway, -sway * 0.5, 0.53 + 1.65 * t) + wind * (t * t);
        if effect_visible(frame, game, center, floor) {
            let alpha = 0.30 * (t * 8.0).min(1.0) * (1.0 - t);
            emit_blast_lobe(
                mesh,
                center,
                0.14 + 0.37 * t,
                [0.26, 0.25, 0.24, alpha],
                meta,
            );
        }
    }
}

struct BlastStyle {
    scale: f32,
    lift: f32,
    fire_time: f32,
    smoke_height: f32,
    hot: [f32; 3],
    edge: [f32; 3],
    smoke: [f32; 3],
    lobes: usize,
    sparks: usize,
    puffs: usize,
}

impl BlastStyle {
    fn for_kind(kind: BlastSnapshotKind) -> Self {
        match kind {
            BlastSnapshotKind::Rocket => Self {
                scale: 1.30,
                lift: 0.28,
                fire_time: 0.32,
                smoke_height: 0.75,
                hot: [1.0, 0.96, 0.69],
                edge: [1.0, 0.29, 0.035],
                smoke: [0.29, 0.26, 0.24],
                lobes: 7,
                sparks: 14,
                puffs: 7,
            },
            BlastSnapshotKind::GasTank => Self {
                scale: 1.27,
                lift: 0.46,
                fire_time: 0.40,
                smoke_height: 1.0,
                hot: [1.0, 0.88, 0.52],
                edge: [0.97, 0.23, 0.035],
                smoke: [0.23, 0.20, 0.20],
                lobes: 8,
                sparks: 12,
                puffs: 8,
            },
            BlastSnapshotKind::FuelPump => Self {
                scale: 1.55,
                lift: 0.61,
                fire_time: 0.48,
                smoke_height: 1.18,
                hot: [1.0, 0.92, 0.50],
                edge: [0.91, 0.19, 0.03],
                smoke: [0.19, 0.17, 0.16],
                lobes: 10,
                sparks: 14,
                puffs: 10,
            },
            BlastSnapshotKind::MechWreck => Self {
                scale: 1.40,
                lift: 0.39,
                fire_time: 0.47,
                smoke_height: 0.94,
                hot: [0.92, 0.97, 1.0],
                edge: [1.0, 0.34, 0.07],
                smoke: [0.24, 0.23, 0.25],
                lobes: 10,
                sparks: 20,
                puffs: 10,
            },
            BlastSnapshotKind::BloaterCaustic => Self {
                scale: 1.0,
                lift: 0.21,
                fire_time: 0.28,
                smoke_height: 0.85,
                hot: [0.88, 1.0, 0.47],
                edge: [0.39, 0.68, 0.12],
                smoke: [0.27, 0.36, 0.17],
                lobes: 5,
                sparks: 10,
                puffs: 6,
            },
        }
    }
}

fn emit_blast(
    mesh: &mut MeshBuilder,
    frame: &FrameSnapshot,
    blast: Blast,
    game: Option<&ActionGame>,
) {
    let visible = |at| effect_visible(frame, game, at, blast.floor);
    if !(visible(blast.at) || (game.is_some() && visible(blast.at + SimVec3::Z * 0.55))) {
        return;
    }
    let style = BlastStyle::for_kind(blast.kind);
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(blast.floor)
        .with_flags(MaterialFlags::UNLIT);
    let age = blast.age;
    let reach = blast.radius.clamp(0.6, 4.0) * style.scale;
    let rotation = blast.at.x * 0.43 + blast.at.y * 0.69;
    let radial = |phase: f32| {
        let angle = rotation + phase * std::f32::consts::TAU;
        SimVec3::new(angle.cos(), angle.sin(), 0.0)
    };
    let expand = |t: f32| 1.0 - (1.0 - t) * (1.0 - t);
    let tint = |rgb: [f32; 3], alpha| [rgb[0], rgb[1], rgb[2], alpha];
    let fire_color =
        |t: f32| std::array::from_fn(|i| style.hot[i] + (style.edge[i] - style.hot[i]) * t);

    // Each lobe swells and cools at a different point in the burst.
    for i in 0..style.lobes {
        let delay = (i % 4) as f32 * 0.024;
        let t = (age - delay) / style.fire_time;
        if !(0.0..1.0).contains(&t) {
            continue;
        }
        let expansion = expand(t);
        let direction = radial(i as f32 * 0.382);
        let spread = reach * (0.08 + (0.22 + 0.05 * (i % 3) as f32) * expansion);
        let lift = reach * (0.03 + style.lift * expansion * (0.55 + 0.15 * (i % 4) as f32));
        let center = blast.at + direction * spread + SimVec3::Z * lift;
        if visible(center) {
            let radius = reach * (0.12 + 0.17 * expansion) * (0.8 + 0.1 * (i % 4) as f32);
            emit_blast_lobe(
                mesh,
                center,
                radius,
                tint(fire_color(0.27 + 0.73 * t), 0.94 * (1.0 - t)),
                meta,
            );
        }
    }

    if age < 0.14 {
        let t = age / 0.14;
        let center = blast.at + SimVec3::Z * (reach * (0.06 + 0.16 * t));
        if visible(center) {
            emit_blast_lobe(
                mesh,
                center,
                reach * (0.20 + 0.22 * expand(t)),
                tint(style.hot, 1.0 - t),
                meta,
            );
        }
    }

    if age < 0.35 {
        const RING_SEGMENTS: usize = 18;
        let t = age / 0.35;
        let radius = reach * (0.20 + 0.87 * expand(t));
        let width = reach * (0.045 + 0.03 * (1.0 - t));
        let center = blast.at + SimVec3::Z * (0.035 - 0.22 * t);
        let color = tint(style.hot, 0.75 * (1.0 - t));
        let fade = tint(style.edge, 0.0);
        for i in 0..RING_SEGMENTS {
            let a = radial(i as f32 / RING_SEGMENTS as f32);
            let b = radial((i + 1) as f32 / RING_SEGMENTS as f32);
            if visible(center + (a + b) * (radius * 0.5)) {
                let p0 = render_point(center + a * (radius - width));
                let p1 = render_point(center + a * radius);
                let p2 = render_point(center + b * radius);
                let p3 = render_point(center + b * (radius - width));
                mesh.push_colored_triangle(p0, fade, p1, color, p2, color, meta);
                mesh.push_colored_triangle(p2, color, p3, fade, p0, fade, meta);
                mesh.push_colored_triangle(p2, color, p1, color, p0, fade, meta);
                mesh.push_colored_triangle(p0, fade, p3, fade, p2, color, meta);
            }
        }
    }

    let wind = smoke_wind(frame);
    for i in 0..style.puffs {
        let delay = 0.085 + i as f32 * 0.035;
        if age <= delay {
            continue;
        }
        let t = (age - delay) / (blast.kind.duration_seconds() - delay);
        let height = reach * (0.12 + style.smoke_height * (0.56 + 0.07 * i as f32) * t);
        let spread = reach * (0.07 + (0.12 + (i % 3) as f32 * 0.065) * t);
        let center = blast.at
            + radial(0.17 + i as f32 * 0.382) * spread
            + SimVec3::Z * height
            + wind * (age * t);
        if visible(center) {
            let alpha = 0.44 * (t * 7.0).min(1.0) * (1.0 - t);
            let shade = 0.76 + 0.11 * (i % 4) as f32 + 0.16 * t;
            let radius = reach * (0.11 + 0.22 * t.sqrt()) * (0.8 + 0.08 * (i % 4) as f32);
            emit_blast_lobe(
                mesh,
                center,
                radius,
                tint(style.smoke.map(|c| c * shade), alpha),
                meta,
            );
        }
    }

    for i in 0..style.sparks {
        let heavy = blast.kind == BlastSnapshotKind::MechWreck && i % 3 == 0;
        let lifetime = if heavy {
            0.85
        } else {
            0.37 + (i % 4) as f32 * 0.066
        };
        if age >= lifetime {
            continue;
        }
        let direction = radial(i as f32 * 0.382);
        let speed = reach * (1.45 + (i % 5) as f32 * 0.28);
        let rise = reach * (0.47 + (i % 4) as f32 * 0.30);
        let point = |t: f32| {
            blast.at
                + direction * (reach * 0.13 + speed * t)
                + SimVec3::Z * (0.08 + rise * t - 4.5 * t * t)
        };
        let t = age / lifetime;
        let head = point(age + 0.012);
        let tail = point((age - 0.055).max(0.0));
        if visible((head + tail) * 0.5) {
            let color = fire_color(t);
            let half_width = if heavy { 0.075 } else { 0.028 } * (1.0 - 0.6 * t);
            emit_tapered_ribbon(
                mesh,
                render_point(tail),
                render_point(head),
                half_width,
                0.73,
                tint(color, 1.0 - t),
                tint(color, 0.9 * (1.0 - t)),
                tint(style.edge, 0.0),
                i as f32 * 0.67,
                meta,
            );
        }
    }
}

fn render_point(position: SimVec3) -> Vec3 {
    Vec3::new(position.x, position.z, position.y)
}

fn render_dir(direction: SimVec3) -> Vec3 {
    Vec3::new(direction.x, direction.z, direction.y).normalize_or(Vec3::Z)
}

fn orthonormal_basis(dir: Vec3, roll: f32) -> (Vec3, Vec3) {
    let up_hint = if dir.y.abs() < 0.92 { Vec3::Y } else { Vec3::X };
    let right = dir.cross(up_hint).normalize_or(Vec3::X);
    let up = right.cross(dir).normalize_or(Vec3::Y);
    if roll.abs() < 1e-5 {
        (right, up)
    } else {
        let (s, c) = roll.sin_cos();
        (right * c + up * s, up * c - right * s)
    }
}

fn sim_orthonormal_basis(normal: SimVec3) -> (SimVec3, SimVec3) {
    let hint = if normal.z.abs() < 0.92 {
        SimVec3::Z
    } else {
        SimVec3::X
    };
    let u = normal.cross(hint).normalized();
    let v = normal.cross(u).normalized();
    (u, v)
}

/// Crossed double-sided tapered ribbon (exact 8 triangles per bullet/ribbon).
#[allow(clippy::too_many_arguments)]
fn emit_tapered_ribbon(
    mesh: &mut MeshBuilder,
    p_tail: Vec3,
    p_head: Vec3,
    half_width: f32,
    body_frac: f32,
    head_color: [f32; 4],
    body_color: [f32; 4],
    tail_color: [f32; 4],
    roll: f32,
    meta: VertexMeta,
) {
    let axis = p_head - p_tail;
    let len = axis.length();
    if len < 1e-3 || half_width < 1e-4 {
        return;
    }
    let dir = axis / len;
    let p_body = p_tail + axis * body_frac;
    let (side_a, side_b) = orthonormal_basis(dir, roll);
    for side in [side_a, side_b] {
        let left = p_body - side * half_width;
        let right = p_body + side * half_width;
        // Front face (2 triangles)
        mesh.push_colored_triangle(
            p_head, head_color, left, body_color, right, body_color, meta,
        );
        mesh.push_colored_triangle(
            p_tail, tail_color, right, body_color, left, body_color, meta,
        );
        // Back face (2 triangles)
        mesh.push_colored_triangle(
            p_head, head_color, right, body_color, left, body_color, meta,
        );
        mesh.push_colored_triangle(
            p_tail, tail_color, left, body_color, right, body_color, meta,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_double_sided_spike(
    mesh: &mut MeshBuilder,
    base: Vec3,
    tip: Vec3,
    side: Vec3,
    half_width: f32,
    base_color: [f32; 4],
    tip_color: [f32; 4],
    meta: VertexMeta,
) {
    let left = base - side * half_width;
    let right = base + side * half_width;
    mesh.push_colored_triangle(left, base_color, right, base_color, tip, tip_color, meta);
    mesh.push_colored_triangle(right, base_color, left, base_color, tip, tip_color, meta);
}

fn emit_bullet_tracer(mesh: &mut MeshBuilder, trace: Trace) {
    if trace.total_len < 0.02 {
        return;
    }
    let raw_head = (trace.age + TRACER_INITIAL_ADVANCE) * trace.speed;
    let head_dist = raw_head.min(trace.total_len);
    let tail_dist = (raw_head - trace.streak_len).clamp(0.0, trace.total_len);
    if head_dist - tail_dist < 0.02 {
        return;
    }
    let dir = (trace.to - trace.from) * (1.0 / trace.total_len);
    let p_tail = render_point(trace.from + dir * tail_dist);
    let p_head = render_point(trace.from + dir * head_dist);
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(trace.floor)
        .with_flags(MaterialFlags::UNLIT);
    emit_tapered_ribbon(
        mesh,
        p_tail,
        p_head,
        trace.half_width,
        0.72,
        TRACER_HEAD_COLOR,
        TRACER_BODY_COLOR,
        TRACER_TAIL_COLOR,
        trace.roll,
        meta,
    );
}

fn emit_muzzle_flash(mesh: &mut MeshBuilder, flash: MuzzleFlash) {
    let t = (flash.age / flash.duration).clamp(0.0, 1.0);
    let fade = (1.0 - t).powf(0.65);
    let scale = 1.0 - 0.35 * t;
    let (fwd_len, radial_r, core_len, prongs) = match (flash.weapon, flash.first_person) {
        (Weapon::Pistol, true) => (0.11, 0.042, 0.042, 4usize),
        (Weapon::Pistol, false) => (0.15, 0.065, 0.060, 4),
        (Weapon::AssaultRifle, true) => (0.16, 0.048, 0.052, 4),
        (Weapon::AssaultRifle, false) => (0.24, 0.085, 0.085, 4),
        (Weapon::Shotgun, true) => (0.19, 0.065, 0.065, 6),
        (Weapon::Shotgun, false) => (0.28, 0.125, 0.100, 6),
        (Weapon::RocketLauncher, true) => (0.18, 0.068, 0.062, 6),
        (Weapon::RocketLauncher, false) => (0.26, 0.130, 0.095, 6),
        (_, true) => (0.11, 0.042, 0.042, 4),
        (_, false) => (0.15, 0.065, 0.060, 4),
    };
    let flags = if flash.first_person {
        MaterialFlags::UNLIT | MaterialFlags::FIRST_PERSON_HELD
    } else {
        MaterialFlags::UNLIT
    };
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(flash.floor)
        .with_flags(flags);

    let fwd = render_dir(flash.forward);
    let (right, up) = orthonormal_basis(fwd, flash.roll);
    let base = render_point(flash.pos) + fwd * if flash.first_person { 0.012 } else { 0.008 };

    // Forward tapered flame petals (crossed double-sided kites along bore).
    emit_tapered_ribbon(
        mesh,
        base,
        base + fwd * (fwd_len * scale),
        radial_r * 0.44 * scale,
        0.30,
        [1.0, 0.40, 0.08, 0.08 * fade],
        [1.0, 0.76, 0.22, 0.88 * fade],
        [1.0, 0.98, 0.85, 0.95 * fade],
        flash.roll,
        meta,
    );

    // Bright white-yellow inner core right at the barrel exit.
    emit_tapered_ribbon(
        mesh,
        base,
        base + fwd * (core_len * scale),
        radial_r * 0.28 * scale,
        0.38,
        [1.0, 0.92, 0.56, 0.35 * fade],
        [1.0, 1.0, 0.94, 0.98 * fade],
        [1.0, 0.99, 0.90, 0.98 * fade],
        flash.roll + std::f32::consts::FRAC_PI_4,
        meta,
    );

    // Radial directional star prongs around the muzzle.
    let prong_base_col = [1.0, 0.95, 0.74, 0.92 * fade];
    let prong_tip_col = [1.0, 0.56, 0.14, 0.10 * fade];
    for i in 0..prongs {
        let angle = i as f32 * std::f32::consts::TAU / prongs as f32;
        let radial = right * angle.cos() + up * angle.sin();
        let tangent = -right * angle.sin() + up * angle.cos();
        let prong_len = radial_r * scale * if i % 2 == 0 { 1.0 } else { 0.76 };
        let tip = base + radial * prong_len + fwd * (prong_len * 0.26);
        emit_double_sided_spike(
            mesh,
            base,
            tip,
            tangent,
            radial_r * 0.17 * scale,
            prong_base_col,
            prong_tip_col,
            meta,
        );
    }
}

fn emit_smoke_wisp(mesh: &mut MeshBuilder, wisp: SmokeWisp, pos: SimVec3) {
    const VERTICES: [Vec3; 6] = [
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, -1.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(-1.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(0.0, 0.0, -1.0),
    ];
    const TRIANGLES: [[usize; 3]; 8] = [
        [0, 4, 2],
        [0, 2, 5],
        [0, 5, 3],
        [0, 3, 4],
        [1, 2, 4],
        [1, 5, 2],
        [1, 3, 5],
        [1, 4, 3],
    ];
    let t = (wisp.age / wisp.duration).clamp(0.0, 1.0);
    let alpha = wisp.peak_alpha * (1.0 - t);
    if alpha < 0.025 {
        return;
    }
    let radius = wisp.start_radius + (wisp.end_radius - wisp.start_radius) * t.sqrt();
    let center = render_point(pos);
    let rot = glam::Quat::from_rotation_y(wisp.roll + t * 0.8);
    let verts = VERTICES.map(|v| center + rot * (v * Vec3::new(1.0, 1.12, 0.92) * radius));
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(wisp.floor)
        .with_flags(MaterialFlags::UNLIT);
    for (idx, [a, b, c]) in TRIANGLES.into_iter().enumerate() {
        let shade = if idx < 4 { 1.0 } else { 0.88 };
        let color = [
            wisp.color[0] * shade,
            wisp.color[1] * shade,
            wisp.color[2] * shade,
            alpha,
        ];
        mesh.push_triangle(verts[a], verts[b], verts[c], color, meta);
    }
}

fn emit_impact_streak(mesh: &mut MeshBuilder, impact: ImpactStreak) {
    let t = (impact.age / impact.duration).clamp(0.0, 1.0);
    let fade = 1.0 - t;
    if fade < 0.03 {
        return;
    }
    let sample = |time: f32| {
        impact.origin + impact.vel * time - SimVec3::Z * (0.5 * impact.gravity * time * time)
    };
    let head_t = impact.age + 0.014;
    let tail_t = (head_t - impact.tail_dt).max(0.0);
    let p_head = render_point(sample(head_t));
    let p_tail = render_point(sample(tail_t));
    let head = [
        impact.head_color[0],
        impact.head_color[1],
        impact.head_color[2],
        impact.head_color[3] * fade,
    ];
    let body = [
        impact.head_color[0] * 0.7 + impact.tail_color[0] * 0.3,
        impact.head_color[1] * 0.7 + impact.tail_color[1] * 0.3,
        impact.head_color[2] * 0.7 + impact.tail_color[2] * 0.3,
        (impact.head_color[3] * 0.65) * fade,
    ];
    let tail = [
        impact.tail_color[0],
        impact.tail_color[1],
        impact.tail_color[2],
        impact.tail_color[3] * fade,
    ];
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(impact.floor)
        .with_flags(MaterialFlags::UNLIT);
    emit_tapered_ribbon(
        mesh,
        p_tail,
        p_head,
        impact.half_width * (0.5 + 0.5 * fade),
        0.68,
        head,
        body,
        tail,
        impact.roll,
        meta,
    );
}

fn emit_blast_lobe(
    mesh: &mut MeshBuilder,
    at: SimVec3,
    radius: f32,
    color: [f32; 4],
    meta: VertexMeta,
) {
    const PHI: f32 = 1.618_034;
    const VERTICES: [Vec3; 12] = [
        Vec3::new(-1.0, PHI, 0.0),
        Vec3::new(1.0, PHI, 0.0),
        Vec3::new(-1.0, -PHI, 0.0),
        Vec3::new(1.0, -PHI, 0.0),
        Vec3::new(0.0, -1.0, PHI),
        Vec3::new(0.0, 1.0, PHI),
        Vec3::new(0.0, -1.0, -PHI),
        Vec3::new(0.0, 1.0, -PHI),
        Vec3::new(PHI, 0.0, -1.0),
        Vec3::new(PHI, 0.0, 1.0),
        Vec3::new(-PHI, 0.0, -1.0),
        Vec3::new(-PHI, 0.0, 1.0),
    ];
    const TRIANGLES: [[usize; 3]; 20] = [
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    let center = render_point(at);
    let rotation = glam::Quat::from_rotation_y(at.x * 0.69 + at.y * 0.43);
    let vertices = VERTICES.map(|p| center + rotation * (p * Vec3::new(0.52, 0.63, 0.48) * radius));
    for (index, [a, b, c]) in TRIANGLES.into_iter().enumerate() {
        let top_light =
            ((VERTICES[a].y + VERTICES[b].y + VERTICES[c].y) * 0.075 + 0.77).clamp(0.55, 1.0);
        let shade = top_light * [1.0, 0.93, 0.97][index % 3];
        let tint = [
            color[0] * shade,
            color[1] * shade,
            color[2] * shade,
            color[3],
        ];
        mesh.push_triangle(vertices[a], vertices[b], vertices[c], tint, meta);
    }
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
fn ground_render_normal(normal: SimVec3) -> Vec3 {
    let raw = Vec3::new(normal.x, normal.z, normal.y);
    if raw.length_squared() > 1e-4 {
        let unit = raw.normalize();
        if unit.y < 0.0 { -unit } else { unit }
    } else {
        Vec3::Y
    }
}

fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn lerp_rgb3(low: [f32; 3], mid: [f32; 3], high: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.5 {
        lerp_rgb(low, mid, t * 2.0)
    } else {
        lerp_rgb(mid, high, (t - 0.5) * 2.0)
    }
}

/// Emits multi-layered glowing hot ground aligned to the tile's surface normal.
///
/// Two regimes anchored at `MIN_REACTIVE_HEAT` (140):
/// - Cooling safe tail (`MIN_GLOW_HEAT..MIN_REACTIVE_HEAT`): dim crimson outer halo only.
/// - Lethal hazard (`MIN_REACTIVE_HEAT..=ELEMENT_MAX_VALUE`): vivid outer halo, inner hot coal
///   core, and subtle stateless rising ember flecks.
fn emit_heated_ground(mesh: &mut MeshBuilder, heated: HeatedTileSnapshot, sim_tick: u64) {
    use zombiebox_core::{ELEMENT_MAX_VALUE, MIN_GLOW_HEAT, MIN_REACTIVE_HEAT, mix64};

    if heated.heat < MIN_GLOW_HEAT {
        return;
    }

    let n = ground_render_normal(heated.normal);
    let hint = if n.y.abs() < 0.92 { Vec3::Y } else { Vec3::X };
    let t_a = n.cross(hint).normalize_or(Vec3::X);
    let t_b = n.cross(t_a).normalize_or(Vec3::Z);

    let key = (heated.tile.x as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (heated.tile.y as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (heated.tile.floor as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    let hash = mix64(key);
    let hash_phase = ((hash & 0xFFFF) as f32 / 65535.0) * std::f32::consts::TAU;
    let hash_u = (((hash >> 16) & 0xFFFF) as f32 / 65535.0) * 2.0 - 1.0;
    let hash_v = (((hash >> 32) & 0xFFFF) as f32 / 65535.0) * 2.0 - 1.0;
    let pulse = 0.92 + 0.08 * (sim_tick as f32 * 0.14 + hash_phase).sin();

    let base = render_point(heated.position);
    let meta = VertexMeta::DEFAULT
        .with_tag(GeometryTag::Effect)
        .with_floor(heated.tile.floor)
        .with_flags(MaterialFlags::UNLIT);

    const FAN_SEGMENTS: usize = 8;
    let emit_radial_fan = |mesh: &mut MeshBuilder,
                           center: Vec3,
                           radius: f32,
                           angle_offset: f32,
                           center_color: [f32; 4],
                           rim_color: [f32; 4]| {
        for i in 0..FAN_SEGMENTS {
            let a0 = angle_offset + i as f32 * std::f32::consts::TAU / FAN_SEGMENTS as f32;
            let a1 = angle_offset + (i + 1) as f32 * std::f32::consts::TAU / FAN_SEGMENTS as f32;
            let v0 = center + (t_a * a0.cos() + t_b * a0.sin()) * radius;
            let v1 = center + (t_a * a1.cos() + t_b * a1.sin()) * radius;
            mesh.push_colored_triangle(center, center_color, v0, rim_color, v1, rim_color, meta);
        }
    };

    const LAYER1_OFFSET: f32 = 0.030;
    const LAYER2_OFFSET: f32 = 0.036;

    if heated.heat < MIN_REACTIVE_HEAT {
        // Cooling safe tail: Layer 1 soft radial fan only, fading smoothly to 0 at MIN_GLOW_HEAT.
        let cool_t = ((heated.heat - MIN_GLOW_HEAT) as f32
            / (MIN_REACTIVE_HEAT - MIN_GLOW_HEAT) as f32)
            .clamp(0.0, 1.0);
        let radius = 0.26 + 0.16 * cool_t;
        let rgb = lerp_rgb([0.24, 0.04, 0.02], [0.62, 0.11, 0.03], cool_t);
        let alpha = (0.04 + 0.38 * cool_t) * pulse;
        let center_color = [rgb[0], rgb[1], rgb[2], alpha];
        let rim_color = [rgb[0] * 0.45, rgb[1] * 0.25, rgb[2] * 0.20, 0.0];
        emit_radial_fan(
            mesh,
            base + n * LAYER1_OFFSET,
            radius,
            hash_phase,
            center_color,
            rim_color,
        );
        return;
    }

    // Lethal hazard regime: MIN_REACTIVE_HEAT..=ELEMENT_MAX_VALUE.
    let hot_t = ((heated.heat.min(ELEMENT_MAX_VALUE) - MIN_REACTIVE_HEAT) as f32
        / (ELEMENT_MAX_VALUE - MIN_REACTIVE_HEAT) as f32)
        .clamp(0.0, 1.0);
    let intensity = hot_t.powf(0.65);

    // Layer 1: outer radial heat halo.
    let outer_radius = 0.42 + 0.16 * intensity;
    let outer_rgb = lerp_rgb3(
        [0.62, 0.11, 0.03],
        [0.96, 0.34, 0.04],
        [1.00, 0.58, 0.10],
        intensity,
    );
    let outer_alpha = (0.42 + 0.40 * intensity) * pulse;
    emit_radial_fan(
        mesh,
        base + n * LAYER1_OFFSET,
        outer_radius,
        hash_phase,
        [outer_rgb[0], outer_rgb[1], outer_rgb[2], outer_alpha],
        [
            outer_rgb[0] * 0.65,
            outer_rgb[1] * 0.30,
            outer_rgb[2] * 0.15,
            0.0,
        ],
    );

    // Layer 2: inner hot coal core with slight deterministic tangent offset & rotation.
    let core_radius = 0.14 + 0.20 * intensity;
    let core_center =
        base + n * LAYER2_OFFSET + (t_a * hash_u + t_b * hash_v) * (0.05 * (0.4 + 0.6 * intensity));
    let core_rgb = lerp_rgb3(
        [0.96, 0.36, 0.05],
        [1.00, 0.72, 0.18],
        [1.00, 0.95, 0.72],
        intensity,
    );
    let core_alpha = (0.28 + 0.64 * intensity) * pulse;
    emit_radial_fan(
        mesh,
        core_center,
        core_radius,
        hash_phase + 0.39,
        [core_rgb[0], core_rgb[1], core_rgb[2], core_alpha],
        [
            core_rgb[0] * 0.85,
            core_rgb[1] * 0.45,
            core_rgb[2] * 0.10,
            0.0,
        ],
    );

    // Layer 3: subtle stateless rising ember flecks (1 for 140..450, 2 for 450..=1000).
    let fleck_count = if heated.heat >= 450 { 2 } else { 1 };
    let max_rise = 0.22 + 0.16 * intensity;
    for idx in 0..fleck_count {
        let speed = 0.018 + 0.004 * idx as f32;
        let life = (sim_tick as f32 * speed + hash_phase * 0.16 + idx as f32 * 0.53).fract();
        let angle = hash_phase + idx as f32 * 2.4 + life * 2.5;
        let lateral_r = (0.10 + 0.14 * intensity) * (0.55 + 0.45 * (angle * 0.7).cos().abs());
        let lateral = (t_a * angle.cos() + t_b * angle.sin()) * lateral_r;
        let ember_center = base + n * 0.04 + Vec3::Y * ((max_rise - 0.04) * life) + lateral;
        let fade = (life * 6.0).min(1.0) * (1.0 - life).powf(1.3);
        let alpha = fade * (0.48 + 0.48 * intensity);
        let half_h = (0.026 + 0.016 * intensity) * (1.0 - 0.35 * life);
        let half_w = (0.018 + 0.010 * intensity) * (1.0 - 0.30 * life);
        let body_col = [1.0, 0.84 + 0.14 * intensity, 0.30 + 0.48 * intensity, alpha];
        let tip_col = [1.0, 0.44, 0.08, alpha * 0.35];
        emit_tapered_ribbon(
            mesh,
            ember_center - Vec3::Y * half_h,
            ember_center + Vec3::Y * half_h,
            half_w,
            0.5,
            tip_col,
            body_col,
            tip_col,
            hash_phase + idx as f32 * 1.1,
            meta,
        );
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
    use zombiebox_core::{ProjectileId, ProjectileView, Vec2, Weapon};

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
        // Flash expires quickly (~48ms), while the brief gunsmoke wisp fades out by ~0.30s.
        assert!(effects.flashes.len() == 1);
        let after_flash = effects.prepare(&frame, 0.06);
        after_flash.validate().unwrap();
        assert!(effects.flashes.is_empty());
        for _ in 0..4 {
            let _ = effects.prepare(&frame, 0.1);
        }
        assert!(effects.prepare(&frame, 0.0).is_empty());
    }

    #[test]
    fn blasts_expand_then_leave_rising_smoke_and_respect_fog() {
        use crate::scene::BlastSnapshot;

        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        let at = frame.dynamic.player.foot_pos + SimVec3::Z * 0.25;
        let radius = 2.4;
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let snapshots = vec![BlastSnapshot {
            id: 1,
            kind: BlastSnapshotKind::Rocket,
            position: at,
            floor: 0,
            radius,
            progress: 0.0,
        }];
        frame.events = vec![ActionEvent::RocketBlast {
            at,
            floor: 0,
            radius,
        }];
        let mut effects = Effects::new();
        let initial = effects.prepare(&frame, 0.0);
        initial.validate().unwrap();
        assert!(initial.vertices.iter().any(|v| v.color[1] > 0.8));
        frame.dynamic.blasts = snapshots;
        assert_eq!(initial, Effects::new().prepare(&frame, 0.0));
        frame.events.clear();
        assert_eq!(initial, Effects::new().prepare(&frame, 0.0));

        let extent = |mesh: &MeshBuffer| {
            mesh.vertices.iter().fold(0.0_f32, |extent, v| {
                let dx = v.position[0] - at.x;
                let dy = v.position[2] - at.y;
                extent.max(dx.hypot(dy))
            })
        };
        frame.dynamic.blasts.clear();
        let expanding = effects.prepare(&frame, 0.10);
        expanding.validate().unwrap();
        assert!(extent(&expanding) > 1.5 * extent(&initial));
        for _ in 0..5 {
            effects.prepare(&frame, 0.1);
        }
        let smoke = effects.prepare(&frame, 0.0);
        smoke.validate().unwrap();
        assert!(!smoke.is_empty());
        assert!(
            smoke
                .vertices
                .iter()
                .all(|v| v.color[0] < 0.5 && v.color[3] < 0.4)
        );
        assert!(smoke.vertices.iter().any(|v| v.position[1] > at.z + 1.0));

        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        assert!(effects.prepare(&frame, 0.0).is_empty());
        for _ in 0..8 {
            effects.prepare(&frame, 0.1);
        }
        assert!(effects.blasts.is_empty());
    }

    #[test]
    fn blasts_visible_through_fort_stairs_stay_hidden_under_solid_floor() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().expect("fort layout");
        let stair = layout.stairs_bottom;
        let landing = zombiebox_core::Tile3D::new(stair.x + 1, stair.y, 1);
        let z = layout.foundation_z + 0.65;
        assert_eq!(game.teleport(landing), Some(landing));
        let mut frame = SceneManager::new().prepare_at_focus(&game, landing.pos(), 0.0);
        frame.dynamic.rain.clear();

        let stair_blast = (stair.center() - Vec2::new(0.3, 0.0)).extend(z);
        let blocked_blast = landing.center().extend(z);
        for (at, visible) in [(stair_blast, true), (blocked_blast, false)] {
            assert!(!tile_visible(&frame, at, 0));
            frame.events = vec![ActionEvent::RocketBlast {
                at,
                floor: 0,
                radius: 2.4,
            }];
            let mesh =
                Effects::new().prepare_with_muzzles(&frame, 0.0, None, &[], &[], Some(&game));
            assert_eq!(!mesh.is_empty(), visible);
        }
    }

    #[test]
    fn tank_and_caustic_blasts_have_distinct_palettes_and_a_live_budget() {
        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        let at = frame.dynamic.player.foot_pos + SimVec3::Z * 0.25;
        let radius = 2.4;
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let mut fuel_peak_heights = Vec::new();
        for fixture in [
            zombiebox_core::PropId::GasTank,
            zombiebox_core::PropId::FuelPump,
        ] {
            frame.events = vec![ActionEvent::FuelPumpBlast {
                fixture,
                at,
                floor: 0,
                radius,
            }];
            let mut effects = Effects::new();
            let fuel = effects.prepare(&frame, 0.0);
            fuel.validate().unwrap();
            assert!(!fuel.is_empty());
            assert!(fuel.vertices.iter().all(|v| v.color[0] > v.color[1]));
            frame.events.clear();
            effects.prepare(&frame, 0.1);
            effects.prepare(&frame, 0.1);
            let peak = effects.prepare(&frame, 0.1);
            fuel_peak_heights.push(
                peak.vertices
                    .iter()
                    .map(|v| v.position[1])
                    .fold(at.z, f32::max),
            );
        }
        assert!(fuel_peak_heights[1] > fuel_peak_heights[0]);

        frame.events = vec![
            ActionEvent::BloaterBurst {
                id: zombiebox_core::MonsterId(1),
                at,
                floor: 0,
                radius,
            };
            MAX_LIVE_BLASTS + 3
        ];
        let mut effects = Effects::new();
        let caustic = effects.prepare(&frame, 0.0);
        caustic.validate().unwrap();
        assert!(caustic.vertices.iter().all(|v| v.color[1] > v.color[0]));
        assert_eq!(effects.blasts.len(), MAX_LIVE_BLASTS);
        frame.events.truncate(1);
        let single = Effects::new().prepare(&frame, 0.0);
        assert_eq!(
            caustic.indices.len(),
            single.indices.len() * MAX_LIVE_BLASTS
        );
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
        aligned.prepare_with_muzzles(
            &frame,
            0.0,
            Some(MuzzlePose {
                pos: visual_muzzle,
                forward: SimVec3::X,
                is_first_person: false,
            }),
            &[],
            &[],
            None,
        );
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
    fn fire_smoke_rises_and_stays_hidden_with_the_fire() {
        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        let at = frame.dynamic.player.foot_pos;
        frame.dynamic.burning = vec![(game.player_tile(), at)];
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let mesh = Effects::new().prepare(&frame, 0.0);
        mesh.validate().unwrap();
        assert!(
            mesh.vertices
                .iter()
                .any(|v| v.position[1] > at.z + 1.0 && v.color[0] < 0.3)
        );
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        assert!(Effects::new().prepare(&frame, 0.0).is_empty());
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

    #[test]
    fn heal_cue_spawns_rising_green_sparks_and_respects_visibility() {
        use zombiebox_core::{GroupId, GroupMemberId, RegionKey};

        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let p = frame.dynamic.player.foot_pos;
        let id = GroupMemberId {
            group: GroupId::Scavengers(RegionKey { x: 0, y: 0 }),
            slot: 0,
        };
        frame.events = vec![ActionEvent::ScavengerCue {
            id,
            at: p,
            kind: ScavengerCueKind::Heal,
        }];
        let mut effects = Effects::new();
        let mesh = effects.prepare(&frame, 0.0);
        assert!(!mesh.is_empty());
        mesh.validate().unwrap();
        assert_eq!(effects.sparks.len(), 6);
        assert!(mesh
            .vertices
            .iter()
            .all(|v| v.color[1] > v.color[0] && v.color[1] > v.color[2]));
        let z0 = effects.sparks[0].at.z;

        frame.events.clear();
        let risen = effects.prepare(&frame, 0.1);
        assert!(!risen.is_empty());
        assert!(effects.sparks[0].at.z > z0);

        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        assert!(effects.prepare(&frame, 0.05).is_empty());

        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        for _ in 0..3 {
            effects.prepare(&frame, 0.1);
        }
        assert!(effects.prepare(&frame, 0.05).is_empty());
        assert!(effects.sparks.is_empty());
    }

    #[test]
    fn tapered_tracer_uses_eight_triangles_starts_at_posed_muzzle_and_never_reverses() {
        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }

        let torso = frame.dynamic.player.foot_pos + SimVec3::Z * 1.1;
        let posed = MuzzlePose {
            pos: torso + SimVec3::X * 0.55,
            forward: SimVec3::X,
            is_first_person: false,
        };
        let target = torso + SimVec3::X * 14.0;
        frame.events = vec![ActionEvent::BulletTrace {
            weapon: Weapon::AssaultRifle,
            from: torso,
            to: target,
            hit_normal: -SimVec3::X,
            hit_material: MaterialCategory::None,
        }];

        // Standalone trace without ShotFired produces exactly 8 triangles (crossed double-sided tapered ribbon).
        let mut standalone = Effects::new();
        let mesh = standalone.prepare(&frame, 0.0);
        mesh.validate().unwrap();
        assert_eq!(mesh.triangle_count(), 8);

        // Paired with ShotFired, the tracer snaps to the posed muzzle ahead of the torso and travels forward.
        frame.events = vec![
            ActionEvent::ShotFired {
                weapon: Weapon::AssaultRifle,
                from: frame.dynamic.player.foot_pos,
                muzzle: torso,
                floor: 0,
                facing: Vec2::new(1.0, 0.0),
                dir: SimVec3::X,
            },
            ActionEvent::BulletTrace {
                weapon: Weapon::AssaultRifle,
                from: torso,
                to: target,
                hit_normal: -SimVec3::X,
                hit_material: MaterialCategory::None,
            },
        ];
        let mut effects = Effects::new();
        let shot_mesh = effects.prepare_with_muzzles(&frame, 0.0, Some(posed), &[], &[], None);
        shot_mesh.validate().unwrap();
        assert_eq!(effects.traces.len(), 1);
        assert_eq!(effects.traces[0].from, posed.pos);
        assert!(
            effects.traces[0].from.x >= torso.x + 0.5,
            "tracer must start at the forward barrel tip, never inside the shooter's torso/back"
        );

        // After one 60fps frame, the tracer tail is already well ahead of the muzzle.
        frame.events.clear();
        let next = effects.prepare_with_muzzles(&frame, 1.0 / 60.0, Some(posed), &[], &[], None);
        next.validate().unwrap();
        let trace = effects.traces[0];
        let raw_head = (trace.age + TRACER_INITIAL_ADVANCE) * trace.speed;
        let tail_dist = (raw_head - trace.streak_len).max(0.0);
        assert!(tail_dist > 0.5, "tail must clear the muzzle within ~1 frame");

        // Ultra-close target behind the extended barrel tip must never produce a backward tracer.
        let close_target = torso + SimVec3::X * 0.30;
        frame.events = vec![
            ActionEvent::ShotFired {
                weapon: Weapon::Pistol,
                from: frame.dynamic.player.foot_pos,
                muzzle: torso,
                floor: 0,
                facing: Vec2::new(1.0, 0.0),
                dir: SimVec3::X,
            },
            ActionEvent::BulletTrace {
                weapon: Weapon::Pistol,
                from: torso,
                to: close_target,
                hit_normal: -SimVec3::X,
                hit_material: MaterialCategory::None,
            },
        ];
        let mut close_fx = Effects::new();
        let close_mesh = close_fx.prepare_with_muzzles(&frame, 0.0, Some(posed), &[], &[], None);
        close_mesh.validate().unwrap();
        assert_eq!(close_fx.traces.len(), 1);
        let dir = close_fx.traces[0].to - close_fx.traces[0].from;
        assert!(
            dir.x > 0.0,
            "clamped point-blank tracer must still travel forward: {dir:?}"
        );
    }

    #[test]
    fn first_person_muzzle_flash_sets_held_flag_and_scavenger_pairs_true_floor() {
        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        frame.dynamic.active_floor = 0;
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }

        let torso = frame.dynamic.player.foot_pos + SimVec3::Z * 1.1;
        let fp_muzzle = MuzzlePose {
            pos: torso + SimVec3::new(0.6, 0.1, 0.2),
            forward: SimVec3::X,
            is_first_person: true,
        };
        frame.events = vec![ActionEvent::ShotFired {
            weapon: Weapon::Pistol,
            from: frame.dynamic.player.foot_pos,
            muzzle: torso,
            floor: 0,
            facing: Vec2::new(1.0, 0.0),
            dir: SimVec3::X,
        }];
        let mut fp_fx = Effects::new();
        let fp_mesh = fp_fx.prepare_with_muzzles(&frame, 0.0, Some(fp_muzzle), &[], &[], None);
        fp_mesh.validate().unwrap();
        assert!(
            fp_mesh
                .vertices
                .iter()
                .any(|v| v.unpacked_meta().flags.contains(MaterialFlags::FIRST_PERSON_HELD)),
            "1P muzzle flash geometry must carry MaterialFlags::FIRST_PERSON_HELD"
        );

        // Multi-pellet Shotgun fired on floor 1 while active_floor == 0 (with an interleaved
        // MaterialHit event) must pair every BulletTrace to the posed muzzle and true floor 1.
        let shooter_torso = torso + SimVec3::new(3.0, 0.0, FLOOR_H);
        let shooter_muzzle = MuzzlePose {
            pos: shooter_torso + SimVec3::new(0.45, 0.0, -0.05),
            forward: SimVec3::new(0.9, 0.0, -0.43).normalized(),
            is_first_person: false,
        };
        let hit_tile = zombiebox_core::Tile3D::from_vec2(shooter_torso.xy(), 0);
        frame.events = vec![
            ActionEvent::ShotFired {
                weapon: Weapon::Shotgun,
                from: shooter_torso - SimVec3::Z,
                muzzle: shooter_torso,
                floor: 1,
                facing: Vec2::new(1.0, 0.0),
                dir: shooter_muzzle.forward,
            },
            ActionEvent::MaterialHit {
                at: hit_tile,
                hit_pos: shooter_torso + SimVec3::new(5.0, 0.2, -FLOOR_H),
                hit_normal: SimVec3::Z,
                destroyed: false,
                light_changed: false,
                material: zombiebox_core::Material::BrickMasonry,
            },
            ActionEvent::BulletTrace {
                weapon: Weapon::Shotgun,
                from: shooter_torso,
                to: shooter_torso + SimVec3::new(5.0, 0.2, -FLOOR_H),
                hit_normal: SimVec3::Z,
                hit_material: MaterialCategory::Stone,
            },
            ActionEvent::BulletTrace {
                weapon: Weapon::Shotgun,
                from: shooter_torso,
                to: shooter_torso + SimVec3::new(5.0, -0.2, -FLOOR_H),
                hit_normal: SimVec3::Z,
                hit_material: MaterialCategory::Metal,
            },
        ];
        let mut multi_fx = Effects::new();
        let multi_mesh =
            multi_fx.prepare_with_muzzles(&frame, 0.0, Some(shooter_muzzle), &[], &[], None);
        multi_mesh.validate().unwrap();
        assert_eq!(multi_fx.traces.len(), 2);
        for trace in &multi_fx.traces {
            assert_eq!(trace.from, shooter_muzzle.pos);
            assert_eq!(trace.floor, 1);
        }
        assert!(
            !multi_fx.impact_streaks.is_empty(),
            "stone and metal impacts must emit directional ricochet streaks"
        );
    }

    #[test]
    fn material_aware_impacts_emit_distinct_palettes_for_each_surface() {
        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }
        let from = frame.dynamic.player.foot_pos + SimVec3::Z;
        let to = from + SimVec3::X * 4.0;

        for (material, expect_wisp) in [
            (MaterialCategory::Metal, false),
            (MaterialCategory::Stone, true),
            (MaterialCategory::Wood, true),
            (MaterialCategory::Glass, false),
            (MaterialCategory::Flesh, false),
        ] {
            frame.events = vec![ActionEvent::BulletTrace {
                weapon: Weapon::Pistol,
                from,
                to,
                hit_normal: -SimVec3::X,
                hit_material: material,
            }];
            let mut fx = Effects::new();
            let mesh = fx.prepare(&frame, 0.0);
            mesh.validate().unwrap();
            assert!(
                !fx.impact_streaks.is_empty(),
                "{material:?} must emit impact streaks"
            );
            assert_eq!(
                !fx.wisps.is_empty(),
                expect_wisp,
                "{material:?} dust puff expectation mismatch"
            );
        }
    }

    #[test]
    fn heated_ground_emits_valid_layered_geometry_scaling_with_heat_and_normal() {
        let game = ActionGame::residential(42);
        let mut frame = SceneManager::new().prepare_at_focus(&game, game.player_tile().pos(), 0.0);
        frame.dynamic.rain.clear();
        frame.dynamic.burning.clear();
        frame.dynamic.heated.clear();
        frame.dynamic.sim_tick = 18;
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Visible;
        }

        let tile = game.player_tile();
        let pos = SimVec3::new(
            tile.x as f32,
            tile.y as f32,
            frame.dynamic.player.foot_pos.z,
        );

        let build = |frame: &mut FrameSnapshot, heat: u16, normal: SimVec3| -> MeshBuffer {
            frame.dynamic.heated = vec![HeatedTileSnapshot {
                tile,
                position: pos,
                normal,
                heat,
            }];
            let mesh = Effects::new().prepare(frame, 0.0);
            mesh.validate().unwrap();
            mesh
        };

        // Below MIN_GLOW_HEAT emits nothing.
        let cold = build(&mut frame, zombiebox_core::MIN_GLOW_HEAT - 1, SimVec3::Z);
        assert!(cold.is_empty());

        // Cooling safe tail (80): Layer 1 only (8 triangles), no core or ember flecks.
        let cooling = build(&mut frame, 80, SimVec3::Z);
        assert_eq!(cooling.triangle_count(), 8);

        // Lethal threshold (140): Layer 1 (8) + Layer 2 (8) + 1 fleck (8) = 24 triangles.
        let threshold = build(&mut frame, zombiebox_core::MIN_REACTIVE_HEAT, SimVec3::Z);
        assert_eq!(threshold.triangle_count(), 24);

        // Mid-hot (400): Layer 1 + Layer 2 + 1 fleck = 24 triangles.
        let warm = build(&mut frame, 400, SimVec3::Z);
        assert_eq!(warm.triangle_count(), 24);

        // Peak hot (1000): Layer 1 + Layer 2 + 2 flecks = 32 triangles.
        let peak = build(&mut frame, zombiebox_core::ELEMENT_MAX_VALUE, SimVec3::Z);
        assert_eq!(peak.triangle_count(), 32);

        // Every vertex carries Effect tag, UNLIT flag, and the tile's floor.
        for v in &peak.vertices {
            let meta = v.unpacked_meta();
            assert_eq!(meta.tag, GeometryTag::Effect);
            assert!(meta.flags.contains(MaterialFlags::UNLIT));
            assert_eq!(meta.floor, tile.floor);
        }

        // Layer 1 radial extent, peak brightness (RGB sum), and peak alpha decrease smoothly as heat cools.
        let max_radial = |mesh: &MeshBuffer| -> f32 {
            mesh.vertices.iter().take(24).fold(0.0_f32, |acc, v| {
                acc.max((v.position[0] - pos.x).hypot(v.position[2] - pos.y))
            })
        };
        let peak_luma = |mesh: &MeshBuffer| -> f32 {
            mesh.vertices
                .iter()
                .map(|v| v.color[0] + v.color[1] + v.color[2])
                .fold(0.0_f32, f32::max)
        };
        let peak_alpha = |mesh: &MeshBuffer| -> f32 {
            mesh.vertices
                .iter()
                .map(|v| v.color[3])
                .fold(0.0_f32, f32::max)
        };

        assert!(max_radial(&peak) > max_radial(&warm));
        assert!(max_radial(&warm) > max_radial(&threshold));
        assert!(max_radial(&threshold) > max_radial(&cooling));

        assert!(peak_luma(&peak) > peak_luma(&warm));
        assert!(peak_luma(&warm) > peak_luma(&threshold));
        assert!(peak_luma(&threshold) > peak_luma(&cooling));

        assert!(peak_alpha(&peak) > peak_alpha(&warm));
        assert!(peak_alpha(&warm) > peak_alpha(&threshold));
        assert!(peak_alpha(&threshold) > peak_alpha(&cooling));

        // Conforms to a sloped tile normal with upward/normal-aligned CCW winding.
        let sloped_normal = SimVec3::new(0.35, -0.25, 0.90).normalized();
        let expected_n = ground_render_normal(sloped_normal);
        let sloped = build(&mut frame, 600, sloped_normal);
        // First 16 triangles are Layer 1 & Layer 2 ground fans.
        for tri in sloped.indices.chunks_exact(3).take(16) {
            let p0 = Vec3::from_array(sloped.vertices[tri[0] as usize].position);
            let p1 = Vec3::from_array(sloped.vertices[tri[1] as usize].position);
            let p2 = Vec3::from_array(sloped.vertices[tri[2] as usize].position);
            let face_n = (p1 - p0).cross(p2 - p0).normalize();
            assert!(
                face_n.dot(expected_n) > 0.99,
                "ground fan must align CCW with sloped normal: face={face_n:?} expected={expected_n:?}"
            );
        }

        // Respects TileVisibility::Hidden.
        for cell in &mut frame.dynamic.local_visibility.cells {
            cell.visibility = TileVisibility::Hidden;
        }
        let hidden = Effects::new().prepare(&frame, 0.0);
        assert!(hidden.is_empty());
    }
}
