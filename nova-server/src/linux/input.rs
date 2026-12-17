//! Linux twin of `input.rs`, mounted as `crate::input` (see `linux/mod.rs`).
//!
//! Phase 0 stubs. The backend this becomes is `/dev/uinput` (keyboard,
//! relative + absolute pointer, multitouch, an Xbox 360 pad with force
//! feedback) and `/dev/uhid` for DualSense. Being kernel-level, it reaches the
//! lock screen and the greeter too, so Linux needs no equivalent of the
//! Windows SYSTEM input helper.

pub use crate::input_types::{is_gamepad_packet, ControllerInput, MouseButton};

/// Inject one GameStream input packet. Phase 0: dropped.
pub fn handle_input_packet(_payload: &[u8]) {}

/// Press or release a mouse button by name (controller mouse mode).
#[cfg_attr(target_os = "linux", allow(dead_code))] // Worker-side: no Linux consumer until the capture/encode Worker
pub fn inject_mouse_button_direct(_button: MouseButton, _down: bool) {}

/// Move the cursor by a pixel delta (controller mouse mode).
#[cfg_attr(target_os = "linux", allow(dead_code))] // Worker-side: no Linux consumer until the capture/encode Worker
pub fn inject_mouse_move_relative(_dx: i32, _dy: i32) {}

/// Windows attaches the injecting thread to the input desktop; Linux has no
/// such thing, and uinput reaches every session and the greeter alike. Always
/// a no-op that reports "nothing changed", here and after Phase 0.
#[cfg_attr(target_os = "linux", allow(dead_code))] // Worker-side: no Linux consumer until the capture/encode Worker
pub(crate) fn sync_desktop_for_input(_force: bool) -> bool {
    false
}
