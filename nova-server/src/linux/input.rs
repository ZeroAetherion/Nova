//! Linux twin of `input.rs`, mounted as `crate::input` (see `linux/mod.rs`).
//!
//! Keyboard and mouse through `/dev/uinput` (`linux/uinput.rs`): the same
//! GameStream packets the Windows Worker parses, injected as evdev events.
//! Being kernel-level, uinput reaches the greeter and the lock screen too, so
//! Linux needs no equivalent of the Windows SYSTEM input helper.
//!
//! Gamepads are virtual Xbox 360 pads (`linux/gamepad.rs`), behind controller
//! mouse mode (`gamepad_mouse.rs`, Start+Select) exactly as on Windows. Touch
//! is not done yet; its packets are dropped with a once-only log line.
//!
//! Absolute motion maps the client's view over the whole pointer space, which
//! the compositor spreads over its whole layout: exact on a single monitor,
//! offset on a multi-monitor desktop. Relative motion (games, and Moonlight's
//! default) is exact everywhere, subject to the compositor's pointer
//! acceleration for the device.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::linux::keymap::evdev_for_vk;
use crate::linux::uinput::{self, Device, Spec};
pub use crate::input_types::{is_gamepad_packet, ControllerInput, MouseButton};
pub use crate::linux::gamepad::{set_rumble_sink, Rumble};
use crate::input_types::parse_multi_controller;

const KEY_DOWN_EVENT_MAGIC: u32 = 0x0000_0003;
const KEY_UP_EVENT_MAGIC: u32 = 0x0000_0004;
const MOUSE_MOVE_ABS_MAGIC: u32 = 0x0000_0005;
const MOUSE_MOVE_REL_MAGIC_GEN5: u32 = 0x0000_0007;
const MOUSE_BUTTON_DOWN_MAGIC_GEN5: u32 = 0x0000_0008;
const MOUSE_BUTTON_UP_MAGIC_GEN5: u32 = 0x0000_0009;
const SCROLL_MAGIC_GEN5: u32 = 0x0000_000A;
/// Sunshine's horizontal-scroll extension (`SS_HSCROLL_MAGIC`).
const HSCROLL_MAGIC: u32 = 0x5500_0001;
const MULTI_CONTROLLER_MAGIC_GEN5: u32 = 0x0000_000C;
const TOUCH_MAGIC: u32 = 0x4E54_4348;

const MODIFIER_SHIFT: u8 = 0x01;
const MODIFIER_CTRL: u8 = 0x02;
const MODIFIER_ALT: u8 = 0x04;

const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTCTRL: u16 = 29;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTALT: u16 = 100;
const KEY_LEFTMETA: u16 = 125;
const KEY_RIGHTMETA: u16 = 126;

/// Windows' WHEEL_DELTA, and also the hi-res wheel's units per notch.
const WHEEL_DELTA: i32 = 120;

struct Devices {
    keyboard: Device,
    mouse: Device,
    pointer: Device,
    /// Keys and buttons we pressed and have not released: what
    /// [`release_all`] lets go of when a session ends.
    held: BTreeSet<(u8, u16)>,
    /// Hi-res wheel remainder below one notch, per axis (vertical, horizontal).
    wheel_rest: [i32; 2],
}

const KBD: u8 = 0;
const MOUSE: u8 = 1;

static DEVICES: Mutex<Option<Devices>> = Mutex::new(None);
/// Set once creating the devices has failed, so a box without access to
/// /dev/uinput logs one clear line instead of one per packet.
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

fn create_devices() -> std::io::Result<Devices> {
    Ok(Devices {
        keyboard: Device::create("Nova virtual keyboard", 0x0001, &Spec::keyboard())?,
        mouse: Device::create("Nova virtual mouse", 0x0002, &Spec::mouse())?,
        pointer: Device::create("Nova virtual pointer (absolute)", 0x0003, &Spec::absolute_pointer())?,
        held: BTreeSet::new(),
        wheel_rest: [0; 2],
    })
}

