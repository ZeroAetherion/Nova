// vpl_encoder.cpp — Intel Video Processing Library (Quick Sync) backend.
//
// The libvpl DISPATCHER (MIT, vendored in third_party/libvpl and compiled into
// nova_shim.dll by build.rs) finds the Intel GPU runtime the graphics driver
// installed (libmfx64-gen.dll for Xe / Arc and newer iGPUs) and loads it at
// run time. No Intel SDK is needed to build, and a PC without an Intel GPU
// simply finds no implementation.
//
// Input is zero-copy where the runtime allows it: the conversion shaders draw
// into our own NV12/P010 texture and mfxMemoryInterface::ImportFrameSurface
// (API 2.10+) hands that texture to the encoder, mapping it when it can and
// copying on the GPU when it cannot. Runtimes without the memory interface
// (the legacy Media SDK runtime of pre-Xe iGPUs) are refused with a clear log
// line instead of a slow CPU readback path.
//
// Configuration mirrors Nova's NVENC session: best-speed target usage, CBR with
// a 4-frame buffer, one reference, no B-frames, IDRs on request only, vertical
// intra refresh for Echo sessions, BT.709 limited / BT.2020 PQ full range
// signalling, HDR10 SEI on IDRs, and AV1 WITHOUT IVF headers (VPL's default is
// to write them, the same trap that broke NVENC AV1 on 2026-07-11).

#ifndef ONEVPL_EXPERIMENTAL
#define ONEVPL_EXPERIMENTAL   // mfxMemoryInterface / mfxSurfaceD3D11Tex2D
#endif

#include "hwenc.h"

#include <windows.h>
#include <dxgi1_2.h>
#include <d3d10.h>   // ID3D10Multithread
#include <cstring>
#include <cstdio>
#include <atomic>
#include <string>

#include "vpl/mfx.h"

#define LOG(...) NovaShimLogExternal(__VA_ARGS__)

