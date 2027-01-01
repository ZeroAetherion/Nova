// The NVENC session core. See nvenc_session.h for what lives here and why.
// Every setting and rule below was moved from shim.cpp unchanged (2026-12-17);
// the history comments came with them.
#include "nvenc_session.h"

#include <cstring>
#include <exception>

void NovaShimLogExternal(const char* fmt, ...);
#define ShimLog NovaShimLogExternal

#ifndef _WIN32
static inline bool operator==(const GUID& a, const GUID& b) { return !memcmp(&a, &b, sizeof(GUID)); }
static inline bool operator!=(const GUID& a, const GUID& b) { return !(a == b); }
#endif

// ── Rate control ──────────────────────────────────────────────────────────────
//
// kNovaVbvFrames (nvenc_session.h): how many frames' worth of bits the CBR rate
// controller may hold in its VBV.
//
// This was 1 -- the tightest possible setting, chosen for latency: a frame can
// never draw on more than its own budget, so it can never take longer than one
// frame-time to transmit. The cost was invisible until it was measured. At
// 4K120 on a 47.5 Mbps session, one frame's budget is 49,466 bytes, and an IDR
// gets exactly that -- 0.048 bits per pixel for a 3840x2160 intra frame, where
// a clean 4K keyframe wants roughly ten times more. Every repair keyframe was
// therefore emitted visibly blocky, and the P-frames after it spent the next
// second refining it back. On a still picture that pulse is the only thing
// moving on screen, which is exactly the "flashing" reported live 2026-08-31.
//
// 4 frames lets a keyframe overshoot and repay it over the frames that follow.
// The worst case is bounded and small: at 120 fps this is 33 ms of VBV, and
// only a keyframe ever draws the full allowance -- steady-state P-frames are
// nowhere near it, so ordinary latency is unchanged.
static const uint32_t kVbvFrames = kNovaVbvFrames;

// Should CBR pad frames it did not need, so every frame costs the full budget?
//
// This was on, added in Phase 10 to stop QP oscillation on static frames -- CBR
// under-spending on an easy frame and then over-correcting, which shows up as
// "pulsing" text. That reasoning was sound at the time, but it was paired with a
// single-frame VBV (kVbvFrames was 1), which is the configuration that makes the
// oscillation worst: with no buffer to smooth across, the controller has to
// correct within every single frame.
//
// The cost, measured live 2026-08-31 at 4K120: a desktop whose content genuinely
// changed only a couple of times a second still cost **54 Mbps on the wire**,
// because every frame -- real or duplicate -- was padded back up to 49,466 bytes.
// Nearly all of that bandwidth was zero-information padding, and it loaded the
// link continuously, which is what produced the packet loss behind the
// repair-keyframe flashing.
//
// Turning it off is only safe because kVbvFrames is now 4: the VBV itself absorbs
// the frame-to-frame variation filler was inserted to hide. If "pulsing" text
// ever comes back on a still image, this is the one-line flip -- but raise
// kVbvFrames first, because a bigger VBV addresses the same problem without
// paying for it in bandwidth.
static const bool kEnableFillerData = false;

// ── DPB depth ─────────────────────────────────────────────────────────────────
//
// How many reference frames the DPB may hold at a given picture size.
//
// This is a DECODER limit, not an encoder preference: both H.264 and HEVC cap
// the DPB by level AND picture size, and a stream that asks for more than the
// client's level allows is rejected outright rather than degraded. So the
// number is derived, never tuned.
//
//   HEVC A.4.2: MaxDpbSize collapses to maxDpbPicBuf (6) once
//   PicSizeInSamplesY exceeds 3/4 of the level's MaxLumaPs. At 3840x2160
//   (8,294,400 samples) against level 5.1's MaxLumaPs of 8,912,896 that
//   threshold is 6,684,672 -- so 4K is hard-capped at 6, and we stay one
//   under it. At 2560x1440 (3,686,400) the picture fits inside MaxLumaPs/2
//   (4,456,448), which yields min(2 * 6, 16) = 12.
//
//   H.264 A.3.1 lands in the same place by a different route: MaxDpbMbs /
//   FrameSizeInMbs is 184320/32400 = 5 at 4K and 184320/14400 = 12 at 1440p.
//
//   AV1 has exactly 8 reference slots, so it clamps there regardless.
//
// Why this matters (measured live 2026-08-22, 4K120): an invalidation can only
// be honoured while the lost frames are still in the DPB. The client reports
// loss ~10 frames after it happens, so a DPB of 5 refused 297 of 300 requests
// and every one became an IDR. Twelve covers that pipeline comfortably; five
// cannot, at any latency we can reach. Hence: RFI does real work at <=1440p
// and falls back honestly at 4K, instead of being uniformly useless.
static uint32_t dpb_depth_for_geometry(int width, int height, const GUID& codecGuid,
                                       bool deepAuthorized) {
    const uint64_t pixels = (uint64_t)(width > 0 ? width : 0)
                          * (uint64_t)(height > 0 ? height : 0);
    // 2560x1440. Anything at or below this has the level headroom for a deep
    // DPB; anything above it (4K and up) does not.
    const uint64_t kDeepDpbPixelLimit = 3686400ull;
    uint32_t depth = (pixels != 0 && pixels <= kDeepDpbPixelLimit) ? 12u : 5u;
    // 16 needs level 6.0 at 1440p (the picture then fits inside MaxLumaPs/4,
    // giving min(4 * 6, 16)). Level 5.1 decoders -- Apple TV, Raspberry Pi,
    // budget Android -- cannot hold it, and a DPB the decoder cannot honour
    // is not a degraded stream, it is a refused one. So the deep tier is
    // opt-in (shim SetDeepDpbAuthorized) and 12 stays the universal default.
    if (deepAuthorized && depth == 12u) {
        depth = 16u;
    }
    if (codecGuid == NV_ENC_CODEC_AV1_GUID && depth > 8u) {
        depth = 8u; // AV1 has 8 reference slots, full stop
    }
    return depth;
}

