// NVENC fed from CUDA: one NvencSession on an NvEncoderCuda, plus the
// device-side picture handling around it. Portable C++ (no Windows or D3D11
// types): the Windows shim's CUDA exports and the Linux host's NVENC backend
// (nvenc_linux.cpp) both drive this one class.
//
// Two ways in:
//   * UploadHostFrame: a picture already in the encoder's input format and
//     size (NV12 / P010), copied straight into the next input buffer. The
//     Windows smoke test uses it.
//   * UploadRgb + EncodeHeldPicture: a 4-byte RGB picture of any size (a
//     captured desktop), scaled on the GPU into a held BGRA picture at the
//     encoder's size, which NVENC converts to YUV itself (input format ARGB).
//     The held picture is copied into the input buffer before EVERY encode,
//     so a duplicate frame re-encodes the current picture, never whatever an
//     older input buffer still holds.
//
// The scaler is a hand-written PTX kernel that the driver compiles at run
// time: no CUDA toolkit at build time, no runtime library, nothing linked.
#pragma once

#include <cstdint>
#include <string>
#include <vector>

#include "cuda_driver.h"
#include "nvenc_session.h"
#include "NvEncoder/NvEncoderCuda.h"

// Both the CUDA driver and the NVENC runtime load, and a CUDA device exists.
// `nvencRuntimeLoads` is the platform's own NVENC library check.
bool NvencCudaUsable(bool nvencRuntimeLoads);

class NvencCudaPipeline {
public:
    NvencCudaPipeline() = default;
    ~NvencCudaPipeline() { Close(); }
    NvencCudaPipeline(const NvencCudaPipeline&) = delete;
    NvencCudaPipeline& operator=(const NvencCudaPipeline&) = delete;

    // Create a CUDA context on `cudaDevice` and an NVENC session in it, its
    // input buffers in `inputFormat`. 0, or a negative code (logged):
    // -31 no CUDA driver, -32 no such device, -33 context failed,
    // -34 the scaler would not load, -1 NVENC refused the session
    // (`*nvencStatus` then holds the NVENCSTATUS when there was one).
    int Open(int cudaDevice, const NvencSessionConfig& cfg, NV_ENC_BUFFER_FORMAT inputFormat,
             int* nvencStatus = nullptr);
    void Close();
    bool IsOpen() const { return m_session != nullptr; }

    NvencSession* Session() const { return m_session; }
    cuda::CUcontext Context() const { return m_ctx; }
    const std::string& DeviceName() const { return m_deviceName; }

    // A picture in the encoder's input format and size, straight into the
    // next input buffer (the next Encode consumes it).
    bool UploadHostFrame(const uint8_t* src, size_t srcPitch);

    // What a 4-byte source pixel holds (cuda_kernels.cu has the layouts).
    enum class Source {
        Rgb8,     // BGRx in memory; RGBx with swapRb. sRGB.
        Rgb10,    // xRGB2101010; xBGR2101010 with swapRb. SDR (sRGB).
        Rgb10Pq,  // the same layouts holding BT.2020 PQ: an HDR desktop.
    };

    // A 4-byte RGB picture scaled into the rectangle (dx, dy, dw, dh) of the
    // held picture, black around it. An ARGB session holds BGRA (a PQ source
    // tone-mapped to SDR); a P010 (HDR) session converts to BT.2020 PQ
    // full-range 4:2:0 on the way (cuda_kernels.cu), an SDR source placed at
    // SetSdrWhiteNits.
    bool UploadRgb(const uint8_t* src, size_t srcPitch, int srcWidth, int srcHeight, bool swapRb,
                   int dx, int dy, int dw, int dh, Source source = Source::Rgb8);
    // Where SDR white sits relative to HDR, both ways (an SDR source in an
    // HDR session, an HDR source in an SDR one). 203 by default (BT.2408
    // reference white); the host passes nova.toml [hdr] sdr_white_nits.
    void SetSdrWhiteNits(float nits) { m_sdrWhiteNits = nits > 0 ? nits : 203.0f; }
    // The same, from a picture already on the GPU: a CUDA array (an imported
    // DMA-BUF's texture, mapped by egl_dmabuf.cpp). Copied device-to-device
    // into the upload buffer, then scaled like UploadRgb: the frame never
    // touches host memory. Must be called with `array` mapped.
    bool UploadArray(cuda::CUarray array, int srcWidth, int srcHeight, bool swapRb,
                     int dx, int dy, int dw, int dh, Source source = Source::Rgb8);
    bool HasHeldPicture() const { return m_haveHeld; }

    // Tests: the held picture, tightly packed, into `dst`: BGRA (width *
    // height * 4 bytes), or P010 luma then chroma (width * height * 3 bytes).
    bool ReadHeld(uint8_t* dst);
    bool IsP010() const { return m_p010; }
    int Width() const { return m_width; }
    int Height() const { return m_height; }

    // Copy the held picture into the next input buffer and encode it.
    // Returns whether the frame is an IDR; throws on failure.
    bool EncodeHeldPicture(uint64_t frameIndex, std::vector<NvEncOutputFrame>& packets);

private:
    bool EnsureStaging(int width, int height);
    bool EnsureHeld();
    // Copy `m` (its destination filled in here) into the upload buffer, then
    // scale that into the held picture. The context must be current.
    bool CopyAndScale(cuda::CUDA_MEMCPY2D& m, int srcWidth, int srcHeight, bool swapRb,
                      int dx, int dy, int dw, int dh, Source source);
    bool EnsureKernels();

    cuda::CUcontext   m_ctx      = nullptr;
    NvEncoderCuda*    m_enc      = nullptr;   // owned by m_session once it exists
    NvencSession*     m_session  = nullptr;
    cuda::CUmodule    m_module   = nullptr;
    cuda::CUfunction  m_scale    = nullptr;
    cuda::CUdeviceptr m_staging  = 0;         // the source picture, as uploaded
    size_t            m_stagingPitch = 0;
    int               m_stagingW = 0, m_stagingH = 0;
    cuda::CUdeviceptr m_held     = 0;         // BGRA at the encoder's size
    size_t            m_heldPitch = 0;
    bool              m_haveHeld = false;
    bool              m_p010     = false;     // an HDR session: m_held is P010
    float             m_sdrWhiteNits = 203.0f;
    cuda::CUmodule    m_module2  = nullptr;   // cuda_kernels.cu, loaded on first use
    cuda::CUfunction  m_rgb10    = nullptr;
    cuda::CUfunction  m_toP010   = nullptr;
    int               m_width = 0, m_height = 0;
    std::string       m_deviceName;
};
