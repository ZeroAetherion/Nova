// See nvenc_cuda.h.
#include "nvenc_cuda.h"
#include "cuda_kernels_ptx.h"

#include <cstring>
#include <stdexcept>

void NovaShimLogExternal(const char* fmt, ...);
#define ShimLog NovaShimLogExternal

namespace {

// The scaler. Generated once by hand-maintained PTX (no CUDA toolkit is used
// to build Nova); the driver JIT-compiles it for the GPU it finds, and PTX is
// forward-compatible, so sm_50 text runs on every NVENC-capable GPU since
// Maxwell. One thread per destination pixel: a bilinear sample of the source
// inside the destination rectangle, opaque black outside it; with swap_rb the
// bytes at bits 0 and 16 trade places (RGBx -> BGRx).
const char kScalePtx[] = R"PTX(
.version 6.0
.target sm_50
.address_size 64

// One thread per destination pixel. Inside the destination rectangle
// (rx, ry, rw, rh) the pixel is a bilinear sample of the source; outside it
// is opaque black. Source and destination are 4-byte pixels; with swap_rb
// the bytes at bits 0 and 16 trade places (RGBx -> BGRx).
.visible .entry nova_scale_bgra(
    .param .u64 p_src, .param .u32 p_src_pitch, .param .u32 p_src_w, .param .u32 p_src_h,
    .param .u64 p_dst, .param .u32 p_dst_pitch, .param .u32 p_dst_w, .param .u32 p_dst_h,
    .param .u32 p_rx, .param .u32 p_ry, .param .u32 p_rw, .param .u32 p_rh,
    .param .u32 p_swap_rb)
{
    .reg .pred  %p<4>;
    .reg .b32   %r<48>;
    .reg .b64   %rd<12>;
    .reg .f32   %f<32>;

    mov.u32         %r1, %ctaid.x;
    mov.u32         %r2, %ntid.x;
    mov.u32         %r3, %tid.x;
    mad.lo.u32      %r4, %r1, %r2, %r3;
    mov.u32         %r1, %ctaid.y;
    mov.u32         %r2, %ntid.y;
    mov.u32         %r3, %tid.y;
    mad.lo.u32      %r5, %r1, %r2, %r3;
    ld.param.u32    %r6, [p_dst_w];
    ld.param.u32    %r7, [p_dst_h];
    setp.ge.u32     %p1, %r4, %r6;
    setp.ge.u32     %p2, %r5, %r7;
    or.pred         %p1, %p1, %p2;
    @%p1 bra        DONE;

    ld.param.u64    %rd1, [p_dst];
    cvta.to.global.u64 %rd1, %rd1;
    ld.param.u32    %r8, [p_dst_pitch];
    mul.wide.u32    %rd2, %r5, %r8;
    mul.wide.u32    %rd3, %r4, 4;
    add.u64         %rd2, %rd2, %rd3;
    add.u64         %rd1, %rd1, %rd2;

    ld.param.u32    %r9, [p_rx];
    ld.param.u32    %r10, [p_ry];
    ld.param.u32    %r11, [p_rw];
    ld.param.u32    %r12, [p_rh];
    sub.u32         %r13, %r4, %r9;
    sub.u32         %r14, %r5, %r10;
    setp.ge.u32     %p1, %r13, %r11;
    setp.ge.u32     %p2, %r14, %r12;
    or.pred         %p1, %p1, %p2;
    @!%p1 bra       INSIDE;
    mov.u32         %r15, -16777216;
    st.global.u32   [%rd1], %r15;
    bra             DONE;

INSIDE:
    ld.param.u32    %r16, [p_src_w];
    ld.param.u32    %r17, [p_src_h];
    // sx = (lx + 0.5) * src_w / rw - 0.5, clamped to [0, src_w - 1]
    cvt.rn.f32.u32  %f1, %r13;
    add.f32         %f1, %f1, 0f3F000000;
    cvt.rn.f32.u32  %f2, %r16;
    cvt.rn.f32.u32  %f3, %r11;
    div.rn.f32      %f4, %f2, %f3;
    mul.f32         %f1, %f1, %f4;
    sub.f32         %f1, %f1, 0f3F000000;
    sub.u32         %r18, %r16, 1;
    cvt.rn.f32.u32  %f5, %r18;
    max.f32         %f1, %f1, 0f00000000;
    min.f32         %f1, %f1, %f5;
    cvt.rmi.f32.f32 %f6, %f1;
    sub.f32         %f7, %f1, %f6;
    cvt.rzi.u32.f32 %r19, %f6;
    add.u32         %r20, %r19, 1;
    min.u32         %r20, %r20, %r18;
    // the same for y
    cvt.rn.f32.u32  %f8, %r14;
    add.f32         %f8, %f8, 0f3F000000;
    cvt.rn.f32.u32  %f9, %r17;
    cvt.rn.f32.u32  %f10, %r12;
    div.rn.f32      %f11, %f9, %f10;
    mul.f32         %f8, %f8, %f11;
    sub.f32         %f8, %f8, 0f3F000000;
    sub.u32         %r21, %r17, 1;
    cvt.rn.f32.u32  %f12, %r21;
    max.f32         %f8, %f8, 0f00000000;
    min.f32         %f8, %f8, %f12;
    cvt.rmi.f32.f32 %f13, %f8;
    sub.f32         %f14, %f8, %f13;
    cvt.rzi.u32.f32 %r22, %f13;
    add.u32         %r23, %r22, 1;
    min.u32         %r23, %r23, %r21;

    ld.param.u64    %rd4, [p_src];
    cvta.to.global.u64 %rd4, %rd4;
    ld.param.u32    %r24, [p_src_pitch];
    mul.wide.u32    %rd5, %r22, %r24;
    add.u64         %rd5, %rd4, %rd5;
    mul.wide.u32    %rd6, %r23, %r24;
    add.u64         %rd6, %rd4, %rd6;
    mul.wide.u32    %rd7, %r19, 4;
    mul.wide.u32    %rd8, %r20, 4;
    add.u64         %rd9, %rd5, %rd7;
    ld.global.u32   %r25, [%rd9];
    add.u64         %rd9, %rd5, %rd8;
    ld.global.u32   %r26, [%rd9];
    add.u64         %rd9, %rd6, %rd7;
    ld.global.u32   %r27, [%rd9];
    add.u64         %rd9, %rd6, %rd8;
    ld.global.u32   %r28, [%rd9];

    // where the bytes at bits 0 and 16 land
    ld.param.u32    %r32, [p_swap_rb];
    setp.ne.u32     %p3, %r32, 0;
    selp.u32        %r40, 16, 0, %p3;
    selp.u32        %r41, 0, 16, %p3;
    mov.u32         %r29, 0;
    // channel at bit 0
    bfe.u32         %r30, %r25, 0, 8;
    cvt.rn.f32.u32  %f20, %r30;
    bfe.u32         %r30, %r26, 0, 8;
    cvt.rn.f32.u32  %f21, %r30;
    bfe.u32         %r30, %r27, 0, 8;
    cvt.rn.f32.u32  %f22, %r30;
    bfe.u32         %r30, %r28, 0, 8;
    cvt.rn.f32.u32  %f23, %r30;
    sub.f32         %f24, %f21, %f20;
    fma.rn.f32      %f24, %f24, %f7, %f20;
    sub.f32         %f25, %f23, %f22;
    fma.rn.f32      %f25, %f25, %f7, %f22;
    sub.f32         %f26, %f25, %f24;
    fma.rn.f32      %f26, %f26, %f14, %f24;
    cvt.rni.u32.f32 %r31, %f26;
    min.u32         %r31, %r31, 255;
    bfi.b32         %r29, %r31, %r29, %r40, 8;
    // channel at bit 8
    bfe.u32         %r30, %r25, 8, 8;
    cvt.rn.f32.u32  %f20, %r30;
    bfe.u32         %r30, %r26, 8, 8;
    cvt.rn.f32.u32  %f21, %r30;
    bfe.u32         %r30, %r27, 8, 8;
    cvt.rn.f32.u32  %f22, %r30;
    bfe.u32         %r30, %r28, 8, 8;
    cvt.rn.f32.u32  %f23, %r30;
    sub.f32         %f24, %f21, %f20;
    fma.rn.f32      %f24, %f24, %f7, %f20;
    sub.f32         %f25, %f23, %f22;
    fma.rn.f32      %f25, %f25, %f7, %f22;
    sub.f32         %f26, %f25, %f24;
    fma.rn.f32      %f26, %f26, %f14, %f24;
    cvt.rni.u32.f32 %r31, %f26;
    min.u32         %r31, %r31, 255;
    bfi.b32         %r29, %r31, %r29, 8, 8;
    // channel at bit 16
    bfe.u32         %r30, %r25, 16, 8;
    cvt.rn.f32.u32  %f20, %r30;
    bfe.u32         %r30, %r26, 16, 8;
    cvt.rn.f32.u32  %f21, %r30;
    bfe.u32         %r30, %r27, 16, 8;
    cvt.rn.f32.u32  %f22, %r30;
    bfe.u32         %r30, %r28, 16, 8;
    cvt.rn.f32.u32  %f23, %r30;
    sub.f32         %f24, %f21, %f20;
    fma.rn.f32      %f24, %f24, %f7, %f20;
    sub.f32         %f25, %f23, %f22;
    fma.rn.f32      %f25, %f25, %f7, %f22;
    sub.f32         %f26, %f25, %f24;
    fma.rn.f32      %f26, %f26, %f14, %f24;
    cvt.rni.u32.f32 %r31, %f26;
    min.u32         %r31, %r31, 255;
    bfi.b32         %r29, %r31, %r29, %r41, 8;
    // channel at bit 24
    bfe.u32         %r30, %r25, 24, 8;
    cvt.rn.f32.u32  %f20, %r30;
    bfe.u32         %r30, %r26, 24, 8;
    cvt.rn.f32.u32  %f21, %r30;
    bfe.u32         %r30, %r27, 24, 8;
    cvt.rn.f32.u32  %f22, %r30;
    bfe.u32         %r30, %r28, 24, 8;
    cvt.rn.f32.u32  %f23, %r30;
    sub.f32         %f24, %f21, %f20;
    fma.rn.f32      %f24, %f24, %f7, %f20;
    sub.f32         %f25, %f23, %f22;
    fma.rn.f32      %f25, %f25, %f7, %f22;
    sub.f32         %f26, %f25, %f24;
    fma.rn.f32      %f26, %f26, %f14, %f24;
    cvt.rni.u32.f32 %r31, %f26;
    min.u32         %r31, %r31, 255;
    bfi.b32         %r29, %r31, %r29, 24, 8;
    st.global.u32   [%rd1], %r29;

DONE:
    ret;
}
)PTX";

