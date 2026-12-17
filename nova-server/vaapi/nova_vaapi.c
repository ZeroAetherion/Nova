/*
 * libnova_vaapi.so — VA-API encoding for Nova's Linux host. See nova_vaapi.h.
 *
 * Per frame:
 *   capture (DMA-BUF or shm, RGB)  --libva VPP-->  NV12 surface from the
 *   encoder's pool  --FFmpeg {h264,hevc,av1}_vaapi-->  Annex B / OBU packet.
 *
 * The VPP step does the colour conversion (BT.709, limited range) and the
 * scale into the session's size on the GPU, so a frame never touches the CPU
 * on the DMA-BUF path. Encoder settings follow the Windows backends: CBR with
 * a 4-frame VBV, no B-frames, an "infinite" GOP, IDR on demand, one frame in
 * flight (async_depth 1) so every call returns its own packet.
 */
#include "nova_vaapi.h"

#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#include <va/va.h>
#include <va/va_drm.h>
#include <va/va_drmcommon.h>
#include <va/va_vpp.h>

#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_vaapi.h>
#include <libavutil/log.h>

#define EXPORT __attribute__((visibility("default")))

#define DRM_FOURCC(a, b, c, d) \
    ((uint32_t)(a) | ((uint32_t)(b) << 8) | ((uint32_t)(c) << 16) | ((uint32_t)(d) << 24))
#define DRM_XRGB8888 DRM_FOURCC('X', 'R', '2', '4')
#define DRM_ARGB8888 DRM_FOURCC('A', 'R', '2', '4')
#define DRM_XBGR8888 DRM_FOURCC('X', 'B', '2', '4')
#define DRM_ABGR8888 DRM_FOURCC('A', 'B', '2', '4')

/* Infinite GOP in practice: the client asks for keyframes when it needs them.
 * Some drivers reject larger intra periods, so this is the usual ceiling. */
#define GOP_FRAMES 32767
/* VBV depth in frames (Windows: kVbvFrames). */
#define VBV_FRAMES 4
#define IMPORT_CACHE 8

typedef struct Import {
    dev_t dev;
    ino_t ino;
    uint32_t fourcc, width, height, offset0, pitch0;
    uint64_t modifier;
    VASurfaceID surface;
    uint64_t last_use;
} Import;

typedef struct Nova {
    int drm_fd;
    VADisplay dpy;
    int own_display;
    uint32_t caps;

    AVBufferRef *device_ref;
    AVBufferRef *frames_ref;
    AVCodecContext *ctx;
    uint32_t codec, width, height, fps, kbps;
    int low_power;

    VAConfigID vpp_config;
    VAContextID vpp_context;

    AVFrame *cur;  /* the latest converted picture */
    int64_t pts;
    AVPacket *pkt;
    uint8_t *out;
    size_t out_cap;

    Import imports[IMPORT_CACHE];
    uint64_t clock;

    VASurfaceID shm_surface;
    uint32_t shm_fourcc, shm_width, shm_height;
    VAImage shm_image;   /* only when vaDeriveImage is refused */
    int shm_have_image;

    char err[256];
} Nova;

static int fail(Nova *h, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(h->err, sizeof h->err, fmt, ap);
    va_end(ap);
    return -1;
}

static const char *averr(int e) {
    static __thread char buf[AV_ERROR_MAX_STRING_SIZE];
    av_strerror(e, buf, sizeof buf);
    return buf;
}

static uint32_t va_fourcc_for(uint32_t drm) {
    switch (drm) {
    case DRM_XRGB8888: return VA_FOURCC_BGRX; /* bytes B,G,R,X */
    case DRM_ARGB8888: return VA_FOURCC_BGRA;
    case DRM_XBGR8888: return VA_FOURCC_RGBX;
    case DRM_ABGR8888: return VA_FOURCC_RGBA;
    default: return 0;
    }
}

/* ── Capabilities ─────────────────────────────────────────────────────────── */

static int has_entry(VADisplay dpy, VAProfile p, VAEntrypoint want) {
    int n = vaMaxNumEntrypoints(dpy);
    if (n <= 0)
        return 0;
    VAEntrypoint *e = calloc((size_t)n, sizeof *e);
    if (!e)
        return 0;
    int got = 0, found = 0;
    if (vaQueryConfigEntrypoints(dpy, p, e, &got) == VA_STATUS_SUCCESS)
        for (int i = 0; i < got; i++)
            found |= e[i] == want;
    free(e);
    return found;
}

