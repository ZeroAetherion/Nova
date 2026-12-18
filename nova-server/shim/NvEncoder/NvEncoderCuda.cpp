// See NvEncoderCuda.h. Allocation and registration follow the SDK's
// NvEncoderCuda.cpp (MIT, NVIDIA); the CUDA calls go through cuda_driver.h.
#include "NvEncoder/NvEncoderCuda.h"

void NovaShimLogExternal(const char* fmt, ...);

#define NOVA_CUDA_CALL(api, call)                                                  \
    do {                                                                           \
        const cuda::CUresult r__ = (api)->call;                                    \
        if (r__ != 0) {                                                            \
            NVENC_THROW_ERROR(std::string("CUDA ") + #call + " failed: "           \
                              + cuda::ErrorName(r__), NV_ENC_ERR_GENERIC);         \
        }                                                                          \
    } while (0)

NvEncoderCuda::NvEncoderCuda(cuda::CUcontext cuContext, uint32_t nWidth, uint32_t nHeight,
                             NV_ENC_BUFFER_FORMAT eBufferFormat, uint32_t nExtraOutputDelay,
                             bool bUseIVFContainer)
    : NvEncoder(NV_ENC_DEVICE_TYPE_CUDA, cuContext, nWidth, nHeight, eBufferFormat,
                nExtraOutputDelay, false /*bMotionEstimationOnly*/, false /*bOutputInVideoMemory*/,
                false /*bDX12Encode*/, bUseIVFContainer),
      m_cuContext(cuContext)
{
    if (!cuda::Driver())
    {
        NVENC_THROW_ERROR("CUDA driver not available", NV_ENC_ERR_NO_ENCODE_DEVICE);
    }
    if (!m_hEncoder)
    {
        NVENC_THROW_ERROR("Encoder Initialization failed", NV_ENC_ERR_INVALID_DEVICE);
    }
    if (!m_cuContext)
    {
        NVENC_THROW_ERROR("Invalid Cuda Context", NV_ENC_ERR_INVALID_DEVICE);
    }
}

NvEncoderCuda::~NvEncoderCuda()
{
    ReleaseCudaResources();
}

void NvEncoderCuda::AllocateInputBuffers(int32_t numInputBuffers)
{
    if (!IsHWEncoderInitialized())
    {
        NVENC_THROW_ERROR("Encoder intialization failed", NV_ENC_ERR_ENCODER_NOT_INITIALIZED);
    }
    const cuda::Api* cu = cuda::Driver();

    std::vector<void*> inputFrames;
    NOVA_CUDA_CALL(cu, cuCtxPushCurrent(m_cuContext));
    for (int i = 0; i < numInputBuffers; i++)
    {
        cuda::CUdeviceptr pDeviceFrame = 0;
        const uint32_t chromaHeight = GetNumChromaPlanes(GetPixelFormat())
                                    * GetChromaHeight(GetPixelFormat(), GetMaxEncodeHeight());
        const cuda::CUresult r = cu->cuMemAllocPitch(&pDeviceFrame, &m_cudaPitch,
            GetWidthInBytes(GetPixelFormat(), GetMaxEncodeWidth()),
            GetMaxEncodeHeight() + chromaHeight, 16);
        if (r != 0)
        {
            cuda::CUcontext popped = nullptr;
            cu->cuCtxPopCurrent(&popped);
            for (void* p : inputFrames) cu->cuMemFree((cuda::CUdeviceptr)p);
            NVENC_THROW_ERROR(std::string("cuMemAllocPitch failed: ") + cuda::ErrorName(r),
                              NV_ENC_ERR_OUT_OF_MEMORY);
        }
        inputFrames.push_back((void*)pDeviceFrame);
    }
    cuda::CUcontext popped = nullptr;
    cu->cuCtxPopCurrent(&popped);

    RegisterInputResources(inputFrames, NV_ENC_INPUT_RESOURCE_TYPE_CUDADEVICEPTR,
        GetMaxEncodeWidth(), GetMaxEncodeHeight(), (int)m_cudaPitch, GetPixelFormat(), false);
}

void NvEncoderCuda::ReleaseInputBuffers()
{
    ReleaseCudaResources();
}

