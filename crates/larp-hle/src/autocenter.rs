//! The vehicle camera's auto-center, made configurable (build 1.0.2.1 only;
//! RVAs from the preferred base `0x140000000`).
//!
//! `vehicle_auto_center` in `controls.ini`, `LARP_VEHICLE_AUTO_CENTER`, or
//! the F10 menu's "Vehicle camera auto-center":
//!
//! - `on` (or `1`, the default): the title's own behaviour;
//! - `off` (or `0`): never recentered while the player is in a vehicle; the
//!   camera stays where the mouse left it;
//! - `weak`: held for 4 s after the mouse last moved, then recentered at a
//!   quarter of the title's speed;
//! - a number of seconds (`2`, `2.5`, `auto` is 1.5): held that long after
//!   the mouse last moved, then the title recenters as usual.
//!
//! Ported from Darner (`crates/darner-hle/src/vehicle.rs`, GPL-3.0,
//! TrustNo1, git.gtahub.st/trustno1/Darner, release v2026.12.08.01): the call
//! from the follow camera to its auto-center update (`0x1407c5ee1`, a call to
//! `0x140b69900`) is hooked; the 5 bytes are checked to be that call before
//! anything is written. When the update is to be bypassed, the heading and
//! pitch it follows are read before it runs and written back to its outputs
//! after, its springs at rest. `weak` lets the update run and keeps only a
//! part of the step it took.

use std::cell::RefCell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use larp_loader::callhook::{self, Regs};

use crate::mousehook::{self, VehicleSeat};

const AUTO_CENTER_CALL_SITE: usize = 0x007c_5ee1;
const AUTO_CENTER_UPDATE: usize = 0x00b6_9900;

/// `weak`: the hold after the mouse last moved.
pub const WEAK_HOLD_MS: u32 = 4_000;
/// `weak`: the part of the title's recentering step that is kept each update.
const WEAK_STEP: f32 = 0.25;
/// `auto`, Darner's name: a hold of 1.5 s.
const AUTO_HOLD_MS: u32 = 1_500;
/// The longest hold a number may ask for.
const MAX_HOLD_MS: u32 = 600_000;

/// How the vehicle camera recenters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// The title's own behaviour.
    On,
    /// Never while in a vehicle.
    Off,
    /// After a 4 s hold, slowly.
    Weak,
    /// After a hold of this many milliseconds, as the title does.
    Hold(u32),
}

impl Mode {
    /// `on`, `off`, `weak`, `auto` or a number of seconds (`0` and `1` keep
    /// their old meaning, off and on).
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim().to_ascii_lowercase();
        let t = t.trim_end_matches('s').trim();
        match t {
            "1" | "on" | "true" | "yes" => Some(Self::On),
            "0" | "off" | "false" | "no" | "never" => Some(Self::Off),
            "weak" | "weaker" | "slow" => Some(Self::Weak),
            "auto" | "delay" | "pc" => Some(Self::Hold(AUTO_HOLD_MS)),
            n => {
                let secs = n.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)?;
                Some(Self::Hold(((secs * 1000.0) as u32).clamp(1, MAX_HOLD_MS)))
            }
        }
    }

    /// The F10 menu's number for it: on 0, off -1, weak -2, else seconds.
    pub fn from_value(v: f64) -> Self {
        if v <= -1.5 {
            Self::Weak
        } else if v < 0.0 {
            Self::Off
        } else if v == 0.0 {
            Self::On
        } else {
            Self::Hold(((v * 1000.0) as u32).clamp(1, MAX_HOLD_MS))
        }
    }

    fn pack(self) -> (u8, u32) {
        match self {
            Self::On => (0, 0),
            Self::Off => (1, 0),
            Self::Weak => (2, WEAK_HOLD_MS),
            Self::Hold(ms) => (3, ms),
        }
    }

    fn unpack(kind: u8, ms: u32) -> Self {
        match kind {
            1 => Self::Off,
            2 => Self::Weak,
            3 => Self::Hold(ms),
            _ => Self::On,
        }
    }

    pub fn describe(self) -> String {
        match self {
            Self::On => "on".into(),
            Self::Off => "off".into(),
            Self::Weak => "weak".into(),
            Self::Hold(ms) => format!("{} s", ms as f32 / 1000.0),
        }
    }
}