/// Run `f` on the devices, creating them on first use.
fn with_devices(f: impl FnOnce(&mut Devices) -> std::io::Result<()>) {
    if UNAVAILABLE.load(Ordering::Relaxed) {
        return;
    }
    let mut guard = DEVICES.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_none() {
        match create_devices() {
            Ok(d) => {
                println!("⌨️  Input: uinput keyboard, mouse and absolute pointer created");
                *guard = Some(d);
            }
            Err(e) => {
                UNAVAILABLE.store(true, Ordering::Relaxed);
                println!(
                    "❌ Input: cannot create virtual input devices through /dev/uinput ({e}). \
                     Remote keyboard and mouse are OFF. Install packaging/linux/60-nova-uinput.rules \
                     into /etc/udev/rules.d, run `sudo udevadm control --reload && sudo udevadm trigger`, \
                     make sure the uinput module is loaded, then restart Nova."
                );
                return;
            }
        }
    }
    if let Some(d) = guard.as_mut() {
        if let Err(e) = f(d) {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                println!("⚠️  Input: a uinput write failed: {e} (logged once)");
            }
        }
    }
}

impl Devices {
    fn press(&mut self, dev: u8, code: u16, down: bool) -> std::io::Result<()> {
        if down {
            self.held.insert((dev, code));
        } else {
            self.held.remove(&(dev, code));
        }
        match dev {
            KBD => self.keyboard.key(code, down),
            _ => self.mouse.key(code, down),
        }
    }

    fn holds_any(&self, codes: [u16; 2]) -> bool {
        codes.iter().any(|c| self.held.contains(&(KBD, *c)))
    }

    /// Accumulate hi-res wheel units and emit whole notches on the low-res axis
    /// alongside, as a real hi-res mouse does.
    fn wheel(&mut self, axis: usize, amount: i32) -> std::io::Result<()> {
        let (hi, lo) = if axis == 0 {
            (uinput::REL_WHEEL_HI_RES, uinput::REL_WHEEL)
        } else {
            (uinput::REL_HWHEEL_HI_RES, uinput::REL_HWHEEL)
        };
        let total = self.wheel_rest[axis] + amount;
        let notches = total / WHEEL_DELTA;
        self.wheel_rest[axis] = total - notches * WHEEL_DELTA;
        self.mouse.rel(&[(hi, amount), (lo, notches)])
    }
}

/// Inject one GameStream input packet.
pub fn handle_input_packet(payload: &[u8]) {
    if payload.len() < 8 {
        return;
    }
    let magic = u32::from_le_bytes(payload[4..8].try_into().unwrap());
    match magic {
        KEY_DOWN_EVENT_MAGIC => keyboard(payload, true),
        KEY_UP_EVENT_MAGIC => keyboard(payload, false),
        MOUSE_MOVE_REL_MAGIC_GEN5 => {
            if let Some((dx, dy)) = parse_rel(payload) {
                with_devices(|d| d.mouse.rel(&[(uinput::REL_X, dx), (uinput::REL_Y, dy)]));
            }
        }
        MOUSE_MOVE_ABS_MAGIC => {
            if let Some((x, y)) = parse_abs(payload) {
                with_devices(|d| d.pointer.abs(x, y));
            }
        }
        MOUSE_BUTTON_DOWN_MAGIC_GEN5 | MOUSE_BUTTON_UP_MAGIC_GEN5 => {
            if let Some(code) = payload.get(8).and_then(|b| button_code(*b)) {
                let down = magic == MOUSE_BUTTON_DOWN_MAGIC_GEN5;
                with_devices(|d| d.press(MOUSE, code, down));
            }
        }
        SCROLL_MAGIC_GEN5 | HSCROLL_MAGIC => {
            if payload.len() >= 10 {
                // Positive = away from the user / to the right, both here and
                // in evdev.
                let amount = i32::from(i16::from_be_bytes([payload[8], payload[9]]));
                let axis = usize::from(magic == HSCROLL_MAGIC);
                if amount != 0 {
                    with_devices(|d| d.wheel(axis, amount));
                }
            }
        }
        MULTI_CONTROLLER_MAGIC_GEN5 => {
            // Controller mouse mode gets first refusal on every pad frame,
            // as on Windows; whatever it hands back drives the virtual pad.
            if let Some(input) = parse_multi_controller(payload) {
                match crate::gamepad_mouse::intercept(input) {
                    crate::gamepad_mouse::Verdict::Forward(i) | crate::gamepad_mouse::Verdict::Release(i) => {
                        crate::linux::gamepad::apply(i)
                    }
                    crate::gamepad_mouse::Verdict::Swallow => {}
                }
            }
        }
        TOUCH_MAGIC => once(&TOUCH_LOGGED, "👆 Input: touch is not supported on Linux yet — touches are dropped"),
        _ if payload.len() == 10 => {}
        _ => println!("⌨️  Input: unrecognized 0x0206 magic 0x{magic:08x} ({} bytes)", payload.len()),
    }
}

