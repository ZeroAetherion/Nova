//! Virtual input devices through `/dev/uinput`, with raw ioctls (no crate).
//!
//! Three devices, each one thing to udev and libinput so every compositor
//! classifies them without help:
//! - **keyboard** — every key in [`super::keymap`];
//! - **mouse** — relative motion, wheel (hi-res too) and five buttons;
//! - **absolute pointer** — `ABS_X`/`ABS_Y` over 0..=65535 plus buttons and no
//!   touch or tool bits, the shape of QEMU's and VMware's USB tablets, which
//!   udev calls a mouse and libinput maps over the screen.
//!
//! uinput is kernel-level, so it reaches the greeter and the lock screen as
//! well as the session — no equivalent of the Windows SYSTEM input helper.
//! `/dev/uinput` is root-only by default; `packaging/linux/60-nova-uinput.rules`
//! grants it to the logged-in user (the rule Steam and Sunshine install).

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0;

pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;

pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
pub const BTN_SIDE: u16 = 0x113;
pub const BTN_EXTRA: u16 = 0x114;
const BUTTONS: [u16; 5] = [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE, BTN_SIDE, BTN_EXTRA];

/// The absolute pointer's range on both axes.
pub const ABS_MAX: i32 = 65535;

const BUS_VIRTUAL: u16 = 0x06;
const NOVA_VENDOR: u16 = 0x4E56; // "NV"

// ioctl numbers: _IOC(dir, 'U', nr, size) = dir<<30 | size<<16 | 'U'<<8 | nr.
const fn iow(nr: u64, size: u64) -> u64 {
    (1 << 30) | (size << 16) | ((b'U' as u64) << 8) | nr
}
const UI_DEV_CREATE: u64 = (b'U' as u64) << 8 | 1;
const UI_DEV_DESTROY: u64 = (b'U' as u64) << 8 | 2;
const UI_DEV_SETUP: u64 = iow(3, std::mem::size_of::<UinputSetup>() as u64);
const UI_ABS_SETUP: u64 = iow(4, std::mem::size_of::<UinputAbsSetup>() as u64);
const UI_SET_EVBIT: u64 = iow(100, 4);
const UI_SET_KEYBIT: u64 = iow(101, 4);
const UI_SET_RELBIT: u64 = iow(102, 4);
const UI_SET_ABSBIT: u64 = iow(103, 4);

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

/// `struct uinput_setup`.
#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

/// `struct input_absinfo`.
#[repr(C)]
#[derive(Default)]
struct AbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

/// `struct uinput_abs_setup`.
#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: AbsInfo,
}

const _: () = assert!(std::mem::size_of::<UinputSetup>() == 92);
const _: () = assert!(std::mem::size_of::<UinputAbsSetup>() == 28);

/// One live uinput device; destroyed on drop.
pub struct Device {
    file: File,
}