// ── Long-term reference (LTR) frames ─────────────────────────────────────────
//
// Tier 1 of the stream-integrity plan: recover from packet loss WITHOUT
// spending a keyframe. Mark a frame as a long-term reference, keep it in the
// DPB, and when the client loses sync encode the next P-frame against that
// known-good picture instead. The repair then costs an ordinary P-frame.
//
// **"LTR Per Picture" mode** (`ltrTrustMode = 0`), which the SDK header
// explicitly prefers -- Trust mode is documented as discouraged and may be
// deprecated. The host marks explicitly (`ltrMarkFrame` + `ltrMarkFrameIdx`)
// and references explicitly (`ltrUseFrames` + `ltrUseFrameBitmap`).
//
// **DPB budget, and why this cannot break level compliance.** LTR frames live
// INSIDE the existing DPB -- `maxNumRefFrames`/`maxNumRefFramesInDPB` is still
// the derived depth and is not raised by a single slot. At 4K that is 5 total:
// kLtrNumFrames of them long-term, the rest short-term. Nothing here changes
// `max_dec_frame_buffering`, so the level a stream conforms to is exactly what
// it was before.
//
// **Whose picture is it anyway.** A long-term reference is only useful if the
// CLIENT still holds that frame. Echo reports the newest frame index it decoded
// (NvencNotifyLtrAcked), and recovery then references a frame the client has
// provably seen. Without an ack (Moonlight) the host falls back to the OLDEST
// live slot, which is the one most likely to have arrived.
//
// How often a frame is marked, as a fraction of the frame rate -- so ~0.5 s at
// any cadence. Two slots then hold roughly 0.5-1.0 s of history. Marking
// faster narrows what a fallback can repair (the newest LTR may be inside the
// same loss burst); marking slower makes the recovery P-frame expensive.
static const uint32_t kLtrMarkDivisor = 2;

// Master switch for long-term-reference recovery. Off makes the session behave
// exactly as it did before LTR: no marking, no LTR references, and
// ArmLtrRecovery() always answers "no reference available".
static const bool kEnableLtr = true;

// Newest wire frame index the client has confirmed decoding (Echo only).
// 0 = no acknowledgement channel, fall back to oldest-slot.
static std::atomic<uint64_t> g_ltrAckedFrame{0};

void NvencNotifyLtrAcked(uint64_t frameIndex) {
    // Monotonic -- a late or reordered report must never walk the watermark
    // backwards, because that would retire a reference the client has.
    uint64_t prev = g_ltrAckedFrame.load();
    while (frameIndex > prev && !g_ltrAckedFrame.compare_exchange_weak(prev, frameIndex)) {
    }
}

// ── Intra refresh ─────────────────────────────────────────────────────────────
//
// The rolling sweep is a repair path of last resort, tiered by DPB depth
// (2026-09-21): a shallow DPB (4K and up, or AV1's 8 slots) cannot span a
// typical loss, so RFI's P-frame repair mostly falls through to an IDR there,
// and those sessions get the sweep back as a passive floor. The deep tier
// (<=1440p, 12 or 16 slots) keeps it off: RFI services ~68% of repairs with a
// P-frame there and the sweep would only cost picture -- a band of intra
// macroblocks crossing every frame, visible on crisp UI edges as a line.
//
// And since 2026-10-12 it is an Echo-only safety net (`intraRefreshAllowed`):
// moonlight-common-c requests an IDR for every frame it fails to decode, and on
// a 4K120 Moonlight/Xbox session the sweep only painted that travelling line.
//
// The references' values: a slow sweep (299 frames) once every 300 -- ~2.5 s at
// 120 fps -- single-sliced. It is a safety net, not a quality feature.
static const uint32_t kIntraRefreshPeriod = 300;
static const uint32_t kIntraRefreshCnt    = 299;
// DPB depth at or below which the rolling sweep is the repair path of last
// resort. 5 is the 4K tier; 8 is AV1's ceiling. 12 and 16 are the deep tier.
static const uint32_t kShallowDpbForIntraRefresh = 8;

// ── Encoder quality tuning ([stream] nvenc_preset / nvenc_aq) ────────────────
// P1 with AQ off is Sunshine's recipe and Nova's default; see encode_bench.
static const int kAqSpatial  = 1;
static const int kAqTemporal = 2;

static const GUID& PresetGuid(int preset) {
    switch (preset) {
        case 2:  return NV_ENC_PRESET_P2_GUID;
        case 3:  return NV_ENC_PRESET_P3_GUID;
        case 4:  return NV_ENC_PRESET_P4_GUID;
        case 5:  return NV_ENC_PRESET_P5_GUID;
        case 6:  return NV_ENC_PRESET_P6_GUID;
        case 7:  return NV_ENC_PRESET_P7_GUID;
        default: return NV_ENC_PRESET_P1_GUID;
    }
}

int NvencCodecId(const char* codecName) {
    if (codecName && strcmp(codecName, "hevc") == 0) return 1;
    if (codecName && strcmp(codecName, "av1") == 0)  return 2;
    return 0;
}

NV_ENC_BUFFER_FORMAT NvencInputFormat(bool hdr) {
    return hdr ? NV_ENC_BUFFER_FORMAT_YUV420_10BIT : NV_ENC_BUFFER_FORMAT_NV12;
}

NvencSession::NvencSession(NvEncoder* encoder) : m_enc(encoder) {}

NvencSession::~NvencSession() {
    if (!m_enc) return;
    try {
        std::vector<NvEncOutputFrame> vFlush;
        m_enc->EndEncode(vFlush);   // flush any trailing packets
    } catch (const std::exception&) {
        // A session whose CreateEncoder failed has nothing to flush.
    }
    try {
        m_enc->DestroyEncoder();
    } catch (const std::exception& e) {
        ShimLog("⚠️  NVENC: DestroyEncoder failed: %s\n", e.what());
    }
    delete m_enc;
    m_enc = nullptr;
}