/* Bit 0 = full-power encode entrypoint, bit 1 = low-power only. */
static int encode_entry(VADisplay dpy, VAProfile p) {
    if (has_entry(dpy, p, VAEntrypointEncSlice))
        return 1;
    if (has_entry(dpy, p, VAEntrypointEncSliceLP))
        return 2;
    return 0;
}

static int profile_listed(const VAProfile *list, int n, VAProfile p) {
    for (int i = 0; i < n; i++)
        if (list[i] == p)
            return 1;
    return 0;
}

/* NOVA_CAP_* plus, in the high bits, which codecs need low_power. */
#define LP_SHIFT 8
static uint32_t query_caps(VADisplay dpy) {
    int max = vaMaxNumProfiles(dpy);
    if (max <= 0)
        return 0;
    VAProfile *p = calloc((size_t)max, sizeof *p);
    if (!p)
        return 0;
    int n = 0;
    uint32_t caps = 0;
    if (vaQueryConfigProfiles(dpy, p, &n) == VA_STATUS_SUCCESS) {
        static const struct { VAProfile profile; uint32_t cap; } want[] = {
            { VAProfileH264High, NOVA_CAP_H264 },
            { VAProfileH264Main, NOVA_CAP_H264 },
            { VAProfileH264ConstrainedBaseline, NOVA_CAP_H264 },
            { VAProfileHEVCMain, NOVA_CAP_HEVC },
            { VAProfileAV1Profile0, NOVA_CAP_AV1 },
        };
        for (size_t i = 0; i < sizeof want / sizeof want[0]; i++) {
            if ((caps & want[i].cap) || !profile_listed(p, n, want[i].profile))
                continue;
            int e = encode_entry(dpy, want[i].profile);
            if (e)
                caps |= want[i].cap | (e == 2 ? want[i].cap << LP_SHIFT : 0);
        }
        if (has_entry(dpy, VAProfileNone, VAEntrypointVideoProc))
            caps |= NOVA_CAP_VPP;
    }
    free(p);
    return caps;
}

static int open_display(Nova *h, const char *node) {
    h->drm_fd = open(node, O_RDWR | O_CLOEXEC);
    if (h->drm_fd < 0)
        return fail(h, "%s: %s", node, strerror(errno));
    h->dpy = vaGetDisplayDRM(h->drm_fd);
    if (!h->dpy)
        return fail(h, "%s: vaGetDisplayDRM failed", node);
    int major, minor;
    VAStatus s = vaInitialize(h->dpy, &major, &minor);
    if (s != VA_STATUS_SUCCESS) {
        h->dpy = NULL;
        return fail(h, "%s: vaInitialize: %s", node, vaErrorStr(s));
    }
    h->own_display = 1;
    return 0;
}

static void close_display(Nova *h) {
    if (h->dpy && h->own_display)
        vaTerminate(h->dpy);
    h->dpy = NULL;
    if (h->drm_fd >= 0)
        close(h->drm_fd);
    h->drm_fd = -1;
}

EXPORT uint32_t nova_vaapi_abi(void) { return NOVA_VAAPI_ABI; }

EXPORT int nova_vaapi_probe(const char *render_node, uint32_t *caps, char *vendor, size_t vendor_len) {
    Nova h = { .drm_fd = -1 };
    if (caps)
        *caps = 0;
    if (vendor && vendor_len)
        vendor[0] = 0;
    if (open_display(&h, render_node) < 0) {
        close_display(&h);
        return -1;
    }
    if (caps)
        *caps = query_caps(h.dpy) & 0xFFu;
    if (vendor && vendor_len) {
        const char *v = vaQueryVendorString(h.dpy);
        snprintf(vendor, vendor_len, "%s", v ? v : "unknown");
    }
    close_display(&h);
    return 0;
}

/* ── Encoder ──────────────────────────────────────────────────────────────── */

