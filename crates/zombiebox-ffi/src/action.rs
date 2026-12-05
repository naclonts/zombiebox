use std::mem;

#[cfg(test)]
use zombiebox_core::{ActionEvent, FloorTransition, Material, ProjectileKind};

use zombiebox_core::{
    ACTION_TICKS_PER_SECOND, ActionGame, ActionInput, ActionOutcome, ControlMode, FortDialogue,
    FrameAudio, InteractPrompt, LookInput, MotorcycleInput, RideInput, RobotCommand, Tile3D, Vec2,
    Weapon,
};

const TICK_UNIT: u64 = 1_000_000_000;
const MAX_FRAME_NS: u64 = 50_000_000;

const ZB_WEAPON_UNCHANGED: i32 = -1;
const ZB_WEAPON_NONE: u8 = 255;

const ZB_INPUT_FIRE_PULSE: u32 = 1 << 0;
const ZB_INPUT_FIRE_HOLD: u32 = 1 << 1;
const ZB_INPUT_INTERACT: u32 = 1 << 2;
const ZB_INPUT_RELOAD: u32 = 1 << 3;
const ZB_INPUT_HEAL: u32 = 1 << 4;
const ZB_INPUT_JUMP: u32 = 1 << 6;
#[cfg(target_os = "android")]
const ZB_INPUT_LOOK_AHEAD: u32 = 1 << 5;

const ZB_V2_WON: u16 = 1 << 0;
const ZB_V2_DEAD: u16 = 1 << 1;
const ZB_V2_RELOADING: u16 = 1 << 2;
const ZB_V2_CAN_RELOAD: u16 = 1 << 3;
const ZB_V2_CAN_HEAL: u16 = 1 << 4;
const ZB_V2_LOW_AMMO: u16 = 1 << 5;
const ZB_V2_INDOORS: u16 = 1 << 6;
const ZB_V2_DANGER_CLOSE: u16 = 1 << 7;
const ZB_V2_READ_OPEN: u16 = 1 << 8;
const ZB_V3_FORT_DIALOGUE_SHIFT: u32 = 9;

#[cfg(test)]
const ZB_SFX_AXE_SWING: u64 = 1 << 0;
#[cfg(test)]
const ZB_SFX_AXE_HIT_FLESH: u64 = 1 << 1;
#[cfg(test)]
const ZB_SFX_AXE_HIT_WOOD: u64 = 1 << 2;
const ZB_SFX_PISTOL_FIRE: u64 = 1 << 3;
#[cfg(test)]
const ZB_SFX_SHOTGUN_FIRE: u64 = 1 << 4;
const ZB_SFX_EXPLOSION: u64 = 1 << 6;
#[cfg(test)]
const ZB_SFX_GLASS_SHATTER: u64 = 1 << 10;
#[cfg(test)]
const ZB_SFX_STONE_THUD: u64 = 1 << 12;
#[cfg(test)]
const ZB_SFX_STREETLIGHT_BREAK: u64 = 1 << 13;
#[cfg(test)]
const ZB_SFX_STAIRS_STEP: u64 = 1 << 16;
#[cfg(test)]
const ZB_SFX_PICKUP: u64 = 1 << 17;
#[cfg(test)]
const ZB_SFX_MEDKIT_HEAL: u64 = 1 << 18;
#[cfg(test)]
const ZB_SFX_MONSTER_DOWN: u64 = 1 << 22;
#[cfg(test)]
const ZB_SFX_SHOOTER_FIRE: u64 = 1 << 24;
#[cfg(test)]
const ZB_SFX_WIN: u64 = 1 << 26;
#[cfg(test)]
const ZB_SFX_STRUCTURAL_BREACH: u64 = 1 << 28;
const ZB_SFX_VEHICLE_CRASH: u64 = 1 << 29;