namespace {

const char* StatusName(mfxStatus s) {
    switch (s) {
        case MFX_ERR_NONE:                 return "MFX_ERR_NONE";
        case MFX_ERR_UNSUPPORTED:          return "MFX_ERR_UNSUPPORTED";
        case MFX_ERR_NOT_FOUND:            return "MFX_ERR_NOT_FOUND";
        case MFX_ERR_INVALID_VIDEO_PARAM:  return "MFX_ERR_INVALID_VIDEO_PARAM";
        case MFX_ERR_INCOMPATIBLE_VIDEO_PARAM: return "MFX_ERR_INCOMPATIBLE_VIDEO_PARAM";
        case MFX_ERR_DEVICE_FAILED:        return "MFX_ERR_DEVICE_FAILED";
        case MFX_ERR_NOT_ENOUGH_BUFFER:    return "MFX_ERR_NOT_ENOUGH_BUFFER";
        case MFX_ERR_MORE_DATA:            return "MFX_ERR_MORE_DATA";
        case MFX_ERR_INVALID_HANDLE:       return "MFX_ERR_INVALID_HANDLE";
        case MFX_ERR_NULL_PTR:             return "MFX_ERR_NULL_PTR";
        case MFX_WRN_DEVICE_BUSY:          return "MFX_WRN_DEVICE_BUSY";
        case MFX_WRN_INCOMPATIBLE_VIDEO_PARAM: return "MFX_WRN_INCOMPATIBLE_VIDEO_PARAM";
        case MFX_WRN_PARTIAL_ACCELERATION: return "MFX_WRN_PARTIAL_ACCELERATION";
        default:                           return "mfxStatus";
    }
}

mfxU16 Align16(int v) { return (mfxU16)((v + 15) & ~15); }

// The DXGI adapter index of `device`, which is what the dispatcher filters on.
int AdapterIndexOf(ID3D11Device* device) {
    int index = -1;
    IDXGIDevice* dxgiDev = nullptr;
    IDXGIAdapter* adapter = nullptr;
    IDXGIFactory1* factory = nullptr;
    DXGI_ADAPTER_DESC want = {};
    if (SUCCEEDED(device->QueryInterface(__uuidof(IDXGIDevice), (void**)&dxgiDev)) &&
        SUCCEEDED(dxgiDev->GetAdapter(&adapter)) && SUCCEEDED(adapter->GetDesc(&want)) &&
        SUCCEEDED(CreateDXGIFactory1(__uuidof(IDXGIFactory1), (void**)&factory))) {
        IDXGIAdapter1* a = nullptr;
        for (UINT i = 0; factory->EnumAdapters1(i, &a) != DXGI_ERROR_NOT_FOUND; ++i) {
            DXGI_ADAPTER_DESC1 d = {};
            a->GetDesc1(&d);
            a->Release();
            if (d.AdapterLuid.LowPart == want.AdapterLuid.LowPart &&
                d.AdapterLuid.HighPart == want.AdapterLuid.HighPart) { index = (int)i; break; }
        }
    }
    if (factory) factory->Release();
    if (adapter) adapter->Release();
    if (dxgiDev) dxgiDev->Release();
    return index;
}

// A loader filtered to hardware implementations reachable through D3D11,
// optionally pinned to one adapter. Caller owns it (MFXUnload).
mfxLoader MakeLoader(int adapterIndex) {
    mfxLoader loader = MFXLoad();
    if (!loader) return nullptr;
    auto filter = [&](const char* name, mfxU32 value) {
        mfxConfig c = MFXCreateConfig(loader);
        mfxVariant v = {};
        v.Version.Version = MFX_VARIANT_VERSION;
        v.Type     = MFX_VARIANT_TYPE_U32;
        v.Data.U32 = value;
        MFXSetConfigFilterProperty(c, (const mfxU8*)name, v);
    };
    filter("mfxImplDescription.Impl", MFX_IMPL_TYPE_HARDWARE);
    filter("mfxImplDescription.AccelerationMode", MFX_ACCEL_MODE_VIA_D3D11);
    if (adapterIndex >= 0) filter("DXGIAdapterIndex", (mfxU32)adapterIndex);
    return loader;
}

std::atomic<int> g_runtimeProbe{-1};   // -1 unknown, 0 absent, 1 present

class VplEncoder final : public NovaHwEncoder {
public:
    ~VplEncoder() override { Shutdown(); }

    const char* Name() const override { return "QSV"; }