void NvencSession::Create(const NvencSessionConfig& cfg,
                          const std::function<bool(NvEncoder&, NV_ENC_BUFFER_FORMAT)>& registerRecon) {
    const char* codec = cfg.codecName ? cfg.codecName : "h264";
    const int  width  = cfg.width, height = cfg.height, fps = cfg.fps;
    const bool is_hdr = cfg.hdr;
    m_codec = NvencCodecId(codec);
    m_hdr   = is_hdr;
    const GUID codecGuid = m_codec == 1 ? NV_ENC_CODEC_HEVC_GUID
                         : m_codec == 2 ? NV_ENC_CODEC_AV1_GUID
                         :                NV_ENC_CODEC_H264_GUID;
    const NV_ENC_BUFFER_FORMAT bufFmt = NvencInputFormat(is_hdr);

    // Derived from the negotiated geometry, and read by all three codec
    // config blocks below plus InvalidateRefFrames' range check -- they must
    // never disagree, which is why it is computed exactly once, here.
    m_refFramesInDpb = dpb_depth_for_geometry(width, height, codecGuid, cfg.deepDpbAuthorized);
    m_intraRefreshActive = cfg.intraRefreshAllowed
                        && (m_refFramesInDpb <= kShallowDpbForIntraRefresh);

    m_initParams = NV_ENC_INITIALIZE_PARAMS{ NV_ENC_INITIALIZE_PARAMS_VER };
    m_encConfig  = NV_ENC_CONFIG{ NV_ENC_CONFIG_VER };
    m_fps = fps;
    NV_ENC_INITIALIZE_PARAMS& initializeParams = m_initParams;
    NV_ENC_CONFIG&            encodeConfig     = m_encConfig;
    initializeParams.encodeConfig              = &encodeConfig;

    // Sunshine's encoder recipe (src/nvenc/nvenc_base.cpp), ported
    // verbatim. The combination that keeps the picture artifact-free
    // WITHOUT any forced IDRs:
    //   - CBR at the full client bitrate: on a near-static desktop every
    //     P-frame has a large surplus bit budget, which the encoder
    //     spends re-encoding/refining blocks — motion-compensation
    //     residue (cursor ghost trails) is scrubbed within a few frames
    //     instead of persisting until a keyframe.
    //   - Infinite GOP: no periodic IDRs to blow the VBV and drag QP up.
    //     IDRs happen only on demand (new client / decoder request).
    const int preset     = cfg.preset;
    const int aqMode     = cfg.aqMode;
    const int aqStrength = cfg.aqStrength;
    m_enc->CreateDefaultEncoderParams(
        &initializeParams, codecGuid,
        PresetGuid(preset),
        NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY);

    // Framerate
    initializeParams.frameRateNum = fps;
    initializeParams.frameRateDen = 1;
    initializeParams.enablePTD    = 1; // driver picks P/I picture types

    encodeConfig.gopLength       = NVENC_INFINITE_GOPLENGTH;
    encodeConfig.frameIntervalP  = 1; // no B-frames (reorder latency)

    encodeConfig.rcParams.rateControlMode       = NV_ENC_PARAMS_RC_CBR;
    encodeConfig.rcParams.averageBitRate        = (uint32_t)cfg.bitrateKbps * 1000;
    encodeConfig.rcParams.vbvBufferSize         = encodeConfig.rcParams.averageBitRate / (uint32_t)fps * kVbvFrames;
    encodeConfig.rcParams.zeroReorderDelay      = 1;
    encodeConfig.rcParams.enableLookahead       = 0;
    // Keep on-demand IDR frames the same size as P frames so they fit
    // the VBV instead of spiking it.
    encodeConfig.rcParams.lowDelayKeyFrameScale = 1;
    // Two-pass (quarter-res first pass): the preliminary pass catches
    // large motion vectors and enforces the VBV.
    encodeConfig.rcParams.multiPass             = NV_ENC_TWO_PASS_QUARTER_RESOLUTION;
    // Adaptive quantisation ([stream] nvenc_aq). Spatial AQ moves bits from
    // busy texture, where the eye forgives error, into flat areas, where
    // banding shows; temporal AQ favours blocks that later frames keep
    // referencing (static UI over motion). Both are off in Sunshine's
    // recipe. Temporal AQ is a per-GPU, per-codec capability: asked for
    // where it is not offered, it is dropped with a log line rather than
    // failing the session.
    bool temporalAq = (aqMode & kAqTemporal) != 0;
    if (temporalAq && !m_enc->GetCapabilityValue(codecGuid, NV_ENC_CAPS_SUPPORT_TEMPORAL_AQ)) {
        ShimLog("⚠️  NVENC: temporal AQ requested but not supported for %s on this GPU — off\n", codec);
        temporalAq = false;
    }
    encodeConfig.rcParams.enableAQ         = (aqMode & kAqSpatial) ? 1 : 0;
    encodeConfig.rcParams.aqStrength       = (aqMode & kAqSpatial) ? (uint32_t)aqStrength : 0;
    encodeConfig.rcParams.enableTemporalAQ = temporalAq ? 1 : 0;

    // VUI colour description must match what the conversion wrote into the
    // input buffer — BT.709 limited range for SDR, BT.2020 PQ for HDR (full
    // range unless the client asked for limited) — otherwise the decoder applies the wrong YUV->RGB matrix/range and
    // the picture comes out wrong-coloured despite decoding fine.
    NV_ENC_CONFIG_H264_VUI_PARAMETERS vuiParams = {};
    vuiParams.videoSignalTypePresentFlag   = 1;
    vuiParams.videoFormat                  = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
    // CS outputs full-range [0,1] YCbCr; SDR VP outputs studio range.
    vuiParams.videoFullRangeFlag           = (is_hdr && !cfg.hdrLimited) ? 1 : 0;
    vuiParams.colourDescriptionPresentFlag = 1;
    vuiParams.bitstreamRestrictionFlag     = 1;
    if (is_hdr) {
        // BT.2020 / SMPTE ST 2084 (PQ) / BT.2020 non-constant luminance
        vuiParams.colourPrimaries         = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
        vuiParams.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
        vuiParams.colourMatrix            = NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
    } else {
        vuiParams.colourPrimaries         = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
        vuiParams.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
        vuiParams.colourMatrix            = NV_ENC_VUI_MATRIX_COEFFS_BT709;
    }

    // LTR is only wired for H.264 and HEVC. AV1's config carries enableLTR
    // too, but AV1 is parked on this project pending a hardware decoder
    // that can keep up, and turning it on there would be untestable.
    const bool ltrCodec = (codecGuid == NV_ENC_CODEC_H264_GUID)
                       || (codecGuid == NV_ENC_CODEC_HEVC_GUID);
    const uint32_t maxLtr = (uint32_t)m_enc->GetCapabilityValue(
                                codecGuid, NV_ENC_CAPS_NUM_MAX_LTR_FRAMES);
    const bool ltrSupported = ltrCodec && maxLtr >= kLtrNumFrames
                           && m_refFramesInDpb > kLtrNumFrames;
    m_ltrActive = kEnableLtr && cfg.ltrAllowed && ltrSupported;
    // Two L0 references arrived WITH LTR; without it, one, as before.
    const NV_ENC_NUM_REF_FRAMES numRefL0 =
        m_ltrActive ? NV_ENC_NUM_REF_FRAMES_2 : NV_ENC_NUM_REF_FRAMES_1;
    // Reset per session: a new encoder has an empty DPB, so every slot is
    // empty and the first mark should happen promptly rather than a full
    // interval away.
    m_ltrMarkInterval  = (uint32_t)(fps > 0 ? fps : 60) / kLtrMarkDivisor;
    if (m_ltrMarkInterval == 0) m_ltrMarkInterval = 1;
    m_ltrMarkCountdown = 1;
    m_ltrNextMarkIdx   = 0;
    for (uint32_t i = 0; i < kLtrNumFrames; ++i) m_ltrSlotFrame[i] = 0;
    g_ltrAckedFrame.store(0);
    m_ltrUsePending = 0;
    m_lastFrameLtrRecovery.store(false);
    ShimLog("[LTR] Long-term references for %s: cap=%u slot(s), requested=%s, active=%s "
           "(%u LTR of %u DPB slots, mark every %u frames, numRefL0=%u)\n",
           codec, maxLtr,
           !kEnableLtr ? "OFF" : (cfg.ltrAllowed ? "ON" : "OFF for this session"),
           m_ltrActive ? "YES" : "no",
           kLtrNumFrames, m_refFramesInDpb, m_ltrMarkInterval, m_ltrActive ? 2u : 1u);
    if (codecGuid == NV_ENC_CODEC_H264_GUID) {
        encodeConfig.profileGUID = NV_ENC_H264_PROFILE_HIGH_GUID;
        auto& h264 = encodeConfig.encodeCodecConfig.h264Config;
        h264.repeatSPSPPS      = 1; // inline SPS/PPS on every IDR
        h264.idrPeriod         = NVENC_INFINITE_GOPLENGTH;
        h264.sliceMode         = 3;
        h264.sliceModeData     = 1; // single slice per frame
        h264.entropyCodingMode = NV_ENC_H264_ENTROPY_CODING_MODE_CABAC;
        // Deep DPB for reference-frame invalidation and for the long-term
        // references below, which are held inside this same budget.
        h264.maxNumRefFrames   = m_refFramesInDpb;
        // Two references, not one, whenever LTR is active (`numRefL0` above;
        // one otherwise). This does NOT change the DPB (maxNumRefFrames is
        // untouched), so the level the stream conforms to is unchanged; it
        // only widens what a single frame is allowed to reference.
        h264.numRefL0          = numRefL0;
        if (m_ltrActive) {
            h264.enableLTR    = 1;
            h264.ltrNumFrames = kLtrNumFrames;
            h264.ltrTrustMode = 0; // per-picture mode; see the LTR block above
        }
        h264.enableFillerDataInsertion = kEnableFillerData ? 1 : 0;
        h264.h264VUIParameters = vuiParams;
        if (m_intraRefreshActive) {
            h264.enableIntraRefresh      = 1;
            h264.intraRefreshPeriod      = kIntraRefreshPeriod;
            h264.intraRefreshCnt         = kIntraRefreshCnt;
            h264.singleSliceIntraRefresh = 1;
        }
    } else if (codecGuid == NV_ENC_CODEC_HEVC_GUID) {
        encodeConfig.profileGUID = is_hdr ? NV_ENC_HEVC_PROFILE_MAIN10_GUID
                                          : NV_ENC_HEVC_PROFILE_MAIN_GUID;
        auto& hevc = encodeConfig.encodeCodecConfig.hevcConfig;
        hevc.inputBitDepth        = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
        hevc.outputBitDepth       = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
        // Disable NVENC's native HDR SEI auto-generator (silently ignored by driver).
        // SEI is injected manually via seiPayloadArray in Encode instead.
        hevc.outputMasteringDisplay = 0;
        hevc.outputMaxCll           = 0;
        hevc.repeatSPSPPS         = 1;
        hevc.idrPeriod            = NVENC_INFINITE_GOPLENGTH;
        hevc.sliceMode            = 3;
        hevc.sliceModeData        = 1;
        hevc.maxNumRefFramesInDPB = m_refFramesInDpb;
        // See the H.264 arm: two references instead of one, DPB unchanged.
        hevc.numRefL0             = numRefL0;
        if (m_ltrActive) {
            hevc.enableLTR    = 1;
            hevc.ltrNumFrames = kLtrNumFrames;
            hevc.ltrTrustMode = 0;
        }
        hevc.enableFillerDataInsertion = kEnableFillerData ? 1 : 0;
        hevc.hevcVUIParameters    = vuiParams;
        if (is_hdr) {
            // Belt-and-suspenders: explicitly stamp HDR10 VUI as raw integer
            // values after the struct copy. Guards against any SDK version
            // where NV_ENC_CONFIG_HEVC_VUI_PARAMETERS diverges from the H264
            // typedef and the struct-by-value copy silently drops fields.
            hevc.hevcVUIParameters.videoSignalTypePresentFlag   = 1;
            hevc.hevcVUIParameters.videoFormat                  = NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
            hevc.hevcVUIParameters.videoFullRangeFlag           = cfg.hdrLimited ? 0 : 1;
            hevc.hevcVUIParameters.colourDescriptionPresentFlag = 1;
            hevc.hevcVUIParameters.colourPrimaries              = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
            hevc.hevcVUIParameters.transferCharacteristics      = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
            hevc.hevcVUIParameters.colourMatrix                 = NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
        }
        if (m_intraRefreshActive) {
            hevc.enableIntraRefresh      = 1;
            hevc.intraRefreshPeriod      = kIntraRefreshPeriod;
            hevc.intraRefreshCnt         = kIntraRefreshCnt;
            hevc.singleSliceIntraRefresh = 1;
        }
    } else if (codecGuid == NV_ENC_CODEC_AV1_GUID) {
        // Mirrors the H264/HEVC blocks and Sunshine's proven AV1 config (AV1 on
        // raw NVENC defaults produced an undecodable stream).
        encodeConfig.profileGUID = NV_ENC_AV1_PROFILE_MAIN_GUID;
        auto& av1 = encodeConfig.encodeCodecConfig.av1Config;
        // Output the sequence header on every key frame — the AV1 analogue of
        // repeatSPSPPS. The decoder needs it to initialise, and it's what
        // rtp::av1_is_keyframe keys off for IDR marking.
        av1.repeatSeqHdr           = 1;
        av1.idrPeriod              = NVENC_INFINITE_GOPLENGTH; // on-demand IDR only
        // Low-overhead OBU stream (obu_has_size_field) — NOT Annex-B. This is
        // the format Moonlight's AV1 depacketizer/decoder expects.
        av1.outputAnnexBFormat     = 0;
        av1.chromaFormatIDC        = 1; // 4:2:0
        av1.enableBitstreamPadding = 1; // CBR filler on static frames (H264/HEVC parity)
        av1.inputBitDepth          = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
        av1.outputBitDepth         = is_hdr ? NV_ENC_BIT_DEPTH_10 : NV_ENC_BIT_DEPTH_8;
        av1.maxNumRefFramesInDPB   = m_refFramesInDpb;
        av1.numFwdRefs             = NV_ENC_NUM_REF_FRAMES_1;
        // level/tier stay at the preset default (autoselect) — Apollo parity.
        // 4:2:0 chroma siting: horizontally collocated with luma (0,0),
        // between two vertical samples (Apollo sets the same).
        av1.chromaSamplePosition   = 1;
        if (is_hdr) {
            av1.colorPrimaries          = NV_ENC_VUI_COLOR_PRIMARIES_BT2020;
            av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SMPTE2084;
            av1.matrixCoefficients      = NV_ENC_VUI_MATRIX_COEFFS_BT2020_NCL;
            av1.colorRange              = cfg.hdrLimited ? 0 : 1;
        } else {
            av1.colorPrimaries          = NV_ENC_VUI_COLOR_PRIMARIES_BT709;
            av1.transferCharacteristics = NV_ENC_VUI_TRANSFER_CHARACTERISTIC_BT709;
            av1.matrixCoefficients      = NV_ENC_VUI_MATRIX_COEFFS_BT709;
            av1.colorRange              = 0;
        }
        if (m_intraRefreshActive) {
            // AV1 has no slices, so its gradual refresh is expressed over
            // TILES and there is no singleSliceIntraRefresh on
            // NV_ENC_CONFIG_AV1; this three-field form is the AV1 equivalent.
            av1.enableIntraRefresh  = 1;
            av1.intraRefreshPeriod  = kIntraRefreshPeriod;
            av1.intraRefreshCnt     = kIntraRefreshCnt;
        }
    }

    ShimLog("📊 NVENC RC config: CBR bitrate=%u vbvBufferSize=%u (%u frame VBV) gop=infinite "
            "preset=P%d/ULL AQ=%s%s%s\n",
           encodeConfig.rcParams.averageBitRate,
           encodeConfig.rcParams.vbvBufferSize, kVbvFrames, preset,
           encodeConfig.rcParams.enableAQ ? "spatial" : "",
           (encodeConfig.rcParams.enableAQ && temporalAq) ? "+" : "",
           temporalAq ? "temporal" : (encodeConfig.rcParams.enableAQ ? "" : "off"));
    if (encodeConfig.rcParams.enableAQ) {
        ShimLog("📊 NVENC spatial AQ strength: %d (0 = driver auto)\n", aqStrength);
    }

    m_reconActive = false;
    if (cfg.reconOutput) {
        if (m_enc->GetCapabilityValue(codecGuid, NV_ENC_CAPS_OUTPUT_RECON_SURFACE)) {
            initializeParams.enableReconFrameOutput = 1;
        } else {
            ShimLog("⚠️  bench: this GPU/codec offers no reconstructed-frame output\n");
        }
    }

    m_enc->CreateEncoder(&initializeParams);

    if (initializeParams.enableReconFrameOutput && registerRecon) {
        m_reconActive = registerRecon(*m_enc, bufFmt);
    }

    // Guarantee the FIRST frame out of a freshly-(re)created encoder is a
    // forced IDR with inline headers (FORCEIDR | OUTPUT_SPSPPS). NVENC AV1's
    // first frame does NOT carry the sequence header otherwise (only
    // OUTPUT_SPSPPS forces it), and a header-less first frame poisons the AV1
    // decoder for the real IDR that follows. Harmless for H264/HEVC.
    nova::RequestIdr();

    // Nova RFI: drive NVENC's inputTimeStamp from the caller (Rust passes the
    // client-facing wire frame index per frame), and probe whether this
    // GPU/codec supports reference-picture invalidation.
    m_enc->SetUseExternalTimeStamp(true);
    nova::ResetFrameIndices();
    nova::ClearRepairQueue();            // a new encoder owes no repairs
    m_rfiConfirm = false;
    m_lastFrameRecovery.store(false);
    m_rfiSupported = m_enc->GetCapabilityValue(
                         codecGuid, NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) != 0;
    ShimLog("🧩 RFI (reference-frame invalidation) support for %s: %s (DPB holds %u ref frames at %dx%d, %s)\n",
           codec, m_rfiSupported ? "YES" : "no", m_refFramesInDpb, width, height,
           m_refFramesInDpb >= 12 ? "deep enough to repair a typical loss"
                                  : "shallow, most invalidations fall back to IDR");

    // Whether this GPU actually honours intra refresh for this codec is
    // worth stating rather than assuming. The capability is per codec GUID.
    const bool irSupported = m_enc->GetCapabilityValue(
                                 codecGuid, NV_ENC_CAPS_SUPPORT_INTRA_REFRESH) != 0;
    const bool shallowDpb = m_refFramesInDpb <= kShallowDpbForIntraRefresh;
    ShimLog("[IR] Intra refresh for %s: cap=%s, requested=%s (period=%u, sweep=%u frames) "
            "- DPB %u is the %s tier, so the rolling sweep is %s\n",
           codec, irSupported ? "YES" : "no",
           m_intraRefreshActive ? "ON" : "OFF",
           kIntraRefreshPeriod, kIntraRefreshCnt,
           m_refFramesInDpb,
           shallowDpb ? "shallow" : "deep",
           m_intraRefreshActive ? "the repair path of last resort"
           : shallowDpb ? "off for this GameStream client (it requests an IDR on every loss)"
                        : "not needed (RFI repairs with a P-frame)");
    if (m_intraRefreshActive && !irSupported) {
        ShimLog("[IR] WARNING: intra refresh requested but UNSUPPORTED for %s on this GPU "
                "- this codec has no repair path for lost packets.\n", codec);
    }

    if (codecGuid == NV_ENC_CODEC_AV1_GUID) {
        // Tile geometry, for reading a corruption report: a damaged band that
        // aligns to a tile-row boundary is a different fault from one that
        // does not. 0 = the driver picks the standard minimum.
        const NV_ENC_CONFIG_AV1& av1cfg = m_encConfig.encodeCodecConfig.av1Config;
        ShimLog("[AV1] tiles: numTileColumns=%u numTileRows=%u customTileConfig=%u "
                "(0 = driver picks the standard minimum) at %dx%d\n",
               av1cfg.numTileColumns, av1cfg.numTileRows,
               (unsigned)av1cfg.enableCustomTileConfig, width, height);
    }

    ShimLog("✅ NVENC READY (%s%s @ %dx%d, %d Kbps, %d fps)\n",
           codec, is_hdr ? (cfg.hdrLimited ? "/HDR10/Main10/limited-range" : "/HDR10/Main10") : "", width, height, cfg.bitrateKbps, fps);
    // Single-line codec summary so the operator can instantly confirm
    // which pipeline is running without parsing the full init log.
    const char* codec_label =
        (m_codec == 1 && is_hdr) ? "HEVC (H.265) - 10-bit HDR"  :
        (m_codec == 1)           ? "HEVC (H.265) - 8-bit SDR"   :
        (m_codec == 2)           ? "AV1"                         :
                                   "H.264 - 8-bit SDR";
    ShimLog("[NVENC] Initialized Codec: %s\n", codec_label);
}

