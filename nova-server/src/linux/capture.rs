//! Screen frames from a portal ScreenCast node, over PipeWire.
//!
//! One thread per capture runs a PipeWire main loop connected through the
//! portal's restricted socket ([`super::portal::ScreenCast::open_pipewire_remote`]).
//! It offers two formats, in order of preference:
//! 1. **DMA-BUF**, 32-bit RGB, with the modifiers (buffer layouts) the
//!    encoder's GPU imports — a [`DmabufOffer`]. The frame never leaves the
//!    GPU.
//!    - VA-API offers `LINEAR` only: `libnova_vaapi.so` imports it as a VA
//!      surface, and LINEAR is the one layout every driver both exports and
//!      imports.
//!    - NVENC offers what EGL on the NVIDIA GPU reports
//!      ([`super::nvenc::dmabuf_modifiers`]): NVIDIA's tiled "block-linear"
//!      layouts, the ones an NVIDIA-rendered desktop is actually in. Offering
//!      LINEAR alone there leaves the compositor nothing it can produce.
//!      Several modifiers go out as one `DONT_FIXATE` choice, so the
//!      compositor picks the one it can allocate (PipeWire's DMA-BUF
//!      negotiation; the producer fixates).
//! 2. **Shared memory** (MemFd / MemPtr), the same formats: copied once into
//!    a buffer here, uploaded by the encoder. ALWAYS offered after the
//!    DMA-BUF formats, so negotiation can fall back instead of ending with
//!    "no more output formats".
//!
//! A buffer the encoder then cannot import (another GPU's memory, a layout
//! the driver advertised and refused) is dropped from the offer with
//! [`Capture::drop_modifier`], which renegotiates; with no modifier left the
//! stream is shared memory. `NOVA_CAPTURE_SHM=1` skips DMA-BUF entirely.
//!
//! **Buffer ownership.** A DMA-BUF frame is the compositor's buffer, so it is
//! held (not re-queued) for as long as anyone holds its [`Frame`]: the newest
//! frame waiting in [`Capture::latest`], and whatever the encoder is
//! converting. Dropping the last `Arc<Frame>` sends a release message to the
//! PipeWire thread, which re-queues the buffer. At most two buffers are held,
//! so a compositor with three or more never stalls. Shared-memory frames are
//! copied and re-queued at once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use pipewire as pw;
use pw::spa;
use pw::spa::pod::{ChoiceValue, Object, Pod, Property, PropertyFlags, Value};
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};
use pw::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::param::ParamType;

/// `DRM_FORMAT_MOD_LINEAR`.
pub const MOD_LINEAR: u64 = 0;

const fn fourcc(s: &[u8; 4]) -> u32 {
    (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}

/// SPA's byte-order names to DRM's (which name the little-endian word).
pub fn drm_fourcc(format: VideoFormat) -> Option<u32> {
    Some(match format {
        VideoFormat::BGRx => fourcc(b"XR24"), // DRM_FORMAT_XRGB8888
        VideoFormat::BGRA => fourcc(b"AR24"), // DRM_FORMAT_ARGB8888
        VideoFormat::RGBx => fourcc(b"XB24"), // DRM_FORMAT_XBGR8888
        VideoFormat::RGBA => fourcc(b"AB24"), // DRM_FORMAT_ABGR8888
        VideoFormat::xRGB_210LE => fourcc(b"XR30"), // DRM_FORMAT_XRGB2101010
        VideoFormat::ARGB_210LE => fourcc(b"AR30"), // DRM_FORMAT_ARGB2101010
        VideoFormat::xBGR_210LE => fourcc(b"XB30"), // DRM_FORMAT_XBGR2101010
        VideoFormat::ABGR_210LE => fourcc(b"AB30"), // DRM_FORMAT_ABGR2101010
        _ => return None,
    })
}

pub const FORMATS: [VideoFormat; 4] = [VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBx, VideoFormat::RGBA];

/// 2:10:10:10, offered AFTER the 8-bit formats and only to an encoder that
/// takes them (NVENC): the format an HDR desktop's capture comes in. Its
/// colorimetry decides whether a frame is HDR ([`Frame::hdr`]).
pub const FORMATS_10BIT: [VideoFormat; 4] =
    [VideoFormat::xRGB_210LE, VideoFormat::ARGB_210LE, VideoFormat::xBGR_210LE, VideoFormat::ABGR_210LE];

/// The DMA-BUF formats to offer, each with the modifiers the encoder imports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DmabufOffer {
    pub formats: Vec<(VideoFormat, Vec<u64>)>,
}