    int Init(ID3D11Device* device, ID3D11DeviceContext*, const NovaHwConfig& cfg) override {
        m_cfg = cfg;
        if (m_cfg.hdr && m_cfg.codec == 0) {
            LOG("❌ [QSV] H.264 has no 10-bit profile on Quick Sync — HDR needs HEVC or AV1\n");
            return -1;
        }

        // The runtime submits on the device's immediate context from its own
        // threads; the conversion draws on the same context from ours.
        ID3D10Multithread* mt = nullptr;
        if (SUCCEEDED(device->QueryInterface(__uuidof(ID3D10Multithread), (void**)&mt))) {
            mt->SetMultithreadProtected(TRUE);
            mt->Release();
        }

        const int adapter = AdapterIndexOf(device);
        m_loader = MakeLoader(adapter);
        if (!m_loader) { LOG("❌ [QSV] MFXLoad failed\n"); return -2; }
        mfxStatus s = MFXCreateSession(m_loader, 0, &m_session);
        if (s != MFX_ERR_NONE) {
            LOG("❌ [QSV] no Intel GPU runtime for DXGI adapter %d: %s (%d) — install the Intel "
                "graphics driver, or this is not an Intel adapter\n", adapter, StatusName(s), (int)s);
            return -3;
        }
        mfxVersion ver = {};
        MFXQueryVersion(m_session, &ver);
        s = MFXVideoCORE_SetHandle(m_session, MFX_HANDLE_D3D11_DEVICE, device);
        if (s != MFX_ERR_NONE) { LOG("❌ [QSV] SetHandle(D3D11): %s (%d)\n", StatusName(s), (int)s); return -4; }

        s = MFXGetMemoryInterface(m_session, &m_mem);
        if (s != MFX_ERR_NONE || !m_mem) {
            LOG("❌ [QSV] runtime API %u.%u has no memory interface (needs 2.10+, Xe/Arc driver) — "
                "texture import unavailable\n", ver.Major, ver.Minor);
            return -5;
        }

        // Ladder: the low-power (VDEnc) path first — it is the low-latency one
        // and the only one Arc has for HEVC/AV1 — then the shader path, then
        // without intra refresh, which older parts lack for some codecs.
        const struct { mfxU16 lowPower; bool intra; } attempts[] = {
            { MFX_CODINGOPTION_ON,  m_cfg.intra_refresh },
            { MFX_CODINGOPTION_OFF, m_cfg.intra_refresh },
            { MFX_CODINGOPTION_ON,  false },
            { MFX_CODINGOPTION_OFF, false },
        };
        for (const auto& a : attempts) {
            if (!m_cfg.intra_refresh && a.intra) continue;
            BuildParams(a.lowPower, a.intra);
            s = MFXVideoENCODE_Init(m_session, &m_par);
            if (s >= MFX_ERR_NONE) { m_intraOn = a.intra; m_lowPower = a.lowPower; break; }
            LOG("⚠️  [QSV] ENCODE_Init (lowpower=%s, intra refresh=%s): %s (%d)\n",
                a.lowPower == MFX_CODINGOPTION_ON ? "on" : "off", a.intra ? "on" : "off",
                StatusName(s), (int)s);
        }
        if (s < MFX_ERR_NONE) {
            LOG("❌ [QSV] no encoder configuration accepted for %s %dx%d%s\n",
                CodecName(), m_cfg.width, m_cfg.height, m_cfg.hdr ? " 10-bit" : "");
            return -6;
        }
        m_inited = true;
        // A warning from ENCODE_Init means the runtime corrected something,
        // and IntRefCycleSize is the usual casualty (it is clamped to the
        // macroblock columns a vertical sweep can walk). Report what the
        // session really holds, not what was asked for.
        const std::string intraReadBack = IntraRefreshReadBack(s);

        // Bitstream buffer: worst case for one frame (an IDR) at this size.
        m_bsBuf.resize((size_t)m_cfg.width * m_cfg.height * 3 / 2 + (1 << 20));

        D3D11_TEXTURE2D_DESC td = {};
        td.Width            = Align16(m_cfg.width);
        td.Height           = Align16(m_cfg.height);
        td.MipLevels        = 1;
        td.ArraySize        = 1;
        td.Format           = m_cfg.hdr ? DXGI_FORMAT_P010 : DXGI_FORMAT_NV12;
        td.SampleDesc.Count = 1;
        td.Usage            = D3D11_USAGE_DEFAULT;
        td.BindFlags        = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        // SHARED lets the runtime map the texture instead of copying it.
        td.MiscFlags        = D3D11_RESOURCE_MISC_SHARED;
        HRESULT hr = device->CreateTexture2D(&td, nullptr, &m_tex);
        if (FAILED(hr)) {
            td.MiscFlags = 0;
            hr = device->CreateTexture2D(&td, nullptr, &m_tex);
        }
        if (FAILED(hr)) { LOG("❌ [QSV] input texture: 0x%08X\n", (unsigned)hr); return -7; }

        LOG("✅ QSV READY (%s @ %dx%d, %d Kbps CBR, %d fps, %s, runtime API %u.%u, adapter %d, "
            "lowpower %s, intra refresh %s)\n",
            CodecName(), m_cfg.width, m_cfg.height, m_cfg.bitrate_kbps, m_cfg.fps,
            m_cfg.hdr ? "HDR10 P010 BT.2020 PQ" : "SDR NV12 BT.709", ver.Major, ver.Minor, adapter,
            m_lowPower == MFX_CODINGOPTION_ON ? "on" : "off", intraReadBack.c_str());
        return 0;
    }

