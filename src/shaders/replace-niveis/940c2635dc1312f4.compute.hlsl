// With the fixes of the R9G9B9E5 exponent sign, the reservoir compare and the reflection XY.
// Not exact: `precise` only where the file keeps it (38 places), so the host may fuse or
// reorder the rest (indirect light may differ in the last bits; flicker or blotches in indirect light
// would show it). Kept out of `shaders/replace` (README.md beside it).
//
// 940c2635dc1312f4, compute: CS_FinalGather_1_1_1_0_a1d0fa7d_Wrapped (probe-grid final gather, SH L2 + octahedral probe radiance).
//
// Interface (the translation's):
//   - b0, space0: 8 dwords of user data (dword 4 = table 0, dword 5 = table 1, dword 6 = Other(260) group_base)
//   - t252, space1: view-table slot lists
//   - t253, space1: per-slot raw-buffer alignment shifts
//   - s0, space0: linear clamp/wrap sampler ([0x0092, 0x00c00000, 0x14500000, 0])
//   - s1, space0: linear wrap sampler ([0x01b6, 0x00c00000, 0x18500000, 0])
//
// Wave32 / [numthreads(8, 4, 1)] (32 threads per group, matching the console's Wave32 dispatch; zero LDS).
// Optimizations over the translation:
//   - 31-branch serial material-ID cascade (0x03b4..0x05c0) replaced by constant 32-entry MAT_FLAGS lookup.
//   - 3 duplicated probe-cell reservoir loops (2x2 bilinear + X/Y neighbor fallbacks, 0x1250..0x1cf4) unified
//     into a single per-lane bounded helper without translator 4096-step loop guards.
//   - 3 duplicated 9-band SH L2 f16 probe evaluations (0x21f4..0x26c8), 5 R9G9B9E5 decodes (0x270c..0x2920),
//     and 2 dual-mip octahedral probe atlas lookups (0x2e70..0x34f8) factored into register-tight helpers.
//   - Uniform WaveReadLaneFirst broadcasts on scalar constants removed.

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2]; // ud[1].x = table 0 (dword 4), ud[1].y = table 1 (dword 5), ud[1].z = group_base (dword 6)
};

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

SamplerState samp0 : register(s0, space0);
SamplerState samp1 : register(s1, space0);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

static const uint MAT_FLAGS[32] = {
    0x00000000u, // 0
    0x00000001u, // 1
    0x00000004u, // 2
    0x00000002u, // 3
    0x00000040u, // 4
    0x00000010u, // 5
    0x00000080u, // 6
    0x00000008u, // 7
    0x00001000u, // 8
    0x00000200u, // 9
    0x00004000u, // 10
    0x00008000u, // 11
    0x00018000u, // 12
    0x00000005u, // 13
    0x00008001u, // 14
    0x00018001u, // 15
    0x00000003u, // 16
    0x00001001u, // 17
    0x0000000cu, // 18
    0x0000002cu, // 19
    0x0000000au, // 20
    0x00000422u, // 21
    0x00000622u, // 22
    0x00000240u, // 23
    0x00008040u, // 24
    0x00008200u, // 25
    0x00021000u, // 26
    0x00021010u, // 27
    0x00040000u, // 28
    0x00002020u, // 29
    0x00000000u, // 30
    0x00000000u  // 31
};

uint table_entry(uint table, uint byte_off)
{
    return table_lists.Load(((table + byte_off) >> 5u) << 2u);
}

uint table_slot(uint table, uint byte_off)
{
    return min(table_entry(table, byte_off), NULL_SLOT);
}