static TOUCH_LOGGED: AtomicBool = AtomicBool::new(false);

fn once(flag: &AtomicBool, line: &str) {
    if !flag.swap(true, Ordering::Relaxed) {
        println!("{line} (logged once)");
    }
}

/// NV_REL_MOUSE_MOVE_PACKET: deltaX, deltaY as i16 BE at 8 and 10.
fn parse_rel(p: &[u8]) -> Option<(i32, i32)> {
    if p.len() < 12 {
        return None;
    }
    let dx = i32::from(i16::from_be_bytes([p[8], p[9]]));
    let dy = i32::from(i16::from_be_bytes([p[10], p[11]]));
    (dx != 0 || dy != 0).then_some((dx, dy))
}

/// NV_ABS_MOUSE_MOVE_PACKET: x, y as i16 BE at 8 and 10, the client's
/// reference width and height as i16 BE in the last four bytes. Returns the
/// position on the pointer's 0..=ABS_MAX axes.
fn parse_abs(p: &[u8]) -> Option<(i32, i32)> {
    if p.len() < 16 {
        return None;
    }
    let n = p.len();
    let x = f64::from(i16::from_be_bytes([p[8], p[9]]));
    let y = f64::from(i16::from_be_bytes([p[10], p[11]]));
    let w = f64::from(i16::from_be_bytes([p[n - 4], p[n - 3]]));
    let h = f64::from(i16::from_be_bytes([p[n - 2], p[n - 1]]));
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let scale = |v: f64, size: f64| ((v / size).clamp(0.0, 1.0) * f64::from(uinput::ABS_MAX)).round() as i32;
    Some((scale(x, w), scale(y, h)))
}

/// NV_MOUSE_BUTTON_PACKET's button byte → evdev button.
fn button_code(b: u8) -> Option<u16> {
    Some(match b {
        1 => uinput::BTN_LEFT,
        2 => uinput::BTN_MIDDLE,
        3 => uinput::BTN_RIGHT,
        4 => uinput::BTN_SIDE,
        5 => uinput::BTN_EXTRA,
        _ => return None,
    })
}

/// The controller VK ranges no keyboard produces (see Windows `input.rs`).
fn is_controller_vk(vk: u8) -> bool {
    (0x88..=0x8F).contains(&vk) || (0xC3..=0xDA).contains(&vk)
}

/// NV_KEYBOARD_PACKET: keyCode u16 LE at 9 (low byte = VK), modifiers at 11.
/// Mirrors the Windows path: a key pressed with SHIFT/CTRL/ALT the host is not
/// already holding is bracketed by synthetic presses of them (Sunshine's
/// `send_key_and_modifiers`).
fn keyboard(p: &[u8], down: bool) {
    if p.len() < 12 {
        return;
    }
    let vk = (u16::from_le_bytes([p[9], p[10]]) & 0xFF) as u8;
    let modifiers = p[11];
    if is_controller_vk(vk) {
        return once(&CONTROLLER_VK_LOGGED, "⌨️  Input: dropped a controller key sent as a keyboard packet");
    }
    let Some(code) = evdev_for_vk(vk) else {
        static UNMAPPED: AtomicBool = AtomicBool::new(false);
        return once(&UNMAPPED, &format!("⌨️  Input: no Linux key for VK 0x{vk:02X} — dropped"));
    };
    with_devices(|d| {
        if !down || is_modifier(code) {
            return d.press(KBD, code, down);
        }
        let mut synthetic = Vec::new();
        for (bit, pair, key) in [
            (MODIFIER_SHIFT, [KEY_LEFTSHIFT, KEY_RIGHTSHIFT], KEY_LEFTSHIFT),
            (MODIFIER_CTRL, [KEY_LEFTCTRL, KEY_RIGHTCTRL], KEY_LEFTCTRL),
            (MODIFIER_ALT, [KEY_LEFTALT, KEY_RIGHTALT], KEY_LEFTALT),
        ] {
            if modifiers & bit != 0 && !d.holds_any(pair) {
                synthetic.push(key);
            }
        }
        for &m in &synthetic {
            d.keyboard.key(m, true)?;
        }
        d.press(KBD, code, true)?;
        for &m in synthetic.iter().rev() {
            d.keyboard.key(m, false)?;
        }
        Ok(())
    });
}