/// What one auto-center update gets.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Action {
    /// The title's update as it is.
    Run,
    /// Bypassed: held where it is.
    Hold,
    /// The title's update, a part of its step kept.
    Ease,
}

static KIND: AtomicU8 = AtomicU8::new(0);
static HOLD_MS: AtomicU32 = AtomicU32::new(0);
/// What `controls.ini` or the environment asked for (the menu's default).
static CONFIGURED: AtomicU64 = AtomicU64::new(0);
static LAST_MOUSE_MOVE_US: AtomicU64 = AtomicU64::new(0);
static AC_AFTER: AtomicUsize = AtomicUsize::new(0);
static HOOKED: AtomicBool = AtomicBool::new(false);
static START: LazyLock<Instant> = LazyLock::new(Instant::now);

thread_local! {
    /// Updates under way on this thread: `(real_ret, auto_center, heading, pitch, action)`.
    static AC_CALLS: RefCell<Vec<(u64, u64, f32, f32, Action)>> = const { RefCell::new(Vec::new()) };
}

fn now_us() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// The mode in use.
pub fn mode() -> Mode {
    Mode::unpack(KIND.load(Ordering::Acquire), HOLD_MS.load(Ordering::Acquire))
}

fn store(mode: Mode) {
    let (kind, ms) = mode.pack();
    HOLD_MS.store(ms, Ordering::Release);
    KIND.store(kind, Ordering::Release);
}

/// The mode `controls.ini` (`vehicle_auto_center`) or the environment
/// (`LARP_VEHICLE_AUTO_CENTER`, `DARNER_VEHICLE_AUTO_CENTER`) asks for; the
/// environment first.
pub fn configured_mode() -> Mode {
    let from_env = ["LARP_VEHICLE_AUTO_CENTER", "DARNER_VEHICLE_AUTO_CENTER"]
        .iter()
        .find_map(|v| std::env::var(v).ok())
        .and_then(|t| Mode::parse(&t));
    from_env
        .or_else(|| {
            crate::modules::gameinput::mouse::controls_ini_value("vehicle_auto_center")
                .and_then(|t| Mode::parse(&t))
        })
        .unwrap_or(Mode::On)
}

/// The F10 menu's value (`None`: back to what `controls.ini` or the
/// environment asked for).
pub fn set_from_menu(value: Option<f64>) {
    let mode = match value {
        Some(v) => Mode::from_value(v),
        None => {
            let (kind, ms) = {
                let c = CONFIGURED.load(Ordering::Acquire);
                ((c >> 32) as u8, c as u32)
            };
            Mode::unpack(kind, ms)
        }
    };
    if mode != self::mode() {
        tracing::info!(mode = %mode.describe(), "vehicle camera auto-center changed");
    }
    store(mode);
}

/// What the menu line says: whether the hook is in.
pub fn status() -> String {
    if HOOKED.load(Ordering::Relaxed) {
        String::new()
    } else {
        "not hooked (build 1.0.2.1 only)".to_owned()
    }
}

/// The mouse moved (raw input, captured): starts the hold again.
pub fn note_mouse_motion() {
    if KIND.load(Ordering::Relaxed) >= 2 {
        LAST_MOUSE_MOVE_US.store(now_us(), Ordering::Relaxed);
    }
}

fn action_at(mode: Mode, last_move_us: u64, now: u64) -> Action {
    let held = |ms: u32| last_move_us != 0 && now.saturating_sub(last_move_us) < u64::from(ms) * 1000;
    match mode {
        Mode::On => Action::Run,
        Mode::Off => Action::Hold,
        Mode::Hold(ms) => {
            if held(ms) {
                Action::Hold
            } else {
                Action::Run
            }
        }
        Mode::Weak => {
            if held(WEAK_HOLD_MS) {
                Action::Hold
            } else {
                Action::Ease
            }
        }
    }
}

