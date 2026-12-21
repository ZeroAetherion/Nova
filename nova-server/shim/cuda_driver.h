// The handful of CUDA driver API entry points the NVENC CUDA input adapter
// needs, loaded at run time: nvcuda.dll from System32 on Windows,
// libcuda.so.1 on Linux. Nothing here is linked — the same rule as NVENC's
// delay-load (Windows) and dlopen (Linux): Nova must start on a PC with no
// NVIDIA driver, and a static import of a vendor runtime breaks that.
//
// The declarations are the driver API's own (cuda.h, CUDA 12), restricted to
// what is used; the _v2 entry points are the ones cuda.h maps the plain names
// to on every 64-bit platform.
#pragma once

#include <cstddef>
#include <cstdint>

namespace cuda {

typedef int                      CUresult;     // CUDA_SUCCESS = 0
typedef int                      CUdevice;
typedef struct CUctx_st*         CUcontext;
typedef unsigned long long       CUdeviceptr;  // 64-bit builds only
typedef struct CUarray_st*       CUarray;
typedef struct CUmod_st*         CUmodule;
typedef struct CUfunc_st*        CUfunction;
typedef struct CUstream_st*      CUstream;
typedef struct CUgraphicsResource_st* CUgraphicsResource;

// cuGraphicsGLRegisterImage's flags.
enum { CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY = 1 };

enum CUmemorytype { CU_MEMORYTYPE_HOST = 1, CU_MEMORYTYPE_DEVICE = 2, CU_MEMORYTYPE_ARRAY = 3 };

struct CUDA_MEMCPY2D {
    size_t srcXInBytes, srcY;
    CUmemorytype srcMemoryType;
    const void*  srcHost;
    CUdeviceptr  srcDevice;
    CUarray      srcArray;
    size_t       srcPitch;
    size_t dstXInBytes, dstY;
    CUmemorytype dstMemoryType;
    void*        dstHost;
    CUdeviceptr  dstDevice;
    CUarray      dstArray;
    size_t       dstPitch;
    size_t WidthInBytes, Height;
};

struct Api {
    CUresult (*cuInit)(unsigned int);
    CUresult (*cuDeviceGetCount)(int*);
    CUresult (*cuDeviceGet)(CUdevice*, int);
    CUresult (*cuDeviceGetName)(char*, int, CUdevice);
    CUresult (*cuCtxCreate)(CUcontext*, unsigned int, CUdevice);          // cuCtxCreate_v2
    CUresult (*cuCtxDestroy)(CUcontext);                                   // cuCtxDestroy_v2
    CUresult (*cuCtxPushCurrent)(CUcontext);                               // cuCtxPushCurrent_v2
    CUresult (*cuCtxPopCurrent)(CUcontext*);                               // cuCtxPopCurrent_v2
    CUresult (*cuMemAllocPitch)(CUdeviceptr*, size_t*, size_t, size_t, unsigned int); // _v2
    CUresult (*cuMemFree)(CUdeviceptr);                                    // cuMemFree_v2
    CUresult (*cuMemcpy2D)(const CUDA_MEMCPY2D*);                          // cuMemcpy2D_v2
    CUresult (*cuGetErrorName)(CUresult, const char**);
    // Nova's one kernel (nvenc_cuda.cpp's scaler) ships as PTX text that the
    // driver compiles for whatever GPU it finds: no CUDA toolkit, no cubin.
    CUresult (*cuModuleLoadData)(CUmodule*, const void*);
    CUresult (*cuModuleUnload)(CUmodule);
    CUresult (*cuModuleGetFunction)(CUfunction*, CUmodule, const char*);
    CUresult (*cuLaunchKernel)(CUfunction, unsigned int, unsigned int, unsigned int,
                               unsigned int, unsigned int, unsigned int,
                               unsigned int, CUstream, void**, void**);
    CUresult (*cuCtxSynchronize)();

    // Graphics interop, OPTIONAL (null when the driver lacks them): the Linux
    // host's zero-copy path registers an OpenGL texture holding an imported
    // DMA-BUF (egl_dmabuf.cpp). Nothing else depends on them, so a driver
    // without them still encodes from shared memory.
    CUresult (*cuGraphicsGLRegisterImage)(CUgraphicsResource*, unsigned int, unsigned int, unsigned int);
    CUresult (*cuGraphicsUnregisterResource)(CUgraphicsResource);
    CUresult (*cuGraphicsMapResources)(unsigned int, CUgraphicsResource*, CUstream);
    CUresult (*cuGraphicsUnmapResources)(unsigned int, CUgraphicsResource*, CUstream);
    CUresult (*cuGraphicsSubResourceGetMappedArray)(CUarray*, CUgraphicsResource, unsigned int, unsigned int);
};

// The loaded API, or null when the driver is absent or too old (logged once).
// cuInit(0) has succeeded on whatever this returns.
const Api* Driver();

// "CUDA_ERROR_xxx (n)" for logs.
const char* ErrorName(CUresult r);

} // namespace cuda