static int open_codec(Nova *h) {
    static const char *names[] = { "h264_vaapi", "hevc_vaapi", "av1_vaapi" };
    const AVCodec *codec = avcodec_find_encoder_by_name(names[h->codec]);
    if (!codec)
        return fail(h, "%s is not in this build", names[h->codec]);
    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c)
        return fail(h, "out of memory");

    c->width = (int)h->width;
    c->height = (int)h->height;
    c->time_base = (AVRational){ 1, (int)h->fps };
    c->framerate = (AVRational){ (int)h->fps, 1 };
    c->pix_fmt = AV_PIX_FMT_VAAPI;
    c->sw_pix_fmt = AV_PIX_FMT_NV12;
    c->hw_frames_ctx = av_buffer_ref(h->frames_ref);
    int64_t bps = (int64_t)h->kbps * 1000;
    c->bit_rate = bps;
    c->rc_max_rate = bps;
    c->rc_buffer_size = (int)(bps * VBV_FRAMES / h->fps);
    c->gop_size = GOP_FRAMES;
    c->max_b_frames = 0;
    c->color_range = AVCOL_RANGE_MPEG;
    c->colorspace = AVCOL_SPC_BT709;
    c->color_primaries = AVCOL_PRI_BT709;
    c->color_trc = AVCOL_TRC_BT709;

    AVDictionary *opts = NULL;
    av_dict_set(&opts, "rc_mode", "CBR", 0);
    av_dict_set(&opts, "async_depth", "1", 0);
    if (h->caps & ((uint32_t)(1u << h->codec) << LP_SHIFT))
        av_dict_set(&opts, "low_power", "1", 0);
    if (h->codec == NOVA_CODEC_H264)
        av_dict_set(&opts, "sei", "0", 0); /* no encoder-identifier SEI */

    int e = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (e < 0) {
        avcodec_free_context(&c);
        return fail(h, "%s: %s", names[h->codec], averr(e));
    }
    h->ctx = c;
    return 0;
}

static void destroy_imports(Nova *h) {
    for (int i = 0; i < IMPORT_CACHE; i++) {
        if (h->imports[i].surface != VA_INVALID_SURFACE)
            vaDestroySurfaces(h->dpy, &h->imports[i].surface, 1);
        memset(&h->imports[i], 0, sizeof h->imports[i]);
        h->imports[i].surface = VA_INVALID_SURFACE;
    }
}

static void destroy_shm(Nova *h) {
    if (h->shm_have_image)
        vaDestroyImage(h->dpy, h->shm_image.image_id);
    h->shm_have_image = 0;
    if (h->shm_surface != VA_INVALID_SURFACE)
        vaDestroySurfaces(h->dpy, &h->shm_surface, 1);
    h->shm_surface = VA_INVALID_SURFACE;
    h->shm_fourcc = h->shm_width = h->shm_height = 0;
}

EXPORT void nova_vaapi_close(void *hv) {
    Nova *h = hv;
    if (!h)
        return;
    avcodec_free_context(&h->ctx);
    av_frame_free(&h->cur);
    av_packet_free(&h->pkt);
    if (h->dpy) {
        destroy_imports(h);
        destroy_shm(h);
        if (h->vpp_context != VA_INVALID_ID)
            vaDestroyContext(h->dpy, h->vpp_context);
        if (h->vpp_config != VA_INVALID_ID)
            vaDestroyConfig(h->dpy, h->vpp_config);
    }
    av_buffer_unref(&h->frames_ref);
    av_buffer_unref(&h->device_ref);
    close_display(h);
    free(h->out);
    free(h);
}

