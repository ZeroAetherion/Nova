// See cuda_driver.h.
#include "cuda_driver.h"

#include <cstdio>
#include <mutex>

#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#endif

void NovaShimLogExternal(const char* fmt, ...);

namespace cuda {

static Api  g_api = {};
static bool g_ok  = false;

static void* Sym(void* lib, const char* name) {
#ifdef _WIN32
    return (void*)GetProcAddress((HMODULE)lib, name);
#else
    return dlsym(lib, name);
#endif
}

static void Load() {
#ifdef _WIN32
    // System32 only: the driver installs it there, and a copy beside the exe
    // must not stand in for a missing driver (NvencRuntimeAvailable's rule).
    void* lib = (void*)LoadLibraryExW(L"nvcuda.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
    const char* libName = "nvcuda.dll";
#else
    void* lib = dlopen("libcuda.so.1", RTLD_NOW | RTLD_LOCAL);
    const char* libName = "libcuda.so.1";
#endif
    if (!lib) {
        NovaShimLogExternal("[CUDA] %s is not installed — no NVIDIA driver\n", libName);
        return;
    }
    struct { void** slot; const char* name; } table[] = {
        { (void**)&g_api.cuInit,           "cuInit" },
        { (void**)&g_api.cuDeviceGetCount, "cuDeviceGetCount" },
        { (void**)&g_api.cuDeviceGet,      "cuDeviceGet" },
        { (void**)&g_api.cuDeviceGetName,  "cuDeviceGetName" },
        { (void**)&g_api.cuCtxCreate,      "cuCtxCreate_v2" },
        { (void**)&g_api.cuCtxDestroy,     "cuCtxDestroy_v2" },
        { (void**)&g_api.cuCtxPushCurrent, "cuCtxPushCurrent_v2" },
        { (void**)&g_api.cuCtxPopCurrent,  "cuCtxPopCurrent_v2" },
        { (void**)&g_api.cuMemAllocPitch,  "cuMemAllocPitch_v2" },
        { (void**)&g_api.cuMemFree,        "cuMemFree_v2" },
        { (void**)&g_api.cuMemcpy2D,       "cuMemcpy2D_v2" },
        { (void**)&g_api.cuGetErrorName,   "cuGetErrorName" },
        { (void**)&g_api.cuModuleLoadData,    "cuModuleLoadData" },
        { (void**)&g_api.cuModuleUnload,      "cuModuleUnload" },
        { (void**)&g_api.cuModuleGetFunction, "cuModuleGetFunction" },
        { (void**)&g_api.cuLaunchKernel,      "cuLaunchKernel" },
        { (void**)&g_api.cuCtxSynchronize,    "cuCtxSynchronize" },
    };
    for (auto& e : table) {
        *e.slot = Sym(lib, e.name);
        if (!*e.slot) {
            NovaShimLogExternal("[CUDA] %s has no %s — driver too old\n", libName, e.name);
            return;   // the library stays loaded; nothing else is kept
        }
    }
    struct { void** slot; const char* name; } optional[] = {
        { (void**)&g_api.cuGraphicsGLRegisterImage,           "cuGraphicsGLRegisterImage" },
        { (void**)&g_api.cuGraphicsUnregisterResource,        "cuGraphicsUnregisterResource" },
        { (void**)&g_api.cuGraphicsMapResources,              "cuGraphicsMapResources" },
        { (void**)&g_api.cuGraphicsUnmapResources,            "cuGraphicsUnmapResources" },
        { (void**)&g_api.cuGraphicsSubResourceGetMappedArray, "cuGraphicsSubResourceGetMappedArray" },
    };
    for (auto& e : optional) *e.slot = Sym(lib, e.name);
    const CUresult r = g_api.cuInit(0);
    if (r != 0) {
        NovaShimLogExternal("[CUDA] cuInit failed: %d\n", r);
        return;
    }
    g_ok = true;
}

const Api* Driver() {
    static std::once_flag once;
    std::call_once(once, Load);
    return g_ok ? &g_api : nullptr;
}

const char* ErrorName(CUresult r) {
    static thread_local char buf[96];
    const char* name = nullptr;
    if (g_ok && g_api.cuGetErrorName) g_api.cuGetErrorName(r, &name);
    snprintf(buf, sizeof(buf), "%s (%d)", name ? name : "CUDA_ERROR", r);
    return buf;
}

} // namespace cuda