const ZB_CONTROL_ON_FOOT: u8 = 0;
const ZB_CONTROL_MOTORCYCLE: u8 = 1;
const ZB_MOUNTED_CHASE: u8 = 0;
const ZB_MOUNTED_ISOMETRIC: u8 = 1;
const ZB_RIDE_RECOVERING: u8 = 1 << 0;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZbActionFrameInput {
    pub move_x: f32,
    pub move_y: f32,
    pub aim_x: f32,
    pub aim_y: f32,
    pub action_flags: u32,
    pub select_weapon: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZbActionFrameOutput {
    pub audio_events: u64,
    pub active_reserve: u16,
    pub pistol_reserve: u16,
    pub shotgun_reserve: u16,
    pub rocket_reserve: u16,
    pub zombies: u16,
    pub zombies_total: u16,
    pub status_flags: u16,
    pub health: u8,
    pub max_health: u8,
    pub floor: u8,
    pub equipped_weapon: u8,
    pub owned_weapons_mask: u8,
    pub active_mag: u8,
    pub active_mag_cap: u8,
    pub pistol_mag: u8,
    pub shotgun_mag: u8,
    pub rocket_mag: u8,
    pub reload_progress: u8,
    pub medkits: u8,
    pub caches_found: u8,
    pub caches_total: u8,
    pub interact_kind: u8,
    pub objective_kind: u8,
    pub flame_fuel: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZbActionFrameInputV3 {
    pub base: ZbActionFrameInput,
    pub steer: f32,
    pub throttle: f32,
    pub brake: f32,
    pub lean: f32,
    pub control_kind: u8,
    pub mounted_camera: u8,
    pub reserved: [u8; 2],
}

impl ZbActionFrameInputV3 {
    fn ride_input(&self) -> Result<Option<RideInput>, ()> {
        if !matches!(self.mounted_camera, ZB_MOUNTED_CHASE | ZB_MOUNTED_ISOMETRIC) {
            return Err(());
        }
        match self.control_kind {
            ZB_CONTROL_ON_FOOT => Ok(None),
            ZB_CONTROL_MOTORCYCLE => Ok(Some(RideInput::Motorcycle(MotorcycleInput {
                steer: self.steer,
                throttle: self.throttle,
                brake: self.brake,
                lean: self.lean,
            }))),
            _ => Err(()),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ZbActionFrameOutputV3 {
    pub base: ZbActionFrameOutput,
    pub control_kind: u8,
    pub grip_use: u8,
    pub speed_mph_x10: u16,
    pub engine_load: u8,
    pub riding_flags: u8,
    pub condition_pct: u8,
    pub reserved: u8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ZbActionLocation {
    pub x: i32,
    pub y: i32,
    pub floor: u8,
    pub mode: u8,
    pub district: u8,
    pub reserved: u8,
}

pub struct ZbAction {
    game: ActionGame,
    audio: FrameAudio,
    #[cfg(target_os = "android")]
    gpu: Option<action3d::SurfaceState>,
    last_frame: Option<u64>,
    partial_tick: u64,
    pending_fire_pulse: bool,
    pending_interact: bool,
    pending_reload: bool,
    pending_heal: bool,
    pending_select_weapon: Option<Weapon>,
}

impl ZbAction {
    fn with_game(game: ActionGame) -> Self {
        Self {
            game,
            audio: FrameAudio::default(),
            #[cfg(target_os = "android")]
            gpu: None,
            last_frame: None,
            partial_tick: 0,
            pending_fire_pulse: false,
            pending_interact: false,
            pending_reload: false,
            pending_heal: false,
            pending_select_weapon: None,
        }
    }

    fn new(seed: u64) -> Self {
        Self::with_game(ActionGame::residential(seed))
    }

    fn new_county(seed: u64) -> Self {
        Self::with_game(ActionGame::county(seed))
    }

    fn location_for(&self, tile: Tile3D) -> ZbActionLocation {
        ZbActionLocation {
            x: tile.x,
            y: tile.y,
            floor: tile.floor,
            mode: self.game.mode() as u8,
            district: self.game.district_code(),
            reserved: 0,
        }
    }

    fn reset_clock_and_latches(&mut self) {
        self.audio.clear();
        self.last_frame = None;
        self.partial_tick = 0;
        self.clear_latches();
        #[cfg(target_os = "android")]
        if let Some(gpu) = &mut self.gpu {
            gpu.presentation.interrupt_frame_timing();
        }
    }

    fn clear_latches(&mut self) {
        self.pending_fire_pulse = false;
        self.pending_interact = false;
        self.pending_reload = false;
        self.pending_heal = false;
        self.pending_select_weapon = None;
    }

    fn advance_clock(&mut self, frame_time_ns: u64) {
        let elapsed = self
            .last_frame
            .replace(frame_time_ns)
            .map_or(0, |previous| {
                frame_time_ns.saturating_sub(previous).min(MAX_FRAME_NS)
            });
        self.partial_tick += elapsed * u64::from(ACTION_TICKS_PER_SECOND);
    }

    fn advance(
        &mut self,
        frame_time_ns: u64,
        movement: Vec2,
        aim: Option<Vec2>,
        look: Option<LookInput>,
        mut action_flags: u32,
        select_weapon: Option<Weapon>,
        ride: Option<RideInput>,
        vehicles_enabled: bool,
    ) -> u64 {
        if vehicles_enabled && self.game.fort_dialogue() != FortDialogue::None {
            self.reset_clock_and_latches();
            return 0;
        }
        self.advance_clock(frame_time_ns);

        let source_mode = if ride.is_some() {
            ControlMode::Motorcycle
        } else {
            ControlMode::OnFoot
        };
        let mut accept_input = source_mode == self.game.control_mode()
            && !self.game.is_recovering_from_vehicle_crash();
        if !accept_input {
            self.clear_latches();
            action_flags = 0;
        }
        self.pending_fire_pulse |= (action_flags & ZB_INPUT_FIRE_PULSE) != 0;
        self.pending_interact |= (action_flags & ZB_INPUT_INTERACT) != 0;
        self.pending_reload |= (action_flags & ZB_INPUT_RELOAD) != 0;
        self.pending_heal |= (action_flags & ZB_INPUT_HEAL) != 0;
        if let Some(weapon) = select_weapon.filter(|_| accept_input) {
            self.pending_select_weapon = Some(weapon);
        }

        let fire_hold = (action_flags & ZB_INPUT_FIRE_HOLD) != 0;
        self.audio.clear();
        #[cfg(target_os = "android")]
        let screen_right = self
            .gpu
            .as_ref()
            .and_then(|gpu| gpu.presentation.camera().audio_screen_right());
        #[cfg(not(target_os = "android"))]
        let screen_right = None;

        while self.partial_tick >= TICK_UNIT {
            self.partial_tick -= TICK_UNIT;
            let fire = mem::take(&mut self.pending_fire_pulse) || (accept_input && fire_hold);
            let interact = mem::take(&mut self.pending_interact);
            let reload = mem::take(&mut self.pending_reload);
            let use_medkit = mem::take(&mut self.pending_heal);
            let select_weapon = self.pending_select_weapon.take();

            let input = ActionInput {
                movement: if accept_input { movement } else { Vec2::ZERO },
                jump: accept_input && (action_flags & ZB_INPUT_JUMP) != 0,
                look: look.filter(|_| accept_input),
                aim: aim.filter(|_| accept_input),
                fire,
                interact,
                select_weapon,
                cycle_weapon: false,
                reload,
                use_medkit,
                quiet_walk: false,
                ride: ride.filter(|_| accept_input),
            };
            if vehicles_enabled {
                self.game.step(input);
            } else {
                self.game.step_without_vehicle_interactions(input);
            }
            if self.game.control_mode() != source_mode
                || self.game.is_recovering_from_vehicle_crash()
            {
                accept_input = false;
                self.clear_latches();
            }
            self.audio.collect(&self.game, screen_right);
            // A readable modal is an explicit frontend pause boundary. Do not
            // consume additional fixed ticks in the same render frame.
            if self.game.hud().read_open {
                break;
            }
            #[cfg(target_os = "android")]
            if let Some(gpu) = &mut self.gpu {
                gpu.presentation.observe_tick(&self.game);
            }
            if vehicles_enabled && self.game.fort_dialogue() != FortDialogue::None {
                break;
            }
        }
        self.audio.legacy_mask()
    }

    fn output_base(&self, audio_events: u64) -> ZbActionFrameOutput {
        let hud = self.game.hud();
        let low_ammo = matches!(
            hud.equipped,
            Some(
                Weapon::Pistol
                    | Weapon::Shotgun
                    | Weapon::RocketLauncher
                    | Weapon::Flamethrower
                    | Weapon::AssaultRifle
            )
        ) && (hud.active_mag == 0
            || (hud.active_mag_cap >= 4 && hud.active_mag <= hud.active_mag_cap / 4));

        let mut status_flags = 0u16;
        if hud.outcome == ActionOutcome::Won {
            status_flags |= ZB_V2_WON;
        }
        if hud.outcome == ActionOutcome::Dead {
            status_flags |= ZB_V2_DEAD;
        }
        if hud.reloading {
            status_flags |= ZB_V2_RELOADING;
        }
        if hud.can_reload {
            status_flags |= ZB_V2_CAN_RELOAD;
        }
        if hud.can_heal {
            status_flags |= ZB_V2_CAN_HEAL;
        }
        if low_ammo {
            status_flags |= ZB_V2_LOW_AMMO;
        }
        if hud.indoors {
            status_flags |= ZB_V2_INDOORS;
        }
        if hud.rocket_danger_close {
            status_flags |= ZB_V2_DANGER_CLOSE;
        }
        if hud.read_open {
            status_flags |= ZB_V2_READ_OPEN;
        }

        ZbActionFrameOutput {
            audio_events,
            active_reserve: hud.active_reserve,
            pistol_reserve: hud.pistol_reserve,
            shotgun_reserve: hud.shotgun_reserve,
            rocket_reserve: hud.rocket_reserve,
            zombies: hud.zombie_count.min(u16::MAX as usize) as u16,
            zombies_total: hud.zombies_total.min(u16::MAX as usize) as u16,
            status_flags,
            health: hud.health,
            max_health: hud.max_health,
            floor: hud.floor,
            equipped_weapon: hud.equipped.map_or(ZB_WEAPON_NONE, |w| w as u8),
            owned_weapons_mask: hud.owned_weapons_mask,
            active_mag: hud.active_mag,
            active_mag_cap: hud.active_mag_cap,
            pistol_mag: hud.pistol_mag,
            shotgun_mag: hud.shotgun_mag,
            rocket_mag: hud.rocket_mag,
            reload_progress: hud.reload_progress,
            medkits: hud.medkits,
            caches_found: hud.caches_found,
            caches_total: hud.caches_total,
            interact_kind: hud.interact_prompt as u8,
            objective_kind: hud.objective_kind as u8,
            flame_fuel: hud
                .flamethrower_reserve
                .saturating_add(u16::from(hud.flamethrower_mag)),
        }
    }

    fn output_v2(&self, audio_events: u64) -> ZbActionFrameOutput {
        let mut out = self.output_base(audio_events);
        if out.interact_kind >= InteractPrompt::Mount as u8 {
            out.interact_kind = InteractPrompt::None as u8;
        }
        // v2 exposes only the original 32 bits. Preserve their familiar
        // weapon/explosion cues for events that gained dedicated v3 IDs.
        if out.audio_events & zombiebox_core::SFX_ASSAULT_RIFLE_FIRE != 0 {
            out.audio_events |= ZB_SFX_PISTOL_FIRE;
        }
        if out.audio_events & zombiebox_core::SFX_FUEL_PUMP_BLAST != 0 {
            out.audio_events |= ZB_SFX_EXPLOSION;
        }
        out.audio_events &= ZB_SFX_VEHICLE_CRASH - 1;
        out
    }

    fn output_v3(&self, audio_events: u64) -> ZbActionFrameOutputV3 {
        let mounted = self.game.hud().mounted;
        let mut base = self.output_base(audio_events);
        base.status_flags |=
            u16::from(self.game.fort_dialogue() as u8) << ZB_V3_FORT_DIALOGUE_SHIFT;
        ZbActionFrameOutputV3 {
            base,
            control_kind: mounted.map_or(ZB_CONTROL_ON_FOOT, |_| ZB_CONTROL_MOTORCYCLE),
            grip_use: mounted.map_or(0, |hud| hud.grip_use),
            speed_mph_x10: mounted.map_or(0, |hud| hud.speed_mph_x10),
            engine_load: mounted.map_or(0, |hud| hud.engine_load),
            riding_flags: if self.game.is_recovering_from_vehicle_crash() {
                ZB_RIDE_RECOVERING
            } else {
                0
            },
            condition_pct: mounted.map_or(0, |hud| hud.condition_pct),
            reserved: self.game.hud().read_id,
        }
    }
}

fn parse_select_weapon(value: i32) -> Result<Option<Weapon>, ()> {
    if value == ZB_WEAPON_UNCHANGED {
        return Ok(None);
    }
    let slot = u8::try_from(value).map_err(|_| ())?;
    Weapon::from_slot(slot).map(Some).ok_or(())
}

#[cfg(test)]
fn events_to_sfx_mask(events: &[ActionEvent]) -> u64 {
    zombiebox_core::events_to_sfx_mask(events)
}

#[unsafe(no_mangle)]
pub extern "C" fn zb_action_v2_create(seed: u64) -> *mut ZbAction {
    Box::into_raw(Box::new(ZbAction::new(seed)))
}

#[unsafe(no_mangle)]
pub extern "C" fn zb_action_v2_create_county(seed: u64) -> *mut ZbAction {
    Box::into_raw(Box::new(ZbAction::new_county(seed)))
}

#[unsafe(no_mangle)]
pub extern "C" fn zb_action_v2_create_rain_trial(seed: u64) -> *mut ZbAction {
    match ActionGame::rain_trial(seed) {
        Ok((game, _)) => Box::into_raw(Box::new(ZbAction::with_game(game))),
        Err(_) => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn zb_action_v2_create_fort_defense(seed: u64) -> *mut ZbAction {
    match ActionGame::fort_defense(seed) {
        Ok(game) => Box::into_raw(Box::new(ZbAction::with_game(game))),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Return the embedded catalog as a process-lifetime UTF-8 C string.
#[unsafe(no_mangle)]
pub extern "C" fn zb_scenario_catalog_json() -> *const std::ffi::c_char {
    static JSON: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
    JSON.get_or_init(|| {
        std::ffi::CString::new(zombiebox_core::scenario::SCENARIO_CATALOG_JSON).unwrap()
    })
    .as_ptr()
}

/// # Safety
/// `id` must be a valid NUL-terminated UTF-8 string for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v2_create_scenario(
    seed: u64,
    id: *const std::ffi::c_char,
) -> *mut ZbAction {
    if id.is_null() {
        return std::ptr::null_mut();
    }
    let Ok(id) = (unsafe { std::ffi::CStr::from_ptr(id) }).to_str() else {
        return std::ptr::null_mut();
    };
    use zombiebox_core::scenario::ScenarioBackend;
    match zombiebox_core::scenario::scenario(id).map(|s| s.backend) {
        Some(ScenarioBackend::County) => zb_action_v2_create_county(seed),
        Some(ScenarioBackend::Birch) => zb_action_v2_create(seed),
        Some(ScenarioBackend::BirchEdited) => match zombiebox_core::scenario::edited_birch(seed) {
            Ok(game) => Box::into_raw(Box::new(ZbAction::with_game(game))),
            Err(_) => std::ptr::null_mut(),
        },
        Some(ScenarioBackend::Rain) => zb_action_v2_create_rain_trial(seed),
        Some(ScenarioBackend::FortDefense) => zb_action_v2_create_fort_defense(seed),
        None => std::ptr::null_mut(),
    }
}

/// # Safety
/// A non-null run must come from a zb_action_v2_create constructor and have no active users.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v2_destroy(run: *mut ZbAction) {
    if !run.is_null() {
        drop(unsafe { Box::from_raw(run) });
    }
}

/// # Safety
/// A non-null run must be live and exclusively accessible for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v2_reset_clock(run: *mut ZbAction) {
    if let Some(run) = unsafe { run.as_mut() } {
        run.reset_clock_and_latches();
    }
}

/// Issue a robot order. Calls require exclusive access to the run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_robot_command(run: *mut ZbAction, command: u32) -> bool {
    let Some(run) = (unsafe { run.as_mut() }) else {
        return false;
    };
    match command {
        0 => run.game.command_robot(RobotCommand::Defensive),
        1 => run.game.command_robot(RobotCommand::Offensive),
        2 => run.game.command_robot(RobotCommand::Stay),
        3 => run.game.command_robot_scout(),
        4 => run.game.command_robot(RobotCommand::Recall),
        5 => run.game.command_robot(RobotCommand::Repair),
        _ => false,
    }
}

/// Read health, mode, behavior and flags into four bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_robot_status(run: *const ZbAction, out: *mut u8) -> bool {
    let Some(run) = (unsafe { run.as_ref() }) else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(run.game.robot_status().as_ptr(), out, 4);
    }
    true
}

/// Total rifle ammunition, exposed separately to preserve the existing frame ABI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_rifle_ammo(run: *const ZbAction) -> u16 {
    let Some(run) = (unsafe { run.as_ref() }) else {
        return 0;
    };
    let hud = run.game.hud();
    hud.rifle_reserve.saturating_add(u16::from(hud.rifle_mag))
}

/// Copies up to `capacity` spatial cues from the latest frame and returns its centered mask.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_frame_audio(
    run: *const ZbAction,
    cues: *mut u32,
    capacity: usize,
    written: *mut usize,
) -> u64 {
    let (Some(run), Some(written)) = (unsafe { run.as_ref() }, unsafe { written.as_mut() }) else {
        return 0;
    };
    *written = 0;
    if !cues.is_null() {
        let count = run.audio.spatial.len().min(capacity);
        unsafe { std::ptr::copy_nonoverlapping(run.audio.spatial.as_ptr(), cues, count) };
        *written = count;
    }
    run.audio.centered
}

/// Read the eight-byte county environment display payload; authored scenes return zeroes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_environment(run: *const ZbAction, out: *mut u8) -> bool {
    let Some(run) = (unsafe { run.as_ref() }) else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    let env = run.game.environment();
    let mut bytes = [0u8; 8];
    if let Some(date) = env.date {
        bytes[0] = env.weather as u8;
        bytes[1] = date.month;
        bytes[2] = date.day;
        bytes[3] = env.wind.from_octant;
        bytes[4..6].copy_from_slice(&date.minute_of_day.to_le_bytes());
        bytes[6] = ((env.temperature_tenths_c as f32 / 10.0).round() as i8) as u8;
        bytes[7] = env.wind.speed_kmh;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, 8);
    }
    true
}