    ID3D11Texture2D* InputTexture() override { return m_tex; }

    int Encode(bool force_idr, uint64_t frame_index, std::vector<uint8_t>& out) override {
        if (!m_inited || !m_tex) return -1;

        mfxSurfaceD3D11Tex2D ext = {};
        ext.SurfaceInterface.Header.SurfaceType  = MFX_SURFACE_TYPE_D3D11_TEX2D;
        ext.SurfaceInterface.Header.SurfaceFlags = MFX_SURFACE_FLAG_IMPORT_SHARED | MFX_SURFACE_FLAG_IMPORT_COPY;
        ext.SurfaceInterface.Header.StructSize   = sizeof(ext);
        ext.texture2D = m_tex;
        mfxFrameSurface1* surf = nullptr;
        mfxStatus s = m_mem->ImportFrameSurface(m_mem, MFX_SURFACE_COMPONENT_ENCODE,
                                                &ext.SurfaceInterface.Header, &surf);
        if (s != MFX_ERR_NONE || !surf) { LogOnce("ImportFrameSurface", s); return -2; }
        if (!m_importLogged) {
            m_importLogged = true;
            LOG("[QSV] input texture imported by %s\n",
                (ext.SurfaceInterface.Header.SurfaceFlags & MFX_SURFACE_FLAG_IMPORT_SHARED)
                    ? "mapping (zero-copy)" : "GPU copy");
        }
        surf->Info = m_par.mfx.FrameInfo;
        surf->Data.TimeStamp = frame_index * 90000ULL / (uint64_t)(m_cfg.fps > 0 ? m_cfg.fps : 60);
        surf->Data.FrameOrder = (mfxU32)frame_index;

        mfxEncodeCtrl ctrl = {};
        mfxEncodeCtrl* pctrl = nullptr;
        if (force_idr || m_first) {
            m_first = false;
            ctrl.FrameType = MFX_FRAMETYPE_I | MFX_FRAMETYPE_IDR | MFX_FRAMETYPE_REF;
            pctrl = &ctrl;
        }

        mfxBitstream bs = {};
        bs.Data      = m_bsBuf.data();
        bs.MaxLength = (mfxU32)m_bsBuf.size();
        mfxSyncPoint sync = nullptr;
        for (int tries = 0; ; ++tries) {
            s = MFXVideoENCODE_EncodeFrameAsync(m_session, pctrl, surf, &bs, &sync);
            if (s != MFX_WRN_DEVICE_BUSY || tries >= 100) break;
            Sleep(1);
        }
        surf->FrameInterface->Release(surf);   // the runtime holds its own reference
        if (s == MFX_ERR_MORE_DATA) return 0;  // buffered (cannot happen with no B-frames)
        if (s < MFX_ERR_NONE || !sync) { LogOnce("EncodeFrameAsync", s); return -3; }

        s = MFXVideoCORE_SyncOperation(m_session, sync, 1000);
        if (s != MFX_ERR_NONE) { LogOnce("SyncOperation", s); return -4; }
        out.insert(out.end(), bs.Data + bs.DataOffset, bs.Data + bs.DataOffset + bs.DataLength);
        return (int)bs.DataLength;
    }

    int Reconfigure(int bitrate_kbps, int fps) override {
        if (!m_inited || bitrate_kbps <= 0) return -1;
        m_cfg.bitrate_kbps = bitrate_kbps;
        if (fps > 0) m_cfg.fps = fps;
        BuildParams(m_lowPower, m_intraOn);
        mfxStatus s = MFXVideoENCODE_Reset(m_session, &m_par);
        if (s < MFX_ERR_NONE) {
            LOG("❌ [QSV] Reset to %d Kbps: %s (%d)\n", bitrate_kbps, StatusName(s), (int)s);
            return -2;
        }
        LOG("📊 QSV reconfigured: CBR bitrate=%d Kbps fps=%d\n", bitrate_kbps, m_cfg.fps);
        return 0;
    }

private:
    const char* CodecName() const {
        return m_cfg.codec == 1 ? "hevc" : m_cfg.codec == 2 ? "av1" : "h264";
    }

