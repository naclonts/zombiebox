//! The platform adapters' C interface. Keep the declarations in include/zombiebox.h in sync.
mod action;

pub use action::{ZbAction, ZbActionFrameInput, ZbActionFrameOutput, ZbActionLocation};

/// Static authoritative text for a Readable ID. The caller must not free the
/// returned pointers.
#[unsafe(no_mangle)]
pub extern "C" fn zb_action_readable_title(id: u8) -> *const std::ffi::c_char {
    zombiebox_core::ReadableId::from_u8(id)
        .map_or(std::ptr::null(), |value| value.title_c().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn zb_action_readable_body(id: u8) -> *const std::ffi::c_char {
    zombiebox_core::ReadableId::from_u8(id)
        .map_or(std::ptr::null(), |value| value.body_c().as_ptr())
}

use zombiebox_core::{Command, Direction, Game, TICKS_PER_SECOND};

pub struct ZbGame(Game);

#[repr(C)]
pub struct ZbHud {
    tick: u64,
    player_x: i32,
    player_y: i32,
    supplies: u16,
    health: u8,
    armed: u8,
}

#[unsafe(no_mangle)]
pub extern "C" fn zb_v1_create(seed: u64) -> *mut ZbGame {
    Box::into_raw(Box::new(ZbGame(Game::new(seed))))
}

#[unsafe(no_mangle)]
pub extern "C" fn zb_v1_ticks_per_second() -> u32 {
    TICKS_PER_SECOND
}

/// # Safety
/// A non-null handle must be live and exclusively accessible during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_v1_step(game: *mut ZbGame, command: u32) -> bool {
    let Some(game) = (unsafe { game.as_mut() }) else {
        return false;
    };
    let command = match command {
        0 => Command::Wait,
        1 => Command::Move(Direction::North),
        2 => Command::Move(Direction::East),
        3 => Command::Move(Direction::South),
        4 => Command::Move(Direction::West),
        5 => Command::Scavenge,
        6 => Command::Attack,
        _ => return false,
    };
    game.0.step(command);
    true
}

/// # Safety
/// A non-null handle must be live and readable throughout the call. A non-null
/// output pointer must address separate, aligned, writable storage for one ZbHud.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_v1_read_hud(game: *const ZbGame, out: *mut ZbHud) -> bool {
    let Some(game) = (unsafe { game.as_ref() }) else {
        return false;
    };
    if out.is_null() {
        return false;
    }
    let hud = game.0.hud();
    unsafe {
        out.write(ZbHud {
            tick: hud.tick,
            player_x: hud.player.x,
            player_y: hud.player.y,
            supplies: hud.supplies,
            health: hud.health,
            armed: u8::from(hud.armed),
        })
    };
    true
}

/// # Safety
/// A non-null handle must come from zb_v1_create, have no active users and
/// never be used again after this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_v1_destroy(game: *mut ZbGame) {
    if !game.is_null() {
        drop(unsafe { Box::from_raw(game) });
    }
}

/// Produce the same NUL-terminated ASCII atlas served by the browser host.
#[unsafe(no_mangle)]
pub extern "C" fn zb_survey_v1_generate(seed: u64) -> *mut std::ffi::c_char {
    std::ffi::CString::new(zombiebox_core::county_survey_json(seed))
        .expect("atlas JSON is ASCII without embedded NULs")
        .into_raw()
}

/// Produce a bounded signed-world atlas page. Coordinates are absolute tile
/// coordinates; width and height are clamped by the core page generator.
#[unsafe(no_mangle)]
pub extern "C" fn zb_survey_v1_page(
    seed: u64,
    origin_x: i32,
    origin_y: i32,
    width: i32,
    height: i32,
) -> *mut std::ffi::c_char {
    zombiebox_core::county_survey_page_json(seed, origin_x, origin_y, width, height)
        .and_then(|json| std::ffi::CString::new(json).ok())
        .map_or(std::ptr::null_mut(), std::ffi::CString::into_raw)
}

/// # Safety
/// A non-null pointer must have been returned by zb_survey_v1_generate or
/// zb_survey_v1_page and must be released exactly once after the last reader
/// has finished.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn zb_survey_v1_free(survey: *mut std::ffi::c_char) {
    if !survey.is_null() {
        drop(unsafe { std::ffi::CString::from_raw(survey) });
    }
}
