//! Virtual gamepads through `/dev/uinput` — the Linux twin of the ViGEmBus
//! pads in `input.rs`.
//!
//! One pad per controller the client plugs in (`activeGamepadMask`), at most
//! [`MAX_PADS`], as on Windows. Each is declared **exactly as the kernel's
//! `xpad` driver declares a wired Xbox 360 pad**: the same name, USB ids
//! (045e:028e, version 0x0110), buttons, axis ranges and the inverted Y axes.
//! That is the whole compatibility story: SDL (and so most native games),
//! Steam Input, Wine/Proton's XInput and the browser Gamepad API all pick a
//! mapping by those ids, and a pad indistinguishable from a real 360 pad needs
//! no mapping of its own. udev tags it `ID_INPUT_JOYSTICK`, which hands the
//! signed-in user access to its event node (`uaccess`).
//!
//! **Rumble** flows back the way it does from ViGEm: a game uploads an
//! `FF_RUMBLE` effect and plays it on the pad's event node; uinput hands the
//! upload to us as a request on the uinput fd, which a thread per pad answers
//! (`UI_BEGIN_FF_UPLOAD` … `UI_END_FF_UPLOAD`) and turns into motor speeds for
//! the rumble sink — the Worker relays them to the Master, which sends them to
//! Moonlight (0x010b) and Echo (sealed 0xE7) as it does for Windows. That
//! thread must keep answering: a game's `EVIOCSFF` blocks until it does.
//!
//! **Not here: DualSense.** A pad with motion sensors, a touchpad and light
//! bar has to be a HID device (`/dev/uhid`), and GameStream's multi-controller
//! packet carries none of those — Windows offers only the Xbox 360 pad too.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::input_types::ControllerInput;
use crate::linux::uinput::{
    self, AbsInfo, Device, FfErase, FfUpload, InputId, Spec, EV_ABS, EV_FF, EV_UINPUT, FF_RUMBLE, UI_FF_ERASE,
    UI_FF_UPLOAD,
};

/// As many as Windows plugs (`input.rs`).
pub const MAX_PADS: usize = 4;

// XInput's wButtons bits — Moonlight's buttonFlags (low 16).
const DPAD_UP: u16 = 0x0001;
const DPAD_DOWN: u16 = 0x0002;
const DPAD_LEFT: u16 = 0x0004;
const DPAD_RIGHT: u16 = 0x0008;

const EV_KEY: u16 = 0x01;
const BTN_A: u16 = 0x130;
const BTN_B: u16 = 0x131;
const BTN_X: u16 = 0x133;
const BTN_Y: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

/// XInput button bit → evdev button, in xpad's order.
const BUTTONS: [(u16, u16); 11] = [
    (0x1000, BTN_A),
    (0x2000, BTN_B),
    (0x4000, BTN_X),
    (0x8000, BTN_Y),
    (0x0100, BTN_TL),     // LB
    (0x0200, BTN_TR),     // RB
    (0x0020, BTN_SELECT), // Back
    (0x0010, BTN_START),
    (0x0400, BTN_MODE), // Guide
    (0x0040, BTN_THUMBL),
    (0x0080, BTN_THUMBR),
];

/// What xpad reports for a wired Xbox 360 pad.
const XBOX360_ID: InputId = InputId { bustype: uinput::BUS_USB, vendor: 0x045e, product: 0x028e, version: 0x0110 };
const XBOX360_NAME: &str = "Microsoft X-Box 360 pad";
/// How many effects a game may upload at once (xpad's ff-memless allows 16).
const FF_EFFECTS_MAX: u32 = 16;

fn spec() -> Spec {
    let stick = AbsInfo { minimum: -32768, maximum: 32767, fuzz: 16, flat: 128, ..AbsInfo::default() };
    let trigger = AbsInfo { maximum: 255, ..AbsInfo::default() };
    let hat = AbsInfo { minimum: -1, maximum: 1, ..AbsInfo::default() };
    Spec {
        keys: BUTTONS.iter().map(|&(_, code)| code).collect(),
        axes: vec![
            (ABS_X, stick),
            (ABS_Y, stick),
            (ABS_Z, trigger),
            (ABS_RX, stick),
            (ABS_RY, stick),
            (ABS_RZ, trigger),
            (ABS_HAT0X, hat),
            (ABS_HAT0Y, hat),
        ],
        ff: vec![FF_RUMBLE],
        ff_effects_max: FF_EFFECTS_MAX,
        ..Spec::default()
    }
}

