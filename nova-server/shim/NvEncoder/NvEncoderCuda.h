// NVENC input adapter for CUDA device memory.
//
// Nova's own, after the SDK's NvEncoderCuda (2026-12-17): the same allocation
// and registration (pitched device memory, NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR),
// but the CUDA driver is reached through cuda_driver.h's run-time loader
// instead of a link against cuda.lib / libcuda.so, so nothing NVIDIA is ever a
// load-time dependency. This is the input side of NVENC on Linux (a captured
// DMA-BUF imported into CUDA) and, on Windows, the proof that the session core
// in nvenc_session.cpp no longer depends on D3D11.
#pragma once

#include <cstdint>
#include <vector>

#include "NvEncoder.h"
#include "cuda_driver.h"

class NvEncoderCuda : public NvEncoder
{
public:
    // `cuContext` must outlive the encoder.
    NvEncoderCuda(cuda::CUcontext cuContext, uint32_t nWidth, uint32_t nHeight,
                  NV_ENC_BUFFER_FORMAT eBufferFormat, uint32_t nExtraOutputDelay = 0,
                  bool bUseIVFContainer = false);
    ~NvEncoderCuda() override;

    // Copy a host-memory picture (NV12, or P010 for YUV420_10BIT: the luma
    // rows, then the interleaved chroma rows at the same pitch) into the next
    // input buffer. False = the copy failed (logged).
    bool UploadHostFrame(const uint8_t* src, size_t srcPitch);

    // Copy a picture already in CUDA device memory (same layout) into the
    // next input buffer.
    bool CopyDeviceFrame(cuda::CUdeviceptr src, size_t srcPitch);

    cuda::CUcontext Context() const { return m_cuContext; }

protected:
    void ReleaseInputBuffers() override;

private:
    void AllocateInputBuffers(int32_t numInputBuffers) override;
    void ReleaseCudaResources();
    bool CopyIntoNextInput(cuda::CUmemorytype srcType, const void* srcHost,
                           cuda::CUdeviceptr srcDevice, size_t srcPitch);

    cuda::CUcontext m_cuContext = nullptr;
    size_t          m_cudaPitch = 0;
};
