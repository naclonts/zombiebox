//! Reusable wave/siege controller, cardinal perimeter spawning, and directional convergence AI.
//!
//! Designed as a general-purpose siege driver shared by the Fort Defense scenario and future
//! procedural county compound raids / horde assaults.

use std::collections::{HashMap, VecDeque};

use crate::Position;
use crate::spatial::{SpatialWorld, resolve_tile_support};

use super::ai::{self, AwarenessState, Monster, monster_spec};
use super::county::CountyStage;
use super::fort::{CardinalSide, FORT_SIZE, FortGate, FortLayout};
use super::mech::{self, MechPatrols};
use super::types::{
    ACTION_TICKS_PER_SECOND, CombatWorld, MonsterId, MonsterKind, ObjectiveKind, Pose, SiegeHud,
    Surface, Tile3D, TileObstruction, Vec2, mix64,
};

/// Maximum live siege infected allowed simultaneously to preserve smooth 60 Hz frame pacing.
pub const MAX_CONCURRENT_SIEGE_MONSTERS: usize = 28;

/// Distance threshold from a gate's `outside_apron` where marching siege zombies switch from
/// stage-1 (`outside_apron`) to stage-2 (`inside_apron`, breaching closed gates).
const RALLY_STAGE1_DIST: f32 = 10.0;
/// Linger duration (ticks) granted on each siege rally assignment (6 seconds at 60 Hz).
const RALLY_LINGER_TICKS: u16 = 360;
/// Staggered cadence (ticks) for refreshing siege rally targets per monster.
const RALLY_REFRESH_INTERVAL: u64 = 30;
/// Refresh threshold when a monster's current `Investigate` linger timer is running low.
const RALLY_REFRESH_LOW_LINGER: u16 = 90;
/// Target minimum valid spawn tiles collected per cardinal side.
const MIN_SPAWN_POOL_PER_SIDE: usize = 6;
/// Maximum outdoor terrain slope grade allowed for perimeter spawn tiles.
const MAX_SPAWN_TERRAIN_GRADE: f32 = 0.70;
/// Maximum outdoor terrain slope grade allowed along walkable approach paths to fort gates.
const MAX_APPROACH_SLOPE_GRADE: f32 = 0.80;
/// Maximum elevation change across one 1-tile outdoor BFS step on continuous terrain.
const MAX_APPROACH_STEP_DZ: f32 = 0.65;
/// Maximum discrete vertical step when transitioning onto/off a bridge deck (`MoveParams::max_step_up`).
const MAX_BRIDGE_STEP_DZ: f32 = 0.22;
/// Bounded F0 reachability BFS padding (tiles outside the fort footprint on each side).
const REACHABLE_BFS_PAD: i32 = 30;
/// Conservative clearance radius covering even the widest archetype (`Bloater`, 0.36m).
const SPAWN_CLEARANCE_RADIUS: f32 = 0.38;
/// Retry delay (ticks) if every spawn tile on a side is momentarily occupied.
const SPAWN_RETRY_COOLDOWN: u8 = 4;

/// Configuration for one discrete wave in a siege encounter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaveSpec {
    pub shamblers: u8,
    pub brisks: u8,
    pub bloaters: u8,
    pub shooters: u8,
    pub breather_before_ticks: u16,
    pub spawn_interval_ticks: u8,
}

impl WaveSpec {
    #[inline]
    pub const fn total_count(self) -> usize {
        self.shamblers as usize
            + self.brisks as usize
            + self.bloaters as usize
            + self.shooters as usize
    }
}

/// Standard 5-wave Fort Defense escalation (`[160, 224, 288, 352, 448]` infected across all 4 archetypes).
pub const FORT_DEFENSE_WAVES: [WaveSpec; 5] = [
    // Wave 1 (160): probing perimeter from all 4 sides
    WaveSpec {
        shamblers: 128,
        brisks: 32,
        bloaters: 0,
        shooters: 0,
        breather_before_ticks: 360,
        spawn_interval_ticks: 18,
    },
    // Wave 2 (224): fast flankers + first ranged pressure
    WaveSpec {
        shamblers: 112,
        brisks: 80,
        bloaters: 0,
        shooters: 32,
        breather_before_ticks: 600,
        spawn_interval_ticks: 15,
    },
    // Wave 3 (288): Bloater breachers enter the siege
    WaveSpec {
        shamblers: 112,
        brisks: 80,
        bloaters: 48,
        shooters: 48,
        breather_before_ticks: 600,
        spawn_interval_ticks: 14,
    },
    // Wave 4 (352): sustained mixed pressure on all 4 gates
    WaveSpec {
        shamblers: 96,
        brisks: 112,
        bloaters: 64,
        shooters: 80,
        breather_before_ticks: 600,
        spawn_interval_ticks: 12,
    },
    // Wave 5 (448): final all-archetype siege
    WaveSpec {
        shamblers: 128,
        brisks: 128,
        bloaters: 96,
        shooters: 96,
        breather_before_ticks: 600,
        spawn_interval_ticks: 10,
    },
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SiegeAttacker {
    Infected(MonsterKind),
    Mech,
}

#[derive(Clone, Copy, Debug)]
enum SiegeWave {
    Infected(WaveSpec),
    Mechs {
        count: u8,
        breather_before_ticks: u16,
    },
}

impl SiegeWave {
    fn breather_before_ticks(self) -> u16 {
        match self {
            Self::Infected(spec) => spec.breather_before_ticks,
            Self::Mechs {
                breather_before_ticks,
                ..
            } => breather_before_ticks,
        }
    }

    fn spawn_interval_ticks(self) -> u8 {
        match self {
            Self::Infected(spec) => spec.spawn_interval_ticks,
            Self::Mechs { .. } => ACTION_TICKS_PER_SECOND as u8,
        }
    }

    fn total_count(self) -> usize {
        match self {
            Self::Infected(spec) => spec.total_count(),
            Self::Mechs { count, .. } => usize::from(count),
        }
    }
}

/// Current state-machine phase of a [`SiegeController`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SiegePhase {
    Breather {
        /// Zero-based index of the upcoming wave.
        next_wave: usize,
        ticks_remaining: u16,
    },
    ActiveWave {
        /// Zero-based index of the active wave.
        wave_index: usize,
        pending: VecDeque<(SiegeAttacker, CardinalSide)>,
        spawn_cooldown: u8,
        wave_total: u16,
    },
    Victory,
}

#[derive(Clone, Debug)]
struct SiegeRng {
    state: u64,
}

impl SiegeRng {
    fn new(seed: u64) -> Self {
        Self {
            state: mix64(seed ^ 0x5349_4547_455F_524E),
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mix64(self.state)
    }

    fn next_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            0
        } else {
            (self.next_u64() % (bound as u64)) as usize
        }
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = self.next_usize(i + 1);
            slice.swap(i, j);
        }
    }
}

/// Deterministic wave-spawning and directional-convergence controller for a fortified compound.
#[derive(Clone, Debug)]
pub struct SiegeController {
    seed: u64,
    rng: SiegeRng,
    waves: Vec<SiegeWave>,
    max_concurrent: usize,
    phase: SiegePhase,
    spawn_pools: [Vec<Tile3D>; 4],
    wave_members: HashMap<MonsterId, CardinalSide>,
}

impl SiegeController {
    /// Construct a siege controller for `layout` using custom `waves` and concurrent cap.
    pub fn new(
        seed: u64,
        waves: Vec<WaveSpec>,
        max_concurrent: usize,
        layout: &FortLayout,
        stage: &CountyStage,
    ) -> Self {
        Self::with_waves(
            seed,
            waves.into_iter().map(SiegeWave::Infected).collect(),
            max_concurrent,
            layout,
            stage,
        )
    }

