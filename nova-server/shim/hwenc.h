// hwenc.h — the seam between shim.cpp and the non-NVIDIA hardware encoders.
//
// NVENC is NOT behind this interface and must not be moved behind it: its
// encode path (RFI, LTR, the repair ladder, the intra-refresh tiers, the
// benchmark hooks) is shim.cpp's own and stays exactly as it is. AMD AMF and
// Intel VPL plug in here instead, and share only what is vendor-neutral:
// the capture-to-YUV conversion (cursor, snapshot, scaling, SDR/HDR shaders),
// the forced-IDR flag and the repair queue, and the recorder tee.
//
// A backend owns one NV12 (SDR) or P010 (HDR) texture on the session's D3D11
// device. shim.cpp's conversion shaders draw into it, then Encode() hands that
// texture to the vendor runtime and returns one access unit: Annex-B for
// H.264/HEVC, low-overhead OBUs (never IVF) for AV1.
//
// Neither backend links anything from a vendor at build time. AMF is loaded
// from amfrt64.dll (AMD Adrenalin driver) and VPL through the vendored libvpl
// dispatcher, which finds the Intel GPU runtime the driver installed. On a PC
// without that driver the probe answers false and nothing else happens.
#pragma once

#include <d3d11.h>
#include <cstdint>
#include <vector>

enum NovaHwBackend {
    NOVA_HW_AMF = 1,
    NOVA_HW_QSV = 2,
};

struct NovaHwConfig {
    int  width         = 0;
    int  height        = 0;
    int  fps           = 60;
    int  bitrate_kbps  = 0;
    int  codec         = 0;     // 0 = H.264, 1 = HEVC, 2 = AV1 (shim.cpp's numbering)
    bool hdr           = false; // 10-bit BT.2020 PQ
    bool hdr_limited   = false; // HDR only: studio range instead of full (what the HDR shaders write)
    bool intra_refresh = false; // rolling intra sweep (Echo sessions only, as for NVENC)
    int  vbv_frames    = 4;     // VBV depth in frames, NVENC's kVbvFrames

    // HDR10 static metadata, in the units HEVC SEI uses (and both runtimes take):
    // primaries / white point in 1/50000, luminance in 1/10000 nit.
    uint16_t prim_r[2] = {}, prim_g[2] = {}, prim_b[2] = {}, white[2] = {};
    uint32_t max_luma = 0, min_luma = 0;
    uint16_t max_cll = 0, max_fall = 0;
};

class NovaHwEncoder {
public:
    virtual ~NovaHwEncoder() = default;
    virtual const char* Name() const = 0;

    // Open the runtime on `device` (the capture/encode device; its immediate
    // context is the one the conversion draws on) and configure the session.
    // 0 on success, a negative step code otherwise (logged by the backend).
    virtual int Init(ID3D11Device* device, ID3D11DeviceContext* context, const NovaHwConfig& cfg) = 0;

    // The render-targetable NV12/P010 texture the conversion writes. Valid
    // after a successful Init, owned by the backend.
    virtual ID3D11Texture2D* InputTexture() = 0;

    // Encode the texture's current contents as wire frame `frame_index`.
    // Appends the whole access unit to `out`. Returns the bytes appended
    // (0 = the runtime produced nothing for this frame) or a negative error.
    virtual int Encode(bool force_idr, uint64_t frame_index, std::vector<uint8_t>& out) = 0;

    // Retarget CBR. fps <= 0 keeps the current rate. 0 or negative.
    virtual int Reconfigure(int bitrate_kbps, int fps) = 0;
};

NovaHwEncoder* NovaCreateAmfEncoder();
NovaHwEncoder* NovaCreateVplEncoder();

// Whether the vendor runtime can be loaded on this PC. Cheap after the first
// call, never throws, never touches a GPU.
bool NovaAmfRuntimeAvailable();
bool NovaVplRuntimeAvailable();

// Can this device's GPU encode `codec` (0 = H.264, 1 = HEVC, 2 = AV1)?
// 1 = yes, 0 = no, negative = the probe itself could not run (no runtime, not
// this vendor's adapter). Opens a throwaway session at 1280x720 NV12 and
// tears it down again; touches no shim state. Run once per Worker, before any
// client can be offered the codec (gpu.rs / ControlMsg::WorkerCapabilities).
int NovaAmfProbeCodec(ID3D11Device* device, int codec);
int NovaVplProbeCodec(ID3D11Device* device, int codec);

// shim.cpp's logger (same handle as every other shim line).
void NovaShimLogExternal(const char* fmt, ...);