    std::string IntraRefreshReadBack(mfxStatus initStatus) {
        if (!m_cfg.intra_refresh) return "off";
        if (!m_intraOn) return "REQUESTED but refused by every configuration — repairs are IDR-only";
        mfxExtCodingOption2 co2 = {};
        co2.Header.BufferId = MFX_EXTBUFF_CODING_OPTION2;
        co2.Header.BufferSz = sizeof(co2);
        mfxExtBuffer* ext[] = { &co2.Header };
        mfxVideoParam got = {};
        got.ExtParam    = ext;
        got.NumExtParam = 1;
        const mfxStatus s = MFXVideoENCODE_GetVideoParam(m_session, &got);
        if (s != MFX_ERR_NONE)
            return std::string("ON (read-back unavailable: ") + StatusName(s) + ")";
        if (co2.IntRefType == MFX_REFRESH_NO || co2.IntRefCycleSize < 2)
            return "REQUESTED but the runtime holds no sweep";
        const int fps = m_cfg.fps > 0 ? m_cfg.fps : 60;
        char line[160];
        snprintf(line, sizeof(line), "ON, %s, cycle %u frames (%.1f s)%s",
                 co2.IntRefType == MFX_REFRESH_VERTICAL ? "vertical" : "horizontal/slice",
                 (unsigned)co2.IntRefCycleSize, (double)co2.IntRefCycleSize / fps,
                 initStatus > MFX_ERR_NONE ? ", corrected by the runtime" : "");
        return line;
    }