/// One pad frame as evdev events, xpad's way: XInput's Y axes point up and
/// evdev's down, which xpad bridges with a bitwise NOT (so +32767 → -32768,
/// not -32767), and the d-pad is a hat.
fn state_events(i: &ControllerInput) -> Vec<(u16, u16, i32)> {
    let b = i.button_flags;
    let bit = |f: u16| i32::from(b & f != 0);
    let mut ev: Vec<(u16, u16, i32)> = BUTTONS.iter().map(|&(f, code)| (EV_KEY, code, bit(f))).collect();
    ev.extend([
        (EV_ABS, ABS_X, i32::from(i.left_stick_x)),
        (EV_ABS, ABS_Y, i32::from(!i.left_stick_y)),
        (EV_ABS, ABS_RX, i32::from(i.right_stick_x)),
        (EV_ABS, ABS_RY, i32::from(!i.right_stick_y)),
        (EV_ABS, ABS_Z, i32::from(i.left_trigger)),
        (EV_ABS, ABS_RZ, i32::from(i.right_trigger)),
        (EV_ABS, ABS_HAT0X, bit(DPAD_RIGHT) - bit(DPAD_LEFT)),
        (EV_ABS, ABS_HAT0Y, bit(DPAD_DOWN) - bit(DPAD_UP)),
    ]);
    ev
}

// ── Rumble sink (same shape as Windows' `input::set_rumble_sink`) ────────────

/// One rumble report: `pad` is the controller number the client sent its
/// input on; `low` = the large (strong) motor, `high` = the small (weak) one,
/// both full `u16` range — evdev's magnitudes already are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rumble {
    pub pad: u8,
    pub low: u16,
    pub high: u16,
}

type RumbleSink = Arc<dyn Fn(Rumble) + Send + Sync>;
static RUMBLE_SINK: Mutex<Option<RumbleSink>> = Mutex::new(None);

/// Where rumble reports go. Replaces any previous sink.
pub fn set_rumble_sink(sink: impl Fn(Rumble) + Send + Sync + 'static) {
    *RUMBLE_SINK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(sink));
}

fn emit_rumble(rumble: Rumble) {
    let sink = RUMBLE_SINK.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(sink) = sink {
        sink(rumble);
    }
}

/// The effects a game has uploaded to one pad, and which are playing. Pure
/// bookkeeping, so it is tested without a device.
#[derive(Default)]
struct FfState {
    /// id → (strong, weak, length in ms; 0 = until stopped)
    effects: HashMap<i16, (u16, u16, u16)>,
    /// id → when it stops by itself
    playing: HashMap<i16, Option<Instant>>,
}

impl FfState {
    /// A new or updated effect. Updating one that is playing changes its
    /// speeds at once (SDL rumbles by re-uploading the same id) and keeps its
    /// original end time, as the kernel's own pads do.
    fn upload(&mut self, id: i16, strong: u16, weak: u16, length_ms: u16) {
        self.effects.insert(id, (strong, weak, length_ms));
    }

    fn erase(&mut self, id: i16) {
        self.effects.remove(&id);
        self.playing.remove(&id);
    }

    /// `EV_FF` with an effect id: a positive count plays it, 0 stops it.
    fn play(&mut self, id: i16, count: i32, now: Instant) {
        match self.effects.get(&id) {
            Some(&(_, _, len)) if count > 0 => {
                let end = (len > 0).then(|| now + Duration::from_millis(u64::from(len)));
                self.playing.insert(id, end);
            }
            _ => {
                self.playing.remove(&id);
            }
        }
    }

    fn expire(&mut self, now: Instant) {
        self.playing.retain(|_, end| end.is_none_or(|e| e > now));
    }

    /// The motors' speeds: every playing effect added up, saturating — what
    /// the kernel's ff-memless does for a real pad.
    fn output(&self) -> (u16, u16) {
        self.playing.keys().filter_map(|id| self.effects.get(id)).fold((0u16, 0u16), |(s, w), &(es, ew, _)| {
            (s.saturating_add(es), w.saturating_add(ew))
        })
    }

    fn next_end(&self) -> Option<Instant> {
        self.playing.values().flatten().min().copied()
    }
}