// ── Retire what an LTR recovery must not be followed by ─────────────────────
//
// `ltrUseFrameBitmap` constrains the ONE frame it is set on. It does not touch
// the short-term references in the DPB, so the frame after the recovery is free
// to predict from them again -- and they are exactly the pictures the client
// never decoded. A decoder handed a slice that names a reference it does not
// hold does not error: FFmpeg's HEVC decoder substitutes a mid-grey picture and
// MediaCodec smears, the client never asks again, and the damage outlives
// every intra sweep because each new LTR mark snapshots it (live 2026-10-05,
// the first time Tier 1 ever fired on the Xbox).
//
// So before the recovery frame is encoded, retire every reference newer than
// the long-term picture it recovers against: the other LTR slot when it is
// newer (unconfirmed by construction), and every short-term frame that can
// still be in the DPB. Retiring a frame the client does hold costs nothing.
//
// Runs on the encode thread, immediately before the recovery encode. Returns
// false if NVENC refused, and the caller then sends an IDR instead.
bool NvencSession::RetireReferencesNewerThanLtr(uint32_t useBitmap) {
    uint64_t ltrFrame = 0;
    for (uint32_t i = 0; i < kLtrNumFrames; ++i) {
        if ((useBitmap & (1u << i)) && m_ltrSlotFrame[i] > ltrFrame) ltrFrame = m_ltrSlotFrame[i];
    }
    if (ltrFrame == 0) {
        ShimLog("[LTR] recovery slot was emptied after arming — sending an IDR instead\n");
        return false;
    }

    for (uint32_t i = 0; i < kLtrNumFrames; ++i) {
        if ((useBitmap & (1u << i)) || m_ltrSlotFrame[i] <= ltrFrame) continue;
        if (!m_enc->InvalidateRefFrame(m_ltrSlotFrame[i])) {
            ShimLog("[LTR] could not retire newer LTR frame %llu — sending an IDR instead\n",
                   (unsigned long long)m_ltrSlotFrame[i]);
            return false;
        }
        m_ltrSlotFrame[i] = 0;
    }

    const uint64_t lastEnc = nova::LastEncodedFrameIndex();
    if (lastEnc <= ltrFrame) return true;   // nothing newer was ever encoded

    // The DPB window: nothing older than this can still be a reference.
    uint64_t lo = lastEnc + 1 > m_refFramesInDpb ? lastEnc + 1 - m_refFramesInDpb : 1;
    if (lo <= ltrFrame) lo = ltrFrame + 1;

    // Frames in the window that have already slid out of the DPB may be
    // refused, and that is harmless. The NEWEST encoded frame is a reference by
    // construction, so its retirement is the proof that this worked at all.
    uint32_t retired = 0;
    bool newestRetired = false;
    for (uint64_t f = lo; f <= lastEnc; ++f) {
        if (m_enc->InvalidateRefFrame(f)) {
            ++retired;
            if (f == lastEnc) newestRetired = true;
        }
    }
    if (!newestRetired) {
        ShimLog("[LTR] could not retire frame %llu ahead of the recovery — sending an IDR instead\n",
               (unsigned long long)lastEnc);
        return false;
    }
    ShimLog("[LTR] retired %u newer reference(s) in %llu-%llu before recovering against frame %llu\n",
           retired, (unsigned long long)lo, (unsigned long long)lastEnc,
           (unsigned long long)ltrFrame);
    return true;
}