/// Hooks the auto-center call, for any mode (the menu may change it while
/// the title runs; `on` leaves every update as it is).
///
/// # Safety
/// `base` is the mapped title image, known to be build 1.0.2.1
/// (`crate::mousehook`), and no title thread runs yet.
pub unsafe fn install(base: usize) {
    let configured = configured_mode();
    let (kind, ms) = configured.pack();
    CONFIGURED.store(u64::from(kind) << 32 | u64::from(ms), Ordering::Release);
    store(configured);
    let stub = match callhook::after_stub(ac_returned) {
        Ok(stub) => stub,
        Err(e) => {
            tracing::warn!(error = %e, "vehicle camera auto-center not hooked (after_stub failed)");
            return;
        }
    };
    AC_AFTER.store(stub, Ordering::Relaxed);
    // SAFETY: the caller's promise; `redirect_call` checks the 5 bytes are
    // that call before it writes anything.
    match unsafe {
        callhook::redirect_call(base + AUTO_CENTER_CALL_SITE, base + AUTO_CENTER_UPDATE, ac_entered)
    } {
        Ok(()) => {
            HOOKED.store(true, Ordering::Release);
            tracing::info!(mode = %configured.describe(), "vehicle camera auto-center hook installed");
        }
        Err(e) => tracing::warn!(error = %e, "vehicle camera auto-center not hooked, the title's stays"),
    }
}

/// Before the auto-center update `(rcx = auto_center, dl = flag)`.
unsafe extern "C" fn ac_entered(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved volatile registers and stack return slot.
    let regs = unsafe { &mut *regs };
    let Ok(Some((h, p, action))) = std::panic::catch_unwind(|| auto_center_state(regs.rcx, regs.rdx))
    else {
        return;
    };
    AC_CALLS.with(|c| c.borrow_mut().push((regs.ret, regs.rcx, h, p, action)));
    regs.ret = AC_AFTER.load(Ordering::Relaxed) as u64;
}

unsafe extern "C" fn ac_returned(_rax: u64, slot: *mut u64) {
    let Some((ret, ac, h, p, action)) = AC_CALLS.with(|c| c.borrow_mut().pop()) else {
        std::process::abort();
    };
    // SAFETY: the after stub's return-address slot on the stack.
    unsafe { *slot = ret };
    let _ = std::panic::catch_unwind(|| {
        // SAFETY: `ac` was checked in `auto_center_state` for this call.
        unsafe {
            match action {
                Action::Ease => ease(ac, h, p),
                _ => hold(ac, h, p),
            }
        }
    });
}

/// The heading / pitch the auto-center at `ac` follows and what its update
/// gets, when it is not left as it is (flag 0, the player in a vehicle).
fn auto_center_state(ac: u64, flag: u64) -> Option<(f32, f32, Action)> {
    let mode = mode();
    if mode == Mode::On || (flag & 0xff) != 0 || !ptr_ok(ac) {
        return None;
    }
    let action = action_at(mode, LAST_MOUSE_MOVE_US.load(Ordering::Relaxed), now_us());
    if action == Action::Run || mousehook::vehicle_seat() == VehicleSeat::None {
        return None;
    }
    // SAFETY: `ac + 0xd8` / `ac + 0xe0` hold pointers to the current heading
    // and pitch (the auto-center's layout in 1.0.2.1), each checked.
    let (h, p) = unsafe {
        let h_ptr = ((ac + 0xd8) as *const u64).read_unaligned();
        let p_ptr = ((ac + 0xe0) as *const u64).read_unaligned();
        if !ptr_ok(h_ptr) || !ptr_ok(p_ptr) {
            return None;
        }
        (
            (h_ptr as *const f32).read_unaligned(),
            (p_ptr as *const f32).read_unaligned(),
        )
    };
    (h.is_finite() && p.is_finite()).then_some((h, p, action))
}

/// A damped spring (0x1c bytes) at rest at `val`.
///
/// # Safety
/// `spring` is one.
unsafe fn reset_spring(spring: *mut u8, val: f32) {
    // SAFETY: the caller's.
    unsafe {
        spring.cast::<f32>().write_unaligned(val);
        spring.add(0x04).cast::<f32>().write_unaligned(0.0);
        spring.add(0x10).cast::<f32>().write_unaligned(val);
        spring.add(0x18).cast::<f32>().write_unaligned(1.0);
    }
}