EXPORT void *nova_vaapi_open(const NovaVaapiOpen *o, char *err, size_t err_len) {
    Nova *h = calloc(1, sizeof *h);
    if (!h) {
        if (err && err_len)
            snprintf(err, err_len, "out of memory");
        return NULL;
    }
    h->drm_fd = -1;
    h->vpp_config = VA_INVALID_ID;
    h->vpp_context = VA_INVALID_ID;
    h->shm_surface = VA_INVALID_SURFACE;
    for (int i = 0; i < IMPORT_CACHE; i++)
        h->imports[i].surface = VA_INVALID_SURFACE;

    int ok = -1;
    if (!o || o->abi != NOVA_VAAPI_ABI) {
        fail(h, "ABI mismatch (host %u, library %u)", o ? o->abi : 0, NOVA_VAAPI_ABI);
        goto out;
    }
    if (o->codec > NOVA_CODEC_AV1 || !o->width || !o->height || !o->fps || !o->bitrate_kbps) {
        fail(h, "bad parameters (codec %u, %ux%u@%u, %u Kbps)", o->codec, o->width, o->height, o->fps,
             o->bitrate_kbps);
        goto out;
    }
    h->codec = o->codec;
    h->width = o->width;
    h->height = o->height;
    h->fps = o->fps;
    h->kbps = o->bitrate_kbps;

    if (o->va_display) {
        h->dpy = o->va_display;
    } else if (open_display(h, o->render_node ? o->render_node : "/dev/dri/renderD128") < 0) {
        goto out;
    }
    h->caps = query_caps(h->dpy);
    if (!(h->caps & NOVA_CAP_VPP)) {
        fail(h, "the driver has no video processing entrypoint (needed for RGB to NV12)");
        goto out;
    }
    if (!(h->caps & (1u << h->codec))) {
        fail(h, "the driver cannot encode %s", h->codec == 0 ? "H.264" : h->codec == 1 ? "HEVC" : "AV1");
        goto out;
    }

    av_log_set_level(AV_LOG_WARNING);
    h->device_ref = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_VAAPI);
    if (!h->device_ref) {
        fail(h, "av_hwdevice_ctx_alloc failed");
        goto out;
    }
    AVHWDeviceContext *dc = (AVHWDeviceContext *)h->device_ref->data;
    ((AVVAAPIDeviceContext *)dc->hwctx)->display = h->dpy;
    int e = av_hwdevice_ctx_init(h->device_ref);
    if (e < 0) {
        fail(h, "av_hwdevice_ctx_init: %s", averr(e));
        goto out;
    }

    h->frames_ref = av_hwframe_ctx_alloc(h->device_ref);
    if (!h->frames_ref) {
        fail(h, "av_hwframe_ctx_alloc failed");
        goto out;
    }
    AVHWFramesContext *fc = (AVHWFramesContext *)h->frames_ref->data;
    fc->format = AV_PIX_FMT_VAAPI;
    fc->sw_format = AV_PIX_FMT_NV12;
    fc->width = (int)h->width;
    fc->height = (int)h->height;
    fc->initial_pool_size = 0; /* grow on demand */
    e = av_hwframe_ctx_init(h->frames_ref);
    if (e < 0) {
        fail(h, "av_hwframe_ctx_init: %s", averr(e));
        goto out;
    }

    VAStatus s = vaCreateConfig(h->dpy, VAProfileNone, VAEntrypointVideoProc, NULL, 0, &h->vpp_config);
    if (s != VA_STATUS_SUCCESS) {
        h->vpp_config = VA_INVALID_ID;
        fail(h, "vaCreateConfig(VideoProc): %s", vaErrorStr(s));
        goto out;
    }
    s = vaCreateContext(h->dpy, h->vpp_config, (int)h->width, (int)h->height, VA_PROGRESSIVE, NULL, 0,
                        &h->vpp_context);
    if (s != VA_STATUS_SUCCESS) {
        h->vpp_context = VA_INVALID_ID;
        fail(h, "vaCreateContext(VideoProc): %s", vaErrorStr(s));
        goto out;
    }

    h->pkt = av_packet_alloc();
    if (!h->pkt) {
        fail(h, "out of memory");
        goto out;
    }
    if (open_codec(h) < 0)
        goto out;
    ok = 0;

out:
    if (ok < 0) {
        if (err && err_len)
            snprintf(err, err_len, "%s", h->err[0] ? h->err : "unknown error");
        nova_vaapi_close(h);
        return NULL;
    }
    return h;
}

EXPORT const char *nova_vaapi_error(void *hv) {
    Nova *h = hv;
    return h && h->err[0] ? h->err : "no error";
}

/* ── Conversion (VPP) ─────────────────────────────────────────────────────── */