constexpr unsigned kBlockX = 32, kBlockY = 8;

struct CtxScope {
    const cuda::Api* cu;
    bool ok;
    CtxScope(const cuda::Api* api, cuda::CUcontext ctx) : cu(api), ok(api->cuCtxPushCurrent(ctx) == 0) {}
    ~CtxScope() {
        if (ok) {
            cuda::CUcontext popped = nullptr;
            cu->cuCtxPopCurrent(&popped);
        }
    }
};

} // namespace

bool NvencCudaUsable(bool nvencRuntimeLoads) {
    if (!nvencRuntimeLoads) return false;
    const cuda::Api* cu = cuda::Driver();
    if (!cu) return false;
    int n = 0;
    return cu->cuDeviceGetCount(&n) == 0 && n > 0;
}

int NvencCudaPipeline::Open(int cudaDevice, const NvencSessionConfig& cfg,
                            NV_ENC_BUFFER_FORMAT inputFormat, int* nvencStatus) {
    Close();
    if (nvencStatus) *nvencStatus = 0;
    const cuda::Api* cu = cuda::Driver();
    if (!cu) {
        ShimLog("❌ NVENC/CUDA: the CUDA driver could not be loaded\n");
        return -31;
    }
    cuda::CUdevice dev = 0;
    cuda::CUresult r = cu->cuDeviceGet(&dev, cudaDevice);
    if (r != 0) {
        ShimLog("❌ NVENC/CUDA: cuDeviceGet(%d) failed: %s\n", cudaDevice, cuda::ErrorName(r));
        return -32;
    }
    char name[128] = {};
    cu->cuDeviceGetName(name, (int)sizeof(name) - 1, dev);
    m_deviceName = name;
    r = cu->cuCtxCreate(&m_ctx, 0, dev);
    if (r != 0) {
        ShimLog("❌ NVENC/CUDA: cuCtxCreate failed: %s\n", cuda::ErrorName(r));
        m_ctx = nullptr;
        return -33;
    }
    // cuCtxCreate makes the context current on this thread; everything below
    // pushes it when it needs it, so leave the thread clean.
    cuda::CUcontext popped = nullptr;
    cu->cuCtxPopCurrent(&popped);

    m_p010 = inputFormat == NV_ENC_BUFFER_FORMAT_YUV420_10BIT;
    if (inputFormat == NV_ENC_BUFFER_FORMAT_ARGB) {
        CtxScope scope(cu, m_ctx);
        r = cu->cuModuleLoadData(&m_module, kScalePtx);
        if (r == 0) r = cu->cuModuleGetFunction(&m_scale, m_module, "nova_scale_bgra");
        if (r != 0) {
            ShimLog("❌ NVENC/CUDA: the scaling kernel would not load: %s\n", cuda::ErrorName(r));
            Close();
            return -34;
        }
    }

    try {
        m_enc     = new NvEncoderCuda(m_ctx, (uint32_t)cfg.width, (uint32_t)cfg.height, inputFormat, 0,
                                      /*bUseIVFContainer=*/false);
        m_session = new NvencSession(m_enc);
        m_session->Create(cfg, nullptr);
        m_width  = cfg.width;
        m_height = cfg.height;
        return 0;
    }
    catch (const NVENCException& e) {
        if (nvencStatus) *nvencStatus = static_cast<int>(e.getErrorCode());
        ShimLog("❌ NVENC/CUDA: session failed (NVENCSTATUS %d): %s\n", (int)e.getErrorCode(), e.what());
    }
    catch (const std::exception& e) {
        ShimLog("❌ NVENC/CUDA: session failed: %s\n", e.what());
    }
    if (!m_session) delete m_enc;   // the session owns it once constructed
    m_enc = nullptr;
    Close();
    return -1;
}

