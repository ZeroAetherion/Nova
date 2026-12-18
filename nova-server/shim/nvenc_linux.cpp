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

#include "encode_requests.h"
#include "nvenc_cuda.h"
#include "nvenc_session.h"

namespace {

typedef void (*LogFn)(const char* line);
LogFn g_log = nullptr;

NvencCudaPipeline g_pipe;
std::vector<NvEncOutputFrame> g_packets;  // the last frame's packets
int g_lastFlags = 0;                      // and its flags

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
// RGB at any size (nova_nvenc_upload_rgb scales it); NVENC converts it to
// YUV itself, with the matrix and range the session's colour description
// names: BT.709 limited, measured on an RTX 5070 (colour bars decoded and
// compared, zero error on all three codecs), the same as the Windows path's
// own conversion.
// 0, or a negative code (logged).
int nova_nvenc_open(int device, const char* codec, int width, int height, int bitrate_kbps, int fps,
                    int intra_refresh, int ltr, int preset, int aq_mode, int aq_strength) {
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
    cfg.hdr                 = false;
    cfg.preset              = preset;
    cfg.aqMode              = aq_mode;
    cfg.aqStrength          = aq_strength;
    cfg.intraRefreshAllowed = intra_refresh != 0;
    cfg.ltrAllowed          = ltr != 0;
    cfg.deepDpbAuthorized   = false;
    cfg.reconOutput         = false;
    return g_pipe.Open(device, cfg, NV_ENC_BUFFER_FORMAT_ARGB);
}

// Scale a 4-byte RGB picture (BGRx in memory, or RGBx with swap_rb) into the
// rectangle (dx, dy, dw, dh) of the session's picture, black around it. It is
// what every following encode sends until the next upload. 0 or -1.
int nova_nvenc_upload_rgb(const uint8_t* src, int pitch, int width, int height, int swap_rb,
                          int dx, int dy, int dw, int dh) {
    if (pitch <= 0) return -1;
    return g_pipe.UploadRgb(src, (size_t)pitch, width, height, swap_rb != 0, dx, dy, dw, dh) ? 0 : -1;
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

void nova_nvenc_close(void) {
    g_pipe.Close();
    g_packets.clear();
    nova::ResetFrameIndices();
    nova::ClearRepairQueue();
}

} // extern "C"