impl DmabufOffer {
    /// Every format, LINEAR only (VA-API).
    pub fn linear() -> Self {
        DmabufOffer { formats: FORMATS.iter().map(|f| (*f, vec![MOD_LINEAR])).collect() }
    }

    /// Ask `modifiers_for(drm fourcc)` per format (with `ten_bit`, the
    /// 10-bit ones too, after); formats with none are left out. `None` when
    /// nothing is importable.
    pub fn query(modifiers_for: impl Fn(u32) -> Vec<u64>, ten_bit: bool) -> Option<Self> {
        let ten: &[VideoFormat] = if ten_bit { &FORMATS_10BIT } else { &[] };
        let formats: Vec<_> = FORMATS
            .iter()
            .chain(ten)
            .filter_map(|f| {
                let mods = modifiers_for(drm_fourcc(*f)?);
                (!mods.is_empty()).then_some((*f, mods))
            })
            .collect();
        (!formats.is_empty()).then_some(DmabufOffer { formats })
    }

    /// Remove `modifier` everywhere. True when it was offered.
    pub fn remove(&mut self, modifier: u64) -> bool {
        let mut found = false;
        for (_, mods) in &mut self.formats {
            let before = mods.len();
            mods.retain(|m| *m != modifier);
            found |= mods.len() != before;
        }
        self.formats.retain(|(_, mods)| !mods.is_empty());
        found
    }

    pub fn is_empty(&self) -> bool {
        self.formats.is_empty()
    }

    /// Formats sharing one modifier list, so each list is one EnumFormat.
    fn groups(&self) -> Vec<(Vec<VideoFormat>, Vec<u64>)> {
        let mut out: Vec<(Vec<VideoFormat>, Vec<u64>)> = vec![];
        for (f, mods) in &self.formats {
            match out.iter_mut().find(|(_, m)| m == mods) {
                Some((fs, _)) => fs.push(*f),
                None => out.push((vec![*f], mods.clone())),
            }
        }
        out
    }
}

/// One captured picture.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc of the pixels (always a 32-bit RGB layout).
    pub fourcc: u32,
    /// Increases by one per frame the compositor delivered.
    pub seq: u64,
    /// The pixels are BT.2020 PQ (a 10-bit format whose negotiated
    /// colorimetry says so): an HDR desktop.
    pub hdr: bool,
    pub data: FrameData,
    release: Option<(pw::channel::Sender<Msg>, usize, u64)>,
}

pub enum FrameData {
    /// Planes as (fd, offset, pitch), fds duplicated for this frame.
    Dmabuf { modifier: u64, planes: Vec<(OwnedFd, u32, u32)> },
    Shm { bytes: Vec<u8>, stride: u32 },
}

impl Drop for Frame {
    fn drop(&mut self) {
        if let Some((tx, ptr, generation)) = self.release.take() {
            let _ = tx.send(Msg::Release(ptr, generation));
        }
    }
}

enum Msg {
    Release(usize, u64),
    /// The encoder could not import this layout: stop offering it.
    DropModifier(u64),
    Quit,
}

/// What the capture thread publishes.
#[derive(Default)]
struct Shared {
    latest: Mutex<Option<Arc<Frame>>>,
    failed: Mutex<Option<String>>,
}

/// A running capture. Stops (and joins its thread) on drop.
pub struct Capture {
    shared: Arc<Shared>,
    tx: pw::channel::Sender<Msg>,
    thread: Option<JoinHandle<()>>,
    dropped: Mutex<Vec<u64>>,
}

