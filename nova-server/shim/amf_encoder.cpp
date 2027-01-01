// amf_encoder.cpp — AMD Advanced Media Framework (VCN) backend.
//
// Built against the vendored MIT-licensed AMF headers (third_party/amf); the
// runtime, amfrt64.dll, is loaded with LoadLibrary from the AMD Adrenalin
// driver at the moment a session needs it. Nothing here is linked, so a PC
// without an AMD driver loads nova_shim.dll exactly as before.
//
// Configuration mirrors what NVENC does for Nova, not AMF's defaults:
//   * ULTRA_LOW_LATENCY usage, speed preset, no B-frames, one reference
//     (two for H.264 with the sweep on, which AMD requires for it)
//   * CBR with a 4-frame VBV and no filler (NVENC's kVbvFrames / filler-off,
//     the static-scene bandwidth fix of 2026-09-06)
//   * infinite GOP: IDRs only on request (session start, repairs)
//   * intra refresh only when shim.cpp allows it (Echo sessions)
//   * SDR = BT.709 limited range NV12, HDR = BT.2020 PQ full range P010, which
//     is exactly what the shared conversion shaders write
//   * HDR10 mastering-display / content-light metadata from nova.toml [hdr]
//
// Encoding is synchronous: submit the surface, wait for its packet. One frame
// in flight is the whole latency budget and means the input texture is free
// again by the time the conversion draws the next one.

#include "hwenc.h"

#include <windows.h>
#include <d3d10.h>   // ID3D10Multithread
#include <cstring>
#include <atomic>
#include <string>

#include "core/Factory.h"
#include "components/VideoEncoderVCE.h"
#include "components/VideoEncoderHEVC.h"
#include "components/VideoEncoderAV1.h"
#include "components/ColorSpace.h"

#define LOG(...) NovaShimLogExternal(__VA_ARGS__)