// Reference-frame invalidation. Non-zero = the client's [first,last] range was
// invalidated in the DPB and the next P-frame references an older good frame;
// zero = the range can't be honoured. Mirrors Sunshine
// nvenc_base::invalidate_ref_frames. ENCODE THREAD ONLY.
int NvencSession::InvalidateRefFrames(uint64_t first_frame, uint64_t last_frame) {
    if (!m_rfiSupported)          return 0;
    if (last_frame < first_frame) return 0;

    // Everything from the first lost frame up to the most recently encoded one
    // transitively depends on the lost reference, so invalidate the whole tail.
    // Exact here: no other thread can be encoding while this one is.
    const uint64_t last_encoded = nova::LastEncodedFrameIndex();
    if (last_encoded > last_frame) last_frame = last_encoded;

    // If the gap is at least the DPB depth, no un-invalidated reference
    // survives for the next P-frame to key off — an IDR is unavoidable.
    if (last_frame - first_frame + 1 >= (uint64_t)m_refFramesInDpb) {
        ShimLog("🧩 RFI range %llu-%llu >= DPB %u — forcing IDR\n",
               (unsigned long long)first_frame, (unsigned long long)last_frame, m_refFramesInDpb);
        return 0;
    }

    for (uint64_t i = first_frame; i <= last_frame; i++) {
        if (!m_enc->InvalidateRefFrame(i)) {
            ShimLog("🧩 RFI: InvalidateRefFrame(%llu) failed — forcing IDR\n",
                   (unsigned long long)i);
            return 0;
        }
    }
    ShimLog("🧩 RFI: invalidated %llu-%llu — recovering with a P-frame\n",
           (unsigned long long)first_frame, (unsigned long long)last_frame);
    m_rfiConfirm = true; // mark the next encoded frame as the recovery frame
    return 1;
}

