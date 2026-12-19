// Nova's CUDA kernels beyond the scaler in nvenc_cuda.cpp, as CUDA C.
//
// Nothing here is built by build.rs: shim/gen_cuda_kernels.sh compiles this
// file with clang's NVPTX backend (no CUDA toolkit, no libdevice) into
// cuda_kernels_ptx.h, which is committed. The driver JIT-compiles the PTX for
// whatever GPU it finds (sm_50 text, PTX ISA 6.3: every NVENC GPU since
// Maxwell, any driver since CUDA 10). Edit this file, run the script, commit
// both.
//
// Pixel conventions (memory byte order, little-endian 32-bit words):
//   8-bit:  BGRx (DRM XR24/AR24); RGBx (XB24/AB24) with `swap_rb`.
//   10-bit: xRGB2101010 (DRM XR30/AR30: B in bits 0-9, G 10-19, R 20-29);
//           xBGR2101010 (XB30/AB30) with `swap_rb`.
// Every kernel draws the source, bilinearly scaled, into the destination
// rectangle (rx, ry, rw, rh) and black around it — the same contract as
// nova_scale_bgra.

typedef unsigned int u32;
typedef unsigned short u16;
typedef unsigned long long u64;

#define KERNEL extern "C" __attribute__((global))
#define DEVICE static __attribute__((device)) inline

DEVICE u32 tid_x() { return __nvvm_read_ptx_sreg_ctaid_x() * __nvvm_read_ptx_sreg_ntid_x() + __nvvm_read_ptx_sreg_tid_x(); }
DEVICE u32 tid_y() { return __nvvm_read_ptx_sreg_ctaid_y() * __nvvm_read_ptx_sreg_ntid_y() + __nvvm_read_ptx_sreg_tid_y(); }

DEVICE float clampf(float v, float lo, float hi) { return __builtin_fminf(__builtin_fmaxf(v, lo), hi); }

// x^y for x >= 0, with the GPU's fast log2/exp2 (ample for 10-bit output).
DEVICE float powf_fast(float x, float y) {
    return x <= 0.0f ? 0.0f : __nvvm_ex2_approx_f(y * __nvvm_lg2_approx_f(x));
}

struct Rgb { float r, g, b; };

// One source pixel, channels in [0, 1].
DEVICE Rgb load(const unsigned char* src, u32 pitch, u32 x, u32 y, int ten_bit, int swap_rb) {
    const u32 w = *(const u32*)(src + (u64)y * pitch + (u64)x * 4);
    Rgb c;
    if (ten_bit) {
        const float lo = (float)(w & 0x3ff) / 1023.0f, g = (float)((w >> 10) & 0x3ff) / 1023.0f,
                    hi = (float)((w >> 20) & 0x3ff) / 1023.0f;
        c.g = g;
        c.b = swap_rb ? hi : lo;
        c.r = swap_rb ? lo : hi;
    } else {
        const float lo = (float)(w & 0xff) / 255.0f, g = (float)((w >> 8) & 0xff) / 255.0f,
                    hi = (float)((w >> 16) & 0xff) / 255.0f;
        c.g = g;
        c.b = swap_rb ? hi : lo;
        c.r = swap_rb ? lo : hi;
    }
    return c;
}

// The source sampled for destination pixel (lx, ly) of the rectangle.
DEVICE Rgb sample(const unsigned char* src, u32 pitch, u32 sw, u32 sh, u32 lx, u32 ly, u32 rw, u32 rh,
                  int ten_bit, int swap_rb) {
    const float sx = clampf(((float)lx + 0.5f) * (float)sw / (float)rw - 0.5f, 0.0f, (float)(sw - 1));
    const float sy = clampf(((float)ly + 0.5f) * (float)sh / (float)rh - 0.5f, 0.0f, (float)(sh - 1));
    const u32 x0 = (u32)__builtin_floorf(sx), y0 = (u32)__builtin_floorf(sy);
    const u32 x1 = x0 + 1 < sw ? x0 + 1 : sw - 1, y1 = y0 + 1 < sh ? y0 + 1 : sh - 1;
    const float fx = sx - (float)x0, fy = sy - (float)y0;
    const Rgb a = load(src, pitch, x0, y0, ten_bit, swap_rb), b = load(src, pitch, x1, y0, ten_bit, swap_rb);
    const Rgb c = load(src, pitch, x0, y1, ten_bit, swap_rb), d = load(src, pitch, x1, y1, ten_bit, swap_rb);
    Rgb o;
    o.r = (a.r * (1 - fx) + b.r * fx) * (1 - fy) + (c.r * (1 - fx) + d.r * fx) * fy;
    o.g = (a.g * (1 - fx) + b.g * fx) * (1 - fy) + (c.g * (1 - fx) + d.g * fx) * fy;
    o.b = (a.b * (1 - fx) + b.b * fx) * (1 - fy) + (c.b * (1 - fx) + d.b * fx) * fy;
    return o;
}