    pub(super) fn mechs(
        seed: u64,
        counts: &[u8],
        rally_ticks: u16,
        layout: &FortLayout,
        stage: &CountyStage,
    ) -> Self {
        let waves = counts
            .iter()
            .enumerate()
            .map(|(index, &count)| SiegeWave::Mechs {
                count,
                breather_before_ticks: if index == 0 {
                    rally_ticks
                } else {
                    FORT_DEFENSE_WAVES[1].breather_before_ticks
                },
            })
            .collect();
        Self::with_waves(seed, waves, 5, layout, stage)
    }

    pub(super) fn is_mech_siege(&self) -> bool {
        matches!(self.waves.first(), Some(SiegeWave::Mechs { .. }))
    }

    fn with_waves(
        seed: u64,
        waves: Vec<SiegeWave>,
        max_concurrent: usize,
        layout: &FortLayout,
        stage: &CountyStage,
    ) -> Self {
        let spawn_pools = collect_cardinal_spawn_pools(stage, layout);
        let phase = waves
            .first()
            .map_or(SiegePhase::Victory, |first| wave_start(seed, 0, *first));
        Self {
            seed,
            rng: SiegeRng::new(seed),
            waves,
            max_concurrent: max_concurrent.max(1),
            phase,
            spawn_pools,
            wave_members: HashMap::new(),
        }
    }

    /// Construct the standard 5-wave Fort Defense siege controller.
    pub fn fort_defense(seed: u64, layout: &FortLayout, stage: &CountyStage) -> Self {
        Self::new(
            seed,
            FORT_DEFENSE_WAVES.to_vec(),
            MAX_CONCURRENT_SIEGE_MONSTERS,
            layout,
            stage,
        )
    }

    pub(super) fn contains_member(&self, id: MonsterId) -> bool {
        self.wave_members.contains_key(&id)
    }

    pub(super) fn live_members(&self, monsters: &[Monster]) -> usize {
        monsters.iter().filter(|monster| {
            (monster.is_alive() || monster.is_swelling()) && self.contains_member(monster.id)
        }).count()
    }

    #[inline]
    pub fn phase(&self) -> &SiegePhase {
        &self.phase
    }

    #[inline]
    pub fn is_breather(&self) -> bool {
        matches!(self.phase, SiegePhase::Breather { .. })
    }

    #[inline]
    pub fn is_active_wave(&self) -> bool {
        matches!(self.phase, SiegePhase::ActiveWave { .. })
    }

    #[inline]
    pub fn is_victory(&self) -> bool {
        matches!(self.phase, SiegePhase::Victory)
    }

    #[inline]
    pub fn total_waves(&self) -> usize {
        self.waves.len()
    }

    /// 1-based current or upcoming wave number (`1..=total_waves`).
    #[inline]
    pub fn current_wave_number(&self) -> u8 {
        match self.phase {
            SiegePhase::Breather { next_wave, .. } => {
                next_wave.saturating_add(1).min(u8::MAX as usize) as u8
            }
            SiegePhase::ActiveWave { wave_index, .. } => {
                wave_index.saturating_add(1).min(u8::MAX as usize) as u8
            }
            SiegePhase::Victory => self.waves.len().min(u8::MAX as usize) as u8,
        }
    }

    /// Total attackers in the current active wave (`0` during breathers).
    #[inline]
    pub fn active_wave_total(&self) -> usize {
        match self.phase {
            SiegePhase::ActiveWave { wave_total, .. } => usize::from(wave_total),
            SiegePhase::Breather { .. } => 0,
            SiegePhase::Victory => self.waves.last().map_or(0, |w| w.total_count()),
        }
    }

    /// Objective kind for the current siege phase (while the player is alive).
    #[inline]
    pub fn objective_kind(&self) -> ObjectiveKind {
        match self.phase {
            SiegePhase::Breather { .. } => ObjectiveKind::FortBreather,
            SiegePhase::ActiveWave { .. } => ObjectiveKind::DefendFort,
            SiegePhase::Victory => ObjectiveKind::Won,
        }
    }

    /// Remaining wave threats, including reinforcements queued during an active wave.
    #[inline]
    pub fn remaining_wave_threats(&self, live_attackers: usize) -> usize {
        match &self.phase {
            SiegePhase::ActiveWave { pending, .. } => live_attackers.saturating_add(pending.len()),
            SiegePhase::Breather { .. } | SiegePhase::Victory => 0,
        }
    }

    /// Build the HUD snapshot for the current siege state and living defender counts.
    pub fn hud(&self, defenders_alive: u8, defenders_total: u8) -> SiegeHud {
        let total_waves = self.waves.len().min(u8::MAX as usize) as u8;
        match self.phase {
            SiegePhase::Breather {
                next_wave,
                ticks_remaining,
            } => SiegeHud {
                wave: next_wave.saturating_add(1).min(u8::MAX as usize) as u8,
                total_waves,
                breather_secs: ticks_remaining
                    .div_ceil(ACTION_TICKS_PER_SECOND as u16)
                    .min(u8::MAX as u16) as u8,
                defenders_alive,
                defenders_total,
                active_wave: false,
            },
            SiegePhase::ActiveWave { wave_index, .. } => SiegeHud {
                wave: wave_index.saturating_add(1).min(u8::MAX as usize) as u8,
                total_waves,
                breather_secs: 0,
                defenders_alive,
                defenders_total,
                active_wave: true,
            },
            SiegePhase::Victory => SiegeHud {
                wave: total_waves,
                total_waves,
                breather_secs: 0,
                defenders_alive,
                defenders_total,
                active_wave: false,
            },
        }
    }

    /// Number of precomputed perimeter spawn tiles per `[North, East, South, West]` side.
    pub fn spawn_pool_counts(&self) -> [usize; 4] {
        [
            self.spawn_pools[0].len(),
            self.spawn_pools[1].len(),
            self.spawn_pools[2].len(),
            self.spawn_pools[3].len(),
        ]
    }

    /// Precomputed walkable, gate-reachable perimeter spawn tiles per `[North, East, South, West]` side.
    pub fn spawn_pools(&self) -> &[Vec<Tile3D>; 4] {
        &self.spawn_pools
    }