// Long-term reference recovery. Non-zero = the NEXT encoded frame will
// reference a long-term reference instead of the frame before it; zero = no
// usable one exists and the caller must force an IDR. Slot choice:
//   * with an acknowledgement (Echo), the NEWEST slot at or below the acked
//     index -- provably held, and the closer the reference the cheaper;
//   * without one (Moonlight), the OLDEST live slot -- with no proof, age is
//     the only evidence available.
// ENCODE THREAD ONLY.
int NvencSession::ArmLtrRecovery() {
    if (!m_ltrActive) return 0;

    const uint64_t acked = g_ltrAckedFrame.load();
    uint32_t chosen      = 0;
    uint64_t chosenFrame = 0;

    for (uint32_t i = 0; i < kLtrNumFrames; ++i) {
        const uint64_t f = m_ltrSlotFrame[i];
        if (f == 0) continue;                 // slot never marked, or cleared by an IDR
        if (acked != 0) {
            if (f > acked) continue;          // client has not confirmed this one
            if (chosenFrame == 0 || f > chosenFrame) { chosen = 1u << i; chosenFrame = f; }
        } else {
            if (chosenFrame == 0 || f < chosenFrame) { chosen = 1u << i; chosenFrame = f; }
        }
    }
    if (chosen == 0) {
        ShimLog("[LTR] no usable long-term reference (acked=%llu) — caller must send an IDR\n",
               (unsigned long long)acked);
        return 0;
    }
    m_ltrUsePending = chosen;
    ShimLog("[LTR] armed recovery against frame %llu (slot bitmap 0x%x, acked=%llu)\n",
           (unsigned long long)chosenFrame, chosen, (unsigned long long)acked);
    return 1;
}