fn ioctl_int(file: &File, req: u64, arg: libc::c_int) -> io::Result<()> {
    // SAFETY: the request takes an int argument by value.
    if unsafe { libc::ioctl(file.as_raw_fd(), req as _, arg) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn ioctl_ptr<T>(file: &File, req: u64, arg: &T) -> io::Result<()> {
    // SAFETY: the request's size field was built from size_of::<T>().
    if unsafe { libc::ioctl(file.as_raw_fd(), req as _, arg as *const T) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// What a device declares before it is created.
#[derive(Default)]
pub struct Spec {
    pub keys: Vec<u16>,
    pub rels: Vec<u16>,
    pub abs: bool,
}

impl Spec {
    pub fn keyboard() -> Self {
        Spec { keys: super::keymap::all_keys(), ..Spec::default() }
    }

    pub fn mouse() -> Self {
        Spec {
            keys: BUTTONS.to_vec(),
            rels: vec![REL_X, REL_Y, REL_WHEEL, REL_HWHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES],
            abs: false,
        }
    }

    pub fn absolute_pointer() -> Self {
        Spec { keys: BUTTONS.to_vec(), rels: Vec::new(), abs: true }
    }
}

impl Device {
    pub fn create(name: &'static str, product: u16, spec: &Spec) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open("/dev/uinput")?;
        if !spec.keys.is_empty() {
            ioctl_int(&file, UI_SET_EVBIT, EV_KEY.into())?;
            for &k in &spec.keys {
                ioctl_int(&file, UI_SET_KEYBIT, k.into())?;
            }
        }
        if !spec.rels.is_empty() {
            ioctl_int(&file, UI_SET_EVBIT, EV_REL.into())?;
            for &r in &spec.rels {
                ioctl_int(&file, UI_SET_RELBIT, r.into())?;
            }
        }
        if spec.abs {
            ioctl_int(&file, UI_SET_EVBIT, EV_ABS.into())?;
            for axis in [ABS_X, ABS_Y] {
                ioctl_int(&file, UI_SET_ABSBIT, axis.into())?;
                let setup = UinputAbsSetup {
                    code: axis,
                    absinfo: AbsInfo { maximum: ABS_MAX, ..AbsInfo::default() },
                };
                ioctl_ptr(&file, UI_ABS_SETUP, &setup)?;
            }
        }
        let mut setup = UinputSetup {
            id: InputId { bustype: BUS_VIRTUAL, vendor: NOVA_VENDOR, product, version: 1 },
            name: [0; 80],
            ff_effects_max: 0,
        };
        let n = name.len().min(79);
        setup.name[..n].copy_from_slice(&name.as_bytes()[..n]);
        ioctl_ptr(&file, UI_DEV_SETUP, &setup)?;
        // SAFETY: no argument.
        if unsafe { libc::ioctl(file.as_raw_fd(), UI_DEV_CREATE as _) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Device { file })
    }

    /// Write `events` (type, code, value) followed by one `SYN_REPORT`.
    pub fn emit(&mut self, events: &[(u16, u16, i32)]) -> io::Result<()> {
        let mut buf = Vec::with_capacity((events.len() + 1) * std::mem::size_of::<libc::input_event>());
        for &(type_, code, value) in events.iter().chain(std::iter::once(&(EV_SYN, SYN_REPORT, 0))) {
            let ev = libc::input_event {
                time: libc::timeval { tv_sec: 0, tv_usec: 0 }, // the kernel stamps it
                type_,
                code,
                value,
            };
            // SAFETY: input_event is plain old data.
            buf.extend_from_slice(unsafe {
                std::slice::from_raw_parts((&ev as *const libc::input_event).cast::<u8>(), std::mem::size_of_val(&ev))
            });
        }
        self.file.write_all(&buf)
    }

    pub fn key(&mut self, code: u16, down: bool) -> io::Result<()> {
        self.emit(&[(EV_KEY, code, i32::from(down))])
    }

    pub fn rel(&mut self, axes: &[(u16, i32)]) -> io::Result<()> {
        let ev: Vec<_> = axes.iter().filter(|(_, v)| *v != 0).map(|&(c, v)| (EV_REL, c, v)).collect();
        if ev.is_empty() {
            return Ok(());
        }
        self.emit(&ev)
    }

    pub fn abs(&mut self, x: i32, y: i32) -> io::Result<()> {
        self.emit(&[(EV_ABS, ABS_X, x.clamp(0, ABS_MAX)), (EV_ABS, ABS_Y, y.clamp(0, ABS_MAX))])
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: no argument; the fd closes with `file` afterwards.
        unsafe { libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY as _) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ioctl numbers are the kernel's (linux/uinput.h), fixed ABI.
    #[test]
    fn ioctl_numbers_match_the_kernel_headers() {
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_DEV_DESTROY, 0x5502);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_ABS_SETUP, 0x401c_5504);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(UI_SET_KEYBIT, 0x4004_5565);
        assert_eq!(UI_SET_RELBIT, 0x4004_5566);
        assert_eq!(UI_SET_ABSBIT, 0x4004_5567);
    }

    /// Creates real devices when /dev/uinput is writable (CI runs this under
    /// sudo); elsewhere it only checks that the failure is an error value.
    #[test]
    #[ignore = "needs write access to /dev/uinput"]
    fn devices_are_created_and_accept_events() {
        let mut kbd = Device::create("Nova test keyboard", 0xF001, &Spec::keyboard()).expect("keyboard");
        kbd.key(30, true).unwrap();
        kbd.key(30, false).unwrap();
        let mut mouse = Device::create("Nova test mouse", 0xF002, &Spec::mouse()).expect("mouse");
        mouse.rel(&[(REL_X, 5), (REL_Y, -3)]).unwrap();
        mouse.key(BTN_LEFT, true).unwrap();
        mouse.key(BTN_LEFT, false).unwrap();
        let mut abs = Device::create("Nova test pointer", 0xF003, &Spec::absolute_pointer()).expect("pointer");
        abs.abs(ABS_MAX / 2, ABS_MAX / 2).unwrap();
    }
}