impl Capture {
    /// Start streaming node `node_id` through the portal socket `remote`.
    /// `dmabuf = None` offers shared memory only; `ten_bit` adds the 10-bit
    /// formats to the shared-memory offer.
    pub fn start(remote: OwnedFd, node_id: u32, dmabuf: Option<DmabufOffer>, ten_bit: bool) -> Result<Self, String> {
        let dmabuf = if std::env::var_os("NOVA_CAPTURE_SHM").is_some_and(|v| v == "1") {
            println!("📺 Capture: NOVA_CAPTURE_SHM=1 — shared memory only");
            None
        } else {
            dmabuf
        };
        let shared = Arc::new(Shared::default());
        let (tx, rx) = pw::channel::channel::<Msg>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = {
            let shared = shared.clone();
            let release_tx = tx.clone();
            std::thread::Builder::new()
                .name("nova-pw-video".into())
                .spawn(move || {
                    if let Err(e) = run(remote, node_id, dmabuf, ten_bit, shared.clone(), rx, release_tx, &ready_tx) {
                        let _ = ready_tx.send(Err(e.clone()));
                        *shared.failed.lock().unwrap() = Some(e);
                    }
                })
                .map_err(|e| e.to_string())?
        };
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Capture { shared, tx, thread: Some(thread), dropped: Mutex::new(vec![]) }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                let _ = tx.send(Msg::Quit);
                Err("the PipeWire capture thread did not start".into())
            }
        }
    }

    /// The newest frame (shared; compare `seq` to tell whether it is new).
    pub fn latest(&self) -> Option<Arc<Frame>> {
        self.shared.latest.lock().unwrap().clone()
    }

    /// The encoder cannot import buffers with `modifier`: renegotiate without
    /// it (once per modifier; shared memory when none is left).
    pub fn drop_modifier(&self, modifier: u64) {
        let mut dropped = self.dropped.lock().unwrap();
        if dropped.contains(&modifier) {
            return;
        }
        dropped.push(modifier);
        let _ = self.tx.send(Msg::DropModifier(modifier));
    }

    /// Why the stream stopped, if it has.
    pub fn failure(&self) -> Option<String> {
        self.shared.failed.lock().unwrap().clone()
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Frames still held elsewhere send their releases to a loop that is
        // gone: harmless, the channel just drops them.
        self.shared.latest.lock().unwrap().take();
        let _ = self.tx.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct StreamState {
    info: Option<VideoInfoRaw>,
    dmabuf: bool,
    shared: Arc<Shared>,
    release_tx: pw::channel::Sender<Msg>,
    /// Buffers we have dequeued and not re-queued: address → generation.
    /// Shared with the release handler, on the same thread.
    held: Rc<RefCell<HashMap<usize, u64>>>,
    generation: u64,
    seq: u64,
    /// The last negotiated (size, format, DMA-BUF, modifier), logged on change.
    logged_format: Option<(u32, u32, u32, bool, u64, bool)>,
}

fn serialize(obj: Object) -> Result<Vec<u8>, String> {
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .map(|(c, _)| c.into_inner())
        .map_err(|e| format!("{e:?}"))
}

fn prop(key: FormatProperties, value: Value) -> Property {
    Property { key: key.as_raw(), flags: PropertyFlags::empty(), value }
}

/// An EnumFormat for raw RGB video in `formats`. With modifiers it is a
/// DMA-BUF format: one modifier is a plain mandatory value, several are a
/// `DONT_FIXATE` choice for the producer to fixate.
fn enum_format(formats: &[VideoFormat], modifiers: Option<&[u64]>) -> Result<Vec<u8>, String> {
    let formats: Vec<Id> = formats.iter().map(|f| Id(f.as_raw())).collect();
    let mut properties = vec![
        prop(FormatProperties::MediaType, Value::Id(Id(MediaType::Video.as_raw()))),
        prop(FormatProperties::MediaSubtype, Value::Id(Id(MediaSubtype::Raw.as_raw()))),
        prop(
            FormatProperties::VideoFormat,
            Value::Choice(ChoiceValue::Id(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum { default: formats[0], alternatives: formats.clone() },
            ))),
        ),
        prop(
            FormatProperties::VideoSize,
            Value::Choice(ChoiceValue::Rectangle(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: Rectangle { width: 1920, height: 1080 },
                    min: Rectangle { width: 1, height: 1 },
                    max: Rectangle { width: 8192, height: 8192 },
                },
            ))),
        ),
        prop(
            FormatProperties::VideoFramerate,
            Value::Choice(ChoiceValue::Fraction(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Range {
                    default: Fraction { num: 60, denom: 1 },
                    min: Fraction { num: 0, denom: 1 },
                    max: Fraction { num: 1000, denom: 1 },
                },
            ))),
        ),
    ];
    match modifiers {
        None | Some([]) => {}
        Some([only]) => properties.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY,
            value: Value::Long(*only as i64),
        }),
        Some(many) => properties.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY | PropertyFlags::from_bits_retain(spa::sys::SPA_POD_PROP_FLAG_DONT_FIXATE),
            value: Value::Choice(ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum { default: many[0] as i64, alternatives: many.iter().map(|m| *m as i64).collect() },
            ))),
        }),
    }
    serialize(Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties })
}

