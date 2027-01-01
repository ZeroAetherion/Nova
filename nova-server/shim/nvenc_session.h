// The NVENC session core: everything Nova decides about an NVENC session that
// does not depend on where its input pictures live.
//
// Split out of shim.cpp on 2026-12-17 (Linux port, Phase 3). Before the split,
// the encoder configuration (Sunshine's recipe, the DPB tiers, LTR, the intra
// refresh tiers, AQ/preset), the RFI -> LTR -> IDR repair ladder and the
// per-frame picture parameters all lived beside the D3D11 colour conversion
// and spoke to an `NvEncoderD3D11*`. They now speak to the SDK's
// device-agnostic `NvEncoder` base class, so an input adapter is only:
//
//   * an `NvEncoder` subclass that allocates and registers input buffers
//     (NvEncoderD3D11: textures on the capture device; NvEncoderCuda: pitched
//     device memory in a CUDA context), and
//   * whatever fills the next input buffer before `NvencSession::Encode`
//     (shim.cpp's D3D11 conversion shaders; a CUDA copy).
//
// The code is moved, not rewritten: every setting, log line and rule is the
// one shim.cpp had. Portable C++ (no Windows or D3D11 types), so the Linux
// NVENC-on-CUDA backend compiles the same file.
#pragma once

#include <atomic>
#include <cstdint>
#include <functional>
#include <vector>

#include "NvEncoder.h"
#include "encode_requests.h"

// How many frames' worth of bits the CBR rate controller may hold in its VBV.
// One value for every backend (AMF/QSV read it too); see nvenc_session.cpp.
constexpr uint32_t kNovaVbvFrames = 4;

struct NvencSessionConfig {
    const char* codecName = "h264";   // "h264" | "hevc" | "av1", as Rust passes it
    int  width = 0, height = 0;
    int  bitrateKbps = 0, fps = 60;
    bool hdr = false;
    bool hdrLimited = false;          // HDR10 input is studio range, not full
    // [stream] nvenc_preset / nvenc_aq / nvenc_aq_strength (shim SetEncoderTuning).
    int  preset = 1, aqMode = 0, aqStrength = 0;
    // Per-session switches set by the Worker before InitEncoder.
    bool intraRefreshAllowed = false;
    bool ltrAllowed          = true;
    bool deepDpbAuthorized   = false;
    // Encoder benchmark only: ask for reconstructed-frame output.
    bool reconOutput         = false;
};

// 0 = H.264, 1 = HEVC, 2 = AV1.
int NvencCodecId(const char* codecName);

// The input buffer format a session at this dynamic range encodes from:
// NV12 for SDR, P010 (YUV420_10BIT) for HDR10.
NV_ENC_BUFFER_FORMAT NvencInputFormat(bool hdr);

// Echo only: the client decoded everything up to and including this wire frame
// index. Monotonic. Callable from any thread, with or without a session.
void NvencNotifyLtrAcked(uint64_t frameIndex);

class NvencSession : public nova::RepairLadder {
public:
    // Takes ownership of the input adapter (already constructed, not yet
    // configured).
    explicit NvencSession(NvEncoder* encoder);
    ~NvencSession() override;   // flushes, destroys the NVENC session, deletes the adapter

    NvencSession(const NvencSession&) = delete;
    NvencSession& operator=(const NvencSession&) = delete;

    // Configure and create the NVENC session. Throws NVENCException (or
    // std::exception) on failure. `registerRecon`, when the config asked for
    // reconstructed-frame output and the GPU offers it, is called right after
    // CreateEncoder to register the adapter's recon surface; it returns
    // whether that worked.
    void Create(const NvencSessionConfig& cfg,
                const std::function<bool(NvEncoder&, NV_ENC_BUFFER_FORMAT)>& registerRecon);

    // HEVC HDR10 SEI (mastering display + content light level) attached to
    // every IDR; null = none. The array must outlive the session.
    void SetHdrSei(NV_ENC_SEI_PAYLOAD* payloads, uint32_t count) { m_sei = payloads; m_seiCount = count; }

    // Encode the picture the caller has put into the encoder's next input
    // buffer, as wire frame `frameIndex`. Consumes the forced-IDR flag and
    // drains the repair queue first. Returns whether the frame was an IDR.
    bool Encode(uint64_t frameIndex, std::vector<NvEncOutputFrame>& packets);

    // Retarget CBR (and the frame rate). 0 = applied or unchanged, < 0 = failed.
    int Reconfigure(int bitrateKbps, int fps);

    // RFI, then LTR. ENCODE THREAD ONLY (called from DrainRepairQueue).
    bool RepairWithoutKeyframe(uint64_t first, uint64_t last) override;

    NvEncoder& Encoder() { return *m_enc; }
    int  CodecId() const { return m_codec; }
    int  Fps() const { return m_fps; }
    bool RfiSupported() const { return m_rfiSupported; }
    bool LastFrameRfiRecovery() const { return m_lastFrameRecovery.load(); }
    bool LastFrameLtrRecovery() const { return m_lastFrameLtrRecovery.load(); }

private:
    int  InvalidateRefFrames(uint64_t first, uint64_t last);
    int  ArmLtrRecovery();
    bool RetireReferencesNewerThanLtr(uint32_t useBitmap);

    NvEncoder* m_enc = nullptr;

    NV_ENC_INITIALIZE_PARAMS m_initParams = {};
    NV_ENC_CONFIG            m_encConfig  = {};
    int      m_codec = 0;
    bool     m_hdr   = false;
    int      m_fps   = 60;
    bool     m_reconActive = false;

    NV_ENC_SEI_PAYLOAD* m_sei      = nullptr;
    uint32_t            m_seiCount = 0;

    // RFI.
    bool                m_rfiSupported   = false;
    uint32_t            m_refFramesInDpb = 5;
    bool                m_rfiConfirm     = false;
    std::atomic<bool>   m_lastFrameRecovery{false};

    // Intra refresh, decided once per session beside the DPB depth.
    bool m_intraRefreshActive = false;

    // Long-term references.
    static constexpr uint32_t kLtrNumFrames = 2;
    bool     m_ltrActive        = false;
    uint32_t m_ltrMarkInterval  = 60;
    uint32_t m_ltrMarkCountdown = 0;
    uint32_t m_ltrNextMarkIdx   = 0;
    uint64_t m_ltrSlotFrame[kLtrNumFrames] = { 0 };
    uint32_t m_ltrUsePending    = 0;
    std::atomic<bool> m_lastFrameLtrRecovery{false};
};
