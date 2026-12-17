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
pub enum MouseButton {
    Left,
    Right,
}