/// Every EnumFormat to offer, best first: the DMA-BUF groups, then shared
/// memory (always, so negotiation has somewhere to fall back to; 8-bit
/// before 10-bit).
fn offered_formats(dmabuf: Option<&DmabufOffer>, ten_bit: bool) -> Result<Vec<Vec<u8>>, String> {
    let mut out = vec![];
    if let Some(offer) = dmabuf {
        for (formats, mods) in offer.groups() {
            out.push(enum_format(&formats, Some(&mods))?);
        }
    }
    let mut shm: Vec<VideoFormat> = FORMATS.to_vec();
    if ten_bit {
        shm.extend(FORMATS_10BIT);
    }
    out.push(enum_format(&shm, None)?);
    Ok(out)
}

/// SPA's `SPA_VIDEO_TRANSFER_SMPTE2084` (PQ) and
/// `SPA_VIDEO_COLOR_PRIMARIES_BT2020`, by value. libspa-sys generates its
/// constants from the system's headers, and PipeWire before 1.2 (Ubuntu
/// 24.04's 1.0, the CI and glibc floor) has no SMPTE2084 entry; SPA's enums
/// only ever append, so the values are the same on every version.
const SPA_TRANSFER_SMPTE2084: u32 = 14;
const SPA_PRIMARIES_BT2020: u32 = 7;

/// Whether a negotiated format is BT.2020 PQ.
fn is_hdr_format(info: &VideoInfoRaw) -> bool {
    super::nvenc::is_ten_bit(drm_fourcc(info.format()).unwrap_or(0))
        && info.transfer_function() as u32 == SPA_TRANSFER_SMPTE2084
        && info.color_primaries() as u32 == SPA_PRIMARIES_BT2020
}

fn as_pods(bytes: &[Vec<u8>]) -> Result<Vec<&Pod>, String> {
    bytes.iter().map(|b| Pod::from_bytes(b).ok_or_else(|| "bad format pod".to_string())).collect()
}

/// The Buffers param: DMA-BUF when a modifier was negotiated, else memory.
fn buffers_param(dmabuf: bool) -> Result<Vec<u8>, String> {
    use spa::sys::{SPA_DATA_DmaBuf, SPA_DATA_MemFd, SPA_DATA_MemPtr, SPA_PARAM_BUFFERS_buffers, SPA_PARAM_BUFFERS_dataType};
    let types = if dmabuf { 1 << SPA_DATA_DmaBuf } else { (1 << SPA_DATA_MemFd) | (1 << SPA_DATA_MemPtr) };
    serialize(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property {
                key: SPA_PARAM_BUFFERS_buffers,
                flags: PropertyFlags::empty(),
                value: Value::Choice(ChoiceValue::Int(Choice(
                    ChoiceFlags::empty(),
                    ChoiceEnum::Range { default: 4, min: 3, max: 16 },
                ))),
            },
            Property { key: SPA_PARAM_BUFFERS_dataType, flags: PropertyFlags::empty(), value: Value::Int(types as i32) },
        ],
    })
}