/// Read the six-byte siege HUD status (`wave, total_waves, breather_secs,
/// defenders_alive, defenders_total, flags`); non-siege runs return zeroes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_siege_status(run: *const ZbAction, out: *mut u8) -> bool {
    let Some(run) = (unsafe { run.as_ref() }) else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    let status = run.game.siege_status();
    unsafe {
        std::ptr::copy_nonoverlapping(status.as_ptr(), out, 6);
    }
    true
}

/// Accept or decline the active fort offer, or dismiss a fort result.
///
/// # Safety
/// A non-null run must be live and exclusively accessible for this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_respond_to_fort_dialogue(
    run: *mut ZbAction,
    accept: bool,
) -> bool {
    let Some(run) = (unsafe { run.as_mut() }) else {
        return false;
    };
    if !run.game.respond_to_fort_dialogue(accept) {
        return false;
    }
    run.reset_clock_and_latches();
    true
}

/// Advance a run with simulation-space stick inputs without a display surface.
///
/// # Safety
/// Non-null pointers must be valid, properly aligned and disjoint during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v2_update(
    run: *mut ZbAction,
    frame_time_ns: u64,
    input: *const ZbActionFrameInput,
    out: *mut ZbActionFrameOutput,
) -> bool {
    let (Some(run), Some(input)) = (unsafe { run.as_mut() }, unsafe { input.as_ref() }) else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    let Ok(weapon) = parse_select_weapon(input.select_weapon) else {
        return false;
    };
    let movement = world_stick(input.move_x, input.move_y);
    let aim = world_stick(input.aim_x, input.aim_y);
    let audio = run.advance(
        frame_time_ns,
        movement,
        (aim != Vec2::ZERO).then_some(aim),
        None,
        input.action_flags,
        weapon,
        None,
        false,
    );
    unsafe { out.write(run.output_v2(audio)) };
    true
}

