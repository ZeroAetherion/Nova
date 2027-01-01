// The Linux host's NVENC backend: a small C API over NvencCudaPipeline,
// linked statically into nova-server (build.rs builds the portable half of
// the shim into libnova_nvenc.a on Linux). Rust calls it from
// src/linux/nvenc.rs.
//
// Nothing NVIDIA is linked: libcuda.so.1 (cuda_driver.cpp) and
// libnvidia-encode.so.1 (NvEncoder.cpp) are dlopen'd when a session is first
// asked for, so nova-server still starts on a PC with no NVIDIA driver; CI's
// `readelf -d` check holds that line.
//
// One session at a time, driven from the Worker's encode loop. The request
// functions (IDR, repair, LTR ack) are safe from any thread: they only record
// what the next encode must do (encode_requests.cpp, as on Windows).
#include <dlfcn.h>

#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <vector>

#include "egl_dmabuf.h"
#include "encode_requests.h"
#include "nvenc_cuda.h"
#include "nvenc_session.h"

namespace {

typedef void (*LogFn)(const char* line);
LogFn g_log = nullptr;

NvencCudaPipeline g_pipe;
std::vector<NvEncOutputFrame> g_packets;  // the last frame's packets
int g_lastFlags = 0;                      // and its flags

// HDR10 metadata, nova.toml [hdr] (nova_nvenc_set_hdr_metadata). The SEI
// payloads are rebuilt from these at every HDR open: HEVC MDCV (type 137) and
// MaxCLL (type 144), big-endian, injected on every IDR through
// seiPayloadArray — the same bytes shim.cpp's BuildHdrSeiPayloads packs on
// Windows (that file is Windows-only, hence the twin).
uint32_t g_maxLuminanceNits = 1000, g_maxCllNits = 1000, g_maxFallNits = 400;
uint8_t g_mdcv[24] = {}, g_cll[4] = {};
NV_ENC_SEI_PAYLOAD g_sei[2] = {};

void BuildHdrSei() {
    auto be16 = [](uint8_t* b, uint32_t v) { b[0] = (uint8_t)(v >> 8); b[1] = (uint8_t)v; };
    auto be32 = [](uint8_t* b, uint32_t v) {
        b[0] = (uint8_t)(v >> 24); b[1] = (uint8_t)(v >> 16); b[2] = (uint8_t)(v >> 8); b[3] = (uint8_t)v;
    };
    // BT.2020 primaries G, B, R and D65 in 1/50000 (HEVC D.2.28 order).
    be16(g_mdcv + 0, 8500);   be16(g_mdcv + 2, 39850);
    be16(g_mdcv + 4, 6550);   be16(g_mdcv + 6, 2300);
    be16(g_mdcv + 8, 35400);  be16(g_mdcv + 10, 14600);
    be16(g_mdcv + 12, 15635); be16(g_mdcv + 14, 16450);
    be32(g_mdcv + 16, g_maxLuminanceNits * 10000);
    be32(g_mdcv + 20, 500);   // 0.05 nit
    be16(g_cll + 0, g_maxCllNits);
    be16(g_cll + 2, g_maxFallNits);
    g_sei[0] = { 24, 137, g_mdcv };
    g_sei[1] = { 4, 144, g_cll };
}

bool NvencLibraryLoads() {
    static void* lib = dlopen("libnvidia-encode.so.1", RTLD_NOW | RTLD_LOCAL);
    return lib != nullptr;
}

} // namespace

// The shim's log sink on Linux: one line at a time to Rust (println!), so
// shim and host lines share one stream and one ordering.
void NovaShimLogExternal(const char* fmt, ...) {
    char buf[1024];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    size_t n = strlen(buf);
    while (n > 0 && (buf[n - 1] == '\n' || buf[n - 1] == '\r')) buf[--n] = '\0';
    if (g_log) {
        g_log(buf);
    } else {
        fprintf(stdout, "%s\n", buf);
        fflush(stdout);
    }
}