    void BuildParams(mfxU16 lowPower, bool intra) {
        std::memset(&m_par, 0, sizeof(m_par));
        const int fps = m_cfg.fps > 0 ? m_cfg.fps : 60;

        mfxInfoMFX& mfx = m_par.mfx;
        mfx.CodecId = m_cfg.codec == 1 ? MFX_CODEC_HEVC : m_cfg.codec == 2 ? MFX_CODEC_AV1 : MFX_CODEC_AVC;
        mfx.CodecProfile = m_cfg.codec == 1 ? (m_cfg.hdr ? MFX_PROFILE_HEVC_MAIN10 : MFX_PROFILE_HEVC_MAIN)
                         : m_cfg.codec == 2 ? MFX_PROFILE_AV1_MAIN
                         :                    MFX_PROFILE_AVC_HIGH;
        mfx.TargetUsage       = MFX_TARGETUSAGE_BEST_SPEED;
        mfx.LowPower          = lowPower;
        mfx.RateControlMethod = MFX_RATECONTROL_CBR;
        mfx.GopPicSize        = 0xFFFF;   // IDRs on request only
        mfx.GopRefDist        = 1;        // no B-frames
        mfx.IdrInterval       = 0;
        mfx.NumRefFrame       = 1;
        mfx.NumSlice          = 1;

        // kbps fields are 16-bit: scale through BRCParamMultiplier above 65 Mbps.
        const uint32_t kbps   = (uint32_t)(m_cfg.bitrate_kbps > 0 ? m_cfg.bitrate_kbps : 1000);
        const uint32_t vbvKB  = kbps / 8 / (uint32_t)fps * (uint32_t)(m_cfg.vbv_frames > 0 ? m_cfg.vbv_frames : 4);
        uint32_t mult = 1;
        while (kbps / mult > 0xFFFF || vbvKB / mult > 0xFFFF) ++mult;
        mfx.BRCParamMultiplier = (mfxU16)mult;
        mfx.TargetKbps         = (mfxU16)(kbps / mult);
        mfx.MaxKbps            = (mfxU16)(kbps / mult);
        mfx.BufferSizeInKB     = (mfxU16)((vbvKB > 0 ? vbvKB : 1) / mult);
        mfx.InitialDelayInKB   = (mfxU16)(mfx.BufferSizeInKB / 2);

        mfxFrameInfo& fi = mfx.FrameInfo;
        fi.FourCC        = m_cfg.hdr ? MFX_FOURCC_P010 : MFX_FOURCC_NV12;
        fi.ChromaFormat  = MFX_CHROMAFORMAT_YUV420;
        fi.PicStruct     = MFX_PICSTRUCT_PROGRESSIVE;
        fi.Width         = Align16(m_cfg.width);
        fi.Height        = Align16(m_cfg.height);
        fi.CropW         = (mfxU16)m_cfg.width;
        fi.CropH         = (mfxU16)m_cfg.height;
        fi.FrameRateExtN = (mfxU32)fps;
        fi.FrameRateExtD = 1;
        fi.BitDepthLuma  = fi.BitDepthChroma = m_cfg.hdr ? 10 : 8;
        fi.Shift         = m_cfg.hdr ? 1 : 0;   // P010 keeps the 10 bits in the high end

        m_par.IOPattern  = MFX_IOPATTERN_IN_VIDEO_MEMORY;
        m_par.AsyncDepth = 1;

        m_ext.clear();

        std::memset(&m_co2, 0, sizeof(m_co2));
        m_co2.Header.BufferId = MFX_EXTBUFF_CODING_OPTION2;
        m_co2.Header.BufferSz = sizeof(m_co2);
        m_co2.RepeatPPS = MFX_CODINGOPTION_OFF;
        if (intra) {
            m_co2.IntRefType      = MFX_REFRESH_VERTICAL;
            m_co2.IntRefCycleSize = (mfxU16)(fps * 5 / 2);   // ~2.5 s per sweep, as NVENC's
        }
        m_ext.push_back(&m_co2.Header);

        std::memset(&m_co3, 0, sizeof(m_co3));
        m_co3.Header.BufferId = MFX_EXTBUFF_CODING_OPTION3;
        m_co3.Header.BufferSz = sizeof(m_co3);
        m_co3.ScenarioInfo    = MFX_SCENARIO_REMOTE_GAMING;
        m_ext.push_back(&m_co3.Header);

        std::memset(&m_vsi, 0, sizeof(m_vsi));
        m_vsi.Header.BufferId          = MFX_EXTBUFF_VIDEO_SIGNAL_INFO;
        m_vsi.Header.BufferSz          = sizeof(m_vsi);
        m_vsi.VideoFormat              = 5;   // unspecified
        m_vsi.ColourDescriptionPresent = 1;
        if (m_cfg.hdr) {
            m_vsi.VideoFullRange          = m_cfg.hdr_limited ? 0 : 1;
            m_vsi.ColourPrimaries         = 9;    // BT.2020
            m_vsi.TransferCharacteristics = 16;   // SMPTE ST 2084 (PQ)
            m_vsi.MatrixCoefficients      = 9;    // BT.2020 NCL
        } else {
            m_vsi.VideoFullRange          = 0;
            m_vsi.ColourPrimaries         = 1;    // BT.709
            m_vsi.TransferCharacteristics = 1;
            m_vsi.MatrixCoefficients      = 1;
        }
        m_ext.push_back(&m_vsi.Header);

        if (m_cfg.hdr) {
            std::memset(&m_mdcv, 0, sizeof(m_mdcv));
            m_mdcv.Header.BufferId     = MFX_EXTBUFF_MASTERING_DISPLAY_COLOUR_VOLUME;
            m_mdcv.Header.BufferSz     = sizeof(m_mdcv);
            m_mdcv.InsertPayloadToggle = MFX_PAYLOAD_IDR;
            // HEVC SEI order, G then B then R — what the runtime writes verbatim.
            m_mdcv.DisplayPrimariesX[0] = m_cfg.prim_g[0]; m_mdcv.DisplayPrimariesY[0] = m_cfg.prim_g[1];
            m_mdcv.DisplayPrimariesX[1] = m_cfg.prim_b[0]; m_mdcv.DisplayPrimariesY[1] = m_cfg.prim_b[1];
            m_mdcv.DisplayPrimariesX[2] = m_cfg.prim_r[0]; m_mdcv.DisplayPrimariesY[2] = m_cfg.prim_r[1];
            m_mdcv.WhitePointX = m_cfg.white[0];
            m_mdcv.WhitePointY = m_cfg.white[1];
            m_mdcv.MaxDisplayMasteringLuminance = m_cfg.max_luma;
            m_mdcv.MinDisplayMasteringLuminance = m_cfg.min_luma;
            m_ext.push_back(&m_mdcv.Header);

            std::memset(&m_cll, 0, sizeof(m_cll));
            m_cll.Header.BufferId          = MFX_EXTBUFF_CONTENT_LIGHT_LEVEL_INFO;
            m_cll.Header.BufferSz          = sizeof(m_cll);
            m_cll.InsertPayloadToggle      = MFX_PAYLOAD_IDR;
            m_cll.MaxContentLightLevel     = m_cfg.max_cll;
            m_cll.MaxPicAverageLightLevel  = m_cfg.max_fall;
            m_ext.push_back(&m_cll.Header);
        }

        if (m_cfg.codec == 2) {
            std::memset(&m_av1bs, 0, sizeof(m_av1bs));
            m_av1bs.Header.BufferId = MFX_EXTBUFF_AV1_BITSTREAM_PARAM;
            m_av1bs.Header.BufferSz = sizeof(m_av1bs);
            m_av1bs.WriteIVFHeaders = MFX_CODINGOPTION_OFF;   // Moonlight wants bare OBUs
            m_ext.push_back(&m_av1bs.Header);
        }

        m_par.ExtParam    = m_ext.data();
        m_par.NumExtParam = (mfxU16)m_ext.size();
    }