    /// Advance the siege state machine by one fixed tick: prune casualties, transition breathers
    /// and waves, spawn perimeter infected up to the concurrent cap, refresh directional siege
    /// convergence rally targets, and sync defender threat context.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::action) fn step(
        &mut self,
        layout: &FortLayout,
        county: &mut CountyStage,
        monsters: &mut Vec<Monster>,
        mechs: &mut MechPatrols,
        player: Pose,
        tick: u64,
    ) {
        // 1. Prune dead (non-swelling) wave members; swelling Bloaters remain tracked until burst!
        self.wave_members.retain(|id, _| {
            monsters
                .iter()
                .any(|m| m.id == *id && (m.is_alive() || m.is_swelling()))
        });

        // 2. Gather living defender positions for spawn separation and interior rally targeting.
        let defender_poses = if let Some(region) = county.active_county_defense_region() {
            county.county_defender_poses(region).collect()
        } else {
            county.local_scavenger_poses()
        };
        let mut defender_f0_positions = Vec::with_capacity(defender_poses.len());
        let mut rally_targets = Vec::with_capacity(defender_poses.len() + 1);
        rally_targets.push(Tile3D::from_vec2(player.position, player.floor));
        for pose in &defender_poses {
            if pose.floor == 0 {
                defender_f0_positions.push(pose.position);
            }
            rally_targets.push(Tile3D::from_vec2(pose.position, pose.floor));
        }

        // 3. Advance Breather -> ActiveWave transition.
        if let SiegePhase::Breather {
            next_wave,
            ticks_remaining,
        } = &mut self.phase
        {
            if *ticks_remaining > 1 {
                *ticks_remaining -= 1;
            } else {
                self.phase = active_wave(self.seed, *next_wave, self.waves[*next_wave]);
            }
        }

        // 4. Advance ActiveWave spawning and wave-clear / victory transitions.
        let live_attackers = self.wave_members.len() + mechs.siege_threats().count();
        if let SiegePhase::ActiveWave {
            wave_index,
            ref mut pending,
            ref mut spawn_cooldown,
            wave_total,
        } = self.phase
        {
            if pending.is_empty() && live_attackers == 0 {
                let next_wave = wave_index + 1;
                self.phase = self
                    .waves
                    .get(next_wave)
                    .map_or(SiegePhase::Victory, |spec| {
                        wave_start(self.seed, next_wave, *spec)
                    });
            } else if let Some(&(attacker, side)) = pending.front() {
                if *spawn_cooldown > 0 {
                    *spawn_cooldown -= 1;
                } else if live_attackers < self.max_concurrent {
                    if attacker == SiegeAttacker::Mech {
                        defender_f0_positions.extend(mechs.positions());
                    }
                    let chosen = pick_spawn_tile(
                        &mut self.rng,
                        &self.spawn_pools,
                        county,
                        layout,
                        side,
                        attacker,
                        player,
                        monsters,
                        &defender_f0_positions,
                    );
                    if let Some((spawn_tile, actual_side)) = chosen {
                        let ordinal = usize::from(wave_total) - pending.len();
                        let gate = layout.gate(actual_side);
                        match attacker {
                            SiegeAttacker::Infected(kind) => {
                                let id = county.alloc_monster_id();
                                let variant = (self.rng.next_u64() % 3) as u8;
                                let mut monster =
                                    Monster::new_in_world(id, kind, variant, spawn_tile, county);
                                let initial_target =
                                    if monster.pos.distance(gate.outside_apron.center())
                                        > RALLY_STAGE1_DIST
                                    {
                                        gate.outside_apron
                                    } else {
                                        gate.inside_apron
                                    };
                                ai::direct_monster_investigate(
                                    &mut monster,
                                    initial_target,
                                    RALLY_LINGER_TICKS,
                                );
                                monsters.push(monster);
                                self.wave_members.insert(id, actual_side);
                            }
                            SiegeAttacker::Mech => {
                                // Road patrols occupy low-nibble slots 0 through 10.
                                let id = mix64(
                                    self.seed
                                        ^ 0x464f_5254_4d45_4348
                                        ^ ((wave_index as u64) << 8 | ordinal as u64),
                                );
                                mechs.spawn_siege_mech(
                                    id | 15,
                                    vec![
                                        spawn_tile,
                                        gate.outside_apron,
                                        gate.inside_apron,
                                        Tile3D::from_pos(layout.center, 0),
                                    ],
                                );
                            }
                        }
                        pending.pop_front();
                        *spawn_cooldown = self.waves[wave_index].spawn_interval_ticks();
                    } else {
                        *spawn_cooldown = SPAWN_RETRY_COOLDOWN;
                    }
                }
            }
        }

        // 5. Staggered directional convergence & breaching rally refresh.
        if !self.wave_members.is_empty() {
            for m in monsters.iter_mut() {
                if !m.is_targetable() {
                    continue;
                }
                let Some(&assigned_side) = self.wave_members.get(&m.id) else {
                    continue;
                };
                let is_wander = matches!(m.state, AwarenessState::Wander { .. });
                let is_investigate = matches!(m.state, AwarenessState::Investigate { .. });
                if !is_wander && !is_investigate {
                    continue;
                }
                if !is_wander
                    && !m
                        .id
                        .0
                        .wrapping_add(tick)
                        .is_multiple_of(RALLY_REFRESH_INTERVAL)
                {
                    continue;
                }

                let desired_target = compute_siege_rally_target(
                    layout,
                    assigned_side,
                    m.pos,
                    m.floor,
                    &rally_targets,
                );
                let needs_direct = match m.state {
                    AwarenessState::Wander { .. } => true,
                    AwarenessState::Investigate {
                        target,
                        linger_ticks,
                        ..
                    } => {
                        target != desired_target
                            || linger_ticks < RALLY_REFRESH_LOW_LINGER
                            || m.path.is_empty()
                    }
                    _ => false,
                };
                if needs_direct {
                    ai::direct_monster_investigate(m, desired_target, RALLY_LINGER_TICKS);
                }
            }
        }

        // 6. Sync allied defender tactical context.
        let active_threats: Vec<Tile3D> = monsters
            .iter()
            .filter(|m| m.is_targetable())
            .map(|m| Tile3D::from_vec2(m.pos, m.floor))
            .chain(mechs.siege_threats())
            .collect();
        county.update_fort_defense_context(self.is_breather(), &active_threats);
    }
}

fn wave_start(seed: u64, wave_index: usize, spec: SiegeWave) -> SiegePhase {
    let ticks_remaining = spec.breather_before_ticks();
    if ticks_remaining == 0 {
        active_wave(seed, wave_index, spec)
    } else {
        SiegePhase::Breather {
            next_wave: wave_index,
            ticks_remaining,
        }
    }
}

fn active_wave(seed: u64, wave_index: usize, spec: SiegeWave) -> SiegePhase {
    let pending = build_wave_queue(seed, wave_index, spec);
    SiegePhase::ActiveWave {
        wave_index,
        wave_total: pending.len() as u16,
        pending,
        spawn_cooldown: 0,
    }
}

/// Build a deterministic wave spawn queue balancing all four cardinal sides (`N/E/S/W`).
fn build_wave_queue(
    seed: u64,
    wave_index: usize,
    spec: SiegeWave,
) -> VecDeque<(SiegeAttacker, CardinalSide)> {
    let mut rng = SiegeRng::new(
        seed ^ (wave_index as u64)
            .wrapping_add(1)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15),
    );
    let total = spec.total_count();
    let mut kinds = Vec::with_capacity(total);
    match spec {
        SiegeWave::Infected(spec) => {
            for (kind, count) in [
                (MonsterKind::Shambler, spec.shamblers),
                (MonsterKind::Brisk, spec.brisks),
                (MonsterKind::Bloater, spec.bloaters),
                (MonsterKind::Shooter, spec.shooters),
            ] {
                kinds.extend(std::iter::repeat_n(
                    SiegeAttacker::Infected(kind),
                    usize::from(count),
                ));
            }
        }
        SiegeWave::Mechs { .. } => kinds.resize(total, SiegeAttacker::Mech),
    }
    rng.shuffle(&mut kinds);

    // Interleave shuffled 4-side chunks so every wave pressures all four cardinal sides evenly.
    let mut queue = VecDeque::with_capacity(total);
    let mut idx = 0usize;
    while idx < kinds.len() {
        let mut sides = CardinalSide::ALL;
        rng.shuffle(&mut sides);
        for side in sides {
            if idx >= kinds.len() {
                break;
            }
            queue.push_back((kinds[idx], side));
            idx += 1;
        }
    }
    queue
}

/// Choose the 2-stage siege rally target for a wave zombie:
/// - Outside fort & > 10 tiles from gate: `gate.outside_apron`
/// - Outside fort & <= 10 tiles from gate: `gate.inside_apron` (drives closed-door breaching!)
/// - Inside fort: nearest living defender or player (including Keep F1 via stairs!)
fn compute_siege_rally_target(
    layout: &FortLayout,
    assigned_side: CardinalSide,
    pos: Vec2,
    floor: u8,
    rally_targets: &[Tile3D],
) -> Tile3D {
    let tile = Tile3D::from_vec2(pos, floor);
    if layout.contains(tile.pos()) {
        if let Some(&target) = rally_targets.iter().min_by(|a, b| {
            let cost_a = pos.distance(a.center()) + f32::from(floor.abs_diff(a.floor)) * 3.0;
            let cost_b = pos.distance(b.center()) + f32::from(floor.abs_diff(b.floor)) * 3.0;
            cost_a
                .total_cmp(&cost_b)
                .then(a.floor.cmp(&b.floor))
                .then(a.y.cmp(&b.y))
                .then(a.x.cmp(&b.x))
        }) {
            return target;
        }
        return layout.player_spawn;
    }

    let gate = pick_approach_gate(layout, assigned_side, pos);
    if pos.distance(gate.outside_apron.center()) > RALLY_STAGE1_DIST {
        gate.outside_apron
    } else {
        gate.inside_apron
    }
}