/// Answer uinput's requests and play effects until `stop`, reporting every
/// change of the motors' speeds.
fn ff_loop(pad: u8, file: File, stop: Arc<AtomicBool>) {
    let mut ff = FfState::default();
    let mut sent = (0u16, 0u16);
    let mut changes = 0u64;
    let fd = file.as_raw_fd();
    const EV_SIZE: usize = std::mem::size_of::<libc::input_event>();
    let mut events = [libc::input_event {
        time: libc::timeval { tv_sec: 0, tv_usec: 0 },
        type_: 0,
        code: 0,
        value: 0,
    }; 32];
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        let wait = ff
            .next_end()
            .map_or(Duration::from_millis(50), |end| end.saturating_duration_since(now))
            .min(Duration::from_millis(50));
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        unsafe { libc::poll(&mut pfd, 1, wait.as_millis() as libc::c_int) };
        loop {
            // SAFETY: reading into an array of plain-old-data events.
            let n = unsafe { libc::read(fd, events.as_mut_ptr().cast(), std::mem::size_of_val(&events)) };
            if n <= 0 {
                break;
            }
            let now = Instant::now();
            for ev in &events[..n as usize / EV_SIZE] {
                match (ev.type_, ev.code) {
                    (EV_UINPUT, UI_FF_UPLOAD) => {
                        let mut up = FfUpload { request_id: ev.value as u32, ..FfUpload::default() };
                        if uinput::ioctl_mut(&file, uinput::UI_BEGIN_FF_UPLOAD, &mut up).is_ok() {
                            if up.effect.type_ == FF_RUMBLE {
                                let e = &up.effect;
                                ff.upload(e.id, e.strong(), e.weak(), e.replay_length);
                                up.retval = 0;
                            } else {
                                up.retval = -libc::EINVAL;
                            }
                            let _ = uinput::ioctl_ptr(&file, uinput::UI_END_FF_UPLOAD, &up);
                        }
                    }
                    (EV_UINPUT, UI_FF_ERASE) => {
                        let mut er = FfErase { request_id: ev.value as u32, ..FfErase::default() };
                        if uinput::ioctl_mut(&file, uinput::UI_BEGIN_FF_ERASE, &mut er).is_ok() {
                            ff.erase(er.effect_id as i16);
                            er.retval = 0;
                            let _ = uinput::ioctl_ptr(&file, uinput::UI_END_FF_ERASE, &er);
                        }
                    }
                    // Effect ids are 0..FF_EFFECTS_MAX; FF_GAIN and the
                    // autocenter codes sit far above them and are ignored.
                    (EV_FF, id) if u32::from(id) < FF_EFFECTS_MAX => ff.play(id as i16, ev.value, now),
                    _ => {}
                }
            }
        }
        ff.expire(Instant::now());
        let out = ff.output();
        if out != sent {
            if changes == 0 {
                println!("📳 uinput: a game is rumbling controller #{pad} — relaying it to the client");
            }
            changes += 1;
            sent = out;
            emit_rumble(Rumble { pad, low: out.0, high: out.1 });
        }
    }
    if sent != (0, 0) {
        emit_rumble(Rumble { pad, low: 0, high: 0 });
    }
    if changes > 0 {
        println!("📳 uinput: controller #{pad} relayed {changes} rumble change(s) while plugged");
    }
}

// ── The pads ─────────────────────────────────────────────────────────────────

struct Pad {
    device: Device,
    stop: Arc<AtomicBool>,
    ff_thread: Option<JoinHandle<()>>,
}

impl Pad {
    fn plug(idx: usize) -> io::Result<Self> {
        let device = Device::create_with_id(XBOX360_NAME, XBOX360_ID, &spec())?;
        let stop = Arc::new(AtomicBool::new(false));
        let ff_thread = {
            let file = device.file().try_clone()?;
            let stop = stop.clone();
            std::thread::Builder::new()
                .name(format!("nova-pad{idx}-ff"))
                .spawn(move || ff_loop(idx as u8, file, stop))?
        };
        Ok(Pad { device, stop, ff_thread: Some(ff_thread) })
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        // The rumble thread first: it reports the motors stopping, and must
        // not be left reading a destroyed device.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.ff_thread.take() {
            let _ = t.join();
        }
        // `device` is destroyed after this (UI_DEV_DESTROY on drop).
    }
}