namespace {

// One runtime per process: the factory is valid until FreeLibrary, which Nova
// never calls (a driver swap needs a new process anyway, as with NVENC).
struct AmfRuntime {
    HMODULE           dll     = nullptr;
    amf::AMFFactory*  factory = nullptr;
    amf_uint64        version = 0;
    bool              tried   = false;
};
AmfRuntime g_rt;
SRWLOCK    g_rtLock = SRWLOCK_INIT;

amf::AMFFactory* LoadRuntime() {
    AcquireSRWLockExclusive(&g_rtLock);
    if (!g_rt.tried) {
        g_rt.tried = true;
        // System32 only: amfrt64.dll is installed there by the driver, and a
        // copy beside nova-server.exe must never shadow it.
        g_rt.dll = LoadLibraryExW(AMF_DLL_NAME, nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (g_rt.dll) {
            auto query = (AMFQueryVersion_Fn)GetProcAddress(g_rt.dll, AMF_QUERY_VERSION_FUNCTION_NAME);
            auto init  = (AMFInit_Fn)GetProcAddress(g_rt.dll, AMF_INIT_FUNCTION_NAME);
            if (query) query(&g_rt.version);
            if (!init || init(AMF_FULL_VERSION, &g_rt.factory) != AMF_OK) {
                g_rt.factory = nullptr;
            }
            LOG("[AMF] runtime %s: amfrt64.dll v%llu.%llu.%llu (headers v%d.%d.%d)\n",
                g_rt.factory ? "loaded" : "REFUSED AMFInit",
                (unsigned long long)AMF_GET_MAJOR_VERSION(g_rt.version),
                (unsigned long long)AMF_GET_MINOR_VERSION(g_rt.version),
                (unsigned long long)AMF_GET_SUBMINOR_VERSION(g_rt.version),
                AMF_VERSION_MAJOR, AMF_VERSION_MINOR, AMF_VERSION_RELEASE);
        }
    }
    amf::AMFFactory* f = g_rt.factory;
    ReleaseSRWLockExclusive(&g_rtLock);
    return f;
}

const char* ResultName(AMF_RESULT r) {
    switch (r) {
        case AMF_OK:                   return "AMF_OK";
        case AMF_FAIL:                 return "AMF_FAIL";
        case AMF_NOT_SUPPORTED:        return "AMF_NOT_SUPPORTED";
        case AMF_INVALID_ARG:          return "AMF_INVALID_ARG";
        case AMF_NOT_INITIALIZED:      return "AMF_NOT_INITIALIZED";
        case AMF_NO_DEVICE:            return "AMF_NO_DEVICE";
        case AMF_DIRECTX_FAILED:       return "AMF_DIRECTX_FAILED";
        case AMF_ENCODER_NOT_PRESENT:  return "AMF_ENCODER_NOT_PRESENT";
        case AMF_CODEC_NOT_SUPPORTED:  return "AMF_CODEC_NOT_SUPPORTED";
        case AMF_INPUT_FULL:           return "AMF_INPUT_FULL";
        case AMF_REPEAT:               return "AMF_REPEAT";
        case AMF_EOF:                  return "AMF_EOF";
        default:                       return "AMF_RESULT";
    }
}

class AmfEncoder final : public NovaHwEncoder {
public:
    ~AmfEncoder() override { Shutdown(); }

    const char* Name() const override { return "AMF"; }

    int Init(ID3D11Device* device, ID3D11DeviceContext*, const NovaHwConfig& cfg) override {
        m_cfg = cfg;
        amf::AMFFactory* factory = LoadRuntime();
        if (!factory) {
            LOG("❌ [AMF] amfrt64.dll is not installed or refused to initialise — "
                "install the AMD Adrenalin driver\n");
            return -1;
        }

        // AMF drives the device's immediate context from its own threads;
        // without this the conversion draws and AMF's copies can interleave.
        ID3D10Multithread* mt = nullptr;
        if (SUCCEEDED(device->QueryInterface(__uuidof(ID3D10Multithread), (void**)&mt))) {
            mt->SetMultithreadProtected(TRUE);
            mt->Release();
        }

        AMF_RESULT r = factory->CreateContext(&m_ctx);
        if (r != AMF_OK) { LOG("❌ [AMF] CreateContext: %s (%d)\n", ResultName(r), (int)r); return -2; }
        r = m_ctx->InitDX11(device, amf::AMF_DX11_1);
        if (r != AMF_OK) {
            // An adapter without VCN (or a non-AMD device) lands here.
            LOG("❌ [AMF] InitDX11 on this device: %s (%d) — not an AMD adapter, or no VCN\n",
                ResultName(r), (int)r);
            return -3;
        }

        const wchar_t* component = m_cfg.codec == 1 ? AMFVideoEncoder_HEVC
                                 : m_cfg.codec == 2 ? AMFVideoEncoder_AV1
                                 :                    AMFVideoEncoderVCE_AVC;
        r = factory->CreateComponent(m_ctx, component, &m_enc);
        if (r != AMF_OK) {
            LOG("❌ [AMF] %S encoder unavailable on this GPU: %s (%d)\n",
                component, ResultName(r), (int)r);
            return -4;
        }
        if (m_cfg.hdr && m_cfg.codec == 0) {
            LOG("❌ [AMF] H.264 has no 10-bit profile on VCN — HDR needs HEVC or AV1\n");
            return -5;
        }

        Configure();

        const amf::AMF_SURFACE_FORMAT fmt = m_cfg.hdr ? amf::AMF_SURFACE_P010 : amf::AMF_SURFACE_NV12;
        r = m_enc->Init(fmt, m_cfg.width, m_cfg.height);
        if (r != AMF_OK) {
            LOG("❌ [AMF] encoder Init(%s %dx%d): %s (%d)\n",
                m_cfg.hdr ? "P010" : "NV12", m_cfg.width, m_cfg.height, ResultName(r), (int)r);
            return -6;
        }

        // The texture the conversion draws into. RENDER_TARGET for the typed
        // Y/UV views, SHADER_RESOURCE because AMF may sample it.
        D3D11_TEXTURE2D_DESC td = {};
        td.Width            = (UINT)m_cfg.width;
        td.Height           = (UINT)m_cfg.height;
        td.MipLevels        = 1;
        td.ArraySize        = 1;
        td.Format           = m_cfg.hdr ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12;
        td.SampleDesc.Count = 1;
        td.Usage            = D3D11_USAGE_DEFAULT;
        td.BindFlags        = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        HRESULT hr = device->CreateTexture2D(&td, nullptr, &m_tex);
        if (FAILED(hr)) {
            LOG("❌ [AMF] input texture %s %dx%d: 0x%08X\n",
                m_cfg.hdr ? "P010" : "NV12", m_cfg.width, m_cfg.height, (unsigned)hr);
            return -7;
        }

        LOG("✅ AMF READY (%s @ %dx%d, %d Kbps CBR, %d fps, %s, intra refresh %s)\n",
            CodecName(), m_cfg.width, m_cfg.height, m_cfg.bitrate_kbps, m_cfg.fps,
            m_cfg.hdr ? "HDR10 P010 BT.2020 PQ" : "SDR NV12 BT.709",
            IntraRefreshReadBack().c_str());
        return 0;
    }

    ID3D11Texture2D* InputTexture() override { return m_tex; }

    int Encode(bool force_idr, uint64_t frame_index, std::vector<uint8_t>& out) override {
        if (!m_enc || !m_tex) return -1;

        amf::AMFSurfacePtr surface;
        AMF_RESULT r = m_ctx->CreateSurfaceFromDX11Native(m_tex, &surface, nullptr);
        if (r != AMF_OK) { LogOnce("CreateSurfaceFromDX11Native", r); return -2; }

        // 100 ns units, like every AMF timestamp; derived from the wire index
        // so the encoder's timeline advances in step with the client's.
        surface->SetPts((amf_pts)(frame_index * 10000000ULL / (uint64_t)(m_cfg.fps > 0 ? m_cfg.fps : 60)));

        if (force_idr || m_first) {
            m_first = false;
            switch (m_cfg.codec) {
            case 1:
                surface->SetProperty(AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE,
                                     (amf_int64)AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR);
                surface->SetProperty(AMF_VIDEO_ENCODER_HEVC_INSERT_HEADER, true);
                break;
            case 2:
                surface->SetProperty(AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE,
                                     (amf_int64)AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_KEY);
                surface->SetProperty(AMF_VIDEO_ENCODER_AV1_FORCE_INSERT_SEQUENCE_HEADER, true);
                break;
            default:
                surface->SetProperty(AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE,
                                     (amf_int64)AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR);
                surface->SetProperty(AMF_VIDEO_ENCODER_INSERT_SPS, true);
                surface->SetProperty(AMF_VIDEO_ENCODER_INSERT_PPS, true);
                break;
            }
        }

        // INPUT_FULL can only mean an output is still waiting; drain it first.
        for (int tries = 0; ; ++tries) {
            r = m_enc->SubmitInput(surface);
            if (r != AMF_INPUT_FULL || tries >= 50) break;
            if (Drain(out, 2) < 0) return -3;
        }
        if (r != AMF_OK && r != AMF_NEED_MORE_INPUT) { LogOnce("SubmitInput", r); return -4; }

        // One in, one out: wait (bounded) for this frame's packet.
        const size_t before = out.size();
        if (Drain(out, 250) < 0) return -5;
        return (int)(out.size() - before);
    }

    int Reconfigure(int bitrate_kbps, int fps) override {
        if (!m_enc || bitrate_kbps <= 0) return -1;
        if (fps > 0 && fps != m_cfg.fps) {
            m_cfg.fps = fps;
            SetRate(m_cfg.codec == 1 ? AMF_VIDEO_ENCODER_HEVC_FRAMERATE
                  : m_cfg.codec == 2 ? AMF_VIDEO_ENCODER_AV1_FRAMERATE
                  :                    AMF_VIDEO_ENCODER_FRAMERATE,
                    AMFConstructRate((amf_uint32)fps, 1));
        }
        m_cfg.bitrate_kbps = bitrate_kbps;
        ApplyRate();
        LOG("📊 AMF reconfigured: CBR bitrate=%d Kbps fps=%d\n", bitrate_kbps, m_cfg.fps);
        return 0;
    }

private:
    const char* CodecName() const {
        return m_cfg.codec == 1 ? "hevc" : m_cfg.codec == 2 ? "av1" : "h264";
    }

    // What the encoder ACCEPTED for the sweep, read back after Init. Set()
    // logs a refusal, but a property can be accepted and still be ignored by
    // a usage/driver combination, and "intra refresh ON" in the READY line
    // used to repeat the request. This says what the session holds.
    std::string IntraRefreshReadBack() const {
        if (!m_cfg.intra_refresh) return "off";
        amf_int64 v = -1;
        AMF_RESULT r = AMF_FAIL;
        const char* unit = "";
        switch (m_cfg.codec) {
        case 1:
            r = m_enc->GetProperty(AMF_VIDEO_ENCODER_HEVC_INTRA_REFRESH_NUM_CTBS_PER_SLOT, &v);
            unit = " CTB(s)/frame";
            break;
        case 2: {
            amf_int64 mode = -1;
            if (m_enc->GetProperty(AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE, &mode) == AMF_OK &&
                mode != AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE__CONTINUOUS) {
                return "REQUESTED but the encoder reports mode " + std::to_string((long long)mode);
            }
            r = m_enc->GetProperty(AMF_VIDEO_ENCODER_AV1_INTRAREFRESH_STRIPES, &v);
            unit = " stripe(s), continuous";
            break;
        }
        default:
            r = m_enc->GetProperty(AMF_VIDEO_ENCODER_INTRA_REFRESH_NUM_MBS_PER_SLOT, &v);
            unit = " MB(s)/frame";
            break;
        }
        if (r != AMF_OK) return std::string("ON (read-back unavailable: ") + ResultName(r) + ")";
        if (v <= 0)      return "REQUESTED but the encoder holds 0 — no sweep";
        return "ON, " + std::to_string((long long)v) + unit;
    }

    template <typename T>
    void Set(const wchar_t* name, const T& value) {
        AMF_RESULT r = m_enc->SetProperty(name, value);
        // Optional knobs vary by VCN generation and driver. A refused one is
        // logged, never fatal: Init() is the authority on whether the session
        // as a whole is acceptable.
        if (r != AMF_OK) LOG("⚠️  [AMF] %S not accepted: %s (%d)\n", name, ResultName(r), (int)r);
    }
    void SetRate(const wchar_t* name, AMFRate rate) { Set(name, rate); }

    int64_t Bps() const { return (int64_t)m_cfg.bitrate_kbps * 1000; }
    int64_t VbvBits() const {
        const int fps = m_cfg.fps > 0 ? m_cfg.fps : 60;
        return Bps() / fps * (m_cfg.vbv_frames > 0 ? m_cfg.vbv_frames : 4);
    }

    void ApplyRate() {
        switch (m_cfg.codec) {
        case 1:
            Set(AMF_VIDEO_ENCODER_HEVC_TARGET_BITRATE,   Bps());
            Set(AMF_VIDEO_ENCODER_HEVC_PEAK_BITRATE,     Bps());
            Set(AMF_VIDEO_ENCODER_HEVC_VBV_BUFFER_SIZE,  VbvBits());
            break;
        case 2:
            Set(AMF_VIDEO_ENCODER_AV1_TARGET_BITRATE,    Bps());
            Set(AMF_VIDEO_ENCODER_AV1_PEAK_BITRATE,      Bps());
            Set(AMF_VIDEO_ENCODER_AV1_VBV_BUFFER_SIZE,   VbvBits());
            break;
        default:
            Set(AMF_VIDEO_ENCODER_TARGET_BITRATE,        Bps());
            Set(AMF_VIDEO_ENCODER_PEAK_BITRATE,          Bps());
            Set(AMF_VIDEO_ENCODER_VBV_BUFFER_SIZE,       VbvBits());
            break;
        }
    }

    // Intra-refresh slice: about one sweep every 2.5 s, the cadence NVENC's
    // sweep runs at 120 fps, expressed in the block size each codec counts.
    int64_t RefreshUnitsPerFrame(int block) const {
        const int64_t units  = (int64_t)((m_cfg.width + block - 1) / block) *
                               (int64_t)((m_cfg.height + block - 1) / block);
        const int64_t frames = (int64_t)(m_cfg.fps > 0 ? m_cfg.fps : 60) * 5 / 2;
        const int64_t per    = (units + frames - 1) / frames;
        return per > 0 ? per : 1;
    }

    void Configure() {
        const AMFRate rate = AMFConstructRate((amf_uint32)(m_cfg.fps > 0 ? m_cfg.fps : 60), 1);
        // Infinite-GOP equivalent; the same value Sunshine gives AMF.
        const int64_t kLongGop = 32767;

        if (m_cfg.codec == 1) {
            // USAGE first: it resets every other property to that usage's defaults.
            Set(AMF_VIDEO_ENCODER_HEVC_USAGE, (amf_int64)AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY);
            Set(AMF_VIDEO_ENCODER_HEVC_PROFILE, (amf_int64)(m_cfg.hdr ? AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN_10
                                                                      : AMF_VIDEO_ENCODER_HEVC_PROFILE_MAIN));
            Set(AMF_VIDEO_ENCODER_HEVC_TIER, (amf_int64)AMF_VIDEO_ENCODER_HEVC_TIER_MAIN);
            Set(AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET, (amf_int64)AMF_VIDEO_ENCODER_HEVC_QUALITY_PRESET_SPEED);
            Set(AMF_VIDEO_ENCODER_HEVC_LOWLATENCY_MODE, true);
            Set(AMF_VIDEO_ENCODER_HEVC_FRAMERATE, rate);
            Set(AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD, (amf_int64)AMF_VIDEO_ENCODER_HEVC_RATE_CONTROL_METHOD_CBR);
            Set(AMF_VIDEO_ENCODER_HEVC_FILLER_DATA_ENABLE, false);
            Set(AMF_VIDEO_ENCODER_HEVC_ENFORCE_HRD, true);
            Set(AMF_VIDEO_ENCODER_HEVC_INITIAL_VBV_BUFFER_FULLNESS, (amf_int64)64);
            Set(AMF_VIDEO_ENCODER_HEVC_MAX_NUM_REFRAMES, (amf_int64)1);
            Set(AMF_VIDEO_ENCODER_HEVC_GOP_SIZE, kLongGop);
            Set(AMF_VIDEO_ENCODER_HEVC_NUM_GOPS_PER_IDR, (amf_int64)0);   // IDRs only on request
            Set(AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE,
                (amf_int64)AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED);
            Set(AMF_VIDEO_ENCODER_HEVC_INTRA_REFRESH_NUM_CTBS_PER_SLOT,
                (amf_int64)(m_cfg.intra_refresh ? RefreshUnitsPerFrame(64) : 0));
            Set(AMF_VIDEO_ENCODER_HEVC_QUERY_TIMEOUT, (amf_int64)50);
            if (m_cfg.hdr) {
                Set(AMF_VIDEO_ENCODER_HEVC_COLOR_BIT_DEPTH, (amf_int64)AMF_COLOR_BIT_DEPTH_10);
                Set(AMF_VIDEO_ENCODER_HEVC_INPUT_COLOR_PROFILE,  (amf_int64)(m_cfg.hdr_limited ? AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 : AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_2020));
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE, (amf_int64)(m_cfg.hdr_limited ? AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 : AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_2020));
                Set(AMF_VIDEO_ENCODER_HEVC_INPUT_TRANSFER_CHARACTERISTIC,  (amf_int64)AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084);
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC, (amf_int64)AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084);
                Set(AMF_VIDEO_ENCODER_HEVC_INPUT_COLOR_PRIMARIES,  (amf_int64)AMF_COLOR_PRIMARIES_BT2020);
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES, (amf_int64)AMF_COLOR_PRIMARIES_BT2020);
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, !m_cfg.hdr_limited);
                SetHdrMetadata(AMF_VIDEO_ENCODER_HEVC_INPUT_HDR_METADATA);
            } else {
                Set(AMF_VIDEO_ENCODER_HEVC_COLOR_BIT_DEPTH, (amf_int64)AMF_COLOR_BIT_DEPTH_8);
                Set(AMF_VIDEO_ENCODER_HEVC_INPUT_COLOR_PROFILE,  (amf_int64)AMF_VIDEO_CONVERTER_COLOR_PROFILE_709);
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PROFILE, (amf_int64)AMF_VIDEO_CONVERTER_COLOR_PROFILE_709);
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_TRANSFER_CHARACTERISTIC, (amf_int64)AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709);
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_COLOR_PRIMARIES, (amf_int64)AMF_COLOR_PRIMARIES_BT709);
                Set(AMF_VIDEO_ENCODER_HEVC_OUTPUT_FULL_RANGE_COLOR, false);
            }
        } else if (m_cfg.codec == 2) {
            Set(AMF_VIDEO_ENCODER_AV1_USAGE, (amf_int64)AMF_VIDEO_ENCODER_AV1_USAGE_ULTRA_LOW_LATENCY);
            Set(AMF_VIDEO_ENCODER_AV1_PROFILE, (amf_int64)AMF_VIDEO_ENCODER_AV1_PROFILE_MAIN);
            Set(AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET, (amf_int64)AMF_VIDEO_ENCODER_AV1_QUALITY_PRESET_SPEED);
            Set(AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE,
                (amf_int64)AMF_VIDEO_ENCODER_AV1_ENCODING_LATENCY_MODE_LOWEST_LATENCY);
            // VCN4 pads AV1 to 64x16 by default (1080p codes as 1082); ask for
            // the exact size so the client's decoder gets the size it asked for.
            Set(AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE, (amf_int64)AMF_VIDEO_ENCODER_AV1_ALIGNMENT_MODE_NO_RESTRICTIONS);
            Set(AMF_VIDEO_ENCODER_AV1_FRAMERATE, rate);
            Set(AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD, (amf_int64)AMF_VIDEO_ENCODER_AV1_RATE_CONTROL_METHOD_CBR);
            Set(AMF_VIDEO_ENCODER_AV1_FILLER_DATA, false);
            Set(AMF_VIDEO_ENCODER_AV1_ENFORCE_HRD, true);
            Set(AMF_VIDEO_ENCODER_AV1_INITIAL_VBV_BUFFER_FULLNESS, (amf_int64)64);
            Set(AMF_VIDEO_ENCODER_AV1_MAX_NUM_REFRAMES, (amf_int64)1);
            Set(AMF_VIDEO_ENCODER_AV1_GOP_SIZE, (amf_int64)0);   // 0 = key frame on the first frame only
            Set(AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE,
                (amf_int64)AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_KEY_FRAME_ALIGNED);
            if (m_cfg.intra_refresh) {
                Set(AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE,
                    (amf_int64)AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE__CONTINUOUS);
                // AMD documents this only as ">= 1, how many stripes in a frame
                // for intra refresh", with no upper bound. One stripe per
                // 64-px superblock row is the finest split that is certainly
                // whole superblocks; refreshing one stripe per frame, the cycle
                // is `height / 64` frames (34 at 2160p: ~0.3 s at 120 fps),
                // FASTER and denser than the ~2.5 s NVENC/H.264/HEVC sweep. Not
                // stretched further without AV1-capable VCN hardware to measure
                // it on; IntraRefreshReadBack() logs what the session accepted.
                const int64_t stripes = (m_cfg.height + 63) / 64;
                Set(AMF_VIDEO_ENCODER_AV1_INTRAREFRESH_STRIPES, stripes > 0 ? stripes : (int64_t)1);
            } else {
                Set(AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE,
                    (amf_int64)AMF_VIDEO_ENCODER_AV1_INTRA_REFRESH_MODE__DISABLED);
            }
            Set(AMF_VIDEO_ENCODER_AV1_QUERY_TIMEOUT, (amf_int64)50);
            Set(AMF_VIDEO_ENCODER_AV1_COLOR_BIT_DEPTH,
                (amf_int64)(m_cfg.hdr ? AMF_COLOR_BIT_DEPTH_10 : AMF_COLOR_BIT_DEPTH_8));
            if (m_cfg.hdr) {
                Set(AMF_VIDEO_ENCODER_AV1_INPUT_COLOR_PROFILE,  (amf_int64)(m_cfg.hdr_limited ? AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 : AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_2020));
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PROFILE, (amf_int64)(m_cfg.hdr_limited ? AMF_VIDEO_CONVERTER_COLOR_PROFILE_2020 : AMF_VIDEO_CONVERTER_COLOR_PROFILE_FULL_2020));
                Set(AMF_VIDEO_ENCODER_AV1_INPUT_TRANSFER_CHARACTERISTIC,  (amf_int64)AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084);
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_TRANSFER_CHARACTERISTIC, (amf_int64)AMF_COLOR_TRANSFER_CHARACTERISTIC_SMPTE2084);
                Set(AMF_VIDEO_ENCODER_AV1_INPUT_COLOR_PRIMARIES,  (amf_int64)AMF_COLOR_PRIMARIES_BT2020);
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PRIMARIES, (amf_int64)AMF_COLOR_PRIMARIES_BT2020);
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_FULL_RANGE_COLOR, !m_cfg.hdr_limited);
                SetHdrMetadata(AMF_VIDEO_ENCODER_AV1_INPUT_HDR_METADATA);
            } else {
                Set(AMF_VIDEO_ENCODER_AV1_INPUT_COLOR_PROFILE,  (amf_int64)AMF_VIDEO_CONVERTER_COLOR_PROFILE_709);
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PROFILE, (amf_int64)AMF_VIDEO_CONVERTER_COLOR_PROFILE_709);
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_TRANSFER_CHARACTERISTIC, (amf_int64)AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709);
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_COLOR_PRIMARIES, (amf_int64)AMF_COLOR_PRIMARIES_BT709);
                Set(AMF_VIDEO_ENCODER_AV1_OUTPUT_FULL_RANGE_COLOR, false);
            }
        } else {
            Set(AMF_VIDEO_ENCODER_USAGE, (amf_int64)AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY);
            Set(AMF_VIDEO_ENCODER_PROFILE, (amf_int64)AMF_VIDEO_ENCODER_PROFILE_HIGH);
            Set(AMF_VIDEO_ENCODER_QUALITY_PRESET, (amf_int64)AMF_VIDEO_ENCODER_QUALITY_PRESET_SPEED);
            Set(AMF_VIDEO_ENCODER_LOWLATENCY_MODE, true);
            Set(AMF_VIDEO_ENCODER_FRAMERATE, rate);
            Set(AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD, (amf_int64)AMF_VIDEO_ENCODER_RATE_CONTROL_METHOD_CBR);
            Set(AMF_VIDEO_ENCODER_FILLER_DATA_ENABLE, false);
            Set(AMF_VIDEO_ENCODER_ENFORCE_HRD, true);
            Set(AMF_VIDEO_ENCODER_INITIAL_VBV_BUFFER_FULLNESS, (amf_int64)64);
            Set(AMF_VIDEO_ENCODER_B_PIC_PATTERN, (amf_int64)0);
            // AMD's H.264 API doc: IntraRefreshNumMBsPerSlot is "available only
            // when MaxOfReferenceFrames is greater than 1 and NumOfLTR is 0".
            // With one reference the sweep below was accepted and then never
            // ran. Two references costs one DPB slot and nothing on the wire
            // (still P-only, no B-frames, no LTR); one is kept without the sweep.
            Set(AMF_VIDEO_ENCODER_MAX_NUM_REFRAMES, (amf_int64)(m_cfg.intra_refresh ? 2 : 1));
            Set(AMF_VIDEO_ENCODER_IDR_PERIOD, kLongGop);
            Set(AMF_VIDEO_ENCODER_HEADER_INSERTION_SPACING, (amf_int64)0);
            Set(AMF_VIDEO_ENCODER_CABAC_ENABLE, (amf_int64)1);
            Set(AMF_VIDEO_ENCODER_INTRA_REFRESH_NUM_MBS_PER_SLOT,
                (amf_int64)(m_cfg.intra_refresh ? RefreshUnitsPerFrame(16) : 0));
            Set(AMF_VIDEO_ENCODER_QUERY_TIMEOUT, (amf_int64)50);
            Set(AMF_VIDEO_ENCODER_INPUT_COLOR_PROFILE,  (amf_int64)AMF_VIDEO_CONVERTER_COLOR_PROFILE_709);
            Set(AMF_VIDEO_ENCODER_OUTPUT_COLOR_PROFILE, (amf_int64)AMF_VIDEO_CONVERTER_COLOR_PROFILE_709);
            Set(AMF_VIDEO_ENCODER_OUTPUT_TRANSFER_CHARACTERISTIC, (amf_int64)AMF_COLOR_TRANSFER_CHARACTERISTIC_BT709);
            Set(AMF_VIDEO_ENCODER_OUTPUT_COLOR_PRIMARIES, (amf_int64)AMF_COLOR_PRIMARIES_BT709);
            Set(AMF_VIDEO_ENCODER_FULL_RANGE_COLOR, false);
        }
        ApplyRate();
    }

    void SetHdrMetadata(const wchar_t* property) {
        amf::AMFBufferPtr buf;
        if (m_ctx->AllocBuffer(amf::AMF_MEMORY_HOST, sizeof(AMFHDRMetadata), &buf) != AMF_OK || !buf) {
            LOG("⚠️  [AMF] could not allocate the HDR metadata buffer — stream is HDR10 without MDCV/CLL\n");
            return;
        }
        AMFHDRMetadata* md = (AMFHDRMetadata*)buf->GetNative();
        std::memset(md, 0, sizeof(*md));
        md->redPrimary[0]   = m_cfg.prim_r[0]; md->redPrimary[1]   = m_cfg.prim_r[1];
        md->greenPrimary[0] = m_cfg.prim_g[0]; md->greenPrimary[1] = m_cfg.prim_g[1];
        md->bluePrimary[0]  = m_cfg.prim_b[0]; md->bluePrimary[1]  = m_cfg.prim_b[1];
        md->whitePoint[0]   = m_cfg.white[0];  md->whitePoint[1]   = m_cfg.white[1];
        md->maxMasteringLuminance     = m_cfg.max_luma;
        md->minMasteringLuminance     = m_cfg.min_luma;
        md->maxContentLightLevel      = m_cfg.max_cll;
        md->maxFrameAverageLightLevel = m_cfg.max_fall;
        Set(property, static_cast<amf::AMFInterface*>(buf.GetPtr()));
    }

    // Collect whatever the encoder has ready, waiting up to `budget_ms` for
    // the first packet. Returns the packets appended (0 = none in time).
    int Drain(std::vector<uint8_t>& out, int budget_ms) {
        const ULONGLONG deadline = GetTickCount64() + (ULONGLONG)budget_ms;
        int got = 0;
        for (;;) {
            amf::AMFDataPtr data;
            AMF_RESULT r = m_enc->QueryOutput(&data);
            if (r == AMF_OK && data) {
                amf::AMFBufferPtr buffer(data);   // QueryInterface to AMFBuffer
                if (buffer) {
                    const uint8_t* p = (const uint8_t*)buffer->GetNative();
                    out.insert(out.end(), p, p + buffer->GetSize());
                    ++got;
                }
                return got;   // one packet per submitted frame
            }
            if (r != AMF_OK && r != AMF_REPEAT) { LogOnce("QueryOutput", r); return -1; }
            if (GetTickCount64() >= deadline) {
                LogOnce("QueryOutput (no packet within the frame budget)", AMF_REPEAT);
                return got;
            }
            // QUERY_TIMEOUT normally makes QueryOutput block; on drivers
            // without it, a short yield keeps this from spinning a core.
            Sleep(0);
        }
    }

    void LogOnce(const char* what, AMF_RESULT r) {
        const uint64_t n = ++m_errors;
        if (n <= 3 || n % 600 == 0)
            LOG("❌ [AMF] %s: %s (%d) — occurrence %llu\n", what, ResultName(r), (int)r,
                (unsigned long long)n);
    }

    void Shutdown() {
        if (m_enc) { m_enc->Terminate(); m_enc.Release(); }
        if (m_ctx) { m_ctx->Terminate(); m_ctx.Release(); }
        if (m_tex) { m_tex->Release(); m_tex = nullptr; }
    }

    NovaHwConfig          m_cfg;
    amf::AMFContextPtr    m_ctx;
    amf::AMFComponentPtr  m_enc;
    ID3D11Texture2D*      m_tex    = nullptr;
    bool                  m_first  = true;
    uint64_t              m_errors = 0;
};

} // namespace