fn pick_approach_gate(layout: &FortLayout, assigned_side: CardinalSide, pos: Vec2) -> &FortGate {
    let assigned = layout.gate(assigned_side);
    let assigned_dist = pos.distance(assigned.outside_apron.center());
    let mut best = assigned;
    let mut best_dist = assigned_dist;
    for gate in &layout.gates {
        let d = pos.distance(gate.outside_apron.center());
        if d <= 8.0 && d + 0.5 < best_dist {
            best = gate;
            best_dist = d;
        }
    }
    best
}

/// Bounded outdoor F0 reachability grid seeded from the fort's four exterior gate aprons.
struct ReachableOutdoorGrid {
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
    width: usize,
    visited: Vec<bool>,
}

impl ReachableOutdoorGrid {
    fn compute(stage: &CountyStage, layout: &FortLayout) -> Self {
        let ox = layout.origin.x;
        let oy = layout.origin.y;
        let last = FORT_SIZE - 1;
        let min_x = ox - REACHABLE_BFS_PAD;
        let max_x = ox + last + REACHABLE_BFS_PAD;
        let min_y = oy - REACHABLE_BFS_PAD;
        let max_y = oy + last + REACHABLE_BFS_PAD;
        let width = (max_x - min_x + 1) as usize;
        let height = (max_y - min_y + 1) as usize;
        let mut grid = Self {
            min_x,
            max_x,
            min_y,
            max_y,
            width,
            visited: vec![false; width * height],
        };

        let mut queue: VecDeque<(Position, f32, Surface)> = VecDeque::new();
        for gate in &layout.gates {
            let apron = gate.outside_apron;
            let pos = apron.pos();
            if !stage.contains_world_tile(pos) {
                continue;
            }
            let Some(idx) = grid.index(pos) else {
                continue;
            };
            if grid.visited[idx] {
                continue;
            }
            let (z, _, surface) = resolve_tile_support(stage, apron);
            if surface == Surface::Water {
                continue;
            }
            grid.visited[idx] = true;
            queue.push_back((pos, z, surface));
        }

        while let Some((cur, cur_z, cur_surface)) = queue.pop_front() {
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                let np = Position::new(cur.x + dx, cur.y + dy);
                if layout.contains(np) || !stage.contains_world_tile(np) {
                    continue;
                }
                let Some(nidx) = grid.index(np) else {
                    continue;
                };
                if grid.visited[nidx] {
                    continue;
                }
                let ntile = Tile3D::from_pos(np, 0);
                if stage.building_id(ntile) != 0
                    || !stage.is_walkable(ntile, false)
                    || stage.obstruction(ntile) != TileObstruction::Open
                {
                    continue;
                }
                let (next_z, _, next_surface) = resolve_tile_support(stage, ntile);
                if next_surface == Surface::Water {
                    continue;
                }
                if next_surface != Surface::Bridge {
                    let Some(sample) = stage.terrain_at(ntile.center()) else {
                        continue;
                    };
                    if sample.normal.z <= 0.05 {
                        continue;
                    }
                    let grade = sample.normal.xy().length() / sample.normal.z;
                    if grade > MAX_APPROACH_SLOPE_GRADE {
                        continue;
                    }
                    if cur_surface != Surface::Bridge {
                        let mid = (Tile3D::from_pos(cur, 0).center() + ntile.center()) * 0.5;
                        let Some(mid_sample) = stage.terrain_at(mid) else {
                            continue;
                        };
                        if mid_sample.normal.z <= 0.05
                            || mid_sample.normal.xy().length() / mid_sample.normal.z
                                > MAX_APPROACH_SLOPE_GRADE
                        {
                            continue;
                        }
                    }
                }
                let bridge_transition =
                    (cur_surface == Surface::Bridge) != (next_surface == Surface::Bridge);
                let max_dz = if bridge_transition {
                    MAX_BRIDGE_STEP_DZ
                } else {
                    MAX_APPROACH_STEP_DZ
                };
                if (next_z - cur_z).abs() > max_dz {
                    continue;
                }
                grid.visited[nidx] = true;
                queue.push_back((np, next_z, next_surface));
            }
        }

        grid
    }

    #[inline]
    fn index(&self, pos: Position) -> Option<usize> {
        if pos.x < self.min_x || pos.x > self.max_x || pos.y < self.min_y || pos.y > self.max_y {
            return None;
        }
        Some(((pos.y - self.min_y) as usize) * self.width + (pos.x - self.min_x) as usize)
    }

    #[inline]
    fn contains(&self, pos: Position) -> bool {
        self.index(pos).is_some_and(|idx| self.visited[idx])
    }
}

/// Collect walkable, gate-reachable outdoor F0 spawn tiles in each cardinal band around the fort,
/// expanding outward (and if necessary slightly inward outside the 2-tile gate apron) if terrain
/// clips a side.
fn collect_cardinal_spawn_pools(stage: &CountyStage, layout: &FortLayout) -> [Vec<Tile3D>; 4] {
    let ox = layout.origin.x;
    let oy = layout.origin.y;
    let last = FORT_SIZE - 1; // 18
    let reachable = ReachableOutdoorGrid::compute(stage, layout);

    let mut pools: [Vec<Tile3D>; 4] = Default::default();
    for side in CardinalSide::ALL {
        let pool = &mut pools[side.index()];
        // Primary band: 10..=18 tiles outside the curtain wall, matching fort site validation.
        let primary = cardinal_band_rect(ox, oy, last, side, 10, 18, 4);
        collect_band_tiles(stage, layout, &reachable, primary, pool);

        // Expansion band 1: 19..=28 tiles outside the curtain wall if terrain/water clipped primary.
        if pool.len() < MIN_SPAWN_POOL_PER_SIDE {
            let expanded = cardinal_band_rect(ox, oy, last, side, 19, 28, 8);
            collect_band_tiles(stage, layout, &reachable, expanded, pool);
        }

        // Expansion band 2 (last resort): 6..=9 tiles outside the curtain wall (strictly outside aprons).
        if pool.len() < MIN_SPAWN_POOL_PER_SIDE {
            let closer = cardinal_band_rect(ox, oy, last, side, 6, 9, 4);
            collect_band_tiles(stage, layout, &reachable, closer, pool);
        }
    }
    pools
}

fn cardinal_band_rect(
    ox: i32,
    oy: i32,
    last: i32,
    side: CardinalSide,
    near: i32,
    far: i32,
    lateral_pad: i32,
) -> (i32, i32, i32, i32) {
    match side {
        CardinalSide::North => (
            ox - lateral_pad,
            oy - far,
            ox + last + lateral_pad,
            oy - near,
        ),
        CardinalSide::East => (
            ox + last + near,
            oy - lateral_pad,
            ox + last + far,
            oy + last + lateral_pad,
        ),
        CardinalSide::South => (
            ox - lateral_pad,
            oy + last + near,
            ox + last + lateral_pad,
            oy + last + far,
        ),
        CardinalSide::West => (
            ox - far,
            oy - lateral_pad,
            ox - near,
            oy + last + lateral_pad,
        ),
    }
}

