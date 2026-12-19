// Zero-copy DMA-BUF import for the Linux NVENC backend.
//
// The compositor hands the screen out as DMA-BUFs (over the ScreenCast
// portal's PipeWire stream). CUDA cannot read a DMA-BUF by itself, so the
// path is the one every NVIDIA-on-Linux streamer uses:
//
//   DMA-BUF --EGL_EXT_image_dma_buf_import--> EGLImage
//           --glEGLImageTargetTexture2DOES--> GL texture
//           --glBlitFramebuffer-------------> a GL-owned RGBA8 texture
//           --cuGraphicsGLRegisterImage-----> CUDA array (mapped per frame)
//
// and NvencCudaPipeline::UploadArray copies that array device-to-device into
// its scaler. The picture never visits host memory.
//
// The EGL display is opened on the EGL *device* that is the CUDA device NVENC
// encodes on (EGL_EXT_device_enumeration + EGL_NV_device_cuda), with a
// surfaceless OpenGL context: no window system, no X, no Wayland connection.
//
// **Nothing is linked.** libEGL.so.1 is dlopen'd on first use, every GL entry
// point comes from eglGetProcAddress, and the CUDA interop calls are the
// optional half of cuda_driver.h. A box without any of it simply reports no
// modifiers and the capture negotiates shared memory, as before.
//
// **Modifiers.** NVIDIA's compositor buffers use NVIDIA's own tiled
// ("block-linear") layouts, not LINEAR. ModifiersFor() asks the driver which
// layouts it can import for a format (eglQueryDmaBufModifiersEXT, minus the
// external-only ones a GL_TEXTURE_2D cannot take), and the capture offers
// exactly those to the portal — offering LINEAR alone is how a stream ends
// with "no more output formats" on an NVIDIA desktop.
//
// **Threads.** One importer, used from whichever thread runs the encode: the
// GL context is made current for each call and released before returning,
// so the caller may move between threads (a tokio worker does).
#pragma once

#include <cstdint>
#include <vector>

#include "nvenc_cuda.h"

namespace egl_dmabuf {

struct Plane {
    int      fd;
    uint32_t offset;
    uint32_t pitch;
};

struct Picture {
    uint32_t width, height;
    uint32_t fourcc;      // DRM fourcc: 'XR24' 'AR24' 'XB24' 'AB24', or 10-bit 'XR30' 'AR30' 'XB30' 'AB30'
    uint64_t modifier;
    int      planeCount;  // 1..4
    Plane    planes[4];
};

// Open EGL on the EGL device that is CUDA device `cudaDevice` (once; later
// calls return the first answer). False, logged, when EGL, the device, an
// extension or the CUDA interop is missing.
bool Init(int cudaDevice);

// The modifiers the GPU imports `fourcc` with, as GL_TEXTURE_2D. Empty when
// Init failed or the driver offers none.
std::vector<uint64_t> ModifiersFor(uint32_t fourcc);

// Import `pic` (cached per buffer: the compositor recycles a handful) and
// scale it into the pipeline's held picture at the destination rectangle
// (dx, dy, dw, dh). Channel order comes from the fourcc itself (the GPU copy
// converts by meaning), so there is no swap flag. 0; -1 the import failed
// (the modifier is unusable here: renegotiate without it); -2 a CUDA step
// failed.
int Upload(NvencCudaPipeline& pipe, const Picture& pic, int dx, int dy, int dw, int dh,
           NvencCudaPipeline::Source source);

// Drop every cached import (session end, renegotiation).
void Forget();

// Tests: make a DMA-BUF on the GPU the way a compositor does — a GL texture
// filled from `pixels` (B,G,R,A bytes, tightly packed), exported with
// EGL_MESA_image_dma_buf_export. The caller closes `out->planes[*].fd`.
bool MakeTestBuffer(const uint8_t* pixels, uint32_t width, uint32_t height, Picture* out);

// Tests: render a solid colour into `pic` through its own fourcc (EGLImage as
// a framebuffer), as a compositor draws its output into a screencast buffer.
bool RenderTestColor(const Picture& pic, float r, float g, float b);

} // namespace egl_dmabuf