#[allow(clippy::too_many_arguments)]
fn run(
    remote: OwnedFd,
    node_id: u32,
    dmabuf: Option<DmabufOffer>,
    ten_bit: bool,
    shared: Arc<Shared>,
    rx: pw::channel::Receiver<Msg>,
    release_tx: pw::channel::Sender<Msg>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), String> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("PipeWire main loop: {e}"))?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| format!("PipeWire context: {e}"))?;
    let core = context.connect_fd_rc(remote, None).map_err(|e| format!("PipeWire connect: {e}"))?;
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Video",
        *pw::keys::MEDIA_CATEGORY => "Capture",
        *pw::keys::MEDIA_ROLE => "Screen",
    };
    let stream = pw::stream::StreamRc::new(core, "nova-screen", props).map_err(|e| format!("PipeWire stream: {e}"))?;

    let held: Rc<RefCell<HashMap<usize, u64>>> = Rc::default();
    let state = StreamState {
        info: None,
        dmabuf: false,
        shared: shared.clone(),
        release_tx,
        held: held.clone(),
        generation: 0,
        seq: 0,
        logged_format: None,
    };
    let _listener = stream
        .add_local_listener_with_user_data(state)
        .state_changed(|_, st, old, new| {
            use pw::stream::StreamState as S;
            match &new {
                S::Error(e) => {
                    *st.shared.failed.lock().unwrap() = Some(format!("PipeWire stream error: {e}"));
                }
                S::Unconnected => {
                    if !matches!(old, S::Unconnected) {
                        *st.shared.failed.lock().unwrap() = Some("the screen-cast stream was closed".into());
                    }
                }
                _ => {}
            }
        })
        .param_changed(|stream, st, id, param| {
            let Some(param) = param else { return };
            if id != ParamType::Format.as_raw() {
                return;
            }
            let mut info = VideoInfoRaw::new();
            if info.parse(param).is_err() {
                return;
            }
            // A negotiated modifier means DMA-BUF. The format pod carries the
            // modifier property only on that path.
            st.dmabuf = format_has_modifier(param);
            let size = info.size();
            let summary = (size.width, size.height, info.format().as_raw(), st.dmabuf, info.modifier(), is_hdr_format(&info));
            if st.logged_format != Some(summary) {
                st.logged_format = Some(summary);
                let via = if st.dmabuf {
                    format!("DMA-BUF (zero-copy, modifier 0x{:016x})", info.modifier())
                } else {
                    "shared memory (one copy per frame)".to_string()
                };
                let colour = if is_hdr_format(&info) {
                    " — HDR (BT.2020 PQ)".to_string()
                } else if super::nvenc::is_ten_bit(drm_fourcc(info.format()).unwrap_or(0)) {
                    format!(" — SDR 10-bit (transfer {}, primaries {})", info.transfer_function(), info.color_primaries())
                } else {
                    String::new()
                };
                println!("📺 Capture: {}x{} {:?} via {via}{colour}", size.width, size.height, info.format());
            }
            st.info = Some(info);
            match buffers_param(st.dmabuf) {
                Ok(bytes) => {
                    if let Some(pod) = Pod::from_bytes(&bytes) {
                        let _ = stream.update_params(&mut [pod]);
                    }
                }
                Err(e) => println!("⚠️  Capture: buffers param: {e}"),
            }
        })
        .remove_buffer(|_, st, buf| {
            st.held.borrow_mut().remove(&(buf as usize));
        })
        .process(|stream, st| process(stream, st))
        .register()
        .map_err(|e| format!("PipeWire listener: {e}"))?;

    if let Some(offer) = &dmabuf {
        let mods: usize = offer.formats.iter().map(|(_, m)| m.len()).sum();
        println!("📺 Capture: offering DMA-BUF ({} format(s), {mods} format+modifier pair(s)), then shared memory", offer.formats.len());
    }
    let formats = offered_formats(dmabuf.as_ref(), ten_bit)?;
    let mut params = as_pods(&formats)?;
    let offer = RefCell::new(dmabuf);
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node_id),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params[..],
        )
        .map_err(|e| format!("PipeWire stream connect: {e}"))?;

    let weak_loop = mainloop.downgrade();
    let weak_stream = stream.downgrade();
    let _rx = rx.attach(mainloop.loop_(), move |msg| match msg {
        Msg::Quit => {
            if let Some(l) = weak_loop.upgrade() {
                l.quit();
            }
        }
        Msg::DropModifier(modifier) => {
            let mut offer = offer.borrow_mut();
            let Some(current) = offer.as_mut() else { return };
            if !current.remove(modifier) {
                return;
            }
            if current.is_empty() {
                *offer = None;
                println!("📺 Capture: no importable DMA-BUF layout left — renegotiating as shared memory");
            } else {
                println!("📺 Capture: dropping modifier 0x{modifier:016x} and renegotiating");
            }
            let Some(stream) = weak_stream.upgrade() else { return };
            match offered_formats(offer.as_ref(), ten_bit).and_then(|f| {
                let mut pods = as_pods(&f)?;
                stream.update_params(&mut pods[..]).map_err(|e| e.to_string())
            }) {
                Ok(()) => {}
                Err(e) => println!("⚠️  Capture: renegotiation failed: {e}"),
            }
        }
        Msg::Release(ptr, generation) => {
            // Re-queue only a buffer still held under this generation: one
            // removed (renegotiation) since is not ours to give back.
            let mine = held.borrow().get(&ptr) == Some(&generation);
            if mine {
                held.borrow_mut().remove(&ptr);
                if let Some(stream) = weak_stream.upgrade() {
                    // SAFETY: a buffer this stream dequeued and has not re-queued.
                    unsafe { stream.queue_raw_buffer(ptr as *mut pw::sys::pw_buffer) };
                }
            }
        }
    });
    let _ = ready.send(Ok(()));
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}