/// The auto-center's outputs held at `(h, p)`, its springs at rest.
///
/// # Safety
/// `ac` is the live auto-center whose update just returned.
unsafe fn hold(ac: u64, h: f32, p: f32) {
    let out = [h, p, 0.0f32, 0.0f32];
    // SAFETY: the caller's; the output pointer is checked before use.
    unsafe {
        let out_ptr = ((ac + 0xe8) as *const u64).read_unaligned();
        if ptr_ok(out_ptr) {
            (out_ptr as *mut [f32; 4]).write_unaligned(out);
        }
        let a = ac as *mut u8;
        a.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
        reset_spring(a.add(0x48), 0.0);
        reset_spring(a.add(0x64), 0.0);
        reset_spring(a.add(0x80), h);
        reset_spring(a.add(0x9c), p);
        a.add(0x178).cast::<f32>().write_unaligned(0.0);
    }
}

/// One weak step: from `(from_h, from_p)` toward where the title's update
/// went, a part of the way.
fn eased(from: f32, to: f32) -> f32 {
    let step = to - from;
    // A wrap of the heading (or a cut): the title's value as it is.
    if !step.is_finite() || step.abs() > 3.0 {
        return to;
    }
    from + step * WEAK_STEP
}

/// The auto-center's heading and pitch outputs moved a part of the step the
/// title's update took; the rest of what it wrote stays.
///
/// # Safety
/// As [`hold`].
unsafe fn ease(ac: u64, h: f32, p: f32) {
    // SAFETY: the caller's; the output pointer is checked before use.
    unsafe {
        let a = ac as *mut u8;
        let mut out = a.add(0xf0).cast::<[f32; 4]>().read_unaligned();
        out[0] = eased(h, out[0]);
        out[1] = eased(p, out[1]);
        let out_ptr = ((ac + 0xe8) as *const u64).read_unaligned();
        if ptr_ok(out_ptr) {
            (out_ptr as *mut [f32; 4]).write_unaligned(out);
        }
        a.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
        reset_spring(a.add(0x80), out[0]);
        reset_spring(a.add(0x9c), out[1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_values() {
        assert_eq!(Mode::parse("on"), Some(Mode::On));
        assert_eq!(Mode::parse("1"), Some(Mode::On));
        assert_eq!(Mode::parse("0"), Some(Mode::Off));
        assert_eq!(Mode::parse(" OFF "), Some(Mode::Off));
        assert_eq!(Mode::parse("weak"), Some(Mode::Weak));
        assert_eq!(Mode::parse("auto"), Some(Mode::Hold(1500)));
        assert_eq!(Mode::parse("2.5"), Some(Mode::Hold(2500)));
        assert_eq!(Mode::parse("3s"), Some(Mode::Hold(3000)));
        assert_eq!(Mode::parse("-2"), None);
        assert_eq!(Mode::parse("banana"), None);
    }

    #[test]
    fn menu_values_round_trip() {
        assert_eq!(Mode::from_value(0.0), Mode::On);
        assert_eq!(Mode::from_value(-1.0), Mode::Off);
        assert_eq!(Mode::from_value(-2.0), Mode::Weak);
        assert_eq!(Mode::from_value(3.0), Mode::Hold(3000));
        for m in [Mode::On, Mode::Off, Mode::Weak, Mode::Hold(2500)] {
            let (k, ms) = m.pack();
            assert_eq!(Mode::unpack(k, ms), m);
        }
    }

    #[test]
    fn holds_and_releases_by_mode() {
        let s = 1_000_000;
        assert_eq!(action_at(Mode::On, 10 * s, 10 * s), Action::Run);
        assert_eq!(action_at(Mode::Off, 0, 99 * s), Action::Hold);
        assert_eq!(action_at(Mode::Hold(2000), 10 * s, 11 * s), Action::Hold);
        assert_eq!(action_at(Mode::Hold(2000), 10 * s, 13 * s), Action::Run);
        assert_eq!(action_at(Mode::Hold(2000), 0, 13 * s), Action::Run);
        assert_eq!(action_at(Mode::Weak, 10 * s, 13 * s), Action::Hold);
        assert_eq!(action_at(Mode::Weak, 10 * s, 15 * s), Action::Ease);
    }

    #[test]
    fn weak_step_is_a_part_of_the_way() {
        assert!((eased(1.0, 0.0) - 0.75).abs() < 1e-6);
        assert_eq!(eased(3.1, -3.1), -3.1);
    }
}