DEVICE float pq(float l);
DEVICE float pq_to_linear(float e);
DEVICE float linear_to_srgb(float c);

// A 10-bit picture into the encoder's 8-bit BGRA picture: an SDR session fed
// 10-bit buffers. `pq_in` = 0: SDR content, the top 8 bits; 1: an HDR desktop
// (BT.2020 PQ), tone-mapped so `sdr_white_nits` is SDR white — the SDR
// rendering an HDR desktop would show its SDR windows with — then BT.709 and
// sRGB, highlights above it clipped.
KERNEL void nova_rgb10_to_bgra(const unsigned char* src, u32 src_pitch, u32 src_w, u32 src_h,
                               unsigned char* dst, u32 dst_pitch, u32 dst_w, u32 dst_h,
                               u32 rx, u32 ry, u32 rw, u32 rh, u32 swap_rb, u32 pq_in, float sdr_white_nits) {
    const u32 x = tid_x(), y = tid_y();
    if (x >= dst_w || y >= dst_h) return;
    u32* out = (u32*)(dst + (u64)y * dst_pitch + (u64)x * 4);
    const u32 lx = x - rx, ly = y - ry;
    if (x < rx || y < ry || lx >= rw || ly >= rh) {
        *out = 0xff000000u;
        return;
    }
    Rgb c = sample(src, src_pitch, src_w, src_h, lx, ly, rw, rh, 1, (int)swap_rb);
    if (pq_in) {
        const float k = 10000.0f / sdr_white_nits;
        const float r = pq_to_linear(c.r) * k, g = pq_to_linear(c.g) * k, b = pq_to_linear(c.b) * k;
        c.r = linear_to_srgb(clampf(1.660491f * r - 0.587641f * g - 0.072850f * b, 0, 1));
        c.g = linear_to_srgb(clampf(-0.124550f * r + 1.132900f * g - 0.008349f * b, 0, 1));
        c.b = linear_to_srgb(clampf(-0.018151f * r - 0.100579f * g + 1.118730f * b, 0, 1));
    }
    const u32 r = (u32)(clampf(c.r, 0, 1) * 255.0f + 0.5f), g = (u32)(clampf(c.g, 0, 1) * 255.0f + 0.5f),
              b = (u32)(clampf(c.b, 0, 1) * 255.0f + 0.5f);
    *out = 0xff000000u | (r << 16) | (g << 8) | b;
}

// SMPTE ST 2084 (PQ) of a linear light level, 1.0 = 10,000 nits.
DEVICE float pq(float l) {
    const float m1 = 2610.0f / 16384.0f, m2 = 128.0f * 2523.0f / 4096.0f;
    const float c1 = 3424.0f / 4096.0f, c2 = 32.0f * 2413.0f / 4096.0f, c3 = 32.0f * 2392.0f / 4096.0f;
    const float lp = powf_fast(clampf(l, 0.0f, 1.0f), m1);
    return powf_fast((c1 + c2 * lp) / (1.0f + c3 * lp), m2);
}

// Its inverse: PQ code value to linear light, 1.0 = 10,000 nits.
DEVICE float pq_to_linear(float e) {
    const float m1 = 2610.0f / 16384.0f, m2 = 128.0f * 2523.0f / 4096.0f;
    const float c1 = 3424.0f / 4096.0f, c2 = 32.0f * 2413.0f / 4096.0f, c3 = 32.0f * 2392.0f / 4096.0f;
    const float ep = powf_fast(clampf(e, 0.0f, 1.0f), 1.0f / m2);
    return powf_fast(__builtin_fmaxf(ep - c1, 0.0f) / (c2 - c3 * ep), 1.0f / m1);
}