static int convert(Nova *h, VASurfaceID src, uint32_t sw, uint32_t sh, const NovaRect *dst) {
    AVFrame *f = av_frame_alloc();
    if (!f)
        return fail(h, "out of memory");
    int e = av_hwframe_get_buffer(h->frames_ref, f, 0);
    if (e < 0) {
        av_frame_free(&f);
        return fail(h, "av_hwframe_get_buffer: %s", averr(e));
    }
    VASurfaceID target = (VASurfaceID)(uintptr_t)f->data[3];

    NovaRect full = { 0, 0, h->width, h->height };
    if (!dst || !dst->width || !dst->height || dst->x + dst->width > h->width || dst->y + dst->height > h->height)
        dst = &full;
    VARectangle in = { 0, 0, (uint16_t)sw, (uint16_t)sh };
    VARectangle out = { (int16_t)dst->x, (int16_t)dst->y, (uint16_t)dst->width, (uint16_t)dst->height };

    VAProcPipelineParameterBuffer p;
    memset(&p, 0, sizeof p);
    p.surface = src;
    p.surface_region = &in;
    p.output_region = &out;
    p.output_background_color = 0xff000000; /* letterbox bars: opaque black */
    p.surface_color_standard = VAProcColorStandardNone; /* RGB in */
    p.output_color_standard = VAProcColorStandardBT709;
    p.output_color_properties.color_range = VA_SOURCE_RANGE_REDUCED;
    p.filter_flags = VA_FRAME_PICTURE | VA_FILTER_SCALING_DEFAULT;

    VABufferID buf;
    VAStatus s = vaCreateBuffer(h->dpy, h->vpp_context, VAProcPipelineParameterBufferType, sizeof p, 1, &p, &buf);
    if (s != VA_STATUS_SUCCESS) {
        av_frame_free(&f);
        return fail(h, "vaCreateBuffer(VPP): %s", vaErrorStr(s));
    }
    s = vaBeginPicture(h->dpy, h->vpp_context, target);
    if (s == VA_STATUS_SUCCESS)
        s = vaRenderPicture(h->dpy, h->vpp_context, &buf, 1);
    VAStatus end = vaEndPicture(h->dpy, h->vpp_context);
    vaDestroyBuffer(h->dpy, buf);
    if (s == VA_STATUS_SUCCESS)
        s = end;
    if (s != VA_STATUS_SUCCESS) {
        av_frame_free(&f);
        return fail(h, "VPP: %s", vaErrorStr(s));
    }
    av_frame_free(&h->cur);
    h->cur = f;
    return 0;
}

static VASurfaceID import_dmabuf(Nova *h, const NovaDmabuf *d) {
    struct stat st;
    if (fstat(d->fd[0], &st) != 0) {
        fail(h, "fstat(dmabuf): %s", strerror(errno));
        return VA_INVALID_SURFACE;
    }
    Import *lru = &h->imports[0];
    for (int i = 0; i < IMPORT_CACHE; i++) {
        Import *c = &h->imports[i];
        if (c->surface != VA_INVALID_SURFACE && c->dev == st.st_dev && c->ino == st.st_ino &&
            c->fourcc == d->drm_fourcc && c->width == d->width && c->height == d->height &&
            c->modifier == d->modifier && c->offset0 == d->offset[0] && c->pitch0 == d->pitch[0]) {
            c->last_use = ++h->clock;
            return c->surface;
        }
        if (c->surface == VA_INVALID_SURFACE || c->last_use < lru->last_use)
            lru = c;
    }

    uint32_t va_fourcc = va_fourcc_for(d->drm_fourcc);
    if (!va_fourcc || d->num_planes < 1 || d->num_planes > 4) {
        fail(h, "unsupported DMA-BUF (fourcc %08x, %u planes)", d->drm_fourcc, d->num_planes);
        return VA_INVALID_SURFACE;
    }
    VADRMPRIMESurfaceDescriptor desc;
    memset(&desc, 0, sizeof desc);
    desc.fourcc = va_fourcc;
    desc.width = d->width;
    desc.height = d->height;
    desc.num_layers = 1;
    desc.layers[0].drm_format = d->drm_fourcc;
    desc.layers[0].num_planes = d->num_planes;
    struct stat ost[4];
    for (uint32_t i = 0; i < d->num_planes; i++) {
        struct stat ps;
        if (fstat(d->fd[i], &ps) != 0) {
            fail(h, "fstat(dmabuf plane %u): %s", i, strerror(errno));
            return VA_INVALID_SURFACE;
        }
        uint32_t obj = desc.num_objects;
        for (uint32_t j = 0; j < desc.num_objects; j++)
            if (ost[j].st_dev == ps.st_dev && ost[j].st_ino == ps.st_ino)
                obj = j;
        if (obj == desc.num_objects) {
            off_t size = lseek(d->fd[i], 0, SEEK_END);
            desc.objects[obj].fd = d->fd[i];
            desc.objects[obj].size = size > 0 ? (uint32_t)size : 0;
            desc.objects[obj].drm_format_modifier = d->modifier;
            ost[obj] = ps;
            desc.num_objects++;
        }
        desc.layers[0].object_index[i] = obj;
        desc.layers[0].offset[i] = d->offset[i];
        desc.layers[0].pitch[i] = d->pitch[i];
    }

    VASurfaceAttrib attrs[2];
    memset(attrs, 0, sizeof attrs);
    attrs[0].type = VASurfaceAttribMemoryType;
    attrs[0].flags = VA_SURFACE_ATTRIB_SETTABLE;
    attrs[0].value.type = VAGenericValueTypeInteger;
    attrs[0].value.value.i = VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2;
    attrs[1].type = VASurfaceAttribExternalBufferDescriptor;
    attrs[1].flags = VA_SURFACE_ATTRIB_SETTABLE;
    attrs[1].value.type = VAGenericValueTypePointer;
    attrs[1].value.value.p = &desc;

    VASurfaceID surface;
    VAStatus s = vaCreateSurfaces(h->dpy, VA_RT_FORMAT_RGB32, d->width, d->height, &surface, 1, attrs, 2);
    if (s != VA_STATUS_SUCCESS) {
        fail(h, "DMA-BUF import (fourcc %08x, modifier %#llx): %s", d->drm_fourcc,
             (unsigned long long)d->modifier, vaErrorStr(s));
        return VA_INVALID_SURFACE;
    }
    if (lru->surface != VA_INVALID_SURFACE)
        vaDestroySurfaces(h->dpy, &lru->surface, 1);
    *lru = (Import){ st.st_dev, st.st_ino, d->drm_fourcc, d->width, d->height, d->offset[0], d->pitch[0],
                     d->modifier, surface, ++h->clock };
    return surface;
}