fn format_has_modifier(param: &Pod) -> bool {
    // SAFETY: walk the object pod with SPA's own helper.
    unsafe {
        let pod = param.as_raw_ptr();
        !spa::sys::spa_pod_find_prop(pod, std::ptr::null(), spa::sys::SPA_FORMAT_VIDEO_modifier).is_null()
    }
}

fn process(stream: &pw::stream::Stream, st: &mut StreamState) {
    // Take the newest buffer; give the older ones straight back.
    let mut newest: *mut pw::sys::pw_buffer = std::ptr::null_mut();
    loop {
        // SAFETY: dequeue from our own stream on its loop thread.
        let b = unsafe { stream.dequeue_raw_buffer() };
        if b.is_null() {
            break;
        }
        if !newest.is_null() {
            unsafe { stream.queue_raw_buffer(newest) };
        }
        newest = b;
    }
    if newest.is_null() {
        return;
    }
    let Some(info) = st.info else {
        unsafe { stream.queue_raw_buffer(newest) };
        return;
    };
    match unsafe { take_frame(newest, &info, st) } {
        Some((frame, hold)) => {
            // A DMA-BUF is held until the last Arc<Frame> drops; a copy is done
            // with the buffer now. Replacing `latest` may drop the previous
            // frame, whose release is queued to the loop and handled next.
            if !hold {
                unsafe { stream.queue_raw_buffer(newest) };
            }
            *st.shared.latest.lock().unwrap() = Some(Arc::new(frame));
        }
        None => unsafe { stream.queue_raw_buffer(newest) },
    }
}