static PADS: Mutex<[Option<Pad>; MAX_PADS]> = Mutex::new([None, None, None, None]);
/// Set once creating a pad has failed, so a box without /dev/uinput access
/// logs one line, not one per packet.
static UNAVAILABLE: AtomicBool = AtomicBool::new(false);

/// Plug, unplug and drive the pads from one multi-controller packet (after
/// controller mouse mode has had first refusal).
pub fn apply(input: ControllerInput) {
    let idx = usize::from(input.controller_number);
    if idx >= MAX_PADS {
        return;
    }
    let want = input.active_gamepad_mask & (1 << idx) != 0;
    let mut pads = PADS.lock().unwrap_or_else(|e| e.into_inner());
    if !want {
        if pads[idx].take().is_some() {
            println!("🎮 uinput: unplugged virtual Xbox 360 controller #{idx}");
        }
        return;
    }
    if pads[idx].is_none() {
        if UNAVAILABLE.load(Ordering::Relaxed) {
            return;
        }
        match Pad::plug(idx) {
            Ok(pad) => {
                let node = pad.device.sysname().unwrap_or_default();
                println!("🎮 uinput: plugged in virtual Xbox 360 controller #{idx} ({node})");
                pads[idx] = Some(pad);
            }
            Err(e) => {
                UNAVAILABLE.store(true, Ordering::Relaxed);
                println!(
                    "❌ uinput: cannot create a virtual gamepad ({e}) — controllers are OFF. \
                     Install packaging/linux/60-nova-uinput.rules (nova-setup.sh does), \
                     make sure the uinput module is loaded, then restart Nova."
                );
                return;
            }
        }
    }
    if let Some(pad) = pads[idx].as_mut() {
        if let Err(e) = pad.device.emit(&state_events(&input)) {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                println!("⚠️  uinput: controller #{idx} update failed: {e} (logged once)");
            }
        }
    }
}