/// Advance a run with simulation-space foot input or raw motorcycle axes.
///
/// # Safety
/// Non-null pointers must be valid, properly aligned and disjoint during the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v3_update(
    run: *mut ZbAction,
    frame_time_ns: u64,
    input: *const ZbActionFrameInputV3,
    out: *mut ZbActionFrameOutputV3,
) -> bool {
    let (Some(run), Some(input)) = (unsafe { run.as_mut() }, unsafe { input.as_ref() }) else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    let (Ok(weapon), Ok(ride)) = (
        parse_select_weapon(input.base.select_weapon),
        input.ride_input(),
    ) else {
        return false;
    };
    let movement = world_stick(input.base.move_x, input.base.move_y);
    let aim = world_stick(input.base.aim_x, input.base.aim_y);
    let audio = run.advance(
        frame_time_ns,
        movement,
        (aim != Vec2::ZERO).then_some(aim),
        None,
        input.base.action_flags,
        weapon,
        ride,
        true,
    );
    unsafe { out.write(run.output_v3(audio)) };
    true
}

/// # Safety
/// A non-null run must be live and readable throughout the call. A non-null
/// output pointer must address aligned, writable storage for one `ZbActionLocation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v2_location(
    run: *const ZbAction,
    out: *mut ZbActionLocation,
) -> bool {
    let Some(run) = (unsafe { run.as_ref() }) else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    let loc = run.location_for(run.game.player_tile());
    unsafe { out.write(loc) };
    true
}

