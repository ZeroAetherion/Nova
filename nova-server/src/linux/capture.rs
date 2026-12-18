//! Screen frames from a portal ScreenCast node, over PipeWire.
//!
//! One thread per capture runs a PipeWire main loop connected through the
//! portal's restricted socket ([`super::portal::ScreenCast::open_pipewire_remote`]).
//! It offers two formats, in order of preference:
//! 1. **DMA-BUF**, 32-bit RGB, modifier `LINEAR` only. The frame never leaves
//!    the GPU: `libnova_vaapi.so` imports it as a VA surface and the video
//!    processor converts and scales it into the encoder's NV12 picture.
//!    LINEAR is the one modifier every driver both exports and imports, so
//!    there is no modifier negotiation to get wrong.
//! 2. **Shared memory** (MemFd / MemPtr), the same formats: copied once into
//!    a buffer here, uploaded by the library. The fallback for compositors or
//!    drivers that cannot hand out DMA-BUFs.
//!
//! The NVENC backend asks for shared memory only (`allow_dmabuf = false`):
//! its v1 path uploads host pictures into CUDA, and importing a DMA-BUF into
//! CUDA is later work.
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
        _ => return None,
    })
}

const FORMATS: [VideoFormat; 4] = [VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBx, VideoFormat::RGBA];

/// One captured picture.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc of the pixels (always a 32-bit RGB layout).
    pub fourcc: u32,
    /// Increases by one per frame the compositor delivered.
    pub seq: u64,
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
}

impl Capture {
    /// Start streaming node `node_id` through the portal socket `remote`.
    /// `allow_dmabuf = false` offers shared memory only.
    pub fn start(remote: OwnedFd, node_id: u32, allow_dmabuf: bool) -> Result<Self, String> {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = pw::channel::channel::<Msg>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = {
            let shared = shared.clone();
            let release_tx = tx.clone();
            std::thread::Builder::new()
                .name("nova-pw-video".into())
                .spawn(move || {
                    if let Err(e) = run(remote, node_id, allow_dmabuf, shared.clone(), rx, release_tx, &ready_tx) {
                        let _ = ready_tx.send(Err(e.clone()));
                        *shared.failed.lock().unwrap() = Some(e);
                    }
                })
                .map_err(|e| e.to_string())?
        };
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Capture { shared, tx, thread: Some(thread) }),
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
    logged_format: bool,
}

fn serialize(obj: Object) -> Result<Vec<u8>, String> {
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        .map(|(c, _)| c.into_inner())
        .map_err(|e| format!("{e:?}"))
}

fn prop(key: FormatProperties, value: Value) -> Property {
    Property { key: key.as_raw(), flags: PropertyFlags::empty(), value }
}

/// An EnumFormat for raw RGB video; with `dmabuf`, restricted to LINEAR.
fn enum_format(dmabuf: bool) -> Result<Vec<u8>, String> {
    let formats: Vec<Id> = FORMATS.iter().map(|f| Id(f.as_raw())).collect();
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
    if dmabuf {
        properties.push(Property {
            key: FormatProperties::VideoModifier.as_raw(),
            flags: PropertyFlags::MANDATORY,
            value: Value::Long(MOD_LINEAR as i64),
        });
    }
    serialize(Object { type_: SpaTypes::ObjectParamFormat.as_raw(), id: ParamType::EnumFormat.as_raw(), properties })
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

fn run(
    remote: OwnedFd,
    node_id: u32,
    allow_dmabuf: bool,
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
        logged_format: false,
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
            if !st.logged_format {
                st.logged_format = true;
                println!(
                    "📺 Capture: {}x{} {:?} via {}",
                    size.width,
                    size.height,
                    info.format(),
                    if st.dmabuf { "DMA-BUF (zero-copy)" } else { "shared memory (one copy per frame)" }
                );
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

    let dmabuf_fmt = enum_format(true)?;
    let shm_fmt = enum_format(false)?;
    let mut params = vec![];
    if allow_dmabuf {
        params.push(Pod::from_bytes(&dmabuf_fmt).ok_or("bad DMA-BUF format pod")?);
    }
    params.push(Pod::from_bytes(&shm_fmt).ok_or("bad shm format pod")?);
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
        assert_eq!(drm_fourcc(VideoFormat::NV12), None);
    }

    #[test]
    fn the_offered_params_serialize() {
        for dmabuf in [true, false] {
            let f = enum_format(dmabuf).unwrap();
            assert!(Pod::from_bytes(&f).is_some());
            let b = buffers_param(dmabuf).unwrap();
            assert!(Pod::from_bytes(&b).is_some());
        }
    }
}