/// Unplug every pad (the session ended: a pad left plugged would hold its
/// last state — a held button, a tilted stick — in whatever game is running).
pub fn unplug_all() {
    let mut pads = PADS.lock().unwrap_or_else(|e| e.into_inner());
    let n = pads.iter_mut().filter_map(Option::take).count();
    if n > 0 {
        println!("🎮 uinput: unplugged {n} virtual controller(s) — session ended");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(buttons: u16) -> ControllerInput {
        ControllerInput {
            controller_number: 0,
            active_gamepad_mask: 1,
            button_flags: buttons,
            left_trigger: 0,
            right_trigger: 0,
            left_stick_x: 0,
            left_stick_y: 0,
            right_stick_x: 0,
            right_stick_y: 0,
        }
    }

    /// NV_MULTI_CONTROLLER_PACKET, as a Moonlight client sends it.
    fn packet(i: &ControllerInput) -> Vec<u8> {
        let mut p = vec![0u8; 34];
        p[0..4].copy_from_slice(&30u32.to_be_bytes());
        p[4..8].copy_from_slice(&0x0Cu32.to_le_bytes());
        p[8..10].copy_from_slice(&0x1Ai16.to_le_bytes());
        p[10..12].copy_from_slice(&i16::from(i.controller_number).to_le_bytes());
        p[12..14].copy_from_slice(&i.active_gamepad_mask.to_le_bytes());
        p[14..16].copy_from_slice(&0x14i16.to_le_bytes());
        p[16..18].copy_from_slice(&i.button_flags.to_le_bytes());
        p[18] = i.left_trigger;
        p[19] = i.right_trigger;
        p[20..22].copy_from_slice(&i.left_stick_x.to_le_bytes());
        p[22..24].copy_from_slice(&i.left_stick_y.to_le_bytes());
        p[24..26].copy_from_slice(&i.right_stick_x.to_le_bytes());
        p[26..28].copy_from_slice(&i.right_stick_y.to_le_bytes());
        p[28..30].copy_from_slice(&0x9Ci16.to_le_bytes());
        p
    }

    #[test]
    fn a_moonlight_pad_packet_parses_to_what_was_sent() {
        let mut i = input(0x8000 | DPAD_DOWN);
        i.controller_number = 2;
        i.active_gamepad_mask = 0b101;
        i.right_stick_x = -7;
        i.left_trigger = 9;
        let got = crate::input_types::parse_multi_controller(&packet(&i)).expect("parses");
        assert_eq!(format!("{got:?}"), format!("{i:?}"));
    }

    fn value(ev: &[(u16, u16, i32)], type_: u16, code: u16) -> i32 {
        ev.iter().find(|e| e.0 == type_ && e.1 == code).map(|e| e.2).expect("event present")
    }

    #[test]
    fn buttons_map_to_xpads_codes() {
        let ev = state_events(&input(0x1000 | 0x0400 | 0x0020 | 0x0080));
        assert_eq!(value(&ev, EV_KEY, BTN_A), 1);
        assert_eq!(value(&ev, EV_KEY, BTN_MODE), 1);
        assert_eq!(value(&ev, EV_KEY, BTN_SELECT), 1);
        assert_eq!(value(&ev, EV_KEY, BTN_THUMBR), 1);
        assert_eq!(value(&ev, EV_KEY, BTN_B), 0);
        assert_eq!(value(&ev, EV_KEY, BTN_START), 0);
        // Every declared button is reported in every frame.
        assert_eq!(ev.iter().filter(|e| e.0 == EV_KEY).count(), spec().keys.len());
    }

    #[test]
    fn y_axes_are_inverted_the_way_xpad_inverts_them() {
        let mut i = input(0);
        i.left_stick_y = 32767; // XInput: fully up
        i.right_stick_y = -32768; // fully down
        i.left_stick_x = -1234;
        i.left_trigger = 200;
        let ev = state_events(&i);
        assert_eq!(value(&ev, EV_ABS, ABS_Y), -32768); // evdev: fully up
        assert_eq!(value(&ev, EV_ABS, ABS_RY), 32767);
        assert_eq!(value(&ev, EV_ABS, ABS_X), -1234);
        assert_eq!(value(&ev, EV_ABS, ABS_Z), 200);
        assert_eq!(value(&ev, EV_ABS, ABS_RZ), 0);
    }

    #[test]
    fn the_dpad_is_a_hat() {
        let ev = state_events(&input(DPAD_UP | DPAD_RIGHT));
        assert_eq!(value(&ev, EV_ABS, ABS_HAT0X), 1);
        assert_eq!(value(&ev, EV_ABS, ABS_HAT0Y), -1);
        let ev = state_events(&input(DPAD_DOWN | DPAD_LEFT));
        assert_eq!(value(&ev, EV_ABS, ABS_HAT0X), -1);
        assert_eq!(value(&ev, EV_ABS, ABS_HAT0Y), 1);
    }

    #[test]
    fn rumble_effects_play_update_add_up_and_expire() {
        let t0 = Instant::now();
        let mut ff = FfState::default();
        ff.upload(0, 0x8000, 0x1000, 0);
        assert_eq!(ff.output(), (0, 0), "uploaded is not playing");
        ff.play(0, 1, t0);
        assert_eq!(ff.output(), (0x8000, 0x1000));
        ff.upload(0, 0xFFFF, 0x1000, 0); // SDL changes speed by re-uploading
        assert_eq!(ff.output(), (0xFFFF, 0x1000));
        ff.upload(1, 0x0100, 0xF000, 100);
        ff.play(1, 1, t0);
        assert_eq!(ff.output(), (0xFFFF, 0xFFFF), "saturates");
        assert_eq!(ff.next_end(), Some(t0 + Duration::from_millis(100)));
        ff.expire(t0 + Duration::from_millis(101));
        assert_eq!(ff.output(), (0xFFFF, 0x1000), "the timed one ended");
        ff.play(0, 0, t0);
        assert_eq!(ff.output(), (0, 0));
        ff.play(7, 1, t0); // never uploaded
        assert_eq!(ff.output(), (0, 0));
        ff.play(0, 1, t0);
        ff.erase(0);
        assert_eq!(ff.output(), (0, 0), "erasing stops it");
    }

    // ── Live: real uinput devices, read back through evdev ──────────────────
    //
    // `cargo test … uinput -- --ignored` (CI runs it as root). Where the event
    // node cannot be opened the evdev half is skipped unless
    // NOVA_REQUIRE_EVDEV=1, which CI sets.

    const fn eioc(dir: u64, nr: u64, size: u64) -> u64 {
        (dir << 30) | (size << 16) | ((b'E' as u64) << 8) | nr
    }
    const EVIOCGID: u64 = eioc(2, 0x02, 8);
    const EVIOCSFF: u64 = eioc(1, 0x80, std::mem::size_of::<uinput::FfEffect>() as u64);
    const EVIOCRMFF: u64 = eioc(1, 0x81, 4);
    const fn eviocgkey(len: u64) -> u64 {
        eioc(2, 0x18, len)
    }
    const fn eviocgbit(ev: u64, len: u64) -> u64 {
        eioc(2, 0x20 + ev, len)
    }
    const fn eviocgabs(abs: u64) -> u64 {
        eioc(2, 0x40 + abs, std::mem::size_of::<AbsInfo>() as u64)
    }

    fn require_evdev() -> bool {
        std::env::var_os("NOVA_REQUIRE_EVDEV").is_some()
    }

    /// The `/dev/input/event*` node of pad `idx`, opened read-write.
    fn open_event_node(idx: usize) -> Option<(File, String)> {
        let sys = PADS.lock().unwrap()[idx].as_ref().expect("pad plugged").device.sysname().expect("sysname");
        for _ in 0..40 {
            let dir = format!("/sys/devices/virtual/input/{sys}");
            let event = std::fs::read_dir(&dir).ok().and_then(|d| {
                d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).find(|n| n.starts_with("event"))
            });
            if let Some(event) = event {
                let node = format!("/dev/input/{event}");
                match std::fs::OpenOptions::new().read(true).write(true).open(&node) {
                    Ok(f) => return Some((f, node)),
                    Err(e) if require_evdev() && e.kind() != io::ErrorKind::NotFound => panic!("{node}: {e}"),
                    Err(_) => {}
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!require_evdev(), "pad #{idx}'s event node never appeared");
        println!("ℹ️  no readable event node for pad #{idx} — evdev checks skipped");
        None
    }

    fn ioctl_buf(f: &File, req: u64, buf: &mut [u8]) {
        // SAFETY: the request's size matches the buffer.
        assert!(unsafe { libc::ioctl(f.as_raw_fd(), req as _, buf.as_mut_ptr()) } >= 0, "{}", io::Error::last_os_error());
    }

    fn has_bit(bits: &[u8], n: u16) -> bool {
        bits[usize::from(n) / 8] & (1 << (n % 8)) != 0
    }

    #[test]
    #[ignore = "needs write access to /dev/uinput"]
    fn uinput_pad_reads_back_as_an_xbox_360_pad() {
        let mut i = input(0x1000 | DPAD_LEFT);
        i.left_stick_y = 2000;
        i.right_trigger = 77;
        // The whole input path: packet → parser → mouse mode's first refusal → pad.
        crate::input::handle_input_packet(&packet(&i));
        assert!(PADS.lock().unwrap()[0].is_some(), "pad #0 was not created");
        if let Some((f, node)) = open_event_node(0) {
            let mut id = [0u8; 8];
            ioctl_buf(&f, EVIOCGID, &mut id);
            let word = |k: usize| u16::from_ne_bytes([id[2 * k], id[2 * k + 1]]);
            assert_eq!((word(0), word(1), word(2), word(3)), (0x03, 0x045e, 0x028e, 0x0110));

            let mut keys = [0u8; 96];
            ioctl_buf(&f, eviocgbit(u64::from(EV_KEY), 96), &mut keys);
            for (_, code) in BUTTONS {
                assert!(has_bit(&keys, code), "button 0x{code:x} not declared");
            }
            let mut ff = [0u8; 16];
            ioctl_buf(&f, eviocgbit(u64::from(EV_FF), 16), &mut ff);
            assert!(has_bit(&ff, FF_RUMBLE), "FF_RUMBLE not declared");

            // The current state, as a game would read it.
            let mut held = [0u8; 96];
            ioctl_buf(&f, eviocgkey(96), &mut held);
            assert!(has_bit(&held, BTN_A) && !has_bit(&held, BTN_B));
            let abs = |code: u16| {
                let mut info = AbsInfo::default();
                // SAFETY: the request's size is AbsInfo's.
                assert!(unsafe { libc::ioctl(f.as_raw_fd(), eviocgabs(u64::from(code)) as _, &mut info) } >= 0);
                info
            };
            assert_eq!(abs(ABS_Y).value, -2001);
            assert_eq!((abs(ABS_Y).minimum, abs(ABS_Y).maximum), (-32768, 32767));
            assert_eq!(abs(ABS_RZ).value, 77);
            assert_eq!(abs(ABS_HAT0X).value, -1);

            apply(input(0));
            ioctl_buf(&f, eviocgkey(96), &mut held);
            assert!(!has_bit(&held, BTN_A), "release reached the device");

            // udev's verdict, which decides whether the session's games may open it.
            if require_evdev() {
                let mut joystick = false;
                for _ in 0..40 {
                    let out = std::process::Command::new("udevadm")
                        .args(["info", "--query=property", "--name", &node])
                        .output()
                        .expect("udevadm");
                    if String::from_utf8_lossy(&out.stdout).lines().any(|l| l == "ID_INPUT_JOYSTICK=1") {
                        joystick = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                assert!(joystick, "udev does not call {node} a joystick");
            }
            println!("✅ {node}: an Xbox 360 pad, state read back");
        }
        let mut gone = input(0);
        gone.active_gamepad_mask = 0;
        apply(gone);
        assert!(PADS.lock().unwrap()[0].is_none(), "pad #0 was not unplugged");
    }

    #[test]
    #[ignore = "needs write access to /dev/uinput"]
    fn uinput_pad_rumble_reaches_the_sink() {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        set_rumble_sink(move |r| {
            if r.pad == 1 {
                let _ = tx.lock().unwrap().send(r);
            }
        });
        let mut i = input(0);
        i.controller_number = 1;
        i.active_gamepad_mask = 0b10;
        apply(i);
        let Some((f, node)) = open_event_node(1) else { return };
        let next = || rx.recv_timeout(Duration::from_secs(2)).expect("no rumble reached the sink");

        // Upload as a game does (the kernel picks the id), then play it.
        let mut effect = uinput::FfEffect::rumble(-1, 0x8000, 0x4000, 0);
        // SAFETY: the request's size is FfEffect's; the kernel writes the id back.
        assert!(unsafe { libc::ioctl(f.as_raw_fd(), EVIOCSFF as _, &mut effect) } >= 0, "{}", io::Error::last_os_error());
        let play = |id: i16, on: i32| {
            let ev = libc::input_event {
                time: libc::timeval { tv_sec: 0, tv_usec: 0 },
                type_: EV_FF,
                code: id as u16,
                value: on,
            };
            // SAFETY: one plain-old-data event.
            let n = unsafe { libc::write(f.as_raw_fd(), (&ev as *const libc::input_event).cast(), std::mem::size_of_val(&ev)) };
            assert_eq!(n as usize, std::mem::size_of_val(&ev));
        };
        play(effect.id, 1);
        assert_eq!(next(), Rumble { pad: 1, low: 0x8000, high: 0x4000 });

        // SDL's way of changing speed: re-upload the same id while it plays.
        let mut faster = uinput::FfEffect::rumble(effect.id, 0xFFFF, 0x4000, 0);
        // SAFETY: as above.
        assert!(unsafe { libc::ioctl(f.as_raw_fd(), EVIOCSFF as _, &mut faster) } >= 0);
        assert_eq!(next(), Rumble { pad: 1, low: 0xFFFF, high: 0x4000 });
        play(effect.id, 0);
        assert_eq!(next(), Rumble { pad: 1, low: 0, high: 0 });

        // A timed effect stops by itself.
        let mut short = uinput::FfEffect::rumble(-1, 0x2000, 0x2000, 120);
        // SAFETY: as above.
        assert!(unsafe { libc::ioctl(f.as_raw_fd(), EVIOCSFF as _, &mut short) } >= 0);
        play(short.id, 1);
        assert_eq!(next(), Rumble { pad: 1, low: 0x2000, high: 0x2000 });
        assert_eq!(next(), Rumble { pad: 1, low: 0, high: 0 });

        for id in [effect.id, short.id] {
            // SAFETY: EVIOCRMFF takes the id by value.
            assert!(unsafe { libc::ioctl(f.as_raw_fd(), EVIOCRMFF as _, libc::c_int::from(id)) } >= 0);
        }
        drop(f);
        i.active_gamepad_mask = 0;
        apply(i);
        println!("✅ {node}: rumble uploaded, played, updated, timed out and erased");
    }
}