void NvencCudaPipeline::Close() {
    delete m_session;   // flushes, destroys the NVENC session, deletes m_enc
    m_session = nullptr;
    m_enc     = nullptr;
    // Only a pipeline that opened a context has anything to free. Asking for
    // the driver otherwise would load it from the global's destructor at
    // every process exit -- and log "not installed" to stdout on a box
    // without NVIDIA, even for `nova-server log-path`.
    const cuda::Api* cu = m_ctx ? cuda::Driver() : nullptr;
    if (cu && m_ctx) {
        CtxScope scope(cu, m_ctx);
        if (m_staging) cu->cuMemFree(m_staging);
        if (m_held)    cu->cuMemFree(m_held);
        if (m_module)  cu->cuModuleUnload(m_module);
        if (m_module2) cu->cuModuleUnload(m_module2);
    }
    m_module2 = nullptr;
    m_rgb10 = m_toP010 = nullptr;
    m_p010 = false;
    m_staging = m_held = 0;
    m_stagingPitch = m_heldPitch = 0;
    m_stagingW = m_stagingH = 0;
    m_module = nullptr;
    m_scale  = nullptr;
    m_haveHeld = false;
    if (cu && m_ctx) cu->cuCtxDestroy(m_ctx);
    m_ctx = nullptr;
    m_width = m_height = 0;
}