extern "C" {

int nova_nvenc_copy_last(uint8_t* out, int max_size, int* flags);

void nova_nvenc_set_log(LogFn fn) { g_log = fn; }

// 1 when the CUDA driver and the NVENC library load and a CUDA device exists.
int nova_nvenc_available(void) {
    return NvencCudaUsable(NvencLibraryLoads()) ? 1 : 0;
}

// The CUDA device's name into `buf` (NUL-terminated). 0 or -1.
int nova_nvenc_device_name(int device, char* buf, int len) {
    const cuda::Api* cu = cuda::Driver();
    if (!cu || !buf || len <= 1) return -1;
    cuda::CUdevice dev = 0;
    if (cu->cuDeviceGet(&dev, device) != 0) return -1;
    buf[0] = '\0';
    return cu->cuDeviceGetName(buf, len - 1, dev) == 0 ? 0 : -1;
}

// Open a session. `codec` is "h264" | "hevc" | "av1". The input is 4-byte
// RGB at any size (nova_nvenc_upload_rgb scales it).
//   SDR: NVENC converts RGB to YUV itself, with the matrix and range the
//        session's colour description names: BT.709 limited, measured on an
//        RTX 5070 (colour bars decoded and compared, zero error on all three
//        codecs), the same as the Windows path's own conversion.
//   HDR (`hdr`, HEVC Main10 / AV1 10-bit): the input buffers are P010 and the
//        upload converts on the GPU to BT.2020 PQ full range
//        (cuda_kernels.cu), what the HDR10 colour description says; HEVC IDRs
//        carry the [hdr] mastering-display and light-level SEI.
// 0, or a negative code (logged).
int nova_nvenc_open(int device, const char* codec, int width, int height, int bitrate_kbps, int fps,
                    int intra_refresh, int ltr, int preset, int aq_mode, int aq_strength, int hdr) {
    if (!codec || width <= 0 || height <= 0 || bitrate_kbps <= 0 || fps <= 0) return -1;
    if (!NvencLibraryLoads()) {
        NovaShimLogExternal("❌ NVENC: libnvidia-encode.so.1 is not installed");
        return -30;
    }
    nova::ResetFrameIndices();
    nova::ClearRepairQueue();
    nova::TakeForceIdr();
    nova::TakeRepairIdrFallbacks();

    NvencSessionConfig cfg;
    cfg.codecName           = codec;
    cfg.width               = width;
    cfg.height              = height;
    cfg.bitrateKbps         = bitrate_kbps;
    cfg.fps                 = fps;
    cfg.hdr                 = hdr != 0 && strcmp(codec, "h264") != 0;
    cfg.preset              = preset;
    cfg.aqMode              = aq_mode;
    cfg.aqStrength          = aq_strength;
    cfg.intraRefreshAllowed = intra_refresh != 0;
    cfg.ltrAllowed          = ltr != 0;
    cfg.deepDpbAuthorized   = false;
    cfg.reconOutput         = false;
    const int rc = g_pipe.Open(device, cfg, cfg.hdr ? NV_ENC_BUFFER_FORMAT_YUV420_10BIT : NV_ENC_BUFFER_FORMAT_ARGB);
    if (rc == 0 && cfg.hdr) {
        BuildHdrSei();
        g_pipe.Session()->SetHdrSei(g_sei, 2);
    }
    return rc;
}

// nova.toml [hdr]: the HDR10 metadata the next HDR session carries.
void nova_nvenc_set_hdr_metadata(uint32_t max_luminance_nits, uint32_t max_cll_nits, uint32_t max_fall_nits) {
    g_maxLuminanceNits = max_luminance_nits;
    g_maxCllNits = max_cll_nits;
    g_maxFallNits = max_fall_nits;
}

// Where SDR white lands when an 8-bit picture reaches an HDR session.
void nova_nvenc_set_sdr_white_nits(float nits) { g_pipe.SetSdrWhiteNits(nits); }

// 1 when the open session is HDR (P010).
int nova_nvenc_is_hdr(void) { return g_pipe.IsOpen() && g_pipe.IsP010() ? 1 : 0; }

// `source`: 0 8-bit sRGB, 1 10-bit sRGB, 2 10-bit BT.2020 PQ.
static NvencCudaPipeline::Source SourceOf(int source) {
    return source == 2 ? NvencCudaPipeline::Source::Rgb10Pq
         : source == 1 ? NvencCudaPipeline::Source::Rgb10
         :               NvencCudaPipeline::Source::Rgb8;
}

// Scale a 4-byte RGB picture (BGRx in memory, or RGBx with swap_rb; 10-bit
// sources xRGB2101010 / xBGR2101010) into the rectangle (dx, dy, dw, dh) of
// the session's picture, black around it. It is what every following encode
// sends until the next upload. 0 or -1.
int nova_nvenc_upload_rgb(const uint8_t* src, int pitch, int width, int height, int swap_rb,
                          int dx, int dy, int dw, int dh, int source) {
    if (pitch <= 0) return -1;
    return g_pipe.UploadRgb(src, (size_t)pitch, width, height, swap_rb != 0, dx, dy, dw, dh, SourceOf(source)) ? 0 : -1;
}

// Encode the current picture as wire frame `frame_index`. Returns the bytes
// written to `out` (0 = no output this time), -1 when there is no session or
// picture, -2 when the encoder failed, or -(needed) when `out` is too small
// (the frame is kept: grow the buffer and call nova_nvenc_copy_last). `flags`: bit 0 IDR, bit 1 the
// frame repaired a loss by reference invalidation, bit 2 by a long-term
// reference (bits 1 and 2 = wire frame type 5).
int nova_nvenc_encode(uint8_t* out, int max_size, uint64_t frame_index, int* flags) {
    if (flags) *flags = 0;
    if (!g_pipe.IsOpen() || !g_pipe.HasHeldPicture() || !out || max_size <= 0) return -1;
    bool idr = false;
    try {
        g_packets.clear();
        idr = g_pipe.EncodeHeldPicture(frame_index, g_packets);
    }
    catch (const std::exception& e) {
        NovaShimLogExternal("❌ NVENC: encoding frame %llu failed: %s", (unsigned long long)frame_index, e.what());
        return -2;
    }
    NvencSession* s = g_pipe.Session();
    g_lastFlags = (idr ? 1 : 0)
                | (!idr && s->LastFrameRfiRecovery() ? 2 : 0)
                | (!idr && s->LastFrameLtrRecovery() ? 4 : 0);
    return nova_nvenc_copy_last(out, max_size, flags);
}

// Copy the last encoded frame (again): after nova_nvenc_encode answered
// -(size), the caller grows its buffer and collects the same frame here, so
// a frame NVENC has already encoded (and may reference) is never lost.
int nova_nvenc_copy_last(uint8_t* out, int max_size, int* flags) {
    if (flags) *flags = 0;
    size_t total = 0;
    for (const auto& p : g_packets) total += p.frame.size();
    if (total == 0) return 0;
    if (!out || total > (size_t)max_size) return -(int)total;
    size_t at = 0;
    for (const auto& p : g_packets) {
        memcpy(out + at, p.frame.data(), p.frame.size());
        at += p.frame.size();
    }
    if (flags) *flags = g_lastFlags;
    return (int)total;
}

// Retarget CBR in place (no keyframe). 0, or negative.
int nova_nvenc_reconfigure(int bitrate_kbps, int fps) {
    NvencSession* s = g_pipe.Session();
    if (!s || bitrate_kbps <= 0) return -1;
    return s->Reconfigure(bitrate_kbps, fps > 0 ? fps : s->Fps());
}

void nova_nvenc_request_idr(void) { nova::RequestIdr(); }

// A client-reported lost range: repaired on the next encode by reference
// invalidation, then a long-term reference, then an IDR. `charge` = an IDR
// fallback counts as congestion (nova_nvenc_take_repair_idr_fallbacks).
void nova_nvenc_queue_repair(uint64_t first, uint64_t last, int charge) {
    nova::QueueRepair(first, last, charge != 0);
}

int nova_nvenc_request_pending(void) {
    return (nova::ForceIdrPending() || nova::RepairPending()) ? 1 : 0;
}

int nova_nvenc_take_repair_idr_fallbacks(void) { return (int)nova::TakeRepairIdrFallbacks(); }

int nova_nvenc_rfi_supported(void) {
    NvencSession* s = g_pipe.Session();
    return s && s->RfiSupported() ? 1 : 0;
}

void nova_nvenc_ltr_acked(uint64_t frame_index) { NvencNotifyLtrAcked(frame_index); }

// ── Zero-copy capture (egl_dmabuf.cpp) ─────────────────────────────────────

// Open EGL on CUDA device `device` for DMA-BUF import. 1 usable, 0 not
// (logged once; the capture then stays in shared memory).
int nova_nvenc_dmabuf_init(int device) { return egl_dmabuf::Init(device) ? 1 : 0; }

// The modifiers `fourcc` imports with, into `out` (at most `max`). The count,
// which may exceed `max`.
int nova_nvenc_dmabuf_modifiers(uint32_t fourcc, uint64_t* out, int max) {
    const std::vector<uint64_t> mods = egl_dmabuf::ModifiersFor(fourcc);
    for (size_t i = 0; out && i < mods.size() && (int)i < max; i++) out[i] = mods[i];
    return (int)mods.size();
}

// Import a DMA-BUF picture and scale it into the session's picture (as
// nova_nvenc_upload_rgb does for a host one). 0; -1 this buffer layout cannot
// be imported here (renegotiate without its modifier); -2 a GPU step failed.
int nova_nvenc_upload_dmabuf(uint32_t width, uint32_t height, uint32_t fourcc, uint64_t modifier, int planes,
                             const int* fds, const uint32_t* offsets, const uint32_t* pitches,
                             int dx, int dy, int dw, int dh, int source) {
    if (!g_pipe.IsOpen() || planes < 1 || planes > 4 || !fds || !offsets || !pitches) return -2;
    egl_dmabuf::Picture pic = {};
    pic.width = width;
    pic.height = height;
    pic.fourcc = fourcc;
    pic.modifier = modifier;
    pic.planeCount = planes;
    for (int i = 0; i < planes; i++) pic.planes[i] = { fds[i], offsets[i], pitches[i] };
    return egl_dmabuf::Upload(g_pipe, pic, dx, dy, dw, dh, SourceOf(source));
}

// Tests: the session's held picture (BGRA, width * height * 4 bytes; P010
// luma then chroma, width * height * 3 bytes).
int nova_nvenc_read_held(uint8_t* out, int len) {
    if (!out || len < g_pipe.Width() * g_pipe.Height() * (g_pipe.IsP010() ? 3 : 4)) return -1;
    return g_pipe.ReadHeld(out) ? 0 : -1;
}

// Tests: a GPU DMA-BUF (B,G,R,A pixels), as a compositor makes one. Calling
// it again at the same size refills the same buffer. 0 or -1; the caller
// owns the plane fds of a new buffer.
int nova_nvenc_test_dmabuf(const uint8_t* pixels, uint32_t width, uint32_t height, int* fd, uint32_t* fourcc,
                           uint64_t* modifier, uint32_t* offset, uint32_t* pitch, int* planes) {
    egl_dmabuf::Picture pic = {};
    pic.planeCount = 0;
    if (!egl_dmabuf::MakeTestBuffer(pixels, width, height, &pic)) return -1;
    if (pic.planeCount > 0) {
        *fd = pic.planes[0].fd;
        *fourcc = pic.fourcc;
        *modifier = pic.modifier;
        *offset = pic.planes[0].offset;
        *pitch = pic.planes[0].pitch;
    }
    *planes = pic.planeCount;
    return 0;
}

// Tests: draw a solid colour into a DMA-BUF through `fourcc`. 0 or -1.
int nova_nvenc_test_render(uint32_t width, uint32_t height, uint32_t fourcc, uint64_t modifier, int fd,
                           uint32_t offset, uint32_t pitch, float r, float g, float b) {
    egl_dmabuf::Picture pic = {};
    pic.width = width;
    pic.height = height;
    pic.fourcc = fourcc;
    pic.modifier = modifier;
    pic.planeCount = 1;
    pic.planes[0] = { fd, offset, pitch };
    return egl_dmabuf::RenderTestColor(pic, r, g, b) ? 0 : -1;
}

void nova_nvenc_close(void) {
    egl_dmabuf::Forget();   // before the context its CUDA resources live in
    g_pipe.Close();
    g_packets.clear();
    nova::ResetFrameIndices();
    nova::ClearRepairQueue();
}

} // extern "C"