ByteAddressBuffer cbv_view(uint e)
{
    bool hi = (e >> 31u) != 0u;
    return ResourceDescriptorHeap[min(hi ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
}

uint cbv_base(uint e)
{
    return ((e >> 31u) != 0u) ? (e << 4u) : 0u;
}

ByteAddressBuffer raw_view(uint e, out uint shift)
{
    bool hi = (e >> 31u) != 0u;
    shift = hi ? (e << 4u) : view_shifts.Load(min(e, 2097151u) << 2u);
    return ResourceDescriptorHeap[min(hi ? HEAP_VIEW_SLOT : e, NULL_SLOT)];
}

uint raw_addr(uint shift, uint off)
{
    uint at = off + shift;
    return min((at < shift) ? off : at, MAX_BYTE);
}

Texture2D<float4> tex_f2d(uint table, uint byte_off)
{
    Texture2D<float4> t = ResourceDescriptorHeap[table_slot(table, byte_off)];
    return t;
}

Texture2D<uint4> tex_u2d(uint table, uint byte_off)
{
    Texture2D<uint4> t = ResourceDescriptorHeap[table_slot(table, byte_off)];
    return t;
}

RWTexture2D<float4> rwtex_f2d(uint table, uint byte_off)
{
    RWTexture2D<float4> t = ResourceDescriptorHeap[table_slot(table, byte_off)];
    return t;
}

Buffer<float4> buf_f4(uint table, uint byte_off)
{
    Buffer<float4> b = ResourceDescriptorHeap[table_slot(table, byte_off)];
    return b;
}

float mul_legacy(float a, float b)
{
    precise float p = a * b;
    return ((a == 0.0f) || (b == 0.0f)) ? 0.0f : p;
}

float mad_legacy(float a, float b, float c)
{
    return mul_legacy(a, b) + c;
}

float max_zero(float x)
{
    return (x > 0.0f) ? x : 0.0f;
}

float fmax_t(float a, float b)
{
    uint ua = asuint(a);
    uint ub = asuint(b);
    uint uor = ua | ub;
    return ((uor & 0x7fffffffu) == 0u) ? asfloat(ua & ub) : max(a, b);
}

float fmin_t(float a, float b)
{
    uint ua = asuint(a);
    uint ub = asuint(b);
    uint uor = ua | ub;
    return ((uor & 0x7fffffffu) == 0u) ? asfloat(uor) : min(a, b);
}

float fmed3_t(float x, float lo, float hi)
{
    float mn = fmin_t(x, lo);
    float mx = fmax_t(x, lo);
    bool nan_any = ((asuint(x) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(lo) & 0x7fffffffu) > 0x7f800000u)
                || ((asuint(hi) & 0x7fffffffu) > 0x7f800000u);
    return nan_any ? fmin_t(mn, hi) : fmax_t(mn, fmin_t(mx, hi));
}

void store_zero_output(uint table_b, ByteAddressBuffer cb_b240, uint base_b240, uint2 px)
{
    uint flag_2c = cb_b240.Load(min(base_b240 + 0x2cu, MAX_BYTE));
    if (flag_2c != 0u)
    {
        RWTexture2D<float4> out_1e0 = rwtex_f2d(table_b, 0x1e0u);
        out_1e0[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
    else
    {
        RWTexture2D<float4> out_1c0 = rwtex_f2d(table_b, 0x1c0u);
        out_1c0[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
}

struct ReservoirState
{
    uint idx0;
    uint idx1;
    uint idx2;
    uint idx3;
    float w0;
    float w1;
    float w2;
    float w3;
    float w_sum;
    float best_score;
    uint best_idx;
    uint pick_idx;
};

// Evaluates all probes in a grid cell (0..max_probes-1) and updates the 4-slot weighted reservoir.
void sample_probe_cell(
    ByteAddressBuffer buf_a460,
    uint sh_a460,
    int max_probes,
    uint cell_base,
    uint grid_stride,
    float2 grid_wh_f,
    float2 inv_wh,
    float2 sub_pos,
    float4 cam_r0,
    float4 cam_r1,
    float3 cam_r2,
    float lin_z,
    float3 surf_n,
    float plane_d0,
    uint rng_seed,
    inout ReservoirState rs)
{
    precise float inv_lin_z = 1.0f / lin_z;
    float z_clamp = max(asfloat(0x3727c5acu), lin_z);
    precise float inv_z_clamp = 1.0f / z_clamp;

    for (int k = 0; k < max_probes; ++k)
    {
        uint probe_idx = uint(int(grid_stride) * k) + cell_base;
        uint3 rec = buf_a460.Load3(raw_addr(sh_a460, probe_idx * 12u));
        uint rec_d0 = rec.x;
        float probe_z = asfloat(rec.y);
        uint rec_d2 = rec.z;

        if (0.0f > probe_z)
        {
            break;
        }

        uint py_i = (rec_d0 >> 13u) & 0x1fffu;
        uint px_i = rec_d0 & 0x1fffu;

        float ny_u = float((rec_d2 >> 8u) & 0xffu);
        float nx_u = float(rec_d2 & 0xffu);
        float nz_u = float((rec_d2 >> 16u) & 0xffu);

        float pn_y = mad(asfloat(0x3c008081u), ny_u, -1.0f);
        float pn_x = mad(asfloat(0x3c008081u), nx_u, -1.0f);
        float pn_z = mad(asfloat(0x3c008081u), nz_u, -1.0f);
        float pn_inv = rsqrt(mad(pn_z, pn_z, mad(pn_x, pn_x, mul_legacy(pn_y, pn_y))));
        pn_y = mul_legacy(pn_inv, pn_y);
        pn_x = mul_legacy(pn_inv, pn_x);
        pn_z = mul_legacy(pn_z, pn_inv);

        float u_norm = mul_legacy(inv_wh.x, 0.5f + float(px_i));
        float v_norm = mul_legacy(inv_wh.y, 0.5f + float(py_i));

        float ndc_y = mad(v_norm, -2.0f, 1.0f);
        float ndc_x = mad(u_norm, 2.0f, -1.0f);

        float dy_grid = mad(grid_wh_f.y, v_norm, -sub_pos.y);
        float dx_grid = mad(grid_wh_f.x, u_norm, -sub_pos.x);
        float dist2_grid = mad(abs(dx_grid), abs(dx_grid), mul_legacy(abs(dy_grid), abs(dy_grid)));
        float w_spatial = exp2(mul_legacy(asfloat(0xc038aa3bu), dist2_grid));

        float pr_z = mul_legacy(mad(cam_r2.x, ndc_x, mad(ndc_y, cam_r2.y, cam_r2.z)), probe_z);
        float pr_y = mul_legacy(mad(cam_r1.z, ndc_x, mad(cam_r1.w, ndc_y, cam_r1.x)), probe_z);
        float pr_x = mul_legacy(mad(cam_r0.z, ndc_x, mad(cam_r0.w, ndc_y, cam_r0.x)), probe_z);

        float plane_dist = mad(pr_x, surf_n.z, mad(pr_y, surf_n.y, mad(pr_z, surf_n.x, plane_d0)));
        float rel_plane = mul_legacy(abs(plane_dist), inv_lin_z);
        float w_plane = exp2(mul_legacy(asfloat(0xc8f42400u), mul_legacy(rel_plane, rel_plane)));

        float ndot = max_zero(mad(pn_z, surf_n.x, mad(pn_x, surf_n.z, mul_legacy(pn_y, surf_n.y))));
        float w_norm = mul_legacy(mul_legacy(ndot, ndot), w_spatial);

        precise float dz = probe_z - lin_z;
        precise float inv_dz1 = 1.0f / (abs(dz) + 1.0f);
        float rel_dz = mul_legacy(abs(dz), inv_z_clamp);
        float w_dz = saturate(mad_legacy(asfloat(0x3faaaaabu), -rel_dz, 1.0f));

        float w_probe = mul_legacy(mul_legacy(w_norm, w_plane), w_dz);
        float score = mul_legacy(max(0.5f, ndot), inv_dz1);
        if (score > rs.best_score)
        {
            rs.best_score = score;
            rs.best_idx = probe_idx;
        }

        if (0.0f < w_probe)
        {
            rs.w_sum = w_probe + rs.w_sum;
            precise float inv_wsum = 1.0f / rs.w_sum;

            uint h = probe_idx + rng_seed;
            h = ((h & 0xffffffu) * 0x00c083c5u) + 0x3c6ef35fu;
            h ^= (h >> 12u);
            h = ((h & 0xffffffu) * 0x00c083c5u) + 0x4cdf5a75u;
            h ^= (h >> 12u);
            h = ((h & 0xffffffu) * 0x00c083c5u) + 0x61c88639u;
            h = (h & 0x00ffffffu) ^ (h >> 12u);
            float rnd = mul_legacy(asfloat(0x33800000u), float(h));

            // Find minimum weight slot among (w0, w1, w2, w3).
            bool lt10 = (rs.w1 < rs.w0);
            float min_w = lt10 ? rs.w1 : rs.w0;
            uint min_slot = lt10 ? 1u : 0u;
            if (rs.w2 < min_w)
            {
                min_slot = 2u;
            }
            float min_w012 = (min_slot == 2u) ? rs.w2 : ((min_slot == 1u) ? rs.w1 : rs.w0);
            if (rs.w3 < min_w012)
            {
                min_slot = 3u;
            }

            float slot_w = (min_slot == 3u) ? rs.w3 : ((min_slot == 2u) ? rs.w2 : ((min_slot == 1u) ? rs.w1 : rs.w0));
            precise float inv_wp = 1.0f / w_probe;
            float key = exp2(mul_legacy(log2(rnd), inv_wp));

            if (rnd < mul_legacy(w_probe, inv_wsum))
            {
                rs.pick_idx = probe_idx;
            }

            if (key > slot_w)
            {
                if (min_slot == 0u) { rs.idx0 = probe_idx; rs.w0 = w_probe; }
                if (min_slot == 1u) { rs.idx1 = probe_idx; rs.w1 = w_probe; }
                if (min_slot == 2u) { rs.idx2 = probe_idx; rs.w2 = w_probe; }
                if (min_slot == 3u) { rs.idx3 = probe_idx; rs.w3 = w_probe; }
            }
        }

        if (-1 < int(rec_d0))
        {
            break;
        }
    }
}

// Evaluates 9-band SH L2 f16 probe coefficients (56 bytes per record at table 0 +0x420) in exact console order.
float3 eval_sh_probe(
    ByteAddressBuffer buf_a420,
    uint sh_a420,
    uint probe_idx,
    float b0,
    float b1,
    float b2,
    float b3,
    float b4,
    float b5,
    float b6,
    float b7,
    float b8)
{
    uint off = probe_idx * 56u;
    uint4 d0 = buf_a420.Load4(raw_addr(sh_a420, off));
    uint4 d1 = buf_a420.Load4(raw_addr(sh_a420, off + 16u));
    uint4 d2 = buf_a420.Load4(raw_addr(sh_a420, off + 32u));
    uint2 d3 = buf_a420.Load2(raw_addr(sh_a420, off + 48u));

    float c0 = mad(f16tof32(d0.x), b0, 0.0f);
    c0 = mad(f16tof32(d0.y >> 16u), b2, c0);
    c0 = mad(f16tof32(d0.z), b1, c0);
    c0 = mad(f16tof32(d1.x), b3, c0);
    c0 = mad(f16tof32(d1.z), b4, c0);
    c0 = mad(f16tof32(d1.w >> 16u), b5, c0);
    c0 = mad(f16tof32(d2.x), b6, c0);
    c0 = mad(f16tof32(d2.z), b7, c0);
    c0 = mad(f16tof32(d3.x), b8, c0);

    float c1 = mad(f16tof32(d0.x >> 16u), b0, 0.0f);
    c1 = mad(f16tof32(d0.z >> 16u), b1, c1);
    c1 = mad(f16tof32(d0.w >> 16u), b2, c1);
    c1 = mad(f16tof32(d1.x >> 16u), b3, c1);
    c1 = mad(f16tof32(d1.z >> 16u), b4, c1);
    c1 = mad(f16tof32(d2.x >> 16u), b6, c1);
    c1 = mad(f16tof32(d2.y >> 16u), b5, c1);
    c1 = mad(f16tof32(d2.z >> 16u), b7, c1);
    c1 = mad(f16tof32(d3.x >> 16u), b8, c1);

    float c2 = mad(f16tof32(d0.y), b0, 0.0f);
    c2 = mad(f16tof32(d0.w), b1, c2);
    c2 = mad(f16tof32(d1.y), b3, c2);
    c2 = mad(f16tof32(d1.y >> 16u), b2, c2);
    c2 = mad(f16tof32(d1.w), b4, c2);
    c2 = mad(f16tof32(d2.y), b6, c2);
    c2 = mad(f16tof32(d2.w), b7, c2);
    c2 = mad(f16tof32(d2.w >> 16u), b5, c2);
    c2 = mad(f16tof32(d3.y), b8, c2);

    return float3(max_zero(c0), max_zero(c1), max_zero(c2));
}

// Decodes packed R9G9B9E5 unsigned word from Buffer<float4> (table 1 +0x080) with weight w.
float3 decode_rgb9e5_weighted(uint packed, float w)
{
    int e = int((packed >> 27u) - 24u);
    float scale = mul_legacy(exp2(float(e)), w);
    float r = float(packed & 0x1ffu);
    float g = float((packed >> 9u) & 0x1ffu);
    float b = float((packed >> 18u) & 0x1ffu);
    return float3(mul_legacy(scale, r), mul_legacy(scale, g), mul_legacy(scale, b));
}

// Evaluates octahedral probe reflection/bent-normal dual-mip lookup in table 0 +0x9e0.
float3 sample_octa_probe_atlas(
    Texture2D<float4> tex_9e0,
    ByteAddressBuffer buf_a460,
    uint sh_a460,
    uint best_idx,
    float3 refl_dir,
    float rough_in,
    float rough_scale,
    float2 atlas_inv_wh)
{
    float tile_x = float((best_idx << 3u) & 0x000007f8u);
    float tile_y = float((best_idx >> 5u) & 0x07fffff8u);

    uint n_word = buf_a460.Load(raw_addr(sh_a460, best_idx * 12u + 8u));
    float ny = mad(asfloat(0x3c008081u), float((n_word >> 8u) & 0xffu), -1.0f);
    float nx = mad(asfloat(0x3c008081u), float(n_word & 0xffu), -1.0f);
    float nz = mad(asfloat(0x3c008081u), float((n_word >> 16u) & 0xffu), -1.0f);

    float n_inv = rsqrt(mad(nz, nz, mad(nx, nx, mul_legacy(ny, ny))));
    float bz = mul_legacy(nz, n_inv);
    float bx = mul_legacy(n_inv, nx);
    float by = mul_legacy(n_inv, ny);

    float sgn = (0.0f <= bz) ? 1.0f : -1.0f;
    precise float inv_1pz = 1.0f / mad(nz, n_inv, sgn);
    float sgn_bx = mul_legacy(sgn, bx);
    float a_by = mul_legacy(by, inv_1pz);
    float a_bx = mul_legacy(inv_1pz, bx);
    float b_xy = mul_legacy(a_by, bx);

    float t1_x = mad(a_bx, sgn_bx, -1.0f);
    float t0_y = mad(a_by, by, -sgn);
    float sgn_bxy = mul_legacy(sgn, b_xy);

    float lx = mad(by, refl_dir.z, mad(t0_y, refl_dir.x, mul_legacy(b_xy, refl_dir.y)));
    float ly = mad(sgn_bx, refl_dir.z, mad(sgn_bxy, refl_dir.x, mul_legacy(t1_x, refl_dir.y)));
    float lz = mad(bz, refl_dir.z, mad(by, refl_dir.x, mul_legacy(bx, refl_dir.y)));

    float ax_max = max(abs(ly), abs(lx));
    float ax_min = min(abs(ly), abs(lx));
    precise float sin_th = sqrt(1.0f - abs(lz));
    bool swap_xy = (abs(ly) < abs(lx));

    precise float ratio = mul_legacy(ax_min, 1.0f / (asfloat(0x1f800000u) + ax_max));
    float p = mad(ratio, asfloat(0xbccdf082u), asfloat(0x3d2ba368u));
    p = mad(p, ratio, asfloat(0x3db4962eu));
    p = mad(p, ratio, asfloat(0xbe7d450eu));
    p = mad(p, ratio, asfloat(0x3bc9c25au));
    p = mad(p, ratio, asfloat(0x3f22dfbeu));
    float atan_a = mad(p, ratio, asfloat(0x36887c4bu));
    float atan_b = mad(-p, ratio, asfloat(0x3f7fffbcu));
    float ang = swap_xy ? atan_b : atan_a;

    float u0 = mad(sin_th, -ang, sin_th);
    float v0 = mul_legacy(ang, sin_th);
    float u1 = mad(-ang, sin_th, 1.0f);
    precise float v1 = 1.0f - u0;

    bool neg_z = (0.0f > lz);
    float ou = asfloat(asuint(neg_z ? u1 : u0) ^ (asuint(ly) & 0x80000000u));
    float ov = asfloat(asuint(neg_z ? v1 : v0) ^ (asuint(lx) & 0x80000000u));

    float oct_u = mad(ov + ou, 0.5f, 0.5f);
    float oct_v = mad(ou - ov, 0.5f, 0.5f);

    float r_adj = max_zero(mad(rough_scale, rough_in, -0.125f));
    float lod = min(2.0f, log2(mad(8.0f, r_adj, 1.0f)));
    float lod_fl = floor(lod);
    float lod_fr = frac(lod);

    float mip0 = lod_fl;
    float mip1 = 1.0f + mip0;

    // Clamped coordinates are in [0.5, 7.5]; folding exact power-of-two scale (8.0f)
    // into reciprocal preserves the exact bit result.
    float w0 = float(8u >> (uint(mip0) & 31u));
    float scale0 = 8.0f / w0;
    float hi0 = -0.5f + w0;
    float cu0 = fmed3_t(mul_legacy(oct_u, w0), 0.5f, hi0);
    float cv0 = fmed3_t(mul_legacy(oct_v, w0), 0.5f, hi0);
    float2 uv0 = float2(
        mul_legacy(atlas_inv_wh.x, mad(cu0, scale0, tile_x)),
        mul_legacy(atlas_inv_wh.y, mad(cv0, scale0, tile_y)));
    float3 s0 = tex_9e0.SampleLevel(samp0, uv0, mip0).xyz;

    float w1 = w0 * 0.5f;
    float scale1 = 8.0f / w1;
    float hi1 = -0.5f + w1;
    float cu1 = fmed3_t(mul_legacy(oct_u, w1), 0.5f, hi1);
    float cv1 = fmed3_t(mul_legacy(oct_v, w1), 0.5f, hi1);
    float2 uv1 = float2(
        mul_legacy(atlas_inv_wh.x, mad(cu1, scale1, tile_x)),
        mul_legacy(atlas_inv_wh.y, mad(cv1, scale1, tile_y)));
    float3 s1 = tex_9e0.SampleLevel(samp0, uv1, mip1).xyz;

    return float3(
        mad(s1.x - s0.x, lod_fr, s0.x),
        mad(s1.y - s0.y, lod_fr, s0.y),
        mad(s1.z - s0.z, lod_fr, s0.z));
}

[numthreads(8, 4, 1)]
void main(uint3 group : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    uint table_a = ud[1].x;
    uint table_b = ud[1].y;
    uint g = group.x + ud[1].z;

    // 0x0024..0x0134: tile dispatch & screen coordinates.
    uint sh_b60;
    ByteAddressBuffer buf_b60 = raw_view(table_entry(table_b, 0x060u), sh_b60);
    float4 b60_44 = asfloat(buf_b60.Load4(raw_addr(sh_b60, 0x44u)));

    uint cb_b240_e = table_entry(table_b, 0x240u);
    ByteAddressBuffer cb_b240 = cbv_view(cb_b240_e);
    uint base_b240 = cbv_base(cb_b240_e);
    uint2 b240_1f4 = cb_b240.Load2(min(base_b240 + 0x1f4u, MAX_BYTE));
    int max_probes = int(b240_1f4.x);
    uint half_res_mode = b240_1f4.y;

    uint w_u = uint(b60_44.x);
    uint h_u = uint(b60_44.y);
    bool mode_nz = (half_res_mode != 0u);
    uint mask_y = mode_nz ? 2u : 6u;
    uint shift_g = mode_nz ? 2u : 3u;
    uint tile_idx = (((h_u + 15u) >> 4u) * ((w_u + 15u) >> 4u)) + (g >> shift_g);

    uint tile_word = asuint(buf_f4(table_b, 0x020u)[min(tile_idx, MAX_ELEMENT)].x);
    uint tile_y = tile_word >> 16u;
    uint tile_x = tile_word & 0xffffu;

    uint sub_x = ((g << 3u) & 8u) + tid.x;
    uint sub_y = ((mask_y & g) << 1u) + tid.y;
    uint px_y = (half_res_mode == 0u)
        ? (tile_y + sub_y)
        : (tile_y + (sub_y << 1u) + ((tile_word + sub_x) & 1u));
    uint px_x = tile_x + sub_x;
    uint2 px = uint2(px_x, px_y);

    float4 b240_10 = asfloat(cb_b240.Load4(min(base_b240 + 0x10u, MAX_BYTE)));
    float px_xf = float(px_x);
    float px_yf = float(px_y);
    if (((b240_10.x + (-1.0f)) < px_xf) || ((b240_10.y + (-1.0f)) < px_yf))
    {
        return;
    }

    // 0x0138..0x024c: early sky / depth == 0 & tile mask checks.
    Texture2D<float4> tex_ac0 = tex_f2d(table_a, 0xac0u);
    float d_early = tex_ac0.Load(int3(int2(px), 0)).x;
    if (0.0f == d_early)
    {
        store_zero_output(table_b, cb_b240, base_b240, px);
        return;
    }

    float uv_x = saturate((0.5f + px_xf) * b240_10.z);
    float uv_y = saturate((0.5f + px_yf) * b240_10.w);

    uint cb_af60_e = table_entry(table_a, 0xf60u);
    ByteAddressBuffer cb_af60 = cbv_view(cb_af60_e);
    uint base_af60 = cbv_base(cb_af60_e);
    uint2 af60_9d8 = cb_af60.Load2(min(base_af60 + 0x9d8u, MAX_BYTE));

    if ((af60_9d8.x != 0u) && (af60_9d8.y != 0u))
    {
        uint tile_m = tex_u2d(table_a, 0x700u).Load(int3(int2(px >> 4u), 0)).x;
        if (tile_m != 0u)
        {
            store_zero_output(table_b, cb_b240, base_b240, px);
            return;
        }
    }

    // 0x0250..0x0ad8: G-buffer & subsurface material decode.
    float f_gy = b60_44.y * uv_y;
    float f_gx = b60_44.x * uv_x;
    uint gy = uint(f_gy);
    uint gx = uint(f_gx);
    int3 gcoord = int3(int2(uint2(gx, gy)), 0);

    float4 b60_08 = asfloat(buf_b60.Load4(raw_addr(sh_b60, 0x08u)));
    float4 b60_18 = asfloat(buf_b60.Load4(raw_addr(sh_b60, 0x18u)));
    float3 b60_28 = asfloat(buf_b60.Load3(raw_addr(sh_b60, 0x28u)));

    float two_inv_h = b60_44.w + b60_44.w;
    float two_inv_w = b60_44.z + b60_44.z;
    float ndc_y = mad(-two_inv_h, 0.5f + float(gy), 1.0f);
    float ndc_x = mad(two_inv_w, 0.5f + float(gx), -1.0f);

    float ray_x = mad(b60_08.z, ndc_x, mad(b60_08.w, ndc_y, b60_18.x));
    float ray_y = mad(b60_18.y, ndc_x, mad(b60_18.z, ndc_y, b60_18.w));
    float ray_z = mad(b60_28.x, ndc_x, mad(ndc_y, b60_28.y, b60_28.z));

    bool use_ac0 = ((cb_b240.Load(min(base_b240 + 0x144u, MAX_BYTE)) & 1u) == 0u);
    float raw_depth = use_ac0
        ? tex_ac0.Load(gcoord).x
        : asfloat(asuint(tex_f2d(table_a, 0xbc0u).Load(gcoord).x) & 0x7fffffffu);

    uint g740_y = tex_u2d(table_a, 0x740u).Load(gcoord).y;
    float g8c0_w = tex_f2d(table_a, 0x8c0u).Load(gcoord).w;
    float g9c0_w = tex_f2d(table_a, 0x9c0u).Load(gcoord).w;
    float gbe0_y = tex_f2d(table_a, 0xbe0u).Load(gcoord).y;

    bool bit3_set = (((g740_y >> 3u) & 1u) == 1u);
    float f_bit3 = bit3_set ? 1.0f : 0.0f;
    uint mat_id = uint(mul_legacy(255.0f, g8c0_w)) & 31u;
    uint mat_flags = MAT_FLAGS[mat_id];

    precise float s17_p1 = b60_08.y + 1.0f;
    precise float lin_z = mul_legacy(b60_08.x, 1.0f / (s17_p1 - raw_depth));
    float pos_x = mul_legacy(lin_z, ray_x);
    float pos_y = mul_legacy(lin_z, ray_y);
    float pos_z = mul_legacy(lin_z, ray_z);
    precise float ao_fac = 1.0f - gbe0_y;

    uint sh_a3e0;
    ByteAddressBuffer buf_a3e0 = raw_view(table_entry(table_a, 0x3e0u), sh_a3e0);
    uint sh_a660;
    ByteAddressBuffer buf_a660 = raw_view(table_entry(table_a, 0x660u), sh_a660);

    float sss_b = 0.0f;
    float sss_g = 0.0f;
    float sss_r = 0.0f;
    uint sss_idx = 0u;
    float trans_w = g9c0_w;

    if ((mat_flags & 0x80u) == 0u)
    {
        float4 ge20 = tex_f2d(table_a, 0xe20u).Load(gcoord);
        sss_b = ge20.w;

        if ((mat_flags & 0x2400u) == 0u)
        {
            if (((mat_flags & 5u) == 5u)
                || ((mat_flags & 0x8001u) == 0x8001u)
                || ((mat_flags & 3u) == 3u)
                || ((mat_flags & 0x1001u) == 0x1001u))
            {
                sss_b = 0.0f;
                sss_idx = 0u;
                sss_g = 0.0f;
                sss_r = 0.0f;
                trans_w = 0.0f;
            }
            else if ((mat_flags & 12u) == 12u)
            {
                if ((mat_flags & 32u) == 0u)
                {
                    sss_b = 0.0f;
                    sss_idx = 0u;
                    sss_g = 0.0f;
                    sss_r = 0.0f;
                }
                else
                {
                    uint idx_16 = (uint(mul_legacy(255.0f, ge20.w)) << 8u) + uint(mul_legacy(255.0f, ge20.z));
                    sss_idx = buf_a3e0.Load(raw_addr(sh_a3e0, (0x7fffu < idx_16) ? 0x5e0u : 0x5e4u));
                    float3 p16 = asfloat(buf_a660.Load3(raw_addr(sh_a660, sss_idx * 48u + 16u)));
                    sss_r = mul_legacy(asfloat(0x3a83126fu), p16.x);
                    sss_g = mul_legacy(asfloat(0x3a83126fu), p16.y);
                    sss_b = mul_legacy(asfloat(0x3a83126fu), p16.z);
                }
                if (0.0f < g9c0_w)
                {
                    mat_flags |= 16u;
                }
            }
            else
            {
                if ((mat_flags & 10u) == 10u)
                {
                    if (0.0f < g9c0_w)
                    {
                        mat_flags |= 16u;
                    }
                }
                else
                {
                    float tw_tmp = 0.0f;
                    if ((mat_flags & 0x8040u) != 0x8040u)
                    {
                        if ((mat_flags & 0x1000u) == 0u)
                        {
                            if ((mat_flags & 16u) == 0u)
                            {
                                if (((mat_flags & 0x4200u) == 0u) && ((mat_flags & 1u) == 0u))
                                {
                                    if ((mat_flags != 0u) && (0.0f < g9c0_w))
                                    {
                                        tw_tmp = g9c0_w;
                                        mat_flags |= 16u;
                                    }
                                }
                            }
                            else
                            {
                                if (mat_id == 27u)
                                {
                                    uint nib = (uint(mul_legacy(255.0f, g9c0_w)) >> 4u) & 15u;
                                    trans_w = mul_legacy(asfloat(0x3d888889u), float(nib));
                                }
                                tw_tmp = trans_w;
                            }
                        }
                        else
                        {
                            if (((mat_flags & 0x20000u) != 0u) && ((mat_flags & 16u) != 0u))
                            {
                                uint nib = (uint(mul_legacy(255.0f, g9c0_w)) >> 4u) & 15u;
                                tw_tmp = mul_legacy(asfloat(0x3d888889u), float(nib));
                            }
                        }
                    }
                    trans_w = tw_tmp;
                }
                sss_b = 0.0f;
                sss_idx = 0u;
                sss_g = 0.0f;
                sss_r = 0.0f;
            }
        }
        else
        {
            uint bit_idx = uint(mad(b60_44.x, float(gy), float(gx)));
            uint bit_word = asuint(buf_f4(table_a, 0x180u)[min(bit_idx >> 5u, MAX_ELEMENT)].x);
            uint bit_hit = (1u << (bit_idx & 31u)) & bit_word;
            float alt_ao;

            if ((mat_flags & 0x2000u) == 0u)
            {
                if ((mat_flags & 0x0400u) == 0u)
                {
                    sss_b = 0.0f;
                    sss_idx = 0u;
                    sss_g = 0.0f;
                    sss_r = 0.0f;
                    alt_ao = 1.0f - g9c0_w;
                }
                else
                {
                    uint s7_idx = buf_a3e0.Load(raw_addr(sh_a3e0, 0x5dcu));
                    bool z_bit3 = ((uint(mul_legacy(255.0f, ge20.y)) & 8u) == 0u);
                    mat_flags |= 1u;
                    ao_fac = 1.0f - g9c0_w;
                    alt_ao = ao_fac;
                    sss_idx = s7_idx;
                    float3 p_s7 = asfloat(buf_a660.Load3(raw_addr(sh_a660, s7_idx * 48u + 16u)));
                    float f_sc = mul_legacy(asfloat(0x3a83126fu), 1.0f - (z_bit3 ? ge20.z : 0.0f));
                    sss_r = mul_legacy(p_s7.x, f_sc);
                    sss_g = mul_legacy(p_s7.y, f_sc);
                    sss_b = mul_legacy(p_s7.z, f_sc);
                }
                trans_w = 0.0f;
            }
            else
            {
                trans_w = sss_b;
                mat_flags |= 16u;
                sss_idx = uint(mul_legacy(255.0f, ge20.x)) & 0x7fu;
                ao_fac = 1.0f - g9c0_w;
                alt_ao = ao_fac;
                float3 p_19 = asfloat(buf_a660.Load3(raw_addr(sh_a660, sss_idx * 48u + 16u)));
                sss_b = mul_legacy(asfloat(0x3a83126fu), p_19.z);
                sss_g = mul_legacy(asfloat(0x3a83126fu), p_19.y);
                sss_r = mul_legacy(asfloat(0x3a83126fu), p_19.x);
            }

            float sel_ao = (((mat_flags >> 10u) & 1u) == 1u) ? alt_ao : ao_fac;
            ao_fac = (((mat_flags & 0x0400u) | bit_hit) == 0u) ? ao_fac : sel_ao;
        }
    }

    // 0x0ae0..0x0d00: view direction, world position, and SSS transmission profile weights.
    float ray_inv = rsqrt(mad(ray_z, ray_z, mad(ray_x, ray_x, mul_legacy(ray_y, ray_y))));
    float view_x = mul_legacy(ray_inv, ray_x);
    float view_y = mul_legacy(ray_inv, ray_y);
    float view_z = mul_legacy(ray_inv, ray_z);

    uint cb_b220_e = table_entry(table_b, 0x220u);
    ByteAddressBuffer cb_b220 = cbv_view(cb_b220_e);
    uint base_b220 = cbv_base(cb_b220_e);
    float3 cam_origin = asfloat(cb_b220.Load3(min(base_b220 + 0xc0u, MAX_BYTE)));
    precise float world_x = pos_x - cam_origin.x;
    precise float world_y = pos_y - cam_origin.y;
    precise float world_z = pos_z - cam_origin.z;

    bool bit10_eq1 = (((mat_flags >> 10u) & 1u) == 1u);
    float3 trans_rgb = float3(0.0f, 0.0f, 0.0f);

    if ((mat_flags & 32u) == 0u)
    {
        if (((mat_flags & 0x80u) == 0u) && (((mat_flags >> 4u) & 1u) == 1u))
        {
            float tw_ao = saturate(mul_legacy(ao_fac, trans_w));
            float e_denom = mul_legacy(asfloat(0x3e4ccccdu), tw_ao);
            float t_val = 0.0f;
            if (0.0f < e_denom)
            {
                precise float rcp_e = 1.0f / max(asfloat(0x38d1b717u), e_denom);
                float tw2 = saturate(tw_ao + tw_ao);
                float poly = mad(mul_legacy(tw2, tw2), asfloat(0x3dbb208eu), asfloat(0xbdc4f9d9u));
                float ex = exp2(mul_legacy(rcp_e, poly));
                t_val = mul_legacy(mul_legacy(0.25f, ex), mad(ex, ex, 3.0f));
            }
            trans_rgb = float3(t_val, t_val, t_val);
            trans_w = tw_ao;
        }
    }
    else
    {
        if ((0.0f < sss_r) || (0.0f < sss_g) || (0.0f < sss_b))
        {
            float3 p36 = asfloat(buf_a660.Load3(raw_addr(sh_a660, sss_idx * 48u + 36u)));
            precise float one_m_tw = 1.0f - trans_w;
            precise float r_inv = 1.0f / max(asfloat(0x38d1b717u), sss_r);
            precise float g_inv = 1.0f / max(asfloat(0x38d1b717u), sss_g);
            precise float b_inv = 1.0f / max(asfloat(0x38d1b717u), sss_b);
            float pw = exp2(mul_legacy(p36.x, log2(one_m_tw)));
            float numer = mul_legacy(asfloat(0xbef6384fu), mad(p36.z - p36.y, pw, p36.y));

            float er = exp2(mul_legacy(numer, r_inv));
            float eg = exp2(mul_legacy(numer, g_inv));
            float eb = exp2(mul_legacy(b_inv, numer));

            trans_rgb.x = mul_legacy(mul_legacy(0.25f, er), mad(er, er, 3.0f));
            trans_rgb.y = mul_legacy(mul_legacy(0.25f, eg), mad(eg, eg, 3.0f));
            trans_rgb.z = mul_legacy(mul_legacy(0.25f, eb), mad(eb, eb, 3.0f));
        }
    }

    // 0x0d04..0x1040: octahedral G-buffer normal + terrain/sky height occlusion tint.
    uint sh_a380;
    ByteAddressBuffer buf_a380 = raw_view(table_entry(table_a, 0x380u), sh_a380);

    bool use_mask_flags = (1.0f > ao_fac) && bit10_eq1;
    uint eff_flags = use_mask_flags ? (mat_flags & 0x0007f7ffu) : mat_flags;
    uint g740_3 = g740_y & 7u;
    uint g740_2 = g740_y & 3u;

    float2 a3e0_6ec = asfloat(buf_a3e0.Load2(raw_addr(sh_a3e0, 0x6ecu)));
    float a3e0_6d0 = asfloat(buf_a3e0.Load(raw_addr(sh_a3e0, 0x6d0u)));
    float3 a3e0_6dc = asfloat(buf_a3e0.Load3(raw_addr(sh_a3e0, 0x6dcu)));

    float4 a380_798 = asfloat(buf_a380.Load4(raw_addr(sh_a380, 0x798u)));
    float3 a380_7a8 = asfloat(buf_a380.Load3(raw_addr(sh_a380, 0x7a8u)));
    float3 a380_7b4 = asfloat(buf_a380.Load3(raw_addr(sh_a380, 0x7b4u)));
    float a380_7c4 = asfloat(buf_a380.Load(raw_addr(sh_a380, 0x7c4u)));

    float4 b_a0 = tex_f2d(table_b, 0x0a0u).Load(int3(int2(px), 0));

    float2 hm_uv = float2(
        mad(a3e0_6dc.y, world_x, a3e0_6ec.x),
        mad(a3e0_6dc.z, world_y, a3e0_6ec.y));
    float hm_680 = tex_f2d(table_a, 0x680u).SampleLevel(samp0, hm_uv, 0.0f).x;
    float hm_d60 = tex_f2d(table_a, 0xd60u).SampleLevel(samp0, hm_uv, 0.0f).x;

    precise float inv_798z = 1.0f / a380_798.z;
    uint abs_inv_798z = asuint(inv_798z) & 0x7fffffffu;
    float safe_inv_798z = (abs_inv_798z == 0x7f800000u) ? inv_798z : asfloat(abs_inv_798z);

    float fade_z = max_zero((1.0f - f_bit3) - saturate(mad(lin_z, a380_798.x, a380_798.y)));
    float3 sky_c = mad(a380_7b4 - a380_7a8, fade_z, a380_7a8);

    uint nb0 = uint(mul_legacy(255.0f, b_a0.x));
    uint nb1 = uint(mul_legacy(255.0f, b_a0.y));
    uint nb2 = uint(mul_legacy(255.0f, b_a0.z));
    uint nb3 = uint(mul_legacy(255.0f, b_a0.w)) & 0x7fu;
    uint n24 = (nb2 << 16u) | (nb1 << 8u) | nb0;

    float oct_nx = mad(asfloat(0x3a000801u), float(n24 & 0xfffu), -1.0f);
    float oct_ny = mad(asfloat(0x3a000801u), float((n24 >> 12u) & 0xfffu), -1.0f);
    float oct_nz = (1.0f - abs(oct_nx)) - abs(oct_ny);
    float oct_fold = saturate(-oct_nz);
    float ox_u = ((0.0f <= oct_nx) ? -oct_fold : oct_fold) + oct_nx;
    float oy_u = ((0.0f <= oct_ny) ? -oct_fold : oct_fold) + oct_ny;
    float on_inv = rsqrt(mad(oct_nz, oct_nz, mad(ox_u, ox_u, mul_legacy(oy_u, oy_u))));
    float3 surf_n = float3(
        mul_legacy(on_inv, oct_nz),
        mul_legacy(oy_u, on_inv),
        mul_legacy(ox_u, on_inv)); // (z, y, x) matching (v9, v10, v11)

    float rough_val = mul_legacy(asfloat(0x3c010204u), float(nb3));
    float rough_sq = max(asfloat(0x3a83126fu), mul_legacy(rough_val, rough_val));

    float hm_h = mad(-(a3e0_6dc.x - a3e0_6d0), hm_680, world_z - a3e0_6d0);
    float hm_occ = saturate(mul_legacy(safe_inv_798z, mad(-a380_798.z, hm_d60, hm_h - a380_7c4)));
    float hm_w = saturate(mul_legacy(hm_d60, a380_798.w));

    float3 tint_occ = float3(
        mad(mad(1.0f - sky_c.x, hm_occ, -1.0f + sky_c.x), hm_w, 1.0f),
        mad(mad(1.0f - sky_c.y, hm_occ, -1.0f + sky_c.y), hm_w, 1.0f),
        mad(mad(1.0f - sky_c.z, hm_occ, -1.0f + sky_c.z), hm_w, 1.0f));

    bool do_trans = !((g740_3 == 4u)
                   || ((eff_flags & 0x00002c00u) != 0u)
                   || ((eff_flags & 0x00040018u) == 0u)
                   || (g740_2 != 1u));

    float3 trans_atten = float3(0.0f, 0.0f, 0.0f);
    uint spec_mode = 0u;
    if (do_trans)
    {
        trans_atten = float3(
            mul_legacy(asfloat(0x3f747643u), trans_rgb.x),
            mul_legacy(asfloat(0x3f747643u), trans_rgb.y),
            mul_legacy(asfloat(0x3f747643u), trans_rgb.z));
        bool m_ok = true;
        if (g740_3 != 3u)
        {
            m_ok = ((((eff_flags >> 4u) & 1u) == 1u) && (0.0f < rough_sq));
        }
        spec_mode = m_ok ? 1u : 0u;
    }

    // 0x1044..0x1cf4: blue-noise jittered probe-grid lookup & 4-slot reservoir sampling.
    uint2 b240_28 = cb_b240.Load2(min(base_b240 + 0x28u, MAX_BYTE));
    uint2 grid_wh = buf_a380.Load2(raw_addr(sh_a380, 0x704u));
    uint grid_slices = buf_a380.Load(raw_addr(sh_a380, 0x70cu));
    float jitter_rad = asfloat(cb_b240.Load(min(base_b240 + 0x68u, MAX_BYTE)));

    uint bn_idx = ((px_y << 7u) & 0x3f80u) | ((tile_word + sub_x) & 0x7fu) | ((b240_28.x << 14u) & 0x1c000u);
    uint bn_word = asuint(buf_f4(table_a, 0x600u)[min(bn_idx, MAX_ELEMENT)].x);

    float bn_x = mad((0.5f + float(bn_word & 0xffu)) * asfloat(0x3b800000u), 2.0f, -1.0f);
    float bn_y = mad((0.5f + float((bn_word >> 8u) & 0xffu)) * asfloat(0x3b800000u), 2.0f, -1.0f);
    uint rng_seed = asuint((0.5f + float((bn_word >> 16u) & 0xffu)) * asfloat(0x3b800000u));

    float scale_f = float(grid_slices);
    float jx = jitter_rad * bn_x;
    float jy = jitter_rad * bn_y;

    uint j_gx = uint(mad(scale_f, jy, f_gy));
    uint j_gy = uint(mad(scale_f, jx, f_gx));
    float j_ndc_y = mad(-two_inv_h, 0.5f + float(j_gx), 1.0f);
    float j_ndc_x = mad(two_inv_w, 0.5f + float(j_gy), -1.0f);

    float j_rx = mad(b60_08.z, j_ndc_x, mad(b60_08.w, j_ndc_y, b60_18.x));
    float j_ry = mad(b60_18.y, j_ndc_x, mad(b60_18.z, j_ndc_y, b60_18.w));
    float j_rz = mad(b60_28.x, j_ndc_x, mad(j_ndc_y, b60_28.y, b60_28.z));

    int3 j_coord = int3(int2(uint2(j_gy, j_gx)), 0);
    float j_raw_d = use_ac0
        ? tex_ac0.Load(j_coord).x
        : asfloat(asuint(tex_f2d(table_a, 0xbc0u).Load(j_coord).x) & 0x7fffffffu);

    precise float j_lin_z = mul_legacy(b60_08.x, 1.0f / (s17_p1 - j_raw_d));
    float j_pz = mul_legacy(j_lin_z, j_rz);
    float j_py = mul_legacy(j_lin_z, j_ry);
    float j_px = mul_legacy(j_lin_z, j_rx);

    float plane_d0 = mad(-pos_z, surf_n.x, -mad(pos_x, surf_n.z, mul_legacy(pos_y, surf_n.y)));
    float j_pdist = mad(j_px, surf_n.z, mad(j_py, surf_n.y, mad(j_pz, surf_n.x, plane_d0)));

    precise float inv_scale = 1.0f / scale_f;
    precise float inv_lin_z = 1.0f / lin_z;
    float rel_jp = mul_legacy(abs(j_pdist), inv_lin_z);
    float j_keep = mad(exp2(mul_legacy(asfloat(0xc61c4000u), mul_legacy(rel_jp, rel_jp))), 0.75f, 0.25f);

    float sub_x_f = mad(j_keep, jx, mul_legacy(f_gx, inv_scale));
    float sub_y_f = mad(j_keep, jy, mul_legacy(f_gy, inv_scale));
    float base_cx_f = -0.5f + sub_x_f;
    float base_cy_f = -0.5f + sub_y_f;

    uint sh_a460;
    ByteAddressBuffer buf_a460 = raw_view(table_entry(table_a, 0x460u), sh_a460);

    ReservoirState rs;
    rs.idx0 = 0xffffffffu;
    rs.idx1 = 0xffffffffu;
    rs.idx2 = 0xffffffffu;
    rs.idx3 = 0xffffffffu;
    rs.w0 = 0.0f;
    rs.w1 = 0.0f;
    rs.w2 = 0.0f;
    rs.w3 = 0.0f;
    rs.w_sum = 0.0f;
    rs.best_score = 0.0f;
    rs.best_idx = 0xffffffffu;
    rs.pick_idx = 0xffffffffu;

    int max_x = int(grid_wh.x) - 1;
    int max_y = int(grid_wh.y) - 1;
    uint grid_stride = grid_wh.x * grid_wh.y;
    float2 grid_wh_f = float2(float(grid_wh.x), float(grid_wh.y));
    float2 sub_pos = float2(sub_x_f, sub_y_f);
    float4 cam_r0 = float4(b60_18.x, 0.0f, b60_08.z, b60_08.w);
    float4 cam_r1 = float4(b60_18.w, 0.0f, b60_18.y, b60_18.z);

    if (max_probes >= 1)
    {
        float fy_off = (0.5f - sub_y_f) + floor(sub_y_f);
        float fx_off = (0.5f - sub_x_f) + floor(sub_x_f);

        [loop]
        for (uint pass_idx = 0u; pass_idx < 6u; ++pass_idx)
        {
            uint cell_base;
            if (pass_idx < 4u)
            {
                int ox = int(pass_idx >> 1u);
                int oy = int(pass_idx & 1u);
                int cy = clamp(int(base_cy_f) + oy, 0, max_y);
                int cx = clamp(int(base_cx_f) + ox, 0, max_x);
                cell_base = uint(cy) * grid_wh.x + uint(cx);
            }
            else if (pass_idx == 4u)
            {
                if (0.0f != rs.w_sum)
                {
                    break;
                }
                int cy0 = clamp(int(sub_y_f), 0, max_y);
                int cx_step = int(sub_x_f) + ((0.0f > fx_off) ? -1 : 0) + ((0.0f < fx_off) ? 1 : 0);
                int cx1 = clamp(cx_step, 0, max_x);
                cell_base = uint(cy0) * grid_wh.x + uint(cx1);
            }
            else
            {
                if (0.0f != rs.w_sum)
                {
                    break;
                }
                int cx0 = clamp(int(sub_x_f), 0, max_x);
                int cy_step = int(sub_y_f) + ((0.0f > fy_off) ? -1 : 0) + ((0.0f < fy_off) ? 1 : 0);
                int cy1 = clamp(cy_step, 0, max_y);
                cell_base = uint(cy1) * grid_wh.x + uint(cx0);
            }

            sample_probe_cell(
                buf_a460, sh_a460, max_probes, cell_base, grid_stride,
                grid_wh_f, b60_44.zw, sub_pos, cam_r0, cam_r1, b60_28,
                lin_z, surf_n, plane_d0, rng_seed, rs);
        }
    }

    bool no_reservoir = (0.0f == rs.w_sum);
    if (rs.pick_idx != 0xffffffffu)
    {
        rs.best_idx = rs.pick_idx;
    }

    // 0x1cf8..0x20c8: 5-tap bent-normal & ambient occlusion cone reconstruction (table 0 +0xc80).
    Texture2D<float4> tex_c80 = tex_f2d(table_a, 0xc80u);
    float3 bn_xp = mad(tex_c80.Load(int3(int2(uint2(px_x + 1u, px_y)), 0)).xyz, 2.0f, -1.0f);
    float3 bn_xn = mad(tex_c80.Load(int3(int2(uint2(px_x - 1u, px_y)), 0)).xyz, 2.0f, -1.0f);
    float3 bn_yp = mad(tex_c80.Load(int3(int2(uint2(px_x, px_y + 1u)), 0)).xyz, 2.0f, -1.0f);
    float3 bn_yn = mad(tex_c80.Load(int3(int2(uint2(px_x, px_y - 1u)), 0)).xyz, 2.0f, -1.0f);
    float3 bn_c  = mad(tex_c80.Load(int3(int2(px), 0)).xyz, 2.0f, -1.0f);

    float d_xp = (0.0f < mad(surf_n.x, bn_xp.z, mad(surf_n.z, bn_xp.x, mul_legacy(surf_n.y, bn_xp.y)))) ? 1.0f : 0.0f;
    float d_xn = (0.0f < mad(surf_n.x, bn_xn.z, mad(surf_n.z, bn_xn.x, mul_legacy(surf_n.y, bn_xn.y)))) ? 1.0f : 0.0f;
    float d_yp = (0.0f < mad(surf_n.x, bn_yp.z, mad(surf_n.z, bn_yp.x, mul_legacy(surf_n.y, bn_yp.y)))) ? 1.0f : 0.0f;
    float d_yn = (0.0f < mad(surf_n.x, bn_yn.z, mad(surf_n.z, bn_yn.x, mul_legacy(surf_n.y, bn_yn.y)))) ? 1.0f : 0.0f;

    float w_xp = mul_legacy(asfloat(0x3f4ccccdu), d_xp);
    float w_xn = mul_legacy(asfloat(0x3f4ccccdu), d_xn);
    float w_yp = mul_legacy(asfloat(0x3f4ccccdu), d_yp);
    float w_yn = mul_legacy(asfloat(0x3f4ccccdu), d_yn);

    float w_tot = mad(asfloat(0x3f4ccccdu), d_yn, mad(asfloat(0x3f4ccccdu), d_yp, mad(asfloat(0x3f4ccccdu), d_xn, mad(asfloat(0x3f4ccccdu), d_xp, 1.0f))));
    precise float inv_wtot = 1.0f / w_tot;

    float len_c  = sqrt(mad(bn_c.z,  bn_c.z,  mad(bn_c.x,  bn_c.x,  mul_legacy(bn_c.y,  bn_c.y))));
    float len_xp = sqrt(mad(bn_xp.z, bn_xp.z, mad(bn_xp.x, bn_xp.x, mul_legacy(bn_xp.y, bn_xp.y))));
    float len_xn = sqrt(mad(bn_xn.z, bn_xn.z, mad(bn_xn.x, bn_xn.x, mul_legacy(bn_xn.y, bn_xn.y))));
    float len_yp = sqrt(mad(bn_yp.z, bn_yp.z, mad(bn_yp.x, bn_yp.x, mul_legacy(bn_yp.y, bn_yp.y))));
    float len_yn = sqrt(mad(bn_yn.z, bn_yn.z, mad(bn_yn.x, bn_yn.x, mul_legacy(bn_yn.y, bn_yn.y))));

    float avg_y = mul_legacy(mad(w_yn, bn_yn.y, mad(w_yp, bn_yp.y, mad(w_xn, bn_xn.y, mad(w_xp, bn_xp.y, bn_c.y)))), inv_wtot);
    float avg_x = mul_legacy(mad(w_yn, bn_yn.x, mad(w_yp, bn_yp.x, mad(w_xn, bn_xn.x, mad(w_xp, bn_xp.x, bn_c.x)))), inv_wtot);
    float avg_z = mul_legacy(mad(w_yn, bn_yn.z, mad(w_yp, bn_yp.z, mad(w_xn, bn_xn.z, mad(w_xp, bn_xp.z, bn_c.z)))), inv_wtot);
    float avg_l = mul_legacy(mad(w_yn, len_yn,  mad(w_yp, len_yp,  mad(w_xn, len_xn,  mad(w_xp, len_xp,  len_c)))),  inv_wtot);

    float avg_inv = rsqrt(mad(avg_z, avg_z, mad(avg_x, avg_x, mul_legacy(avg_y, avg_y))));
    float cone_y = mul_legacy(mul_legacy(avg_l, avg_y), avg_inv);
    float cone_x = mul_legacy(mul_legacy(avg_l, avg_x), avg_inv);
    float cone_z = mul_legacy(mul_legacy(avg_l, avg_z), avg_inv);
    float cone_len = sqrt(mad(cone_z, cone_z, mad(cone_x, cone_x, mul_legacy(cone_y, cone_y))));

    float3 eval_n = surf_n; // (z, y, x) -> (v34, v38, v37)
    float cone_cos = -1.0f;

    if (1.0f > cone_len)
    {
        float b220_54 = asfloat(cb_b220.Load(min(base_b220 + 0x54u, MAX_BYTE)));
        float z_fac = saturate(mul_legacy(mul_legacy(b60_44.y, mul_legacy(asfloat(0x3d4ccccdu), b220_54)), inv_lin_z));
        float exp_hi = asfloat(cb_b240.Load(min(base_b240 + (bit3_set ? 0x0e4u : 0x1fcu), MAX_BYTE)));
        float2 b240_dc = asfloat(cb_b240.Load2(min(base_b240 + 0x0dcu, MAX_BYTE)));
        float pw_e = mad(exp_hi - b240_dc.y, z_fac, b240_dc.y);
        float cone_pow = exp2(mul_legacy(pw_e, log2(cone_len)));

        float blend_s = b240_dc.x;
        if (do_trans)
        {
            float b240_f8 = asfloat(cb_b240.Load(min(base_b240 + 0x0f8u, MAX_BYTE)));
            trans_w = saturate(trans_w + trans_w);
            blend_s = mad(b240_f8 - b240_dc.x, trans_w, b240_dc.x);
        }

        float cone_a = mad(blend_s, -1.0f + cone_pow, 1.0f);
        if (0.0f < cone_a)
        {
            precise float inv_cp = 1.0f / cone_pow;
            float ny_b = mad(mad(inv_cp, -cone_y, surf_n.y), cone_a, mul_legacy(cone_y, inv_cp));
            float nx_b = mad(mad(inv_cp, -cone_x, surf_n.z), cone_a, mul_legacy(cone_x, inv_cp));
            float nz_b = mad(mad(inv_cp, -cone_z, surf_n.x), cone_a, mul_legacy(cone_z, inv_cp));
            float nb_inv = rsqrt(mad(nz_b, nz_b, mad(ny_b, ny_b, mul_legacy(nx_b, nx_b))));
            eval_n.z = mul_legacy(nb_inv, nx_b);
            eval_n.y = mul_legacy(ny_b, nb_inv);
            eval_n.x = mul_legacy(nz_b, nb_inv);
        }
        cone_cos = saturate(1.0f - cone_a);
    }

    // 0x20cc..0x26cc: SH L2 zonal/directional basis & 4-probe SH evaluation.
    float c2 = mul_legacy(cone_cos, cone_cos);
    float one_m_c2 = mad(-cone_cos, cone_cos, 1.0f);
    float one_m_c3 = mad(-c2, cone_cos, 1.0f);
    float one_m_c4 = mad(-c2, c2, 1.0f);
    float zh2 = mad(3.0f, one_m_c4, -(one_m_c2 + one_m_c2));
    float zh1 = mul_legacy(asfloat(0x3efa2a1cu), one_m_c3);

    float sh_b0 = mul_legacy(asfloat(0x3f62dfc6u), one_m_c2);
    float sh_b1 = mul_legacy(mul_legacy(asfloat(0x40060a92u), eval_n.y), zh1);
    float sh_b2 = mul_legacy(mul_legacy(asfloat(0x40060a92u), eval_n.z), zh1);
    float sh_b3 = mul_legacy(mul_legacy(asfloat(0x40060a92u), eval_n.x), zh1);
    float sh_b4 = mul_legacy(mul_legacy(mul_legacy(asfloat(0x3f5bab7eu), eval_n.z), eval_n.x), zh2);
    float sh_b5 = mul_legacy(mul_legacy(asfloat(0x3edbab7eu), mad(eval_n.z, eval_n.z, -mul_legacy(eval_n.y, eval_n.y))), zh2);
    float sh_b6 = mul_legacy(mul_legacy(mul_legacy(asfloat(0x3f5bab7eu), eval_n.y), eval_n.x), zh2);
    float sh_b7 = mul_legacy(mul_legacy(mul_legacy(asfloat(0x3f5bab7eu), eval_n.z), eval_n.y), zh2);
    float sh_b8 = mul_legacy(mad(mul_legacy(eval_n.x, eval_n.x), asfloat(0x3f3e3d5eu), asfloat(0xbe7da728u)), zh2);

    uint sh_a420;
    ByteAddressBuffer buf_a420 = raw_view(table_entry(table_a, 0x420u), sh_a420);

    float sh_wsum = 0.0f;
    float3 sh_acc = float3(0.0f, 0.0f, 0.0f);
    float3 sh_fallback = float3(0.0f, 0.0f, 0.0f);

    [loop]
    for (uint s = 0u; s < 5u; ++s)
    {
        if (s < 4u)
        {
            float ws = (s < 2u) ? ((s == 0u) ? rs.w0 : rs.w1) : ((s == 2u) ? rs.w2 : rs.w3);
            uint pidx = (s < 2u) ? ((s == 0u) ? rs.idx0 : rs.idx1) : ((s == 2u) ? rs.idx2 : rs.idx3);
            if ((0.0f < ws) && (pidx != 0xffffffffu))
            {
                sh_wsum = ws + sh_wsum;
                float3 c = eval_sh_probe(buf_a420, sh_a420, pidx, sh_b0, sh_b1, sh_b2, sh_b3, sh_b4, sh_b5, sh_b6, sh_b7, sh_b8);
                float r_s = (1.0f < c.x) ? sqrt(c.x) : c.x;
                float g_s = (1.0f < c.y) ? sqrt(c.y) : c.y;
                float b_s = (1.0f < c.z) ? sqrt(c.z) : c.z;
                sh_acc.x = mad(r_s, ws, sh_acc.x);
                sh_acc.y = mad(g_s, ws, sh_acc.y);
                sh_acc.z = mad(b_s, ws, sh_acc.z);
            }
        }
        else
        {
            if (0.0f < sh_wsum)
            {
                break;
            }
            sh_fallback = eval_sh_probe(buf_a420, sh_a420, rs.best_idx, sh_b0, sh_b1, sh_b2, sh_b3, sh_b4, sh_b5, sh_b6, sh_b7, sh_b8);
        }
    }

    uint sh_a2e0;
    ByteAddressBuffer buf_a2e0 = raw_view(table_entry(table_a, 0x2e0u), sh_a2e0);
    float a2e0_0 = asfloat(buf_a2e0.Load(raw_addr(sh_a2e0, 0u)));

    float3 rad_rgb;
    if (0.0f < sh_wsum)
    {
        precise float inv_shw = 1.0f / sh_wsum;
        float rx = mul_legacy(sh_acc.x, inv_shw);
        float ry = mul_legacy(sh_acc.y, inv_shw);
        float rz = mul_legacy(sh_acc.z, inv_shw);
        rx = (1.0f < rx) ? mul_legacy(rx, rx) : rx;
        ry = (1.0f < ry) ? mul_legacy(ry, ry) : ry;
        rz = (1.0f < rz) ? mul_legacy(rz, rz) : rz;
        rad_rgb = float3(
            mul_legacy(a2e0_0, mul_legacy(asfloat(0x3ea2f983u), rx)),
            mul_legacy(a2e0_0, mul_legacy(asfloat(0x3ea2f983u), ry)),
            mul_legacy(a2e0_0, mul_legacy(asfloat(0x3ea2f983u), rz)));
    }
    else
    {
        rad_rgb = float3(
            mul_legacy(a2e0_0, mul_legacy(asfloat(0x3ea2f983u), sh_fallback.x)),
            mul_legacy(a2e0_0, mul_legacy(asfloat(0x3ea2f983u), sh_fallback.y)),
            mul_legacy(a2e0_0, mul_legacy(asfloat(0x3ea2f983u), sh_fallback.z)));
    }

    // 0x26d0..0x294c: subsurface R9G9B9E5 probe transmission accumulation (table 1 +0x080).
    if (do_trans)
    {
        Buffer<float4> buf_b80 = buf_f4(table_b, 0x080u);
        float e5_wsum = 0.0f;
        float3 e5_acc = float3(0.0f, 0.0f, 0.0f);

        [loop]
        for (uint s = 0u; s < 4u; ++s)
        {
            float ws = (s < 2u) ? ((s == 0u) ? rs.w0 : rs.w1) : ((s == 2u) ? rs.w2 : rs.w3);
            uint pidx = (s < 2u) ? ((s == 0u) ? rs.idx0 : rs.idx1) : ((s == 2u) ? rs.idx2 : rs.idx3);
            if (0.0f < ws)
            {
                uint pk = asuint(buf_b80[min(pidx, MAX_ELEMENT)].x);
                e5_wsum = ws + e5_wsum;
                int e = int((pk >> 27u) - 24u);
                float sc = mul_legacy(exp2(float(e)), ws);
                float pr = float(pk & 0x1ffu);
                float pg = float((pk >> 9u) & 0x1ffu);
                float pb = float((pk >> 18u) & 0x1ffu);
                e5_acc.x = (s == 0u) ? mul_legacy(sc, pr) : mad(sc, pr, e5_acc.x);
                e5_acc.y = (s == 0u) ? mul_legacy(sc, pg) : mad(sc, pg, e5_acc.y);
                e5_acc.z = (s == 0u) ? mul_legacy(sc, pb) : mad(sc, pb, e5_acc.z);
            }
        }

        float3 e5_rgb;
        if (0.0f < e5_wsum)
        {
            precise float inv_ew = 1.0f / e5_wsum;
            e5_rgb = float3(
                mul_legacy(e5_acc.x, inv_ew),
                mul_legacy(e5_acc.y, inv_ew),
                mul_legacy(e5_acc.z, inv_ew));
        }
        else
        {
            uint pk = asuint(buf_b80[min(rs.best_idx, MAX_ELEMENT)].x);
            int e = int((pk >> 27u) - 24u);
            float sc = exp2(float(e));
            e5_rgb = float3(
                mul_legacy(float(pk & 0x1ffu), sc),
                mul_legacy(float((pk >> 9u) & 0x1ffu), sc),
                mul_legacy(float((pk >> 18u) & 0x1ffu), sc));
        }

        rad_rgb.x = mad(a2e0_0, mul_legacy(e5_rgb.x, trans_atten.x), rad_rgb.x);
        rad_rgb.y = mad(a2e0_0, mul_legacy(e5_rgb.y, trans_atten.y), rad_rgb.y);
        rad_rgb.z = mad(a2e0_0, mul_legacy(e5_rgb.z, trans_atten.z), rad_rgb.z);
    }

    // 0x2950..0x2be8: distant ambient / sky irradiance map (table 0 +0xb80) & primary output store.
    float a380_744 = asfloat(buf_a380.Load(raw_addr(sh_a380, 0x744u)));
    float4 b240_1a0 = asfloat(cb_b240.Load4(min(base_b240 + 0x1a0u, MAX_BYTE)));
    float b240_1d8 = asfloat(cb_b240.Load(min(base_b240 + 0x1d8u, MAX_BYTE)));
    float3 a380_7e0 = asfloat(buf_a380.Load3(raw_addr(sh_a380, 0x7e0u)));

    float d_near = saturate(mad(lin_z, b240_1a0.x, b240_1a0.y));
    float d_far = saturate(mad(lin_z, b240_1a0.z, b240_1a0.w));
    float d_lerp = mad(b240_1d8, d_far - d_near, d_near);
    float d_bit3 = mul_legacy(d_lerp, f_bit3);

    rad_rgb.x = mad(a380_7e0.x, d_bit3, rad_rgb.x);
    rad_rgb.y = mad(a380_7e0.y, d_bit3, rad_rgb.y);
    rad_rgb.z = mad(a380_7e0.z, d_bit3, rad_rgb.z);

    if (!(a380_744 <= 0.0f))
    {
        float2 b240_1b0 = asfloat(cb_b240.Load2(min(base_b240 + 0x1b0u, MAX_BYTE)));
        float3 a3e0_4fc = asfloat(buf_a3e0.Load3(raw_addr(sh_a3e0, 0x4fcu)));
        float a380_74c = asfloat(buf_a380.Load(raw_addr(sh_a380, 0x74cu)));
        float af60_8ac = asfloat(cb_af60.Load(min(base_af60 + 0x8acu, MAX_BYTE)));
        float4 af60_8b0 = asfloat(cb_af60.Load4(min(base_af60 + 0x8b0u, MAX_BYTE)));

        precise float n_up_sub = asfloat(0x3dcccccd) - surf_n.x;
        float n_up_cl = saturate(n_up_sub);
        float h_norm = saturate(mad(world_z, b240_1b0.x, b240_1b0.y));
        float h_pow = exp2(mul_legacy(a380_74c, log2(h_norm)));

        float2 sky_uv = float2(
            mad(af60_8b0.z, world_x, af60_8b0.x),
            mad(af60_8b0.w, world_y, af60_8b0.y));
        float sky_lod = mul_legacy(af60_8ac, saturate(1.0f - h_pow));
        float3 sky_tex = tex_f2d(table_a, 0xb80u).SampleLevel(samp1, sky_uv, sky_lod).xyz;

        float4 af60_8d0 = asfloat(cb_af60.Load4(min(base_af60 + 0x8d0u, MAX_BYTE)));
        float3 af60_b44 = asfloat(cb_af60.Load3(min(base_af60 + 0xb44u, MAX_BYTE)));

        float sky_s = mul_legacy(a380_744, mul_legacy(d_lerp, cone_len));
        float up_w = mad(saturate(1.0f - n_up_sub), h_pow, n_up_cl);

        float3 sky_val = float3(
            mul_legacy(mul_legacy(a3e0_4fc.x, mad(sky_tex.x, sky_s, af60_b44.x)), up_w),
            mul_legacy(mul_legacy(a3e0_4fc.y, mad(sky_tex.y, sky_s, af60_b44.y)), up_w),
            mul_legacy(mul_legacy(a3e0_4fc.z, mad(sky_tex.z, sky_s, af60_b44.z)), up_w));

        float rad_falloff = 1.0f;
        if (af60_8d0.z != -1.0f)
        {
            precise float dx = world_x - af60_8d0.x;
            precise float dy = world_y - af60_8d0.y;
            float dist = sqrt(mad(dx, dx, mul_legacy(dy, dy)));
            precise float inv_1mw = 1.0f / (1.0f - af60_8d0.w);
            float t_f = saturate(mul_legacy(mad(af60_8d0.z, dist, -af60_8d0.w), inv_1mw));
            rad_falloff = mad(mul_legacy(t_f, t_f), mad_legacy(-2.0f, t_f, 3.0f), asfloat(0x38d1b717u));
        }

        rad_rgb.x = mad(sky_val.x, rad_falloff, rad_rgb.x);
        rad_rgb.y = mad(sky_val.y, rad_falloff, rad_rgb.y);
        rad_rgb.z = mad(sky_val.z, rad_falloff, rad_rgb.z);
    }

    float a2e0_4 = asfloat(buf_a2e0.Load(raw_addr(sh_a2e0, 0x04u)));
    float3 final_rgb = float3(
        mul_legacy(a2e0_4, mul_legacy(rad_rgb.x, tint_occ.x)),
        mul_legacy(a2e0_4, mul_legacy(rad_rgb.y, tint_occ.y)),
        mul_legacy(a2e0_4, mul_legacy(rad_rgb.z, tint_occ.z)));

    uint flag_2c = cb_b240.Load(min(base_b240 + 0x2cu, MAX_BYTE));
    if (flag_2c != 0u)
    {
        float r_c = fmed3_t(final_rgb.x, 0.0f, asfloat(0x477f8000u));
        float g_c = fmed3_t(final_rgb.y, 0.0f, asfloat(0x477f8000u));
        float b_c = fmed3_t(final_rgb.z, 0.0f, asfloat(0x477f8000u));
        float m_rg = fmax_t(max(asfloat(0x37800000u), r_c), g_c);
        float m_rgb = fmax_t(m_rg, b_c);
        uint exp_u = (asuint(m_rgb) + 0x07804000u) & 0x7f800000u;
        float bias_f = asfloat(exp_u);
        uint rm = asuint(bias_f + r_c) & 0x1ffu;
        uint gm = asuint(bias_f + g_c) << 9u;
        uint bm = (asuint(bias_f + b_c) << 18u) | ((exp_u << 4u) + 0x10000000u);
        float pk_f = asfloat(bm | gm | rm);
        RWTexture2D<float4> out_1e0 = rwtex_f2d(table_b, 0x1e0u);
        out_1e0[px] = float4(pk_f, pk_f, pk_f, pk_f);
    }
    else
    {
        RWTexture2D<float4> out_1c0 = rwtex_f2d(table_b, 0x1c0u);
        out_1c0[px] = float4(final_rgb, 0.0f);
    }

    // 0x2be8..0x3638: confidence / AO pack (B +0x160), specular probe reflections (B +0x180, B +0x1a0), & debug/reproj (B +0x200).
    float b240_80 = asfloat(cb_b240.Load(min(base_b240 + 0x80u, MAX_BYTE)));
    uint a5c0_y = asuint(buf_f4(table_a, 0x5c0u)[min(rs.best_idx, MAX_ELEMENT)].y);
    uint b100_y = tex_u2d(table_b, 0x100u).Load(int3(int2(px), 0)).y;

    float age_log = log2(mad(asfloat(0xbb808081u), float(a5c0_y), 1.0f));
    float cone_dot = mad(
        mul_legacy(eval_n.x, cone_len), surf_n.x,
        mad(mul_legacy(eval_n.z, cone_len), surf_n.z, mul_legacy(mul_legacy(eval_n.y, cone_len), surf_n.y)));
    float cone_vis = saturate(mul_legacy(asfloat(0x3f969696u), cone_dot));
    float age_exp = exp2(mul_legacy(b240_80, age_log));

    uint pk_160 = uint(mul_legacy(15.0f, age_exp))
                | (no_reservoir ? 0x80u : 0u)
                | (uint(mul_legacy(7.0f, cone_vis)) << 4u);
    RWTexture2D<float4> out_160 = rwtex_f2d(table_b, 0x160u);
    out_160[px] = float4(asfloat(pk_160), 0.0f, 0.0f, 0.0f);

    bool has_spec_180 = ((b100_y & 4u) != 0u);
    bool has_spec_1a0 = (((b100_y >> 3u) & 1u) == 1u);

    Texture2D<float4> tex_9e0 = tex_f2d(table_a, 0x9e0u);
    float2 atlas_inv_wh = asfloat(buf_a380.Load2(raw_addr(sh_a380, 0x714u)));
    float rough_scale = asfloat(cb_b240.Load(min(base_b240 + 0x104u, MAX_BYTE)));

    if (!has_spec_180)
    {
        RWTexture2D<float4> out_180 = rwtex_f2d(table_b, 0x180u);
        out_180[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
    else
    {
        float z_t = min(10.0f, mul_legacy(asfloat(0x3ca3d70au), lin_z));
        float ep = exp2(asfloat(0x3fb8aa3bu) * z_t);
        float en = exp2(mad(asfloat(0xbfb8aa3bu), z_t, 0.0f));
        precise float tanh_z = saturate((ep - en) * (1.0f / (ep + en)));
        float tanh_z2 = mul_legacy(tanh_z, tanh_z);

        float4 b140 = tex_f2d(table_b, 0x140u).Load(int3(int2(px), 0));
        uint sb0 = uint(mul_legacy(255.0f, b140.x));
        uint sb1 = uint(mul_legacy(255.0f, b140.y));
        uint sb2 = uint(mul_legacy(255.0f, b140.z));
        uint sn24 = (sb2 << 16u) | (sb1 << 8u) | sb0;

        float spec_r2 = max(asfloat(0x3a83126fu), mul_legacy(b140.w, b140.w));
        float sn_x = mad(asfloat(0x3a000801u), float(sn24 & 0xfffu), -1.0f);
        float sn_y = mad(asfloat(0x3a000801u), float((sn24 >> 12u) & 0xfffu), -1.0f);
        float sn_z = (1.0f - abs(sn_x)) - abs(sn_y);
        float sn_fold = saturate(-sn_z);
        float sox = ((0.0f <= sn_x) ? -sn_fold : sn_fold) + sn_x;
        float soy = ((0.0f <= sn_y) ? -sn_fold : sn_fold) + sn_y;
        float sn_inv = rsqrt(mad(sn_z, sn_z, mad(sox, sox, mul_legacy(soy, soy))));
        float3 spec_n = float3(
            mul_legacy(soy, sn_inv),
            mul_legacy(sox, sn_inv),
            mul_legacy(sn_inv, sn_z)); // (y, x, z) -> (v15, v16, v23)

        float2 exp_cfg = asfloat(cb_b240.Load2(min(base_b240 + ((spec_mode == 0u) ? 0x0e8u : 0x0f0u), MAX_BYTE)));
        float vis_pow = exp2(mul_legacy(log2(saturate(cone_vis)), fmax_t(exp_cfg.x, mul_legacy(exp_cfg.y, tanh_z2))));

        float two_vn = 2.0f * mad(view_z, spec_n.z, mad(view_y, spec_n.x, mul_legacy(view_x, spec_n.y)));
        float3 refl_180 = float3(
            mad(spec_n.x, -two_vn, view_y),
            mad(spec_n.y, -two_vn, view_x),
            mad(spec_n.z, -two_vn, view_z));

        float3 s_180 = sample_octa_probe_atlas(tex_9e0, buf_a460, sh_a460, rs.best_idx, refl_180, spec_r2, rough_scale, atlas_inv_wh);
        RWTexture2D<float4> out_180 = rwtex_f2d(table_b, 0x180u);
        out_180[px] = float4(
            mul_legacy(s_180.x, vis_pow),
            mul_legacy(s_180.y, vis_pow),
            mul_legacy(s_180.z, vis_pow),
            0.0f);
    }

    if (has_spec_1a0)
    {
        float two_vn = 2.0f * mad(view_z, surf_n.x, mad(view_x, surf_n.z, mul_legacy(view_y, surf_n.y)));
        float3 refl_1a0 = float3(
            mad(-two_vn, surf_n.y, view_y),
            mad(-two_vn, surf_n.z, view_x),
            mad(-two_vn, surf_n.x, view_z));

        float3 s_1a0 = sample_octa_probe_atlas(tex_9e0, buf_a460, sh_a460, rs.best_idx, refl_1a0, rough_sq, rough_scale, atlas_inv_wh);
        RWTexture2D<float4> out_1a0 = rwtex_f2d(table_b, 0x1a0u);
        out_1a0[px] = float4(s_1a0, 0.0f);
    }

    if (((px_x | px_y) & 1u) == 0u)
    {
        uint2 best_rec = buf_a460.Load2(raw_addr(sh_a460, rs.best_idx * 12u));
        float af60_acc = asfloat(cb_af60.Load(min(base_af60 + 0xaccu, MAX_BYTE)));
        uint b0_w = asuint(buf_f4(table_b, 0x000u)[min(rs.best_idx, MAX_ELEMENT)].x);

        precise float inv_acc = 1.0f / af60_acc;
        float bx_ndc = mad(two_inv_w, 0.5f + float(best_rec.x & 0x1fffu), -1.0f);
        float by_ndc = mad(-two_inv_h, 0.5f + float((best_rec.x >> 13u) & 0x1fffu), 1.0f);
        float bz_ray = mad(b60_28.x, bx_ndc, mad(by_ndc, b60_28.y, b60_28.z));
        float bz_diff = mad(af60_acc, saturate(mul_legacy(asfloat(0x3c820821u), float(b0_w & 63u))), mad(-bz_ray, asfloat(best_rec.y), pos_z));

        float c_g = mul_legacy(31.0f, saturate(mul_legacy(asfloat(0x3d042108u), float((b0_w >> 6u) & 31u))));
        float c_b = mul_legacy(31.0f, saturate(mul_legacy(asfloat(0x3d042108u), float((b0_w >> 11u) & 31u))));
        float c_r = mul_legacy(63.0f, saturate(mul_legacy(bz_diff, inv_acc)));

        uint pk_200 = (uint(c_g) << 6u) | uint(c_r) | (uint(c_b) << 11u);
        float pk_200_f = asfloat(pk_200);
        RWTexture2D<float4> out_200 = rwtex_f2d(table_b, 0x200u);
        out_200[uint2(gx >> 1u, gy >> 1u)] = float4(pk_200_f, pk_200_f, pk_200_f, pk_200_f);
    }
}