bool NvencCudaPipeline::UploadHostFrame(const uint8_t* src, size_t srcPitch) {
    return m_enc && m_enc->UploadHostFrame(src, srcPitch);
}

bool NvencCudaPipeline::EnsureStaging(int width, int height) {
    const cuda::Api* cu = cuda::Driver();
    if (m_staging && m_stagingW == width && m_stagingH == height) return true;
    if (m_staging) {
        cu->cuMemFree(m_staging);
        m_staging = 0;
    }
    const cuda::CUresult r = cu->cuMemAllocPitch(&m_staging, &m_stagingPitch, (size_t)width * 4, (size_t)height, 16);
    if (r != 0) {
        ShimLog("❌ NVENC/CUDA: could not allocate a %dx%d upload buffer: %s\n", width, height, cuda::ErrorName(r));
        m_staging = 0;
        m_stagingW = m_stagingH = 0;
        return false;
    }
    m_stagingW = width;
    m_stagingH = height;
    return true;
}

bool NvencCudaPipeline::EnsureKernels() {
    if (m_module2) return true;
    const cuda::Api* cu = cuda::Driver();
    cuda::CUresult r = cu->cuModuleLoadData(&m_module2, kNovaKernelsPtx);
    if (r == 0) r = cu->cuModuleGetFunction(&m_rgb10, m_module2, "nova_rgb10_to_bgra");
    if (r == 0) r = cu->cuModuleGetFunction(&m_toP010, m_module2, "nova_to_p010");
    if (r != 0) {
        ShimLog("❌ NVENC/CUDA: the conversion kernels would not load: %s\n", cuda::ErrorName(r));
        if (m_module2) cu->cuModuleUnload(m_module2);
        m_module2 = nullptr;
        m_rgb10 = m_toP010 = nullptr;
        return false;
    }
    return true;
}