fn collect_band_tiles(
    stage: &CountyStage,
    layout: &FortLayout,
    reachable: &ReachableOutdoorGrid,
    rect: (i32, i32, i32, i32),
    out: &mut Vec<Tile3D>,
) {
    let (x0, y0, x1, y1) = rect;
    for wy in y0..=y1 {
        for wx in x0..=x1 {
            let tile = Tile3D::new(wx, wy, 0);
            if reachable.contains(tile.pos()) && is_valid_static_spawn_tile(stage, layout, tile) {
                out.push(tile);
            }
        }
    }
}

fn is_valid_static_spawn_tile(stage: &CountyStage, layout: &FortLayout, tile: Tile3D) -> bool {
    let pos = tile.pos();
    if layout.contains(pos) || !stage.contains_world_tile(pos) {
        return false;
    }
    if stage.building_id(tile) != 0
        || !stage.is_walkable(tile, false)
        || stage.obstruction(tile) != TileObstruction::Open
    {
        return false;
    }
    let center = tile.center();
    if !stage.circle_walkable(center, 0, SPAWN_CLEARANCE_RADIUS, false) {
        return false;
    }
    if resolve_tile_support(stage, tile).2 == Surface::Water {
        return false;
    }
    let Some(sample) = stage.terrain_at(center) else {
        return false;
    };
    if sample.normal.z <= 0.05 {
        return false;
    }
    let grade = sample.normal.xy().length() / sample.normal.z;
    grade <= MAX_SPAWN_TERRAIN_GRADE
}

