//! Functions the program exports for mods running in its process (found with
//! `GetProcAddress(GetModuleHandleW(NULL), ...)`).

use std::ffi::{CStr, c_char};

/// Sets a settings option as the F10 menu would (`larp_hle::settings::set_option`):
/// `key` and `value` are NUL-terminated UTF-8 (for example `darner_mouse`, `on`).
/// Returns 1 when it was set, 0 otherwise.
///
/// # Safety
///
/// Both pointers are NUL-terminated strings or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn larp_set_option(key: *const c_char, value: *const c_char) -> i32 {
    if key.is_null() || value.is_null() {
        return 0;
    }
    // SAFETY: NUL-terminated, per the caller.
    let (Ok(key), Ok(value)) = (unsafe { CStr::from_ptr(key) }.to_str(), unsafe { CStr::from_ptr(value) }.to_str()) else {
        return 0;
    };
    i32::from(larp_hle::settings::set_option(key, value))
}

/// 1 while mouse and keyboard (Darner's) is on, 0 otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn larp_mnk_enabled() -> i32 {
    i32::from(larp_hle::modules::gameinput::mnk::enabled())
}

/// Loads a bindings file (Darner format) for mouse and keyboard while the title runs.
/// Returns 1 when it was read and parsed.
///
/// # Safety
///
/// `path` is a NUL-terminated UTF-8 string or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn larp_load_bindings(path: *const c_char) -> i32 {
    if path.is_null() {
        return 0;
    }
    // SAFETY: NUL-terminated, per the caller.
    let Ok(path) = unsafe { CStr::from_ptr(path) }.to_str() else { return 0 };
    i32::from(larp_hle::modules::gameinput::mnk::load_bindings_file(path))
}

/// Sets the input context for mouse and keyboard bindings: 0 on foot,
/// 1 vehicle, 2 aircraft (the bindings file's `[foot]`, `[vehicle]`,
/// `[aircraft]` sections). Returns 1 when the value was valid.
#[unsafe(no_mangle)]
pub extern "C" fn larp_set_input_context(context: i32) -> i32 {
    i32::from(larp_hle::modules::gameinput::mnk::set_input_context(context))
}

/// Holds pad buttons on pad 0 for `ms` milliseconds (bits as the title's pad: A = 0x4, B = 0x8,
/// Menu = 0x1). For scripted tests.
#[unsafe(no_mangle)]
pub extern "C" fn larp_inject_buttons(mask: u32, ms: u32) {
    larp_hle::modules::gameinput::inject_buttons(mask, ms);
}

/// Copies the path of the bindings file last loaded with `larp_load_bindings` into
/// `out` (UTF-8, NUL-terminated when it fits) and returns its length in bytes; 0 when
/// the start-up bindings are in use. A mod reloaded in the same process reads its
/// layout from this.
///
/// # Safety
///
/// `out` has room for `cap` bytes, or is null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn larp_bindings_path(out: *mut u8, cap: u32) -> u32 {
    let path = larp_hle::modules::gameinput::mnk::loaded_bindings_path();
    if !out.is_null() && cap as usize > path.len() {
        // SAFETY: room for `cap` bytes, per the caller.
        unsafe {
            std::ptr::copy_nonoverlapping(path.as_ptr(), out, path.len());
            out.add(path.len()).write(0);
        }
    }
    path.len() as u32
}