bool NvencCudaPipeline::EnsureHeld() {
    if (m_held) return true;
    const cuda::Api* cu = cuda::Driver();
    // P010: luma rows (2 bytes a pixel), then half as many chroma rows,
    // contiguous — the layout NvEncoderCuda::CopyDeviceFrame copies from.
    const size_t rowBytes = (size_t)m_width * (m_p010 ? 2 : 4);
    const size_t rows     = m_p010 ? (size_t)m_height * 3 / 2 : (size_t)m_height;
    const cuda::CUresult r = cu->cuMemAllocPitch(&m_held, &m_heldPitch, rowBytes, rows, 16);
    if (r != 0) {
        ShimLog("❌ NVENC/CUDA: could not allocate the %dx%d picture: %s\n", m_width, m_height, cuda::ErrorName(r));
        m_held = 0;
        return false;
    }
    return true;
}

bool NvencCudaPipeline::UploadRgb(const uint8_t* src, size_t srcPitch, int srcWidth, int srcHeight,
                                  bool swapRb, int dx, int dy, int dw, int dh, Source source) {
    const cuda::Api* cu = cuda::Driver();
    if (!cu || !m_session || !(m_scale || m_p010) || !src || srcWidth <= 0 || srcHeight <= 0
        || srcPitch < (size_t)srcWidth * 4 || dw <= 0 || dh <= 0) {
        return false;
    }
    CtxScope scope(cu, m_ctx);
    if (!scope.ok) return false;
    cuda::CUDA_MEMCPY2D m = {};
    m.srcMemoryType = cuda::CU_MEMORYTYPE_HOST;
    m.srcHost       = src;
    m.srcPitch      = srcPitch;
    return CopyAndScale(m, srcWidth, srcHeight, swapRb, dx, dy, dw, dh, source);
}

bool NvencCudaPipeline::UploadArray(cuda::CUarray array, int srcWidth, int srcHeight, bool swapRb,
                                    int dx, int dy, int dw, int dh, Source source) {
    const cuda::Api* cu = cuda::Driver();
    if (!cu || !m_session || !(m_scale || m_p010) || !array || srcWidth <= 0 || srcHeight <= 0 || dw <= 0 || dh <= 0) {
        return false;
    }
    CtxScope scope(cu, m_ctx);
    if (!scope.ok) return false;
    cuda::CUDA_MEMCPY2D m = {};
    m.srcMemoryType = cuda::CU_MEMORYTYPE_ARRAY;
    m.srcArray      = array;
    return CopyAndScale(m, srcWidth, srcHeight, swapRb, dx, dy, dw, dh, source);
}