/// Build a [`Frame`] from a dequeued buffer. Returns whether the buffer must be
/// held (DMA-BUF) rather than re-queued now (copied).
///
/// # Safety
/// `b` is a buffer dequeued from the stream `st` belongs to.
unsafe fn take_frame(b: *mut pw::sys::pw_buffer, info: &VideoInfoRaw, st: &mut StreamState) -> Option<(Frame, bool)> {
    let buf = unsafe { (*b).buffer };
    if buf.is_null() || unsafe { (*buf).n_datas } == 0 {
        return None;
    }
    let datas = unsafe { std::slice::from_raw_parts((*buf).datas, (*buf).n_datas as usize) };
    let first = &datas[0];
    let chunk = unsafe { &*first.chunk };
    if chunk.flags & spa::sys::SPA_CHUNK_FLAG_CORRUPTED as i32 != 0 {
        return None;
    }
    let size = info.size();
    let fourcc = drm_fourcc(info.format())?;
    let hdr = is_hdr_format(info);
    st.seq += 1;
    if first.type_ == spa::sys::SPA_DATA_DmaBuf {
        let mut planes = Vec::with_capacity(datas.len());
        for d in datas {
            let c = unsafe { &*d.chunk };
            let fd = unsafe { BorrowedFd::borrow_raw(d.fd as i32) }.try_clone_to_owned().ok()?;
            planes.push((fd, c.offset, c.stride.max(0) as u32));
        }
        st.generation += 1;
        st.held.borrow_mut().insert(b as usize, st.generation);
        let frame = Frame {
            width: size.width,
            height: size.height,
            fourcc,
            seq: st.seq,
            hdr,
            data: FrameData::Dmabuf { modifier: info.modifier(), planes },
            release: Some((st.release_tx.clone(), b as usize, st.generation)),
        };
        return Some((frame, true));
    }
    // Shared memory: MAP_BUFFERS mapped it for us.
    if first.data.is_null() || chunk.size == 0 {
        return None;
    }
    let stride = if chunk.stride > 0 { chunk.stride as u32 } else { size.width * 4 };
    let len = (stride as usize) * (size.height as usize);
    let avail = (first.maxsize as usize).saturating_sub(chunk.offset as usize);
    if len > avail {
        return None;
    }
    let src = unsafe { std::slice::from_raw_parts((first.data as *const u8).add(chunk.offset as usize), len) };
    let frame = Frame {
        width: size.width,
        height: size.height,
        fourcc,
        seq: st.seq,
        hdr,
        data: FrameData::Shm { bytes: src.to_vec(), stride },
        release: None,
    };
    Some((frame, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spa_formats_map_to_drm_fourccs() {
        assert_eq!(drm_fourcc(VideoFormat::BGRx), Some(0x3432_5258)); // 'XR24'
        assert_eq!(drm_fourcc(VideoFormat::BGRA), Some(0x3432_5241)); // 'AR24'
        assert_eq!(drm_fourcc(VideoFormat::RGBx), Some(0x3432_4258)); // 'XB24'
        assert_eq!(drm_fourcc(VideoFormat::RGBA), Some(0x3432_4241)); // 'AB24'
        assert_eq!(drm_fourcc(VideoFormat::xRGB_210LE), Some(0x3033_5258)); // 'XR30'
        assert_eq!(drm_fourcc(VideoFormat::xBGR_210LE), Some(0x3033_4258)); // 'XB30'
        assert_eq!(drm_fourcc(VideoFormat::NV12), None);
    }

    #[test]
    fn the_offered_params_serialize() {
        for dmabuf in [true, false] {
            let b = buffers_param(dmabuf).unwrap();
            assert!(Pod::from_bytes(&b).is_some());
        }
        let tiled = DmabufOffer {
            formats: vec![
                (VideoFormat::BGRx, vec![0x0300_0000_0060_6010, 0x0300_0000_0060_6011]),
                (VideoFormat::BGRA, vec![0x0300_0000_0060_6010, 0x0300_0000_0060_6011]),
                (VideoFormat::RGBx, vec![MOD_LINEAR]),
            ],
        };
        for (offer, ten_bit) in [(None, false), (None, true), (Some(DmabufOffer::linear()), false), (Some(tiled), true)] {
            let pods = offered_formats(offer.as_ref(), ten_bit).unwrap();
            assert!(as_pods(&pods).is_ok());
            // Shared memory is always the last resort.
            assert!(!format_has_modifier(Pod::from_bytes(pods.last().unwrap()).unwrap()));
        }
    }

    #[test]
    fn the_offer_groups_formats_and_drops_modifiers() {
        let mods = |fourcc| match fourcc {
            0x3432_5258 | 0x3432_5241 => vec![7, 8], // XR24, AR24
            0x3432_4258 => vec![8],                  // XB24
            0x3033_5258 => vec![9],                  // XR30
            _ => vec![],
        };
        assert_eq!(DmabufOffer::query(mods, true).unwrap().formats.last(), Some(&(VideoFormat::xRGB_210LE, vec![9])));
        let mut offer = DmabufOffer::query(mods, false).unwrap();
        assert_eq!(offer.formats.len(), 3);
        assert_eq!(offer.groups(), vec![(vec![VideoFormat::BGRx, VideoFormat::BGRA], vec![7, 8]), (vec![VideoFormat::RGBx], vec![8])]);
        assert!(offer.remove(8));
        assert!(!offer.remove(8));
        assert_eq!(offer.formats, vec![(VideoFormat::BGRx, vec![7]), (VideoFormat::BGRA, vec![7])]);
        assert!(offer.remove(7));
        assert!(offer.is_empty());
        assert_eq!(DmabufOffer::query(|_| vec![], true), None);
        // One EnumFormat for VA-API's LINEAR, as before.
        assert_eq!(DmabufOffer::linear().groups().len(), 1);
    }
}
