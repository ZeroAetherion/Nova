//! Input types shared by every platform's injection backend.
//!
//! Split out of `input.rs` (Linux Phase 0, 2026-12-16): `gamepad_mouse` drives
//! the cursor through whichever backend is compiled in, and both
//! `input.rs` (Windows: SendInput + ViGEm) and `linux/input.rs` (uinput, later)
//! re-export these so `crate::input::X` paths are identical on both. Moved
//! verbatim.

/// Public so `gamepad_mouse` can inspect a pad frame before it reaches the
/// virtual controller, and synthesise a neutral one to replace it.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(target_os = "linux", allow(dead_code))] // Worker-side: no Linux consumer until the capture/encode Worker
pub struct ControllerInput {
    pub controller_number: u8,
    pub active_gamepad_mask: u16,
    pub button_flags: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_stick_x: i16,
    pub left_stick_y: i16,
    pub right_stick_x: i16,
    pub right_stick_y: i16,
}

/// Which mouse button a controller trigger stands in for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", allow(dead_code))] // Worker-side: no Linux consumer until the capture/encode Worker
pub enum MouseButton {
    Left,
    Right,
}

/// NV_MULTI_CONTROLLER_PACKET magic (moonlight-common-c Input.h): the input
/// header value that marks a gamepad frame.
pub(crate) const MULTI_CONTROLLER_MAGIC_GEN5: u32 = 0x0000_000C;

/// True if this INPUT_DATA payload is a gamepad packet (dispatched to
/// ViGEmBus rather than `SendInput`).
///
/// Master uses this to keep gamepad traffic on the Worker even while
/// mouse/keyboard is detoured to the SYSTEM input helper: ViGEmBus is a kernel
/// bus device and was never subject to the UIPI swallow (gamepad input was
/// never among the symptoms), and routing it to the helper would have the
/// helper connect its OWN ViGEm client — a second virtual pad appearing, and
/// the Worker's going idle, every time the screen locked.
pub fn is_gamepad_packet(payload: &[u8]) -> bool {
    payload.len() >= 8
        && u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]])
            == MULTI_CONTROLLER_MAGIC_GEN5
}