static CONTROLLER_VK_LOGGED: AtomicBool = AtomicBool::new(false);

fn is_modifier(code: u16) -> bool {
    matches!(
        code,
        KEY_LEFTSHIFT | KEY_RIGHTSHIFT | KEY_LEFTCTRL | KEY_RIGHTCTRL | KEY_LEFTALT | KEY_RIGHTALT | KEY_LEFTMETA | KEY_RIGHTMETA
    )
}

/// Let go of every key and button a session left down (a client that dropped
/// mid-keystroke never sends the release), unplug its controllers and hand the
/// pad back from mouse mode. Called when a session ends.
pub fn release_all() {
    crate::gamepad_mouse::stop_session();
    crate::linux::gamepad::unplug_all();
    let mut guard = DEVICES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = guard.as_mut() {
        let held = std::mem::take(&mut d.held);
        if !held.is_empty() {
            println!("⌨️  Input: released {} key(s)/button(s) the session left down", held.len());
        }
        for (dev, code) in held {
            let _ = d.press(dev, code, false);
        }
        d.wheel_rest = [0; 2];
    }
}

/// Press or release a mouse button by name (controller mouse mode).
pub fn inject_mouse_button_direct(button: MouseButton, down: bool) {
    let code = match button {
        MouseButton::Left => uinput::BTN_LEFT,
        MouseButton::Right => uinput::BTN_RIGHT,
    };
    with_devices(|d| d.press(MOUSE, code, down));
}

/// Move the cursor by a pixel delta (controller mouse mode).
pub fn inject_mouse_move_relative(dx: i32, dy: i32) {
    with_devices(|d| d.mouse.rel(&[(uinput::REL_X, dx), (uinput::REL_Y, dy)]));
}

/// Windows attaches the injecting thread to the input desktop; Linux has no
/// such thing, and uinput reaches every session and the greeter alike. Always
/// a no-op that reports "nothing changed".
pub(crate) fn sync_desktop_for_input(_force: bool) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(magic: u32, body: &[u8]) -> Vec<u8> {
        let mut p = vec![0, 0, 0, 0];
        p.extend_from_slice(&magic.to_le_bytes());
        p.extend_from_slice(body);
        p
    }

    #[test]
    fn relative_moves_parse_big_endian_deltas() {
        let p = packet(MOUSE_MOVE_REL_MAGIC_GEN5, &[0x00, 0x05, 0xFF, 0xFD]);
        assert_eq!(parse_rel(&p), Some((5, -3)));
        assert_eq!(parse_rel(&packet(MOUSE_MOVE_REL_MAGIC_GEN5, &[0, 0, 0, 0])), None);
    }

    #[test]
    fn absolute_moves_scale_the_client_view_onto_the_pointer_axes() {
        // x=960, y=540 in a 1920x1080 view, padded as clients send it.
        let mut body = vec![0x03, 0xC0, 0x02, 0x1C, 0, 0];
        body.extend_from_slice(&[0x07, 0x80, 0x04, 0x38]);
        let (x, y) = parse_abs(&packet(MOUSE_MOVE_ABS_MAGIC, &body)).unwrap();
        assert_eq!((x, y), (32768, 32768));
        // Outside the view clamps to the edge.
        let mut body = vec![0x7F, 0xFF, 0x00, 0x00, 0, 0];
        body.extend_from_slice(&[0x07, 0x80, 0x04, 0x38]);
        assert_eq!(parse_abs(&packet(MOUSE_MOVE_ABS_MAGIC, &body)), Some((uinput::ABS_MAX, 0)));
        // A zero reference size is refused.
        let body = [0, 1, 0, 1, 0, 0, 0, 0, 0, 0];
        assert_eq!(parse_abs(&packet(MOUSE_MOVE_ABS_MAGIC, &body)), None);
    }

    #[test]
    fn buttons_and_modifiers_map_to_evdev() {
        assert_eq!(button_code(1), Some(uinput::BTN_LEFT));
        assert_eq!(button_code(3), Some(uinput::BTN_RIGHT));
        assert_eq!(button_code(5), Some(uinput::BTN_EXTRA));
        assert_eq!(button_code(9), None);
        assert!(is_modifier(evdev_for_vk(0xA1).unwrap()));
        assert!(!is_modifier(evdev_for_vk(0x41).unwrap()));
        assert!(is_controller_vk(0xC3) && !is_controller_vk(0xDB));
    }
}
