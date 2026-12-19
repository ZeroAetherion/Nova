// See egl_dmabuf.h. Linux only.
#include "egl_dmabuf.h"

#include <dlfcn.h>
#include <sys/stat.h>

#include <cstdio>
#include <cstring>
#include <mutex>

#include "cuda_driver.h"
#include "nvenc_cuda.h"

void NovaShimLogExternal(const char* fmt, ...);
#define ShimLog NovaShimLogExternal

namespace egl_dmabuf {
namespace {

// ── The slice of EGL / GL this file uses, declared here (as cuda_driver.h
// does for CUDA) so the build needs no EGL or GL headers. Values are
// Khronos' registry numbers. ────────────────────────────────────────────────
typedef void*         EGLDisplay;
typedef void*         EGLDeviceEXT;
typedef void*         EGLContext;
typedef void*         EGLConfig;
typedef void*         EGLSurface;
typedef void*         EGLImage;
typedef void*         EGLClientBuffer;
typedef int32_t       EGLint;
typedef intptr_t      EGLAttrib;
typedef unsigned int  EGLBoolean;
typedef unsigned int  EGLenum;
typedef unsigned int  GLuint;
typedef unsigned int  GLenum;
typedef int           GLint;
typedef int           GLsizei;

constexpr EGLint EGL_NONE                      = 0x3038;
constexpr EGLint EGL_EXTENSIONS                = 0x3055;
constexpr EGLint EGL_WIDTH                     = 0x3057;
constexpr EGLint EGL_HEIGHT                    = 0x3056;
constexpr EGLint EGL_SURFACE_TYPE              = 0x3033;
constexpr EGLint EGL_RENDERABLE_TYPE           = 0x3040;
constexpr EGLint EGL_OPENGL_BIT                = 0x0008;
constexpr EGLenum EGL_OPENGL_API               = 0x30A2;
constexpr EGLint EGL_PLATFORM_DEVICE_EXT       = 0x313F;
constexpr EGLint EGL_CUDA_DEVICE_NV            = 0x323A;
constexpr EGLint EGL_DRM_RENDER_NODE_FILE_EXT  = 0x3377;
constexpr EGLint EGL_DRM_DEVICE_FILE_EXT       = 0x3233;
constexpr EGLenum EGL_LINUX_DMA_BUF_EXT        = 0x3270;
constexpr EGLenum EGL_GL_TEXTURE_2D_KHR        = 0x30B1;
constexpr EGLint EGL_LINUX_DRM_FOURCC_EXT      = 0x3271;
constexpr EGLint EGL_IMAGE_PRESERVED_KHR       = 0x30D2;
constexpr EGLint kPlaneFd[4]     = { 0x3272, 0x3275, 0x3278, 0x3440 };
constexpr EGLint kPlaneOffset[4] = { 0x3273, 0x3276, 0x3279, 0x3441 };
constexpr EGLint kPlanePitch[4]  = { 0x3274, 0x3277, 0x327A, 0x3442 };
constexpr EGLint kPlaneModLo[4]  = { 0x3443, 0x3445, 0x3447, 0x3449 };
constexpr EGLint kPlaneModHi[4]  = { 0x3444, 0x3446, 0x3448, 0x344A };
constexpr uint64_t DRM_FORMAT_MOD_INVALID = 0x00ffffffffffffffULL;

constexpr GLenum GL_TEXTURE_2D         = 0x0DE1;
constexpr GLenum GL_TEXTURE_MIN_FILTER = 0x2801;
constexpr GLenum GL_TEXTURE_MAG_FILTER = 0x2800;
constexpr GLint  GL_NEAREST            = 0x2600;
constexpr GLint  GL_RGBA8              = 0x8058;
constexpr GLenum GL_BGRA               = 0x80E1;
constexpr GLenum GL_UNSIGNED_BYTE      = 0x1401;
constexpr GLenum GL_FRAMEBUFFER          = 0x8D40;
constexpr GLenum GL_READ_FRAMEBUFFER     = 0x8CA8;
constexpr GLenum GL_DRAW_FRAMEBUFFER     = 0x8CA9;
constexpr GLenum GL_COLOR_ATTACHMENT0    = 0x8CE0;
constexpr GLenum GL_FRAMEBUFFER_COMPLETE = 0x8CD5;
constexpr GLuint GL_COLOR_BUFFER_BIT     = 0x4000;
constexpr GLint  GL_RGB10_A2             = 0x8059;
constexpr GLenum GL_RGBA                 = 0x1908;
constexpr GLenum GL_UNSIGNED_INT_2_10_10_10_REV = 0x8368;

#define EGL_NO_DISPLAY ((EGLDisplay)nullptr)
#define EGL_NO_CONTEXT ((EGLContext)nullptr)
#define EGL_NO_SURFACE ((EGLSurface)nullptr)
#define EGL_NO_IMAGE   ((EGLImage)nullptr)
#define EGL_NO_CONFIG  ((EGLConfig)nullptr)

struct Egl {
    void* (*GetProcAddress)(const char*);
    EGLBoolean (*Initialize)(EGLDisplay, EGLint*, EGLint*);
    EGLBoolean (*BindAPI)(EGLenum);
    EGLContext (*CreateContext)(EGLDisplay, EGLConfig, EGLContext, const EGLint*);
    EGLBoolean (*MakeCurrent)(EGLDisplay, EGLSurface, EGLSurface, EGLContext);
    const char* (*QueryString)(EGLDisplay, EGLint);
    EGLint (*GetError)();
    EGLBoolean (*ChooseConfig)(EGLDisplay, const EGLint*, EGLConfig*, EGLint, EGLint*);
    // extensions
    EGLBoolean (*QueryDevicesEXT)(EGLint, EGLDeviceEXT*, EGLint*);
    EGLBoolean (*QueryDeviceAttribEXT)(EGLDeviceEXT, EGLint, EGLAttrib*);
    const char* (*QueryDeviceStringEXT)(EGLDeviceEXT, EGLint);
    EGLDisplay (*GetPlatformDisplayEXT)(EGLenum, void*, const EGLint*);
    EGLBoolean (*QueryDmaBufModifiersEXT)(EGLDisplay, EGLint, EGLint, uint64_t*, EGLBoolean*, EGLint*);
    EGLImage (*CreateImageKHR)(EGLDisplay, EGLContext, EGLenum, EGLClientBuffer, const EGLint*);
    EGLBoolean (*DestroyImageKHR)(EGLDisplay, EGLImage);
    EGLBoolean (*ExportDMABUFImageQueryMESA)(EGLDisplay, EGLImage, int*, int*, uint64_t*);
    EGLBoolean (*ExportDMABUFImageMESA)(EGLDisplay, EGLImage, int*, EGLint*, EGLint*);
    // GL
    void (*EGLImageTargetTexture2DOES)(GLenum, void*);
    void (*GenTextures)(GLsizei, GLuint*);
    void (*DeleteTextures)(GLsizei, const GLuint*);
    void (*BindTexture)(GLenum, GLuint);
    void (*TexParameteri)(GLenum, GLenum, GLint);
    void (*TexImage2D)(GLenum, GLint, GLint, GLsizei, GLsizei, GLint, GLenum, GLenum, const void*);
    void (*TexSubImage2D)(GLenum, GLint, GLint, GLint, GLsizei, GLsizei, GLenum, GLenum, const void*);
    GLenum (*GLGetError)();
    void (*Finish)();
    void (*CopyImageSubData)(GLuint, GLenum, GLint, GLint, GLint, GLint, GLuint, GLenum, GLint, GLint, GLint, GLint,
                             GLsizei, GLsizei, GLsizei);
    void (*GenFramebuffers)(GLsizei, GLuint*);
    void (*DeleteFramebuffers)(GLsizei, const GLuint*);
    void (*BindFramebuffer)(GLenum, GLuint);
    void (*FramebufferTexture2D)(GLenum, GLenum, GLenum, GLuint, GLint);
    GLenum (*CheckFramebufferStatus)(GLenum);
    void (*BlitFramebuffer)(GLint, GLint, GLint, GLint, GLint, GLint, GLint, GLint, GLuint, GLenum);
    void (*ClearColor)(float, float, float, float);
    void (*Clear)(GLuint);
};

struct Entry {
    // What identifies one compositor buffer: the DMA-BUF's inode plus the
    // layout it was imported with.
    dev_t    dev = 0;
    ino_t    ino = 0;
    uint32_t width = 0, height = 0, fourcc = 0;
    uint64_t modifier = 0;
    uint32_t offset0 = 0, pitch0 = 0;
    EGLImage image = EGL_NO_IMAGE;
    GLuint   texture = 0;
    uint64_t lastUse = 0;
};

constexpr size_t kMaxEntries = 8;   // compositors recycle 2-4 buffers

std::mutex        g_lock;
Egl               g = {};
bool              g_tried = false, g_ok = false;
EGLDisplay        g_dpy = EGL_NO_DISPLAY;
EGLContext        g_ctx = EGL_NO_CONTEXT;
std::vector<Entry> g_cache;
// CUDA cannot read a texture that is only an EGLImage sibling (it maps as
// zeros), so each frame is copied on the GPU into this GL-owned RGBA8
// texture, registered with CUDA once per size.
//
// The copy is a BLIT (glBlitFramebuffer), which converts by meaning: red
// lands in the R channel whatever the source's storage. A raw texel copy
// (glCopyImageSubData) is not safe here: NVIDIA stores an imported AR24
// image (PipeWire BGRA, COSMIC's screencast format) with red and blue in the
// other order from its DRM label, so a raw copy streamed red as blue, while
// XR24, XB24 and AB24 happened to agree. After the blit the array is always
// R,G,B,A (8-bit) or R-in-the-low-bits 2:10:10:10 (10-bit), so the scaler is
// always told to swap, whatever the fourcc.
GLuint            g_copyTex = 0;
// 10-bit pictures blit into this RGB10_A2 texture first (same meaning-based
// conversion, no loss of precision), then raw-copy into g_copyTex: a raw copy
// between two of GL's OWN textures in the same 32-bit class keeps the
// standard packed layout.
GLuint            g_tenTex = 0;
GLuint            g_readFbo = 0, g_drawFbo = 0;
uint32_t          g_copyW = 0, g_copyH = 0;
cuda::CUgraphicsResource g_copyRes = nullptr;
cuda::CUcontext   g_cacheCtx = nullptr;   // the CUDA context g_copyRes belongs to
uint64_t          g_clock = 0;
GLuint            g_testTexture = 0;
uint32_t          g_testW = 0, g_testH = 0;

bool HasExtension(const char* list, const char* name) {
    if (!list) return false;
    const size_t n = strlen(name);
    for (const char* p = list; (p = strstr(p, name)) != nullptr; p += n) {
        if ((p == list || p[-1] == ' ') && (p[n] == ' ' || p[n] == '\0')) return true;
    }
    return false;
}

template <typename T> bool Proc(T& slot, const char* name) {
    slot = reinterpret_cast<T>(g.GetProcAddress(name));
    return slot != nullptr;
}

// The GL context current on this thread for one call.
struct Current {
    bool ok;
    Current() {
        g.BindAPI(EGL_OPENGL_API);   // per-thread EGL state
        ok = g.MakeCurrent(g_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, g_ctx) != 0;
    }
    ~Current() {
        if (ok) g.MakeCurrent(g_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
    }
};

// A CUDA context pushed for one scope.
struct CudaCurrent {
    const cuda::Api* cu;
    bool ok;
    CudaCurrent(const cuda::Api* api, cuda::CUcontext ctx) : cu(api), ok(ctx && api->cuCtxPushCurrent(ctx) == 0) {}
    ~CudaCurrent() {
        if (ok) {
            cuda::CUcontext popped = nullptr;
            cu->cuCtxPopCurrent(&popped);
        }
    }
};

bool InitLocked(int cudaDevice) {
    const cuda::Api* cu = cuda::Driver();
    if (!cu || !cu->cuGraphicsGLRegisterImage || !cu->cuGraphicsMapResources
        || !cu->cuGraphicsSubResourceGetMappedArray || !cu->cuGraphicsUnmapResources
        || !cu->cuGraphicsUnregisterResource) {
        ShimLog("➖ NVENC zero-copy: the CUDA driver has no OpenGL interop — capture stays in shared memory\n");
        return false;
    }
    void* lib = dlopen("libEGL.so.1", RTLD_NOW | RTLD_LOCAL);
    if (!lib) {
        ShimLog("➖ NVENC zero-copy: libEGL.so.1 is not installed — capture stays in shared memory\n");
        return false;
    }
    g.GetProcAddress = reinterpret_cast<void* (*)(const char*)>(dlsym(lib, "eglGetProcAddress"));
    if (!g.GetProcAddress) return false;
    bool core = Proc(g.Initialize, "eglInitialize") && Proc(g.BindAPI, "eglBindAPI")
             && Proc(g.CreateContext, "eglCreateContext") && Proc(g.MakeCurrent, "eglMakeCurrent")
             && Proc(g.QueryString, "eglQueryString") && Proc(g.GetError, "eglGetError")
             && Proc(g.ChooseConfig, "eglChooseConfig");
    const char* client = core ? g.QueryString(EGL_NO_DISPLAY, EGL_EXTENSIONS) : nullptr;
    if (!core || !HasExtension(client, "EGL_EXT_platform_device")
        || !(HasExtension(client, "EGL_EXT_device_enumeration") || HasExtension(client, "EGL_EXT_device_base"))
        || !Proc(g.QueryDevicesEXT, "eglQueryDevicesEXT") || !Proc(g.QueryDeviceAttribEXT, "eglQueryDeviceAttribEXT")
        || !Proc(g.QueryDeviceStringEXT, "eglQueryDeviceStringEXT")
        || !Proc(g.GetPlatformDisplayEXT, "eglGetPlatformDisplayEXT")) {
        ShimLog("➖ NVENC zero-copy: EGL cannot enumerate GPUs (no EGL_EXT_platform_device) — shared memory\n");
        return false;
    }

    EGLDeviceEXT devices[16];
    EGLint count = 0;
    if (!g.QueryDevicesEXT(16, devices, &count)) count = 0;
    EGLDeviceEXT device = nullptr;
    for (EGLint i = 0; i < count && !device; i++) {
        EGLAttrib cudaIndex = -1;
        if (g.QueryDeviceAttribEXT(devices[i], EGL_CUDA_DEVICE_NV, &cudaIndex) && cudaIndex == cudaDevice) {
            device = devices[i];
        }
    }
    if (!device) {
        ShimLog("➖ NVENC zero-copy: no EGL device is CUDA device %d — shared memory\n", cudaDevice);
        return false;
    }
    const char* node = g.QueryDeviceStringEXT(device, EGL_DRM_RENDER_NODE_FILE_EXT);
    if (!node) node = g.QueryDeviceStringEXT(device, EGL_DRM_DEVICE_FILE_EXT);

    g_dpy = g.GetPlatformDisplayEXT(EGL_PLATFORM_DEVICE_EXT, device, nullptr);
    EGLint major = 0, minor = 0;
    if (g_dpy == EGL_NO_DISPLAY || !g.Initialize(g_dpy, &major, &minor)) {
        ShimLog("➖ NVENC zero-copy: eglInitialize on the NVIDIA device failed (0x%x) — shared memory\n", g.GetError());
        g_dpy = EGL_NO_DISPLAY;
        return false;
    }
    const char* ext = g.QueryString(g_dpy, EGL_EXTENSIONS);
    if (!HasExtension(ext, "EGL_EXT_image_dma_buf_import") || !HasExtension(ext, "EGL_EXT_image_dma_buf_import_modifiers")
        || !HasExtension(ext, "EGL_KHR_surfaceless_context")
        || !Proc(g.QueryDmaBufModifiersEXT, "eglQueryDmaBufModifiersEXT")
        || !Proc(g.CreateImageKHR, "eglCreateImageKHR") || !Proc(g.DestroyImageKHR, "eglDestroyImageKHR")) {
        ShimLog("➖ NVENC zero-copy: EGL on %s cannot import DMA-BUFs with modifiers — shared memory\n", node ? node : "the GPU");
        return false;
    }
    Proc(g.ExportDMABUFImageQueryMESA, "eglExportDMABUFImageQueryMESA");   // tests only
    Proc(g.ExportDMABUFImageMESA, "eglExportDMABUFImageMESA");

    g.BindAPI(EGL_OPENGL_API);
    EGLConfig config = EGL_NO_CONFIG;
    if (!HasExtension(ext, "EGL_KHR_no_config_context")) {
        const EGLint want[] = { EGL_SURFACE_TYPE, 0, EGL_RENDERABLE_TYPE, EGL_OPENGL_BIT, EGL_NONE };
        EGLint n = 0;
        if (!g.ChooseConfig(g_dpy, want, &config, 1, &n) || n < 1) config = EGL_NO_CONFIG;
    }
    g_ctx = g.CreateContext(g_dpy, config, EGL_NO_CONTEXT, nullptr);
    if (g_ctx == EGL_NO_CONTEXT) {
        ShimLog("➖ NVENC zero-copy: no surfaceless OpenGL context (0x%x) — shared memory\n", g.GetError());
        return false;
    }
    bool gl = Proc(g.EGLImageTargetTexture2DOES, "glEGLImageTargetTexture2DOES") && Proc(g.GenTextures, "glGenTextures")
           && Proc(g.DeleteTextures, "glDeleteTextures") && Proc(g.BindTexture, "glBindTexture")
           && Proc(g.TexParameteri, "glTexParameteri") && Proc(g.TexImage2D, "glTexImage2D")
           && Proc(g.TexSubImage2D, "glTexSubImage2D") && Proc(g.GLGetError, "glGetError") && Proc(g.Finish, "glFinish")
           && Proc(g.CopyImageSubData, "glCopyImageSubData") && Proc(g.GenFramebuffers, "glGenFramebuffers")
           && Proc(g.DeleteFramebuffers, "glDeleteFramebuffers") && Proc(g.BindFramebuffer, "glBindFramebuffer")
           && Proc(g.FramebufferTexture2D, "glFramebufferTexture2D")
           && Proc(g.CheckFramebufferStatus, "glCheckFramebufferStatus")
           && Proc(g.BlitFramebuffer, "glBlitFramebuffer") && Proc(g.ClearColor, "glClearColor")
           && Proc(g.Clear, "glClear");
    if (!gl) {
        ShimLog("➖ NVENC zero-copy: OpenGL entry points are missing — shared memory\n");
        return false;
    }
    ShimLog("🧬 NVENC zero-copy: EGL %d.%d on %s (CUDA device %d) imports DMA-BUFs\n", major, minor,
            node ? node : "the NVIDIA GPU", cudaDevice);
    return true;
}

void ReleaseEntry(Entry& e) {
    if (e.texture) g.DeleteTextures(1, &e.texture);
    if (e.image != EGL_NO_IMAGE) g.DestroyImageKHR(g_dpy, e.image);
    e = Entry{};
}

// The GL context must be current; `cu` non-null with g_cacheCtx current
// (null when that context is already gone).
void ForgetLocked(const cuda::Api* cu) {
    for (auto& e : g_cache) ReleaseEntry(e);
    g_cache.clear();
    if (g_copyRes && cu) cu->cuGraphicsUnregisterResource(g_copyRes);
    g_copyRes = nullptr;
    if (g_copyTex) g.DeleteTextures(1, &g_copyTex);
    g_copyTex = 0;
    if (g_tenTex) g.DeleteTextures(1, &g_tenTex);
    g_tenTex = 0;
    if (g_readFbo) g.DeleteFramebuffers(1, &g_readFbo);
    if (g_drawFbo) g.DeleteFramebuffers(1, &g_drawFbo);
    g_readFbo = g_drawFbo = 0;
    g_copyW = g_copyH = 0;
    g_cacheCtx = nullptr;
}

// The registered copy target at `width` x `height`. Both contexts current.
bool EnsureCopyTarget(const cuda::Api* cu, uint32_t width, uint32_t height) {
    if (g_copyTex && g_copyRes && g_copyW == width && g_copyH == height) return true;
    if (g_copyRes) cu->cuGraphicsUnregisterResource(g_copyRes);
    g_copyRes = nullptr;
    if (g_copyTex) g.DeleteTextures(1, &g_copyTex);
    g_copyTex = 0;
    if (g_tenTex) g.DeleteTextures(1, &g_tenTex);
    g_tenTex = 0;
    while (g.GLGetError() != 0) {}
    if (!g_readFbo) g.GenFramebuffers(1, &g_readFbo);
    if (!g_drawFbo) g.GenFramebuffers(1, &g_drawFbo);
    g.GenTextures(1, &g_tenTex);
    g.BindTexture(GL_TEXTURE_2D, g_tenTex);
    g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
    g.TexImage2D(GL_TEXTURE_2D, 0, GL_RGB10_A2, (GLsizei)width, (GLsizei)height, 0, GL_RGBA,
                 GL_UNSIGNED_INT_2_10_10_10_REV, nullptr);
    g.GenTextures(1, &g_copyTex);
    g.BindTexture(GL_TEXTURE_2D, g_copyTex);
    g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
    g.TexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, (GLsizei)width, (GLsizei)height, 0, GL_BGRA, GL_UNSIGNED_BYTE, nullptr);
    g.BindTexture(GL_TEXTURE_2D, 0);
    if (g.GLGetError() != 0) return false;
    const cuda::CUresult r = cu->cuGraphicsGLRegisterImage(&g_copyRes, g_copyTex, GL_TEXTURE_2D,
                                                           cuda::CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY);
    if (r != 0) {
        ShimLog("❌ NVENC zero-copy: CUDA would not register a %ux%u texture: %s\n", width, height, cuda::ErrorName(r));
        g_copyRes = nullptr;
        return false;
    }
    g_copyW = width;
    g_copyH = height;
    return true;
}

// Copy `src` into `dst` by meaning (see g_copyTex). Context current.
bool BlitTexture(GLuint src, GLuint dst, uint32_t width, uint32_t height) {
    g.BindFramebuffer(GL_READ_FRAMEBUFFER, g_readFbo);
    g.FramebufferTexture2D(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, src, 0);
    g.BindFramebuffer(GL_DRAW_FRAMEBUFFER, g_drawFbo);
    g.FramebufferTexture2D(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, dst, 0);
    bool ok = g.CheckFramebufferStatus(GL_READ_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE
           && g.CheckFramebufferStatus(GL_DRAW_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
    if (ok) {
        g.BlitFramebuffer(0, 0, (GLint)width, (GLint)height, 0, 0, (GLint)width, (GLint)height, GL_COLOR_BUFFER_BIT,
                          (GLenum)GL_NEAREST);
    }
    // Detach, so a cached import is never left bound to a framebuffer.
    g.FramebufferTexture2D(GL_READ_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, 0, 0);
    g.FramebufferTexture2D(GL_DRAW_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, 0, 0);
    g.BindFramebuffer(GL_FRAMEBUFFER, 0);
    return ok;
}

EGLImage Import(const Picture& pic) {
    EGLint attrs[64];
    int n = 0;
    attrs[n++] = EGL_WIDTH;                 attrs[n++] = (EGLint)pic.width;
    attrs[n++] = EGL_HEIGHT;                attrs[n++] = (EGLint)pic.height;
    attrs[n++] = EGL_LINUX_DRM_FOURCC_EXT;  attrs[n++] = (EGLint)pic.fourcc;
    for (int i = 0; i < pic.planeCount && i < 4; i++) {
        attrs[n++] = kPlaneFd[i];     attrs[n++] = pic.planes[i].fd;
        attrs[n++] = kPlaneOffset[i]; attrs[n++] = (EGLint)pic.planes[i].offset;
        attrs[n++] = kPlanePitch[i];  attrs[n++] = (EGLint)pic.planes[i].pitch;
        if (pic.modifier != DRM_FORMAT_MOD_INVALID) {
            attrs[n++] = kPlaneModLo[i]; attrs[n++] = (EGLint)(pic.modifier & 0xffffffffu);
            attrs[n++] = kPlaneModHi[i]; attrs[n++] = (EGLint)(pic.modifier >> 32);
        }
    }
    attrs[n++] = EGL_IMAGE_PRESERVED_KHR; attrs[n++] = 1;
    attrs[n++] = EGL_NONE;
    return g.CreateImageKHR(g_dpy, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, nullptr, attrs);
}

} // namespace

bool Init(int cudaDevice) {
    std::lock_guard<std::mutex> lock(g_lock);
    if (!g_tried) {
        g_tried = true;
        g_ok = InitLocked(cudaDevice);
    }
    return g_ok;
}

std::vector<uint64_t> ModifiersFor(uint32_t fourcc) {
    std::lock_guard<std::mutex> lock(g_lock);
    std::vector<uint64_t> out;
    if (!g_ok) return out;
    EGLint n = 0;
    if (!g.QueryDmaBufModifiersEXT(g_dpy, (EGLint)fourcc, 0, nullptr, nullptr, &n) || n <= 0) return out;
    std::vector<uint64_t> mods((size_t)n);
    std::vector<EGLBoolean> externalOnly((size_t)n);
    if (!g.QueryDmaBufModifiersEXT(g_dpy, (EGLint)fourcc, n, mods.data(), externalOnly.data(), &n)) return out;
    for (EGLint i = 0; i < n; i++) {
        // External-only layouts bind only as GL_TEXTURE_EXTERNAL_OES, which
        // CUDA cannot register.
        if (!externalOnly[(size_t)i]) out.push_back(mods[(size_t)i]);
    }
    return out;
}

int Upload(NvencCudaPipeline& pipe, const Picture& pic, int dx, int dy, int dw, int dh,
           NvencCudaPipeline::Source source) {
    std::lock_guard<std::mutex> lock(g_lock);
    const cuda::Api* cu = cuda::Driver();
    if (!g_ok || !cu || !pipe.IsOpen() || pic.planeCount < 1 || pic.planeCount > 4) return -2;
    struct stat st = {};
    if (fstat(pic.planes[0].fd, &st) != 0) return -1;

    Current gl;
    if (!gl.ok) {
        ShimLog("❌ NVENC zero-copy: eglMakeCurrent failed (0x%x)\n", g.GetError());
        return -2;
    }
    CudaCurrent cuda(cu, pipe.Context());
    if (!cuda.ok) return -2;
    if (g_cacheCtx != pipe.Context()) {
        // A new session: the old registration died with its context (Forget
        // normally ran first). The GL halves are still ours to free.
        g_copyRes = nullptr;
        ForgetLocked(nullptr);
        g_cacheCtx = pipe.Context();
    }

    Entry* entry = nullptr;
    for (auto& e : g_cache) {
        if (e.dev == st.st_dev && e.ino == st.st_ino && e.width == pic.width && e.height == pic.height
            && e.fourcc == pic.fourcc && e.modifier == pic.modifier && e.offset0 == pic.planes[0].offset
            && e.pitch0 == pic.planes[0].pitch) {
            entry = &e;
            break;
        }
    }
    if (!entry) {
        if (g_cache.size() >= kMaxEntries) {
            size_t oldest = 0;
            for (size_t i = 1; i < g_cache.size(); i++) {
                if (g_cache[i].lastUse < g_cache[oldest].lastUse) oldest = i;
            }
            ReleaseEntry(g_cache[oldest]);
            g_cache.erase(g_cache.begin() + (long)oldest);
        }
        Entry e;
        e.dev = st.st_dev;
        e.ino = st.st_ino;
        e.width = pic.width;
        e.height = pic.height;
        e.fourcc = pic.fourcc;
        e.modifier = pic.modifier;
        e.offset0 = pic.planes[0].offset;
        e.pitch0 = pic.planes[0].pitch;
        e.image = Import(pic);
        if (e.image == EGL_NO_IMAGE) {
            ShimLog("⚠️  NVENC zero-copy: EGL refused a %ux%u DMA-BUF (fourcc 0x%08x, modifier 0x%016llx): 0x%x\n",
                    pic.width, pic.height, pic.fourcc, (unsigned long long)pic.modifier, g.GetError());
            return -1;
        }
        while (g.GLGetError() != 0) {}
        g.GenTextures(1, &e.texture);
        g.BindTexture(GL_TEXTURE_2D, e.texture);
        g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
        g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
        g.EGLImageTargetTexture2DOES(GL_TEXTURE_2D, e.image);
        const GLenum glErr = g.GLGetError();
        g.BindTexture(GL_TEXTURE_2D, 0);
        if (glErr != 0) {
            ShimLog("⚠️  NVENC zero-copy: binding the imported DMA-BUF to a texture failed (GL 0x%x)\n", glErr);
            ReleaseEntry(e);
            return -1;
        }
        g_cache.push_back(e);
        entry = &g_cache.back();
    }
    entry->lastUse = ++g_clock;

    if (!EnsureCopyTarget(cu, pic.width, pic.height)) return -2;
    while (g.GLGetError() != 0) {}
    const bool tenBit = source != NvencCudaPipeline::Source::Rgb8;
    bool blitted = BlitTexture(entry->texture, tenBit ? g_tenTex : g_copyTex, pic.width, pic.height);
    if (blitted && tenBit) {
        g.CopyImageSubData(g_tenTex, GL_TEXTURE_2D, 0, 0, 0, 0, g_copyTex, GL_TEXTURE_2D, 0, 0, 0, 0,
                           (GLsizei)pic.width, (GLsizei)pic.height, 1);
    }
    const GLenum copyErr = g.GLGetError();
    if (!blitted || copyErr != 0) {
        ShimLog("⚠️  NVENC zero-copy: copying the imported DMA-BUF on the GPU failed (%s, GL 0x%x)\n",
                blitted ? "copy" : "framebuffer incomplete", copyErr);
        return -1;
    }

    // Mapping waits for the GL copy (CUDA orders itself after prior GL work).
    cuda::CUresult r = cu->cuGraphicsMapResources(1, &g_copyRes, nullptr);
    if (r != 0) {
        ShimLog("❌ NVENC zero-copy: mapping the imported picture failed: %s\n", cuda::ErrorName(r));
        return -2;
    }
    cuda::CUarray array = nullptr;
    r = cu->cuGraphicsSubResourceGetMappedArray(&array, g_copyRes, 0, 0);
    // R first, whatever the fourcc (see g_copyTex): the scaler always swaps
    // into its B,G,R order.
    bool ok = r == 0 && pipe.UploadArray(array, (int)pic.width, (int)pic.height, true, dx, dy, dw, dh, source);
    cu->cuGraphicsUnmapResources(1, &g_copyRes, nullptr);
    if (r != 0) ShimLog("❌ NVENC zero-copy: no array for the imported picture: %s\n", cuda::ErrorName(r));
    return ok ? 0 : -2;
}

void Forget() {
    std::lock_guard<std::mutex> lock(g_lock);
    if (!g_ok || (g_cache.empty() && !g_copyTex)) return;
    const cuda::Api* cu = cuda::Driver();
    Current gl;
    CudaCurrent cuda(cu, g_cacheCtx);
    ForgetLocked(cuda.ok ? cu : nullptr);   // not ok: the context is already gone
}

bool MakeTestBuffer(const uint8_t* pixels, uint32_t width, uint32_t height, Picture* out) {
    std::lock_guard<std::mutex> lock(g_lock);
    if (!g_ok || !out || !g.ExportDMABUFImageQueryMESA || !g.ExportDMABUFImageMESA) return false;
    Current gl;
    if (!gl.ok) return false;
    if (g_testTexture && width == g_testW && height == g_testH) {
        // Same size: refill the existing texture, so the caller's earlier
        // import (cached by inode) must show the new pixels.
        g.BindTexture(GL_TEXTURE_2D, g_testTexture);
        g.TexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, (GLsizei)width, (GLsizei)height, GL_BGRA, GL_UNSIGNED_BYTE, pixels);
        g.BindTexture(GL_TEXTURE_2D, 0);
        g.Finish();
        return true;
    }
    g.GenTextures(1, &g_testTexture);
    g.BindTexture(GL_TEXTURE_2D, g_testTexture);
    g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
    g.TexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
    // Storage first, pixels after the export: NVIDIA moves a texture into
    // exportable memory when an EGLImage is made from it, without its contents.
    g.TexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, (GLsizei)width, (GLsizei)height, 0, GL_BGRA, GL_UNSIGNED_BYTE, nullptr);
    g.BindTexture(GL_TEXTURE_2D, 0);
    g_testW = width;
    g_testH = height;
    EGLImage image = g.CreateImageKHR(g_dpy, g_ctx, EGL_GL_TEXTURE_2D_KHR,
                                      (EGLClientBuffer)(uintptr_t)g_testTexture, nullptr);
    if (image == EGL_NO_IMAGE) return false;
    int fourcc = 0, planes = 0;
    uint64_t modifier = 0;
    if (!g.ExportDMABUFImageQueryMESA(g_dpy, image, &fourcc, &planes, &modifier) || planes < 1 || planes > 4) {
        return false;
    }
    int fds[4] = { -1, -1, -1, -1 };
    EGLint strides[4] = {}, offsets[4] = {};
    if (!g.ExportDMABUFImageMESA(g_dpy, image, fds, strides, offsets)) return false;
    g.BindTexture(GL_TEXTURE_2D, g_testTexture);
    g.TexSubImage2D(GL_TEXTURE_2D, 0, 0, 0, (GLsizei)width, (GLsizei)height, GL_BGRA, GL_UNSIGNED_BYTE, pixels);
    g.BindTexture(GL_TEXTURE_2D, 0);
    g.Finish();
    out->width = width;
    out->height = height;
    out->fourcc = (uint32_t)fourcc;
    out->modifier = modifier;
    out->planeCount = planes;
    for (int i = 0; i < planes; i++) out->planes[i] = { fds[i], (uint32_t)offsets[i], (uint32_t)strides[i] };
    return true;
}


bool RenderTestColor(const Picture& pic, float r, float gr, float b) {
    std::lock_guard<std::mutex> lock(g_lock);
    if (!g_ok) return false;
    Current gl;
    if (!gl.ok) return false;
    EGLImage image = Import(pic);
    if (image == EGL_NO_IMAGE) return false;
    while (g.GLGetError() != 0) {}
    GLuint tex = 0, fbo = 0;
    g.GenTextures(1, &tex);
    g.BindTexture(GL_TEXTURE_2D, tex);
    g.EGLImageTargetTexture2DOES(GL_TEXTURE_2D, image);
    g.BindTexture(GL_TEXTURE_2D, 0);
    g.GenFramebuffers(1, &fbo);
    g.BindFramebuffer(GL_FRAMEBUFFER, fbo);
    g.FramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
    bool ok = g.CheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
    if (ok) {
        g.ClearColor(r, gr, b, 1.0f);
        g.Clear(GL_COLOR_BUFFER_BIT);
        g.Finish();
        ok = g.GLGetError() == 0;
    }
    g.BindFramebuffer(GL_FRAMEBUFFER, 0);
    g.DeleteFramebuffers(1, &fbo);
    g.DeleteTextures(1, &tex);
    g.DestroyImageKHR(g_dpy, image);
    return ok;
}

} // namespace egl_dmabuf