bool NvencSession::RepairWithoutKeyframe(uint64_t first, uint64_t last) {
    if (InvalidateRefFrames(first, last)) return true;
    return ArmLtrRecovery() != 0;
}

bool NvencSession::Encode(uint64_t frame_index, std::vector<NvEncOutputFrame>& vPacket) {
    // Nova RFI: every frame carries picParams, because inputTimeStamp must
    // equal the client-facing wire frame index on EVERY frame (not just IDRs)
    // for reference invalidation to target frames by that index. The SDK
    // wrapper honours this only because SetUseExternalTimeStamp(true) was set.
    NV_ENC_PIC_PARAMS picParams = {};
    picParams.inputTimeStamp = frame_index;
    bool forceIdr = nova::TakeForceIdr();
    // Client-reported loss is repaired here and nowhere else. Must precede the
    // LTR consumption below: the ladder's second rung arms m_ltrUsePending for
    // this very frame.
    if (nova::DrainRepairQueue(forceIdr, this)) forceIdr = true;
    // An armed LTR recovery is consumed HERE, before the IDR flags are built,
    // because retiring the references it depends on can fail -- and a failed
    // retirement must turn this very frame into an IDR.
    uint32_t ltrUseBitmap = 0;
    if (m_ltrActive && !forceIdr) {
        ltrUseBitmap = m_ltrUsePending;
        m_ltrUsePending = 0;
        if (ltrUseBitmap && !RetireReferencesNewerThanLtr(ltrUseBitmap)) {
            ltrUseBitmap = 0;
            forceIdr     = true;
        }
    }
    if (forceIdr) {
        // FORCEIDR alone does not guarantee inline SPS/PPS/VPS (or the AV1
        // sequence header) on an on-demand IDR; OUTPUT_SPSPPS does, so the
        // decoder can initialise from this packet alone.
        picParams.encodePicFlags = NV_ENC_PIC_FLAG_FORCEIDR | NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
        if (m_hdr && m_sei && m_codec == 1) {
            // Manual byte-packed SEI injection matching FFmpeg/Apollo/Sunshine:
            // MDCV (type 137) + MaxCLL (type 144). seiPayloadArray bypasses
            // NVENC's broken native pMasteringDisplay path.
            picParams.codecPicParams.hevcPicParams.seiPayloadArrayCnt = m_seiCount;
            picParams.codecPicParams.hevcPicParams.seiPayloadArray    = m_sei;
        }
    }

    // ── Long-term reference bookkeeping ──────────────────────────────────────
    //
    //   IDR      -- an IDR empties the DPB, so every LTR slot it held is gone.
    //   recover  -- an LTR bitmap was armed; this frame references it instead
    //               of the frame before it, and does not also mark.
    //   mark     -- the periodic case: hand this frame to a slot and move on.
    bool ltrRecoveryFrame = false;
    if (m_ltrActive) {
        if (forceIdr) {
            for (uint32_t i = 0; i < kLtrNumFrames; ++i) m_ltrSlotFrame[i] = 0;
            m_ltrUsePending    = 0;
            m_ltrNextMarkIdx   = 0;
            m_ltrMarkCountdown = m_ltrMarkInterval;
        } else if (const uint32_t useBitmap = ltrUseBitmap) {
            ltrRecoveryFrame = true;
            if (m_codec == 1) {
                picParams.codecPicParams.hevcPicParams.ltrUseFrames      = 1;
                picParams.codecPicParams.hevcPicParams.ltrUseFrameBitmap = useBitmap;
            } else {
                picParams.codecPicParams.h264PicParams.ltrUseFrames      = 1;
                picParams.codecPicParams.h264PicParams.ltrUseFrameBitmap = useBitmap;
            }
            ShimLog("[LTR] frame %llu encoded against LTR bitmap 0x%x — repaired without a keyframe\n",
                   (unsigned long long)frame_index, useBitmap);
        } else if (m_ltrMarkCountdown > 0 && --m_ltrMarkCountdown == 0) {
            const uint32_t idx = m_ltrNextMarkIdx;
            if (m_codec == 1) {
                picParams.codecPicParams.hevcPicParams.ltrMarkFrame    = 1;
                picParams.codecPicParams.hevcPicParams.ltrMarkFrameIdx = idx;
            } else {
                picParams.codecPicParams.h264PicParams.ltrMarkFrame    = 1;
                picParams.codecPicParams.h264PicParams.ltrMarkFrameIdx = idx;
            }
            m_ltrSlotFrame[idx] = frame_index;
            m_ltrNextMarkIdx    = (idx + 1) % kLtrNumFrames;
            m_ltrMarkCountdown  = m_ltrMarkInterval;
        }
    }
    if (m_reconActive) picParams.encodePicFlags |= NV_ENC_PIC_FLAG_OUTPUT_RECON_FRAME;
    m_enc->EncodeFrame(vPacket, &picParams);
    nova::NoteFrameEncoded(frame_index, forceIdr);
    // Tie the RFI recovery marker to the frame just encoded: if an invalidation
    // landed since the last encode, THIS frame is the one that references the
    // re-pointed (older, good) frame, so the wire must mark it type 5.
    m_lastFrameRecovery.store(m_rfiConfirm);
    m_rfiConfirm = false;
    m_lastFrameLtrRecovery.store(ltrRecoveryFrame);
    return forceIdr;
}