/// # Safety
/// A non-null run must be live and exclusively accessible for this call.
/// If `out_resolved` is non-null, it must address aligned, writable storage
/// for one `ZbActionLocation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v2_teleport(
    run: *mut ZbAction,
    x: i32,
    y: i32,
    floor: u8,
    out_resolved: *mut ZbActionLocation,
) -> bool {
    let Some(run) = (unsafe { run.as_mut() }) else {
        return false;
    };
    let Some(dest) = run.game.teleport(Tile3D::new(x, y, floor)) else {
        return false;
    };
    run.reset_clock_and_latches();
    #[cfg(target_os = "android")]
    if let Some(gpu) = &mut run.gpu {
        gpu.presentation.notify_teleport();
    }
    if !out_resolved.is_null() {
        unsafe { out_resolved.write(run.location_for(dest)) };
    }
    true
}

/// # Safety
/// A non-null run must be live and exclusively accessible for this call.
/// If `out_resolved` is non-null, it must address aligned, writable storage
/// for one `ZbActionLocation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_v2_deploy(
    run: *mut ZbAction,
    x: i32,
    y: i32,
    floor: u8,
    out_resolved: *mut ZbActionLocation,
) -> bool {
    let Some(run) = (unsafe { run.as_mut() }) else {
        return false;
    };
    let Some(dest) = run.game.deploy(Tile3D::new(x, y, floor)) else {
        return false;
    };
    run.reset_clock_and_latches();
    #[cfg(target_os = "android")]
    if let Some(gpu) = &mut run.gpu {
        gpu.presentation.notify_teleport();
    }
    if !out_resolved.is_null() {
        unsafe { out_resolved.write(run.location_for(dest)) };
    }
    true
}