    void LogOnce(const char* what, mfxStatus s) {
        const uint64_t n = ++m_errors;
        if (n <= 3 || n % 600 == 0)
            LOG("❌ [QSV] %s: %s (%d) — occurrence %llu\n", what, StatusName(s), (int)s,
                (unsigned long long)n);
    }

    void Shutdown() {
        if (m_inited) { MFXVideoENCODE_Close(m_session); m_inited = false; }
        if (m_session) { MFXClose(m_session); m_session = nullptr; }
        if (m_loader)  { MFXUnload(m_loader); m_loader = nullptr; }
        if (m_tex)     { m_tex->Release(); m_tex = nullptr; }
        m_mem = nullptr;
    }

    NovaHwConfig         m_cfg;
    mfxLoader            m_loader  = nullptr;
    mfxSession           m_session = nullptr;
    mfxMemoryInterface*  m_mem     = nullptr;
    bool                 m_inited  = false;
    bool                 m_first   = true;
    bool                 m_intraOn = false;
    bool                 m_importLogged = false;
    mfxU16               m_lowPower = MFX_CODINGOPTION_ON;
    uint64_t             m_errors  = 0;
    ID3D11Texture2D*     m_tex     = nullptr;
    std::vector<mfxU8>   m_bsBuf;

    mfxVideoParam                       m_par   = {};
    std::vector<mfxExtBuffer*>          m_ext;
    mfxExtCodingOption2                 m_co2   = {};
    mfxExtCodingOption3                 m_co3   = {};
    mfxExtVideoSignalInfo               m_vsi   = {};
    mfxExtMasteringDisplayColourVolume  m_mdcv  = {};
    mfxExtContentLightLevelInfo         m_cll   = {};
    mfxExtAV1BitstreamParam             m_av1bs = {};
};

} // namespace

NovaHwEncoder* NovaCreateVplEncoder() { return new VplEncoder(); }