#[allow(clippy::too_many_arguments)]
fn pick_spawn_tile(
    rng: &mut SiegeRng,
    spawn_pools: &[Vec<Tile3D>; 4],
    stage: &CountyStage,
    layout: &FortLayout,
    preferred_side: CardinalSide,
    attacker: SiegeAttacker,
    player: Pose,
    monsters: &[Monster],
    defender_f0_positions: &[Vec2],
) -> Option<(Tile3D, CardinalSide)> {
    let (radius, mech_spacing) = match attacker {
        SiegeAttacker::Infected(kind) => (monster_spec(kind).radius + 0.02, 0.0),
        SiegeAttacker::Mech => (mech::SHAPE.radius, mech::SHAPE.radius * 2.0),
    };

    // Pass 1: Preferred side with standard actor spacing.
    if let Some(tile) = probe_side_pool(
        rng,
        &spawn_pools[preferred_side.index()],
        stage,
        layout,
        radius,
        player,
        monsters,
        defender_f0_positions,
        1.5,
        f32::max(1.2, mech_spacing),
    ) {
        return Some((tile, preferred_side));
    }

    // Pass 2: Preferred side with tighter spacing if busy.
    if let Some(tile) = probe_side_pool(
        rng,
        &spawn_pools[preferred_side.index()],
        stage,
        layout,
        radius,
        player,
        monsters,
        defender_f0_positions,
        1.0,
        f32::max(0.75, mech_spacing),
    ) {
        return Some((tile, preferred_side));
    }

    // Pass 3: Fallback to other cardinal sides so a wave can never soft-lock.
    for offset in 1..4 {
        let side = CardinalSide::ALL[(preferred_side.index() + offset) % 4];
        if let Some(tile) = probe_side_pool(
            rng,
            &spawn_pools[side.index()],
            stage,
            layout,
            radius,
            player,
            monsters,
            defender_f0_positions,
            1.2,
            f32::max(0.9, mech_spacing),
        ) {
            return Some((tile, side));
        }
    }

    // Last-resort ring scan outside the fort if precomputed pools were all altered mid-run.
    let origin = layout.origin;
    let reachable = ReachableOutdoorGrid::compute(stage, layout);
    let mut fallback = Vec::new();
    for side in CardinalSide::ALL {
        let rect = cardinal_band_rect(origin.x, origin.y, FORT_SIZE - 1, side, 8, 22, 4);
        collect_band_tiles(stage, layout, &reachable, rect, &mut fallback);
        if let Some(tile) = probe_side_pool(
            rng,
            &fallback,
            stage,
            layout,
            radius,
            player,
            monsters,
            defender_f0_positions,
            1.0,
            f32::max(0.75, mech_spacing),
        ) {
            return Some((tile, side));
        }
        fallback.clear();
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn probe_side_pool(
    rng: &mut SiegeRng,
    pool: &[Tile3D],
    stage: &CountyStage,
    layout: &FortLayout,
    radius: f32,
    player: Pose,
    monsters: &[Monster],
    defender_f0_positions: &[Vec2],
    min_player_dist: f32,
    min_actor_dist: f32,
) -> Option<Tile3D> {
    if pool.is_empty() {
        return None;
    }
    let start = rng.next_usize(pool.len());
    for i in 0..pool.len() {
        let tile = pool[(start + i) % pool.len()];
        let pos = tile.pos();
        if layout.contains(pos)
            || !stage.contains_world_tile(pos)
            || stage.building_id(tile) != 0
            || !stage.is_walkable(tile, false)
            || stage.obstruction(tile) != TileObstruction::Open
        {
            continue;
        }
        let center = tile.center();
        if !stage.circle_walkable(center, 0, radius, false) {
            continue;
        }
        if resolve_tile_support(stage, tile).2 == Surface::Water {
            continue;
        }
        if player.floor == 0 && center.distance(player.position) < min_player_dist {
            continue;
        }
        if monsters.iter().any(|m| {
            (m.is_alive() || m.is_swelling())
                && m.floor == 0
                && center.distance(m.pos) < min_actor_dist
        }) {
            continue;
        }
        if defender_f0_positions
            .iter()
            .any(|&dpos| center.distance(dpos) < min_actor_dist)
        {
            continue;
        }
        return Some(tile);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::Position;
    use crate::action::{ActionEvent, ActionGame, ActionInput, ActionOutcome, Stage, TileKind};

    /// Disable defenders in tests that want to observe pure zombie wave spawning / convergence
    /// without defenders shooting zombies mid-march.
    fn clear_defenders(game: &mut ActionGame) {
        if let Stage::County(county) = &mut game.stage {
            let ids: Vec<_> = county
                .local_scavengers(game.player.position)
                .into_iter()
                .map(|p| p.id)
                .collect();
            for id in ids {
                county.damage_scavenger(id, 255);
            }
        }
    }

    /// Classify a world position outside the fort by its dominant cardinal side relative to fort center.
    fn classify_side(layout: &FortLayout, pos: Position) -> CardinalSide {
        let dx = pos.x - layout.center.x;
        let dy = pos.y - layout.center.y;
        if dy.abs() >= dx.abs() {
            if dy < 0 {
                CardinalSide::North
            } else {
                CardinalSide::South
            }
        } else if dx >= 0 {
            CardinalSide::East
        } else {
            CardinalSide::West
        }
    }

    #[test]
    fn siege_spawns_are_deterministic_and_cover_all_four_cardinal_sides() {
        let mut a = ActionGame::fort_defense(42).expect("seed 42 run A");
        let mut b = ActionGame::fort_defense(42).expect("seed 42 run B");
        clear_defenders(&mut a);
        clear_defenders(&mut b);

        let layout = a.fort_layout().unwrap().clone();
        let pools = a.siege().unwrap().spawn_pool_counts();
        for (i, &count) in pools.iter().enumerate() {
            assert!(
                count >= MIN_SPAWN_POOL_PER_SIDE,
                "side {:?} pool too small: {count}",
                CardinalSide::ALL[i]
            );
        }

        // Initial prep breather: 360 ticks (6s), wave 1 upcoming, 0 threats.
        let hud0 = a.hud();
        assert_eq!(hud0.objective_kind, ObjectiveKind::FortBreather);
        assert_eq!(hud0.zombie_count, 0);
        assert_eq!(hud0.zombies_total, 0);
        assert_eq!(
            hud0.siege,
            Some(SiegeHud {
                wave: 1,
                total_waves: 5,
                breather_secs: 6,
                defenders_alive: 0,
                defenders_total: 6,
                active_wave: false,
            })
        );
        assert_eq!(a.siege_status(), [1, 5, 6, 0, 6, 0x02]);

        // Advance through initial prep and sample the opening of Wave 1.
        let mut seen_ids_a = HashSet::new();
        let mut spawns_a: Vec<(MonsterId, MonsterKind, Tile3D, CardinalSide)> = Vec::new();
        let mut seen_ids_b = HashSet::new();
        let mut spawns_b: Vec<(MonsterId, MonsterKind, Tile3D, CardinalSide)> = Vec::new();

        for _ in 0..600 {
            a.step(ActionInput::default());
            b.step(ActionInput::default());
            for m in &a.monsters {
                if seen_ids_a.insert(m.id) {
                    let t = Tile3D::from_vec2(m.pos, m.floor);
                    assert!(
                        !layout.contains(t.pos()),
                        "wave zombie must spawn outside fort bounds, got {t:?}"
                    );
                    assert_eq!(
                        m.id.0 >> 60,
                        0x8,
                        "siege IDs must use county runtime range (distinct from road packs)"
                    );
                    spawns_a.push((m.id, m.kind, t, classify_side(&layout, t.pos())));
                }
            }
            for m in &b.monsters {
                if seen_ids_b.insert(m.id) {
                    let t = Tile3D::from_vec2(m.pos, m.floor);
                    spawns_b.push((m.id, m.kind, t, classify_side(&layout, t.pos())));
                }
            }
        }

        assert_eq!(
            spawns_a, spawns_b,
            "identical seed + inputs must produce identical wave spawn IDs, kinds, and positions"
        );

        let expected_kinds = build_wave_queue(42, 0, SiegeWave::Infected(FORT_DEFENSE_WAVES[0]))
            .into_iter()
            .take(spawns_a.len())
            .map(|(kind, _)| kind);
        assert!(
            spawns_a
                .iter()
                .map(|s| SiegeAttacker::Infected(s.1))
                .eq(expected_kinds)
        );

        let sides: HashSet<CardinalSide> = spawns_a.iter().map(|s| s.3).collect();
        assert_eq!(
            sides.len(),
            4,
            "Wave 1 must spawn across all 4 cardinal sides N/E/S/W, got {sides:?}"
        );

        // Verify all 5 wave queues split their rosters evenly across all 4 cardinal sides.
        for (wave_idx, &spec) in FORT_DEFENSE_WAVES.iter().enumerate() {
            let queue = build_wave_queue(42, wave_idx, SiegeWave::Infected(spec));
            assert_eq!(queue.len(), spec.total_count());
            let mut side_counts = [0usize; 4];
            for &(_, side) in &queue {
                side_counts[side.index()] += 1;
            }
            for side in CardinalSide::ALL {
                assert!(
                    side_counts[side.index()] == spec.total_count() / CardinalSide::ALL.len(),
                    "wave {} must pressure side {:?}, counts={side_counts:?}",
                    wave_idx + 1,
                    side
                );
            }
        }

        // Verify valid cardinal perimeter spawn pools exist across multiple county seeds.
        for seed in [1u64, 7, 99] {
            let game = ActionGame::fort_defense(seed)
                .unwrap_or_else(|err| panic!("seed {seed} fort_defense failed: {err}"));
            let counts = game.siege().unwrap().spawn_pool_counts();
            for side in CardinalSide::ALL {
                assert!(
                    counts[side.index()] >= MIN_SPAWN_POOL_PER_SIDE,
                    "seed {seed} side {:?} spawn pool too small: {}",
                    side,
                    counts[side.index()]
                );
            }
        }
    }

    #[test]
    fn wave_progression_concurrent_cap_bloater_swell_and_victory() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().unwrap().clone();
        clear_defenders(&mut game);

        // Configure a compact 5-wave siege with a low concurrent cap (2) and a Bloater in Wave 5
        // to test breathers, concurrent cap enforcement, Bloater swell delay, and Wave 5 Victory.
        let test_waves = vec![
            WaveSpec {
                shamblers: 3,
                brisks: 1,
                bloaters: 0,
                shooters: 0,
                breather_before_ticks: 4,
                spawn_interval_ticks: 1,
            },
            WaveSpec {
                shamblers: 1,
                brisks: 1,
                bloaters: 0,
                shooters: 0,
                breather_before_ticks: 3,
                spawn_interval_ticks: 1,
            },
            WaveSpec {
                shamblers: 1,
                brisks: 0,
                bloaters: 1,
                shooters: 0,
                breather_before_ticks: 3,
                spawn_interval_ticks: 1,
            },
            WaveSpec {
                shamblers: 0,
                brisks: 1,
                bloaters: 0,
                shooters: 1,
                breather_before_ticks: 3,
                spawn_interval_ticks: 1,
            },
            WaveSpec {
                shamblers: 0,
                brisks: 0,
                bloaters: 1,
                shooters: 1,
                breather_before_ticks: 3,
                spawn_interval_ticks: 1,
            },
        ];
        if let Stage::County(county) = &game.stage {
            game.siege = Some(SiegeController::new(
                42,
                test_waves.clone(),
                2,
                &layout,
                county,
            ));
        }

        // Initial breather before Wave 1.
        assert_eq!(game.hud().objective_kind, ObjectiveKind::FortBreather);
        assert_eq!(game.hud().zombie_count, 0);

        // Step 4 ticks to transition into Wave 1 (breather ticks 4 -> 3 -> 2 -> 1 -> ActiveWave + first spawn).
        for _ in 0..4 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.hud().objective_kind, ObjectiveKind::DefendFort);
        assert_eq!(
            game.hud().zombie_count,
            4,
            "remaining threats = alive + unspawned"
        );
        assert_eq!(game.hud().zombies_total, 4);
        assert_eq!(game.siege_status()[0], 1); // wave 1
        assert_eq!(game.siege_status()[5] & 0x03, 0x03); // active_wave | siege_active

        // Step enough ticks for cap=2 to saturate while 2 stay pending.
        for _ in 0..10 {
            game.step(ActionInput::default());
            assert!(
                game.monsters.len() <= 2,
                "concurrent cap of 2 must be respected, got {}",
                game.monsters.len()
            );
        }
        assert_eq!(game.monsters.len(), 2);
        assert_eq!(game.hud().zombie_count, 4);

        // Kill Wave 1 in batches until Wave 2 breather starts.
        for _ in 0..10 {
            if game.siege().unwrap().is_breather() {
                break;
            }
            for m in &mut game.monsters {
                m.alive = false;
                m.hp = 0;
            }
            game.step(ActionInput::default());
        }
        assert_eq!(game.hud().objective_kind, ObjectiveKind::FortBreather);
        assert_eq!(game.hud().zombie_count, 0);
        assert_eq!(game.hud().zombies_total, 0);
        assert_eq!(game.siege_hud().unwrap().wave, 2);

        // Advance through Waves 2, 3, and 4 into Wave 5.
        for expected_wave in 2u8..=4u8 {
            // Wait out breather
            for _ in 0..10 {
                if game.siege().unwrap().is_active_wave() {
                    break;
                }
                game.step(ActionInput::default());
            }
            assert_eq!(game.siege_hud().unwrap().wave, expected_wave);
            assert_eq!(game.hud().objective_kind, ObjectiveKind::DefendFort);
            // Clear wave
            for _ in 0..20 {
                if game.siege().unwrap().is_breather() {
                    break;
                }
                for m in &mut game.monsters {
                    m.alive = false;
                    m.hp = 0;
                }
                game.step(ActionInput::default());
            }
            assert_eq!(game.hud().objective_kind, ObjectiveKind::FortBreather);
            assert_eq!(game.siege_hud().unwrap().wave, expected_wave + 1);
        }

        // Wait out breather into Wave 5 (1 Bloater + 1 Shooter).
        for _ in 0..10 {
            if game.siege().unwrap().is_active_wave() {
                break;
            }
            game.step(ActionInput::default());
        }
        assert_eq!(game.siege_hud().unwrap().wave, 5);
        for _ in 0..5 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.monsters.len(), 2);

        // Kill the non-Bloater and put the Bloater into DyingSwell via damage_monster:
        // victory must NOT trigger while the Bloater is still swelling!
        let mut events = Vec::new();
        for m in &mut game.monsters {
            if m.kind == MonsterKind::Bloater {
                let hp = m.hp;
                ai::damage_monster(m, hp, Vec2::ZERO, 0, false, &mut events);
                assert!(m.is_swelling(), "Bloater should enter DyingSwell");
            } else {
                m.alive = false;
                m.hp = 0;
            }
        }
        game.step(ActionInput::default());
        assert_eq!(
            game.outcome(),
            ActionOutcome::Playing,
            "Victory must wait until final Bloater swell fuse resolves"
        );
        assert_eq!(game.hud().zombie_count, 1);

        // Step until Bloater detonates -> Victory triggers once!
        let mut won_events = 0usize;
        for _ in 0..30 {
            game.step(ActionInput::default());
            won_events += game
                .events()
                .iter()
                .filter(|e| matches!(e, ActionEvent::Won))
                .count();
        }
        assert_eq!(won_events, 1, "ActionEvent::Won must fire exactly once");
        assert_eq!(game.outcome(), ActionOutcome::Won);
        assert_eq!(game.hud().objective_kind, ObjectiveKind::Won);
        assert_eq!(game.hud().zombie_count, 0);
        assert_eq!(game.siege_status(), [5, 5, 0, 0, 6, 0x06]); // siege_active (0x02) | victory (0x04)
    }

    #[test]
    fn player_death_ends_run_and_takes_precedence_while_ally_loss_does_not_defeat() {
        // 1. Losing all 6 allies during breather or wave does NOT cause defeat.
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        clear_defenders(&mut game);
        assert_eq!(game.fort_defender_counts(), (0, 6));
        for _ in 0..10 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.outcome(), ActionOutcome::Playing);
        assert_eq!(game.hud().objective_kind, ObjectiveKind::FortBreather);
        assert_eq!(game.siege_hud().unwrap().defenders_alive, 0);
        assert_eq!(game.siege_hud().unwrap().defenders_total, 6);

        // 2. Player death during breather -> Dead.
        game.health = 0;
        game.step(ActionInput::default());
        assert_eq!(game.outcome(), ActionOutcome::Dead);
        assert_eq!(game.hud().objective_kind, ObjectiveKind::Dead);
        assert!(game.events().iter().any(|e| matches!(e, ActionEvent::Died)));

        // 3. Simultaneous player death + final Wave 5 kill resolves as Dead (never Won).
        let mut sim = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = sim.fort_layout().unwrap().clone();
        clear_defenders(&mut sim);
        let single_wave = vec![WaveSpec {
            shamblers: 1,
            brisks: 0,
            bloaters: 0,
            shooters: 0,
            breather_before_ticks: 0,
            spawn_interval_ticks: 1,
        }];
        if let Stage::County(county) = &sim.stage {
            sim.siege = Some(SiegeController::new(42, single_wave, 4, &layout, county));
        }
        sim.step(ActionInput::default());
        assert_eq!(sim.monsters.len(), 1);
        sim.monsters[0].alive = false;
        sim.monsters[0].hp = 0;
        sim.health = 0;
        sim.step(ActionInput::default());
        assert_eq!(sim.outcome(), ActionOutcome::Dead);
        assert_eq!(sim.hud().objective_kind, ObjectiveKind::Dead);
        assert!(sim.events().iter().any(|e| matches!(e, ActionEvent::Died)));
        assert!(!sim.events().iter().any(|e| matches!(e, ActionEvent::Won)));
        assert_eq!(
            sim.siege_status()[5] & 0x04,
            0,
            "victory flag must stay clear on defeat"
        );
    }

    #[test]
    fn perimeter_zombies_converge_breach_closed_gates_and_engage_inside_fort() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().unwrap().clone();
        // Remove defenders so zombies aren't killed before reaching/breaching the gates;
        // keep player silent and motionless inside Keep F0 so zombies start well outside sight range.
        clear_defenders(&mut game);
        game.health = 200; // let player survive prolonged engagement test

        // Start Wave 1 immediately (4 fast Brisks, 1 from each cardinal side N/E/S/W).
        let test_waves = vec![WaveSpec {
            shamblers: 0,
            brisks: 4,
            bloaters: 0,
            shooters: 0,
            breather_before_ticks: 0,
            spawn_interval_ticks: 1,
        }];
        if let Stage::County(county) = &game.stage {
            game.siege = Some(SiegeController::new(42, test_waves, 8, &layout, county));
        }

        // Verify all 4 cardinal gates start closed.
        for gate in &layout.gates {
            assert!(matches!(
                game.spatial_cell(gate.door).unwrap().kind,
                TileKind::Door { open: false, .. }
            ));
        }

        // Step headless ticks with zero player movement/noise.
        let mut entered_fort: HashSet<MonsterId> = HashSet::new();
        let mut player_engaged = false;
        for _ in 0..1200 {
            game.step(ActionInput::default());
            for m in &game.monsters {
                let t = Tile3D::from_vec2(m.pos, m.floor);
                if layout.contains(t.pos()) {
                    entered_fort.insert(m.id);
                }
            }
            if game
                .events()
                .iter()
                .any(|e| matches!(e, ActionEvent::PlayerHurt { .. }))
            {
                player_engaged = true;
            }
            if entered_fort.len() == 4 && player_engaged {
                break;
            }
        }

        let breached_gates = layout
            .gates
            .iter()
            .filter(|gate| {
                !matches!(
                    game.spatial_cell(gate.door).unwrap().kind,
                    TileKind::Door { open: false, .. }
                )
            })
            .count();

        assert!(
            breached_gates >= 1,
            "converging perimeter zombies must bash down closed fort gates"
        );
        assert_eq!(
            entered_fort.len(),
            4,
            "all 4 cardinal-side zombies must converge from outside sight range into the fort, entered={}",
            entered_fort.len()
        );
        assert!(
            player_engaged,
            "breaching zombies must continue through courtyard into Keep and engage the silent player"
        );
    }

    #[test]
    fn siege_zombies_ascend_keep_stairs_to_reach_second_floor_player() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().unwrap().clone();
        clear_defenders(&mut game);
        game.health = 200;

        // Place the silent player on Keep F1 (2F overlook).
        let f1_spot = Tile3D::new(layout.origin.x + 9, layout.origin.y + 9, 1);
        assert!(
            game.teleport(f1_spot).is_some(),
            "teleport player to Keep F1"
        );

        // Open North gate so the zombie marches straight into the Keep and up the stairs.
        assert_eq!(game.toggle_door(layout.gates[0].door), Some(true));

        let test_waves = vec![WaveSpec {
            shamblers: 0,
            brisks: 4,
            bloaters: 0,
            shooters: 0,
            breather_before_ticks: 0,
            spawn_interval_ticks: 1,
        }];
        if let Stage::County(county) = &game.stage {
            game.siege = Some(SiegeController::new(42, test_waves, 8, &layout, county));
        }

        let mut reached_f1 = false;
        for _ in 0..1400 {
            game.step(ActionInput::default());
            if game.monsters.iter().any(|m| m.is_alive() && m.floor == 1) {
                reached_f1 = true;
                break;
            }
        }
        assert!(
            reached_f1,
            "siege zombies must ascend Keep interior stairs to F1 when target is upstairs"
        );
    }

    #[test]
    fn siege_wave_does_not_hibernate_or_clear_when_player_walks_far_away() {
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().unwrap().clone();
        clear_defenders(&mut game);

        // Single-wave siege so any false hibernation of live wave zombies would immediately
        // clear wave_members and trigger an unearned Wave 5 / final Victory.
        let single_wave = vec![WaveSpec {
            shamblers: 4,
            brisks: 0,
            bloaters: 0,
            shooters: 0,
            breather_before_ticks: 0,
            spawn_interval_ticks: 1,
        }];
        if let Stage::County(county) = &game.stage {
            game.siege = Some(SiegeController::new(42, single_wave, 8, &layout, county));
        }

        for _ in 0..10 {
            game.step(ActionInput::default());
        }
        assert_eq!(game.monsters.len(), 4);
        assert!(game.siege().unwrap().is_active_wave());
        assert_eq!(game.outcome(), ActionOutcome::Playing);
        let spawned_ids: HashSet<MonsterId> = game.monsters.iter().map(|m| m.id).collect();

        // Teleport > 160 tiles away so the entire fort leaves ACTIVE_CHUNK_RADIUS (144 tiles).
        let far = Tile3D::new(layout.center.x + 220, layout.center.y + 220, 0);
        assert!(
            layout.center.distance(far.pos()) > 160,
            "destination must exceed ACTIVE_CHUNK_RADIUS"
        );
        assert!(game.teleport(far).is_some(), "teleport >160 tiles away");

        for _ in 0..30 {
            game.step(ActionInput::default());
        }

        // Fort chunks must stay materialized (marked dirty), wave must stay active,
        // and all 4 siege zombies must remain alive and tracked (not hibernated).
        if let Stage::County(county) = &game.stage {
            let keep_cx = layout.center.x.div_euclid(crate::CHUNK_SIZE);
            let keep_cy = layout.center.y.div_euclid(crate::CHUNK_SIZE);
            assert!(
                county.chunk_allocated_floors(keep_cx, keep_cy).is_some(),
                "fort keep chunk must remain materialized when player leaves window"
            );
        }
        assert_eq!(
            game.outcome(),
            ActionOutcome::Playing,
            "walking >160 tiles away must never trigger unearned victory"
        );
        assert!(
            game.siege().unwrap().is_active_wave(),
            "active wave must not prematurely clear when player leaves window"
        );
        let alive_ids: HashSet<MonsterId> = game
            .monsters
            .iter()
            .filter(|m| m.is_alive())
            .map(|m| m.id)
            .collect();
        assert_eq!(
            alive_ids, spawned_ids,
            "all siege monsters must remain alive and tracked instead of hibernating"
        );
        assert_eq!(game.hud().zombie_count, 4);

        // Returning to the fort and clearing the wave resolves victory normally.
        assert!(
            game.teleport(layout.player_spawn).is_some(),
            "return to fort"
        );
        for m in &mut game.monsters {
            m.alive = false;
            m.hp = 0;
        }
        game.step(ActionInput::default());
        assert_eq!(game.outcome(), ActionOutcome::Won);
    }

    #[test]
    fn cardinal_spawn_pools_are_gate_reachable_and_reject_sealed_obstacles() {
        use crate::action::{
            BuildingInfo, BuildingStyle, BuildingUid, CustomCellSpec, Material, StairSegment,
        };

        // 1. Across multiple seeds, every tile in all 4 cardinal spawn pools must have a
        //    walkable outdoor F0 path to at least one fort gate outside_apron.
        for seed in [1u64, 7, 42, 99, 1337] {
            let game = ActionGame::fort_defense(seed)
                .unwrap_or_else(|err| panic!("seed {seed} fort_defense failed: {err}"));
            let layout = game.fort_layout().unwrap();
            let Stage::County(county) = &game.stage else {
                panic!("county");
            };
            let reachable = ReachableOutdoorGrid::compute(county, layout);
            let pools = game.siege().unwrap().spawn_pools();
            for side in CardinalSide::ALL {
                let pool = &pools[side.index()];
                assert!(
                    pool.len() >= MIN_SPAWN_POOL_PER_SIDE,
                    "seed {seed} side {:?} pool too small: {}",
                    side,
                    pool.len()
                );
                for &tile in pool {
                    assert!(
                        reachable.contains(tile.pos()),
                        "seed {seed} side {:?} spawn tile {tile:?} is not walkable-reachable from any fort gate apron",
                        side
                    );
                }
            }
        }

        // 2. Synthetic blocked obstacle: pick a reachable spawn tile in the North pool whose
        //    surrounding 3×3 ring is open outdoor ground, enclose it with a solid masonry wall
        //    ring (leaving the center tile itself open at building_id == 0), and verify the
        //    reachability BFS rejects the sealed tile while keeping reachable tiles outside it.
        let mut game = ActionGame::fort_defense(42).expect("seed 42 fort");
        let layout = game.fort_layout().unwrap().clone();
        if let Stage::County(county) = &mut game.stage {
            let before = collect_cardinal_spawn_pools(county, &layout);
            let sealed_center = before[CardinalSide::North.index()]
                .iter()
                .copied()
                .find(|&tile| {
                    (-1..=1).all(|dy| {
                        (-1..=1).all(|dx| {
                            let p = Position::new(tile.x + dx, tile.y + dy);
                            let t = Tile3D::from_pos(p, 0);
                            !layout.contains(p)
                                && county.contains_world_tile(p)
                                && county.building_id(t) == 0
                        })
                    })
                })
                .expect("expected an open North spawn tile with a clear 3×3 neighborhood");

            let box_x = sealed_center.x - 1;
            let box_y = sealed_center.y - 1;
            let mut wall_cells = Vec::new();
            for dy in 0..3 {
                for dx in 0..3 {
                    if dx != 1 || dy != 1 {
                        wall_cells.push(CustomCellSpec {
                            pos: Position::new(box_x + dx, box_y + dy),
                            floor: 0,
                            surface: Surface::Gravel,
                            kind: TileKind::ExteriorWall,
                            material: Material::BrickMasonry,
                            indoor: false,
                            load_bearing: true,
                            door_axis: None,
                            stair_dir: (0, 0),
                            stair_segment: StairSegment::Single,
                        });
                    }
                }
            }
            let (wings, wing_count) = BuildingInfo::single_wing_array(box_x, box_y, 3, 3, 1);
            let wall_info = BuildingInfo {
                id: 0,
                uid: BuildingUid::default(),
                name: "Test Barrier",
                x: box_x,
                y: box_y,
                width: 3,
                height: 3,
                floors: 1,
                style: BuildingStyle::ArmyBarracks,
                front_door: Position::new(box_x, box_y),
                foundation_z: layout.foundation_z,
                wings,
                wing_count,
            };
            county.stamp_custom_building(
                &game.world,
                wall_info,
                &wall_cells,
                game.player.position,
                game.player.floor,
            );

            // Center tile itself is still outdoor open walkable ground, just sealed off from gates.
            assert_eq!(county.building_id(sealed_center), 0);
            assert!(county.is_walkable(sealed_center, false));

            let after = collect_cardinal_spawn_pools(county, &layout);
            let north_after = &after[CardinalSide::North.index()];
            assert!(
                !north_after.contains(&sealed_center),
                "sealed tile {sealed_center:?} must be rejected by reachability BFS"
            );
            assert!(
                north_after.len() >= MIN_SPAWN_POOL_PER_SIDE,
                "reachable tiles outside synthetic barrier must remain in North pool"
            );
        }
    }
}