DEVICE float srgb_to_linear(float c) {
    return c <= 0.04045f ? c / 12.92f : powf_fast((c + 0.055f) / 1.055f, 2.4f);
}

DEVICE float linear_to_srgb(float c) {
    return c <= 0.0031308f ? c * 12.92f : 1.055f * powf_fast(c, 1.0f / 2.4f) - 0.055f;
}

// The pixel as BT.2020 PQ R'G'B'. A PQ source already is (the capture said
// so: BT.2020 primaries, PQ transfer); anything else is sRGB, placed with SDR
// white at `sdr_white_nits` as an HDR desktop composites SDR content.
DEVICE Rgb to_pq2020(Rgb c, int pq_in, float sdr_white_nits) {
    if (pq_in) return c;
    const float r = srgb_to_linear(c.r), g = srgb_to_linear(c.g), b = srgb_to_linear(c.b);
    const float s = sdr_white_nits / 10000.0f;
    Rgb o;
    o.r = pq((0.627404f * r + 0.329282f * g + 0.043314f * b) * s);
    o.g = pq((0.069097f * r + 0.919540f * g + 0.011363f * b) * s);
    o.b = pq((0.016391f * r + 0.088013f * g + 0.895596f * b) * s);
    return o;
}

DEVICE u16 p010(float v) { return (u16)((u32)(clampf(v, 0.0f, 1.0f) * 1023.0f + 0.5f) << 6); }

// Into P010 (10-bit 4:2:0 in the high bits of 16-bit words; luma rows, then
// interleaved Cb/Cr rows at dst + dst_pitch * dst_h), BT.2020 non-constant
// luminance, FULL range — exactly what NvencSession's HDR10 colour
// description says and what the Windows shaders (ps_hdr_y / ps_hdr_uv)
// write. One thread per 2x2 block of luma; its chroma is their average.
KERNEL void nova_to_p010(const unsigned char* src, u32 src_pitch, u32 src_w, u32 src_h,
                         unsigned char* dst, u32 dst_pitch, u32 dst_w, u32 dst_h,
                         u32 rx, u32 ry, u32 rw, u32 rh, u32 swap_rb, u32 ten_bit, float sdr_white_nits,
                         u32 pq_in) {
    const u32 bx = tid_x(), by = tid_y();
    if (bx * 2 >= dst_w || by * 2 >= dst_h) return;
    float cb = 0.0f, cr = 0.0f;
    for (u32 j = 0; j < 2; j++) {
        for (u32 i = 0; i < 2; i++) {
            const u32 x = bx * 2 + i, y = by * 2 + j;
            float yv = 0.0f, u = 0.0f, v = 0.0f;   // black: Y 0, chroma 0 (stored + 0.5)
            const u32 lx = x - rx, ly = y - ry;
            if (x < dst_w && y < dst_h && x >= rx && y >= ry && lx < rw && ly < rh) {
                const Rgb c = to_pq2020(sample(src, src_pitch, src_w, src_h, lx, ly, rw, rh, (int)ten_bit, (int)swap_rb),
                                        (int)(ten_bit && pq_in), sdr_white_nits);
                yv = 0.262700f * c.r + 0.678000f * c.g + 0.059300f * c.b;
                u  = -0.139630f * c.r - 0.360370f * c.g + 0.500000f * c.b;
                v  = 0.500000f * c.r - 0.459786f * c.g - 0.040214f * c.b;
            }
            if (x < dst_w && y < dst_h) *(u16*)(dst + (u64)y * dst_pitch + (u64)x * 2) = p010(yv);
            cb += u;
            cr += v;
        }
    }
    u16* uv = (u16*)(dst + (u64)dst_pitch * dst_h + (u64)by * dst_pitch + (u64)bx * 4);
    uv[0] = p010(cb * 0.25f + 0.5f);
    uv[1] = p010(cr * 0.25f + 0.5f);
}