bool NvencCudaPipeline::CopyAndScale(cuda::CUDA_MEMCPY2D& m, int srcWidth, int srcHeight, bool swapRb,
                                     int dx, int dy, int dw, int dh, Source source) {
    const cuda::Api* cu = cuda::Driver();
    const bool tenBit = source != Source::Rgb8;
    const bool pqIn   = source == Source::Rgb10Pq;
    if ((m_p010 || tenBit) && !EnsureKernels()) return false;
    if (!EnsureHeld() || !EnsureStaging(srcWidth, srcHeight)) return false;
    m.dstMemoryType = cuda::CU_MEMORYTYPE_DEVICE;
    m.dstDevice     = m_staging;
    m.dstPitch      = m_stagingPitch;
    m.WidthInBytes  = (size_t)srcWidth * 4;
    m.Height        = (size_t)srcHeight;
    cuda::CUresult r = cu->cuMemcpy2D(&m);
    if (r != 0) {
        ShimLog("❌ NVENC/CUDA: copying a %dx%d picture into CUDA failed: %s\n", srcWidth, srcHeight, cuda::ErrorName(r));
        return false;
    }

    // Clamp the rectangle to the picture; the kernel draws black around it.
    if (dx < 0) dx = 0;
    if (dy < 0) dy = 0;
    if (dx + dw > m_width)  dw = m_width - dx;
    if (dy + dh > m_height) dh = m_height - dy;
    if (dw <= 0 || dh <= 0) return false;

    unsigned long long srcPtr = m_staging, dstPtr = m_held;
    unsigned int srcP = (unsigned)m_stagingPitch, sw = (unsigned)srcWidth, sh = (unsigned)srcHeight;
    unsigned int dstP = (unsigned)m_heldPitch, ow = (unsigned)m_width, oh = (unsigned)m_height;
    unsigned int rx = (unsigned)dx, ry = (unsigned)dy, rw = (unsigned)dw, rh = (unsigned)dh;
    unsigned int swap = swapRb ? 1u : 0u;
    unsigned int ten = tenBit ? 1u : 0u, pq = pqIn ? 1u : 0u;
    float white = m_sdrWhiteNits;
    // The scalers share their first 13 parameters (nova_scale_bgra takes only
    // those); then nova_rgb10_to_bgra (pq, white) and nova_to_p010 (ten,
    // white, pq) differ.
    void* p010Args[]  = { &srcPtr, &srcP, &sw, &sh, &dstPtr, &dstP, &ow, &oh, &rx, &ry, &rw, &rh, &swap, &ten, &white, &pq };
    void* rgb10Args[] = { &srcPtr, &srcP, &sw, &sh, &dstPtr, &dstP, &ow, &oh, &rx, &ry, &rw, &rh, &swap, &pq, &white };
    void** args = m_p010 ? p010Args : rgb10Args;
    if (m_p010) {
        // One thread per 2x2 luma block.
        const unsigned bw = (ow + 1) / 2, bh = (oh + 1) / 2;
        r = cu->cuLaunchKernel(m_toP010, (bw + kBlockX - 1) / kBlockX, (bh + kBlockY - 1) / kBlockY, 1,
                               kBlockX, kBlockY, 1, 0, nullptr, args, nullptr);
    } else {
        r = cu->cuLaunchKernel(tenBit ? m_rgb10 : m_scale,
                               (ow + kBlockX - 1) / kBlockX, (oh + kBlockY - 1) / kBlockY, 1,
                               kBlockX, kBlockY, 1, 0, nullptr, args, nullptr);
    }
    if (r == 0) r = cu->cuCtxSynchronize();
    if (r != 0) {
        ShimLog("❌ NVENC/CUDA: the scaling kernel failed: %s\n", cuda::ErrorName(r));
        return false;
    }
    m_haveHeld = true;
    return true;
}

bool NvencCudaPipeline::ReadHeld(uint8_t* dst) {
    const cuda::Api* cu = cuda::Driver();
    if (!cu || !m_haveHeld || !dst) return false;
    CtxScope scope(cu, m_ctx);
    if (!scope.ok) return false;
    cuda::CUDA_MEMCPY2D m = {};
    m.srcMemoryType = cuda::CU_MEMORYTYPE_DEVICE;
    m.srcDevice     = m_held;
    m.srcPitch      = m_heldPitch;
    m.dstMemoryType = cuda::CU_MEMORYTYPE_HOST;
    m.dstHost       = dst;
    m.dstPitch      = (size_t)m_width * (m_p010 ? 2 : 4);
    m.WidthInBytes  = m.dstPitch;
    m.Height        = m_p010 ? (size_t)m_height * 3 / 2 : (size_t)m_height;
    return cu->cuMemcpy2D(&m) == 0;
}

bool NvencCudaPipeline::EncodeHeldPicture(uint64_t frameIndex, std::vector<NvEncOutputFrame>& packets) {
    if (!m_session || !m_haveHeld) throw std::runtime_error("no picture to encode");
    if (!m_enc->CopyDeviceFrame(m_held, m_heldPitch)) throw std::runtime_error("copying the picture into NVENC failed");
    return m_session->Encode(frameIndex, packets);
}
