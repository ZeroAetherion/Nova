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
    const std::string& DeviceName() const { return m_deviceName; }

    // A picture in the encoder's input format and size, straight into the
    // next input buffer (the next Encode consumes it).
    bool UploadHostFrame(const uint8_t* src, size_t srcPitch);

    // A 4-byte RGB picture (BGRx in memory; RGBx with `swapRb`) scaled into
    // the rectangle (dx, dy, dw, dh) of the held picture, black around it.
    // Needs an ARGB session.
    bool UploadRgb(const uint8_t* src, size_t srcPitch, int srcWidth, int srcHeight, bool swapRb,
                   int dx, int dy, int dw, int dh);
    bool HasHeldPicture() const { return m_haveHeld; }

    // Copy the held picture into the next input buffer and encode it.
    // Returns whether the frame is an IDR; throws on failure.
    bool EncodeHeldPicture(uint64_t frameIndex, std::vector<NvEncOutputFrame>& packets);

private:
    bool EnsureStaging(int width, int height);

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
    int               m_width = 0, m_height = 0;
    std::string       m_deviceName;
};