#[cfg(target_os = "android")]
#[path = "action3d.rs"]
mod action3d;

fn world_stick(x: f32, y: f32) -> Vec2 {
    if !x.is_finite() || !y.is_finite() {
        return Vec2::ZERO;
    }
    let magnitude = x.hypot(y).max(1.0);
    Vec2::new(x / magnitude, y / magnitude)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zombiebox_core::{CacheLoot, MonsterId, MonsterKind, ProjectileId, Vec3};

    #[test]
    fn parse_select_weapon_validates_bounds() {
        assert_eq!(parse_select_weapon(ZB_WEAPON_UNCHANGED), Ok(None));
        assert_eq!(parse_select_weapon(0), Ok(Some(Weapon::Axe)));
        assert_eq!(parse_select_weapon(1), Ok(Some(Weapon::Pistol)));
        assert_eq!(parse_select_weapon(2), Ok(Some(Weapon::Shotgun)));
        assert_eq!(parse_select_weapon(3), Ok(Some(Weapon::RocketLauncher)));
        assert!(parse_select_weapon(-2).is_err());
        assert_eq!(parse_select_weapon(4), Ok(Some(Weapon::Flamethrower)));
        assert_eq!(parse_select_weapon(5), Ok(Some(Weapon::AssaultRifle)));
        assert!(parse_select_weapon(6).is_err());
    }

    #[test]
    fn events_to_sfx_mask_maps_all_categories() {
        let events = [
            ActionEvent::AxeSwing {
                from: Vec3::ZERO,
                floor: 0,
                facing: Vec2::new(1.0, 0.0),
                hit_flesh: true,
                hit_solid: true,
            },
            ActionEvent::ShotFired {
                weapon: Weapon::Shotgun,
                from: Vec3::ZERO,
                muzzle: Vec3::ZERO,
                floor: 0,
                facing: Vec2::new(1.0, 0.0),
                dir: Vec3::X,
            },
            ActionEvent::ProjectileLaunched {
                id: ProjectileId(1),
                kind: ProjectileKind::ShooterBolt,
                from: Vec3::ZERO,
                floor: 0,
                dir: Vec2::new(-1.0, 0.0),
                velocity: Vec3::new(-10.0, 0.0, 0.0),
            },
            ActionEvent::RocketBlast {
                at: Vec3::ZERO,
                floor: 0,
                radius: 2.4,
            },
            ActionEvent::MaterialHit {
                at: Tile3D::default(),
                hit_pos: Vec3::ZERO,
                hit_normal: Vec3::Z,
                material: Material::Glass,
                destroyed: true,
                light_changed: false,
            },
            ActionEvent::MaterialHit {
                at: Tile3D::default(),
                hit_pos: Vec3::ZERO,
                hit_normal: Vec3::Z,
                material: Material::MetalPole,
                destroyed: true,
                light_changed: true,
            },
            ActionEvent::MaterialHit {
                at: Tile3D::default(),
                hit_pos: Vec3::ZERO,
                hit_normal: Vec3::Z,
                material: Material::BrickMasonry,
                destroyed: true,
                light_changed: false,
            },
            ActionEvent::Looted {
                at: Tile3D::default(),
                pos: Vec3::ZERO,
                loot: CacheLoot::default(),
            },
            ActionEvent::Healed {
                at: Vec3::ZERO,
                floor: 0,
                amount: 3,
                new_health: 6,
            },
            ActionEvent::MonsterDown {
                id: MonsterId(1),
                kind: MonsterKind::Shambler,
                at: Vec3::ZERO,
                floor: 0,
                facing: Vec2::new(1.0, 0.0),
                overkill: false,
            },
            ActionEvent::FloorChanged {
                from_floor: 0,
                to_floor: 1,
                at: Tile3D::default(),
                pos: Vec3::ZERO,
                via: FloorTransition::Stairs,
            },
            ActionEvent::Won,
        ];
        let mask = events_to_sfx_mask(&events);
        assert_ne!(mask & ZB_SFX_AXE_SWING, 0);
        assert_ne!(mask & ZB_SFX_AXE_HIT_FLESH, 0);
        assert_ne!(mask & ZB_SFX_AXE_HIT_WOOD, 0);
        assert_ne!(mask & ZB_SFX_SHOTGUN_FIRE, 0);
        assert_ne!(mask & ZB_SFX_SHOOTER_FIRE, 0);
        assert_ne!(mask & ZB_SFX_EXPLOSION, 0);
        assert_ne!(mask & ZB_SFX_GLASS_SHATTER, 0);
        assert_ne!(mask & ZB_SFX_STREETLIGHT_BREAK, 0);
        assert_ne!(mask & ZB_SFX_STONE_THUD, 0);
        assert_ne!(mask & ZB_SFX_STRUCTURAL_BREACH, 0);
        assert_ne!(mask & ZB_SFX_PICKUP, 0);
        assert_ne!(mask & ZB_SFX_MEDKIT_HEAL, 0);
        assert_ne!(mask & ZB_SFX_MONSTER_DOWN, 0);
        assert_ne!(mask & ZB_SFX_STAIRS_STEP, 0);
        assert_ne!(mask & ZB_SFX_WIN, 0);
    }

    #[test]
    fn legacy_frame_output_size_stays_reserved_compatible() {
        assert_eq!(std::mem::size_of::<ZbActionFrameOutput>(), 40);
        assert_eq!(std::mem::size_of::<ZbActionFrameOutputV3>(), 48);
    }

    #[test]
    fn fort_defense_scenario_and_siege_status_ffi() {
        let id = std::ffi::CString::new("fort-defense").unwrap();
        let fort = unsafe { zb_action_v2_create_scenario(42, id.as_ptr()) };
        assert!(!fort.is_null());

        let mut status = [0u8; 6];
        assert!(unsafe { zb_action_siege_status(fort, status.as_mut_ptr()) });
        assert_eq!(status[0], 1);
        assert_eq!(status[1], 5);
        assert!(status[2] > 0);
        assert_eq!(status[3], 6);
        assert_eq!(status[4], 6);
        assert_eq!(status[5], 0x02);

        assert!(!unsafe { zb_action_siege_status(std::ptr::null(), status.as_mut_ptr()) });
        assert!(!unsafe { zb_action_siege_status(fort, std::ptr::null_mut()) });
        unsafe { zb_action_v2_destroy(fort) };

        let birch = zb_action_v2_create(42);
        assert!(!birch.is_null());
        status = [0xff; 6];
        assert!(unsafe { zb_action_siege_status(birch, status.as_mut_ptr()) });
        assert_eq!(status, [0; 6]);
        unsafe { zb_action_v2_destroy(birch) };
    }

    #[test]
    fn fort_dialogue_pauses_v3_and_can_be_declined_and_accepted() {
        let mut run = ZbAction::new_county(42);
        // A dry tile next to the scavenger outside the signed-region fort.
        assert!(run.game.deploy(Tile3D::new(-19, -83, 0)).is_some());
        run.game.step(ActionInput::default());

        run.last_frame = Some(0);
        let tick = run.game.hud().tick;
        let audio = run.advance(
            MAX_FRAME_NS,
            Vec2::new(1.0, 0.0),
            None,
            None,
            ZB_INPUT_FIRE_PULSE | ZB_INPUT_INTERACT,
            None,
            None,
            true,
        );
        assert_eq!(audio, 0);
        assert_eq!(run.game.hud().tick, tick);
        assert_eq!(run.game.siege_status(), [0, 0, 0, 0, 0, 8]);
        assert_eq!(
            run.output_v3(audio).base.status_flags >> ZB_V3_FORT_DIALOGUE_SHIFT,
            1
        );
        assert_eq!(
            run.output_v2(audio).status_flags >> ZB_V3_FORT_DIALOGUE_SHIFT,
            0
        );

        assert!(unsafe { zb_action_respond_to_fort_dialogue(&mut run, false) });
        assert_eq!(
            run.output_v3(0).base.interact_kind,
            InteractPrompt::Talk as u8
        );
        assert_eq!(run.game.siege_status(), [0; 6]);
        run.game.step(ActionInput {
            interact: true,
            ..Default::default()
        });
        assert!(unsafe { zb_action_respond_to_fort_dialogue(&mut run, true) });
        assert_eq!(
            run.output_v3(0).base.status_flags >> ZB_V3_FORT_DIALOGUE_SHIFT,
            0
        );
        let status = run.game.siege_status();
        assert_eq!((status[0], status[2]), (1, 8));
        assert_eq!(status[5] & 0x0a, 0x0a);
        assert!((1..=3).contains(&status[1]));
    }
}

/// Return an owned debug atlas JSON snapshot; release with zb_survey_v1_free.
/// # Safety
/// The handle must be live and exclusively accessible for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_action_scavenger_atlas(run: *const ZbAction) -> *mut std::ffi::c_char {
    let Some(run) = (unsafe { run.as_ref() }) else { return std::ptr::null_mut(); };
    std::ffi::CString::new(run.game.scavenger_atlas_json()).unwrap().into_raw()
}
