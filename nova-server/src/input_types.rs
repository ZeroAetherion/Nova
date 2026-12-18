//! Input types shared by every platform's injection backend.
//!
//! Split out of `input.rs` (Linux Phase 0, 2026-12-16): `gamepad_mouse` drives
//! the cursor through whichever backend is compiled in, and both
//! `input.rs` (Windows: SendInput + ViGEm) and `linux/input.rs` (uinput)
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

/// NV_MULTI_CONTROLLER_PACKET's length (GEN5, with buttonFlags2).
const PACKET_LEN: usize = 34;

/// Parse the payload of a 0x0206 INPUT_DATA message (i.e. everything after
/// the `[u16 type][u16 len]` control envelope header) as a
/// NV_MULTI_CONTROLLER_PACKET. Returns `None` for short/unrecognized packets
/// (e.g. the older GEN4 layout without buttonFlags2, which we don't bother
/// translating).
pub(crate) fn parse_multi_controller(payload: &[u8]) -> Option<ControllerInput> {
    if payload.len() < PACKET_LEN {
        return None;
    }
    let magic = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    if magic != MULTI_CONTROLLER_MAGIC_GEN5 {
        return None;
    }
    Some(ControllerInput {
        controller_number: i16::from_le_bytes(payload[10..12].try_into().unwrap()) as u8,
        active_gamepad_mask: u16::from_le_bytes(payload[12..14].try_into().unwrap()),
        button_flags: u16::from_le_bytes(payload[16..18].try_into().unwrap()),
        left_trigger: payload[18],
        right_trigger: payload[19],
        left_stick_x: i16::from_le_bytes(payload[20..22].try_into().unwrap()),
        left_stick_y: i16::from_le_bytes(payload[22..24].try_into().unwrap()),
        right_stick_x: i16::from_le_bytes(payload[24..26].try_into().unwrap()),
        right_stick_y: i16::from_le_bytes(payload[26..28].try_into().unwrap()),
    })
}