bool NovaVplRuntimeAvailable() {
    int known = g_runtimeProbe.load();
    if (known >= 0) return known == 1;
    // Any hardware D3D11 implementation at all. Enumeration only reads the
    // driver's registration; no session or device is created.
    bool present = false;
    if (mfxLoader loader = MakeLoader(-1)) {
        mfxImplDescription* desc = nullptr;
        if (MFXEnumImplementations(loader, 0, MFX_IMPLCAPS_IMPLDESCSTRUCTURE, (mfxHDL*)&desc) == MFX_ERR_NONE && desc) {
            present = true;
            MFXDispReleaseImplDescription(loader, desc);
        }
        MFXUnload(loader);
    }
    g_runtimeProbe.store(present ? 1 : 0);
    return present;
}

// MFXVideoENCODE_Query on a session for the device's own adapter: the runtime
// answers MFX_ERR_UNSUPPORTED for a codec the GPU cannot encode (AV1 before
// Arc / Xe-LPG). Low-power first, then the shader path, as Init() tries them.
int NovaVplProbeCodec(ID3D11Device* device, int codec) {
    if (!device || !NovaVplRuntimeAvailable()) return -1;
    const int adapter = AdapterIndexOf(device);
    mfxLoader loader = MakeLoader(adapter);
    if (!loader) return -2;
    mfxSession session = nullptr;
    mfxStatus s = MFXCreateSession(loader, 0, &session);
    if (s != MFX_ERR_NONE) {
        MFXUnload(loader);
        return -3;   // not an Intel adapter, or no runtime for it
    }
    MFXVideoCORE_SetHandle(session, MFX_HANDLE_D3D11_DEVICE, device);

    const mfxU32 codecId = codec == 1 ? MFX_CODEC_HEVC : codec == 2 ? MFX_CODEC_AV1 : MFX_CODEC_AVC;
    int supported = 0;
    for (mfxU16 lowPower : { (mfxU16)MFX_CODINGOPTION_ON, (mfxU16)MFX_CODINGOPTION_OFF }) {
        mfxVideoParam in = {};
        in.mfx.CodecId           = codecId;
        in.mfx.CodecProfile      = codec == 1 ? MFX_PROFILE_HEVC_MAIN
                                 : codec == 2 ? MFX_PROFILE_AV1_MAIN : MFX_PROFILE_AVC_HIGH;
        in.mfx.TargetUsage       = MFX_TARGETUSAGE_BEST_SPEED;
        in.mfx.LowPower          = lowPower;
        in.mfx.RateControlMethod = MFX_RATECONTROL_CBR;
        in.mfx.TargetKbps        = 5000;
        in.mfx.MaxKbps           = 5000;
        in.mfx.GopRefDist        = 1;
        in.mfx.NumRefFrame       = 1;
        mfxFrameInfo& fi = in.mfx.FrameInfo;
        fi.FourCC        = MFX_FOURCC_NV12;
        fi.ChromaFormat  = MFX_CHROMAFORMAT_YUV420;
        fi.PicStruct     = MFX_PICSTRUCT_PROGRESSIVE;
        fi.Width         = 1280;
        fi.Height        = 720;
        fi.CropW         = 1280;
        fi.CropH         = 720;
        fi.FrameRateExtN = 60;
        fi.FrameRateExtD = 1;
        in.IOPattern     = MFX_IOPATTERN_IN_VIDEO_MEMORY;
        mfxVideoParam out = in;
        s = MFXVideoENCODE_Query(session, &in, &out);
        if (s >= MFX_ERR_NONE) { supported = 1; break; }   // a warning = supported, with corrections
    }
    MFXClose(session);
    MFXUnload(loader);
    LOG("[QSV] probe %s on adapter %d: %s (%s)\n",
        codec == 1 ? "HEVC" : codec == 2 ? "AV1" : "H.264", adapter,
        supported ? "supported" : "NOT supported", StatusName(s));
    return supported;
}