EXPORT int nova_vaapi_upload_dmabuf(void *hv, const NovaDmabuf *d, const NovaRect *dst) {
    Nova *h = hv;
    if (!h || !d)
        return -1;
    VASurfaceID src = import_dmabuf(h, d);
    if (src == VA_INVALID_SURFACE)
        return -1;
    return convert(h, src, d->width, d->height, dst);
}

static int find_image_format(Nova *h, uint32_t fourcc, VAImageFormat *out) {
    int max = vaMaxNumImageFormats(h->dpy);
    if (max <= 0)
        return -1;
    VAImageFormat *f = calloc((size_t)max, sizeof *f);
    if (!f)
        return -1;
    int n = 0, found = -1;
    if (vaQueryImageFormats(h->dpy, f, &n) == VA_STATUS_SUCCESS)
        for (int i = 0; i < n; i++)
            if (f[i].fourcc == fourcc) {
                *out = f[i];
                found = 0;
                break;
            }
    free(f);
    return found;
}

static int ensure_shm_surface(Nova *h, uint32_t va_fourcc, uint32_t w, uint32_t ht) {
    if (h->shm_surface != VA_INVALID_SURFACE && h->shm_fourcc == va_fourcc && h->shm_width == w &&
        h->shm_height == ht)
        return 0;
    destroy_shm(h);
    VASurfaceAttrib a;
    memset(&a, 0, sizeof a);
    a.type = VASurfaceAttribPixelFormat;
    a.flags = VA_SURFACE_ATTRIB_SETTABLE;
    a.value.type = VAGenericValueTypeInteger;
    a.value.value.i = (int)va_fourcc;
    VAStatus s = vaCreateSurfaces(h->dpy, VA_RT_FORMAT_RGB32, w, ht, &h->shm_surface, 1, &a, 1);
    if (s != VA_STATUS_SUCCESS) {
        h->shm_surface = VA_INVALID_SURFACE;
        return fail(h, "vaCreateSurfaces(RGB %ux%u): %s", w, ht, vaErrorStr(s));
    }
    h->shm_fourcc = va_fourcc;
    h->shm_width = w;
    h->shm_height = ht;
    return 0;
}

static void copy_rows(uint8_t *dst, uint32_t dst_pitch, const uint8_t *src, uint32_t src_pitch, uint32_t row,
                      uint32_t rows) {
    for (uint32_t y = 0; y < rows; y++)
        memcpy(dst + (size_t)y * dst_pitch, src + (size_t)y * src_pitch, row);
}

