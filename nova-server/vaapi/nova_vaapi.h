/*
 * libnova_vaapi.so — the C ABI between Nova's Linux host and VA-API.
 *
 * The host never links this library: linux/vaapi.rs dlopen()s it, so
 * `readelf -d nova-server` lists no libva and a box without VA-API still
 * starts (and streams the test pattern). Inside, a minimal static FFmpeg
 * (the h264/hevc/av1 VA-API encoders and nothing else) does the encoding,
 * and libva itself does the DMA-BUF import and the RGB -> NV12 conversion.
 *
 * Mirror every change in nova-server/src/linux/vaapi.rs and bump
 * NOVA_VAAPI_ABI: the host refuses a library whose ABI differs.
 */
#ifndef NOVA_VAAPI_H
#define NOVA_VAAPI_H

#include <stddef.h>
#include <stdint.h>

#define NOVA_VAAPI_ABI 1

/* Codecs, as NovaVaapiOpen.codec takes them. */
#define NOVA_CODEC_H264 0u
#define NOVA_CODEC_HEVC 1u
#define NOVA_CODEC_AV1  2u

/* nova_vaapi_probe() capability bits. */
#define NOVA_CAP_H264 0x01u /* H.264 encode (any entrypoint) */
#define NOVA_CAP_HEVC 0x02u /* HEVC Main encode */
#define NOVA_CAP_AV1  0x04u /* AV1 Main (profile 0) encode */
#define NOVA_CAP_VPP  0x80u /* video processing: required for any of the above */

typedef struct NovaVaapiOpen {
    uint32_t abi;           /* NOVA_VAAPI_ABI */
    uint32_t codec;         /* NOVA_CODEC_* */
    uint32_t width, height; /* encoded size */
    uint32_t fps;
    uint32_t bitrate_kbps;  /* CBR target */
    const char *render_node;/* e.g. "/dev/dri/renderD128"; ignored if va_display is set */
    void *va_display;       /* optional: an initialised VADisplay the caller owns */
} NovaVaapiOpen;

/* One captured frame as DMA-BUF planes (a PipeWire SPA_DATA_DmaBuf buffer). */
typedef struct NovaDmabuf {
    uint32_t drm_fourcc;    /* DRM_FORMAT_XRGB8888 etc. */
    uint32_t width, height;
    uint64_t modifier;      /* DRM_FORMAT_MOD_* (LINEAR = 0) */
    uint32_t num_planes;    /* 1..4 */
    int32_t fd[4];          /* borrowed: the library never closes them */
    uint32_t offset[4];
    uint32_t pitch[4];
} NovaDmabuf;

/* Where the captured picture lands inside the encoded frame (letterboxing). */
typedef struct NovaRect {
    uint32_t x, y, width, height;
} NovaRect;

/* Returns NOVA_VAAPI_ABI. The host calls this before anything else. */
uint32_t nova_vaapi_abi(void);

/* Open `render_node`, report what it can encode (NOVA_CAP_*), and copy the
 * driver's vendor string into `vendor` (NUL-terminated, may be truncated).
 * 0 on success, negative if the node or VA-API is unusable. */
int nova_vaapi_probe(const char *render_node, uint32_t *caps, char *vendor, size_t vendor_len);

/* Open an encoder. NULL on failure, with the reason in `err`. */
void *nova_vaapi_open(const NovaVaapiOpen *o, char *err, size_t err_len);

/* Convert a captured frame into the encoder's next input picture.
 * 0 on success, negative on failure (see nova_vaapi_error). */
int nova_vaapi_upload_dmabuf(void *h, const NovaDmabuf *d, const NovaRect *dst);
int nova_vaapi_upload_shm(void *h, const uint8_t *data, uint32_t stride, uint32_t drm_fourcc,
                          uint32_t width, uint32_t height, const NovaRect *dst);

/* Encode the latest uploaded picture (again, if nothing new was uploaded: a
 * duplicate frame). The packet stays valid until the next call on `h`.
 * 0 = packet returned, 1 = nothing to encode yet, negative = error. */
int nova_vaapi_encode(void *h, int force_idr, const uint8_t **data, size_t *len, int *is_idr);

/* Retarget the CBR rate. VA-API through FFmpeg sends rate control only with a
 * sequence header, so this reopens the encoder and the next frame is an IDR.
 * 0 on success, negative on failure (the encoder is then unusable). */
int nova_vaapi_set_bitrate(void *h, uint32_t bitrate_kbps);

/* The last error on `h`, never NULL. */
const char *nova_vaapi_error(void *h);

void nova_vaapi_close(void *h);

#endif