void NvEncoderCuda::ReleaseCudaResources()
{
    if (!m_hEncoder)
    {
        return;
    }
    if (!m_cuContext)
    {
        return;
    }

    UnregisterInputResources();

    const cuda::Api* cu = cuda::Driver();
    if (cu && cu->cuCtxPushCurrent(m_cuContext) == 0)
    {
        for (uint32_t i = 0; i < m_vInputFrames.size(); ++i)
        {
            if (m_vInputFrames[i].inputPtr)
            {
                cu->cuMemFree(reinterpret_cast<cuda::CUdeviceptr>(m_vInputFrames[i].inputPtr));
            }
        }
        for (uint32_t i = 0; i < m_vReferenceFrames.size(); ++i)
        {
            if (m_vReferenceFrames[i].inputPtr)
            {
                cu->cuMemFree(reinterpret_cast<cuda::CUdeviceptr>(m_vReferenceFrames[i].inputPtr));
            }
        }
        cuda::CUcontext popped = nullptr;
        cu->cuCtxPopCurrent(&popped);
    }
    m_vInputFrames.clear();
    m_vReferenceFrames.clear();
    m_cuContext = nullptr;
}

bool NvEncoderCuda::CopyIntoNextInput(cuda::CUmemorytype srcType, const void* srcHost,
                                      cuda::CUdeviceptr srcDevice, size_t srcPitch)
{
    const cuda::Api* cu = cuda::Driver();
    const NvEncInputFrame* frame = GetNextInputFrame();
    if (!cu || !frame || !frame->inputPtr)
    {
        return false;
    }
    const NV_ENC_BUFFER_FORMAT fmt = GetPixelFormat();
    const uint32_t widthBytes = GetWidthInBytes(fmt, GetEncodeWidth());
    const uint32_t height     = GetEncodeHeight();
    const uint32_t chroma     = GetNumChromaPlanes(fmt) * GetChromaHeight(fmt, height);
    const cuda::CUdeviceptr dst = reinterpret_cast<cuda::CUdeviceptr>(frame->inputPtr);

    // Luma, then the chroma plane, which sits chromaOffsets[0] bytes into the
    // buffer (pitch * max height) and immediately after the luma in the source.
    struct Plane { size_t srcOffset; size_t dstOffset; uint32_t rows; } planes[2] = {
        { 0,                          0,                       height },
        { srcPitch * (size_t)height,  frame->chromaOffsets[0], chroma },
    };
    if (cu->cuCtxPushCurrent(m_cuContext) != 0)
    {
        return false;
    }
    bool ok = true;
    for (const Plane& p : planes)
    {
        if (p.rows == 0)
        {
            continue;   // a packed RGB format has no chroma plane
        }
        cuda::CUDA_MEMCPY2D m = {};
        m.srcMemoryType = srcType;
        if (srcType == cuda::CU_MEMORYTYPE_HOST)
        {
            m.srcHost = static_cast<const uint8_t*>(srcHost) + p.srcOffset;
        }
        else
        {
            m.srcDevice = srcDevice + p.srcOffset;
        }
        m.srcPitch      = srcPitch;
        m.dstMemoryType = cuda::CU_MEMORYTYPE_DEVICE;
        m.dstDevice     = dst + p.dstOffset;
        m.dstPitch      = frame->pitch;
        m.WidthInBytes  = widthBytes;
        m.Height        = p.rows;
        const cuda::CUresult r = cu->cuMemcpy2D(&m);
        if (r != 0)
        {
            NovaShimLogExternal("[CUDA] cuMemcpy2D into the NVENC input failed: %s\n", cuda::ErrorName(r));
            ok = false;
            break;
        }
    }
    cuda::CUcontext popped = nullptr;
    cu->cuCtxPopCurrent(&popped);
    return ok;
}

bool NvEncoderCuda::UploadHostFrame(const uint8_t* src, size_t srcPitch)
{
    return src && CopyIntoNextInput(cuda::CU_MEMORYTYPE_HOST, src, 0, srcPitch);
}

bool NvEncoderCuda::CopyDeviceFrame(cuda::CUdeviceptr src, size_t srcPitch)
{
    return src && CopyIntoNextInput(cuda::CU_MEMORYTYPE_DEVICE, nullptr, src, srcPitch);
}