EXPORT int nova_vaapi_upload_shm(void *hv, const uint8_t *data, uint32_t stride, uint32_t drm_fourcc,
                                 uint32_t width, uint32_t height, const NovaRect *dst) {
    Nova *h = hv;
    if (!h || !data || !width || !height || stride < width * 4)
        return -1;
    uint32_t va_fourcc = va_fourcc_for(drm_fourcc);
    if (!va_fourcc)
        return fail(h, "unsupported shm format %08x", drm_fourcc);
    if (ensure_shm_surface(h, va_fourcc, width, height) < 0)
        return -1;

    /* Write straight into the surface where the driver allows it; otherwise
     * through an image and vaPutImage. */
    VAImage img;
    int derived = !h->shm_have_image && vaDeriveImage(h->dpy, h->shm_surface, &img) == VA_STATUS_SUCCESS;
    if (!derived && !h->shm_have_image) {
        VAImageFormat fmt;
        if (find_image_format(h, va_fourcc, &fmt) < 0)
            return fail(h, "the driver has no %.4s image format", (const char *)&va_fourcc);
        VAStatus s = vaCreateImage(h->dpy, &fmt, (int)width, (int)height, &h->shm_image);
        if (s != VA_STATUS_SUCCESS)
            return fail(h, "vaCreateImage: %s", vaErrorStr(s));
        h->shm_have_image = 1;
    }
    VAImage *target = derived ? &img : &h->shm_image;
    void *map = NULL;
    VAStatus s = vaMapBuffer(h->dpy, target->buf, &map);
    if (s == VA_STATUS_SUCCESS) {
        copy_rows((uint8_t *)map + target->offsets[0], target->pitches[0], data, stride, width * 4, height);
        vaUnmapBuffer(h->dpy, target->buf);
    }
    if (derived)
        vaDestroyImage(h->dpy, img.image_id);
    else if (s == VA_STATUS_SUCCESS)
        s = vaPutImage(h->dpy, h->shm_surface, h->shm_image.image_id, 0, 0, width, height, 0, 0, width, height);
    if (s != VA_STATUS_SUCCESS)
        return fail(h, "shm upload: %s", vaErrorStr(s));
    return convert(h, h->shm_surface, width, height, dst);
}

/* ── Encode ───────────────────────────────────────────────────────────────── */

EXPORT int nova_vaapi_encode(void *hv, int force_idr, const uint8_t **data, size_t *len, int *is_idr) {
    Nova *h = hv;
    if (!h || !h->ctx)
        return -1;
    if (!h->cur)
        return 1;
    AVFrame *f = av_frame_alloc();
    if (!f)
        return fail(h, "out of memory");
    int e = av_frame_ref(f, h->cur);
    if (e < 0) {
        av_frame_free(&f);
        return fail(h, "av_frame_ref: %s", averr(e));
    }
    f->pts = h->pts++;
    f->pict_type = force_idr ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
    e = avcodec_send_frame(h->ctx, f);
    av_frame_free(&f);
    if (e < 0)
        return fail(h, "avcodec_send_frame: %s", averr(e));
    e = avcodec_receive_packet(h->ctx, h->pkt);
    if (e == AVERROR(EAGAIN))
        return 1;
    if (e < 0)
        return fail(h, "avcodec_receive_packet: %s", averr(e));
    size_t n = (size_t)h->pkt->size;
    if (n > h->out_cap) {
        uint8_t *grown = realloc(h->out, n);
        if (!grown) {
            av_packet_unref(h->pkt);
            return fail(h, "out of memory (%zu-byte packet)", n);
        }
        h->out = grown;
        h->out_cap = n;
    }
    memcpy(h->out, h->pkt->data, n);
    int key = (h->pkt->flags & AV_PKT_FLAG_KEY) != 0;
    av_packet_unref(h->pkt);
    *data = h->out;
    *len = n;
    if (is_idr)
        *is_idr = key;
    return 0;
}

EXPORT int nova_vaapi_set_bitrate(void *hv, uint32_t kbps) {
    Nova *h = hv;
    if (!h || !kbps)
        return -1;
    avcodec_free_context(&h->ctx);
    h->kbps = kbps;
    h->pts = 0;
    return open_codec(h);
}