int NvencSession::Reconfigure(int bitrate_kbps, int fps) {
    if (bitrate_kbps <= 0) return -1;
    if (fps <= 0) fps = m_fps;

    const uint32_t newRate = (uint32_t)bitrate_kbps * 1000;
    const bool rateChanged = (newRate != m_encConfig.rcParams.averageBitRate);
    const bool fpsChanged  = ((uint32_t)fps != m_initParams.frameRateNum);
    if (!rateChanged && !fpsChanged) return 0;

    m_encConfig.rcParams.averageBitRate = newRate;
    m_encConfig.rcParams.vbvBufferSize  = newRate / (uint32_t)fps * kVbvFrames;

    if (fpsChanged) {
        m_initParams.frameRateNum = (uint32_t)fps;
        m_initParams.frameRateDen = 1;
        m_fps = fps;
    }

    NV_ENC_RECONFIGURE_PARAMS rp = { NV_ENC_RECONFIGURE_PARAMS_VER };
    rp.reInitEncodeParams              = m_initParams;
    rp.reInitEncodeParams.encodeConfig = &m_encConfig;
    // An IDR is NOT required to change the rate: `resetEncoder` stays 0, so
    // the reference chain survives and NVENC spends the new budget from the
    // next P-frame on. Forcing one cost 161 4K keyframes in one session
    // (live 2026-08-22) as the QoS ramp ran. An fps change does want a clean
    // restart (the VBV is sized per frame), and that path is rare.
    rp.forceIDR = fpsChanged ? 1 : 0;

    try {
        m_enc->Reconfigure(&rp);
    } catch (const std::exception& e) {
        ShimLog("❌ ReconfigureBitrate failed: %s\n", e.what());
        return -2;
    }

    ShimLog("📊 NVENC reconfigured: CBR bitrate=%u fps=%u vbvBufferSize=%u (client-negotiated)\n",
           m_encConfig.rcParams.averageBitRate, (uint32_t)fps, m_encConfig.rcParams.vbvBufferSize);
    return 0;
}