NovaHwEncoder* NovaCreateAmfEncoder() { return new AmfEncoder(); }

bool NovaAmfRuntimeAvailable() { return LoadRuntime() != nullptr; }

// Creating the component is the first gate (an iGPU without AV1 encode answers
// AMF_CODEC_NOT_SUPPORTED there, live on the 9800X3D's RDNA 2 iGPU), but not
// proof on every driver, so a small ULL Init must succeed as well.
int NovaAmfProbeCodec(ID3D11Device* device, int codec) {
    amf::AMFFactory* factory = LoadRuntime();
    if (!factory || !device) return -1;

    // As Init() does: AMF may drive the immediate context from its threads.
    ID3D10Multithread* mt = nullptr;
    if (SUCCEEDED(device->QueryInterface(__uuidof(ID3D10Multithread), (void**)&mt))) {
        mt->SetMultithreadProtected(TRUE);
        mt->Release();
    }

    amf::AMFContextPtr ctx;
    if (factory->CreateContext(&ctx) != AMF_OK || !ctx) return -2;
    AMF_RESULT r = ctx->InitDX11(device, amf::AMF_DX11_1);
    if (r != AMF_OK) {
        ctx->Terminate();
        return -3;
    }

    const wchar_t* component = codec == 1 ? AMFVideoEncoder_HEVC
                             : codec == 2 ? AMFVideoEncoder_AV1
                             :              AMFVideoEncoderVCE_AVC;
    int supported = 0;
    const char* step = "CreateComponent";
    amf::AMFComponentPtr enc;
    r = factory->CreateComponent(ctx, component, &enc);
    if (r == AMF_OK && enc) {
        switch (codec) {
        case 1:  enc->SetProperty(AMF_VIDEO_ENCODER_HEVC_USAGE, (amf_int64)AMF_VIDEO_ENCODER_HEVC_USAGE_ULTRA_LOW_LATENCY); break;
        case 2:  enc->SetProperty(AMF_VIDEO_ENCODER_AV1_USAGE,  (amf_int64)AMF_VIDEO_ENCODER_AV1_USAGE_ULTRA_LOW_LATENCY);  break;
        default: enc->SetProperty(AMF_VIDEO_ENCODER_USAGE,      (amf_int64)AMF_VIDEO_ENCODER_USAGE_ULTRA_LOW_LATENCY);      break;
        }
        step = "Init(NV12 1280x720)";
        r = enc->Init(amf::AMF_SURFACE_NV12, 1280, 720);
        supported = (r == AMF_OK) ? 1 : 0;
        enc->Terminate();
        enc.Release();
    }
    ctx->Terminate();
    LOG("[AMF] probe %S: %s (%s %s)\n", component, supported ? "supported" : "NOT supported",
        step, ResultName(r));
    return supported;
}
