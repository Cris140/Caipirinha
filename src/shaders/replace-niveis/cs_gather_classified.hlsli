// Not exact: no `precise`, so the host may fuse or reorder the
// arithmetic (the volumetric fog, clouds and haze may differ in the last bits; noise or banding in
// fog would show it). Kept out of `shaders/replace` (its own folder, compiled by hand; README.md
// beside it): used only from a replacement folder that has its .dxil files.
//
// cs_gather_classified.hlsli: unified, bit-exact parameterized HLSL template for all 32
// CS_Gather_Classified_0..31_255b235d_Wrapped compute shaders (CLASS_ID = 0..31).
//
// Classification bits (CLASS_ID = 0..31):
//   BIT0 (+1) : Clustered local fog volumes (table A +160 typed buffer, +1728 2D Z-max, +1856 3D cluster mask).
//   BIT1 (+2) : Volumetric 3D clouds + sun self-shadowing + wind motion vectors (table A +832 3D map, +3104 3D amb; s0..s7).
//   BIT2 (+4) : High-altitude 2D cloud sheet + terrain-height shadow attenuation (table A +1024 2D map, +2880 2D height).
//   BIT3 (+8) : Dual-cubic height-dependent atmospheric haze layer (cb_vol +1056, +1072, +800, +896, +704, +608).
//   BIT4 (+16): Tile classification bucket offset only (tile_idx = (vol_hdr.y * vol_hdr.z) * CLASS_ID + tile_id).

#ifndef CAIPI_CS_GATHER_CLASSIFIED_HLSLI
#define CAIPI_CS_GATHER_CLASSIFIED_HLSLI

#ifndef CLASS_ID
#error "Define CLASS_ID (0..31) when compiling cs_gather_classified.hlsli"
#endif

#include "view_heap_layout.hlsli"

#define GATHER_BIT0 ((CLASS_ID & 1) != 0)
#define GATHER_BIT1 ((CLASS_ID & 2) != 0)
#define GATHER_BIT2 ((CLASS_ID & 4) != 0)
#define GATHER_BIT3 ((CLASS_ID & 8) != 0)

cbuffer UserData : register(b0, space0) { uint4 ud[2]; }; // ud[1].x = table A, .y = table B, .w = tile base

ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

SamplerState           g_samp_clamp_lin  : register(s0, space0); // (0x0092, 0x00c00000, 0x14500000, 0)
SamplerState           g_samp_clamp_tri  : register(s1, space0); // (0x0092, 0x00c00000, 0x18500000, 0)
#if GATHER_BIT1
SamplerState           g_samp_cld_vol    : register(s2, space0); // (0x0180, 0x00c00000, 0x14500000, 0)
SamplerState           g_samp_wrap_lin   : register(s3, space0); // (0x0000, 0x00c00000, 0x14500000, 0)
SamplerState           g_samp_wrap_tri   : register(s4, space0); // (0x0000, 0x00c00000, 0x18500000, 0)
SamplerState           g_samp_border_tri : register(s5, space0); // (0x01b6, 0x00c00000, 0x18500000, 0)
SamplerState           g_samp_clamp_pt   : register(s6, space0); // (0x0092, 0x00c00000, 0x14000000, 0)
SamplerComparisonState g_samp_shadow_cmp : register(s7, space0); // (0x3092, 0x00c00000, 0x18500000, 0)
#else
SamplerState           g_samp_wrap_lin   : register(s2, space0); // (0x0000, 0x00c00000, 0x14500000, 0)
SamplerState           g_samp_border_tri : register(s3, space0); // (0x01b6, 0x00c00000, 0x18500000, 0)
SamplerState           g_samp_wrap_tri   : register(s4, space0); // (0x0000, 0x00c00000, 0x18500000, 0)
SamplerState           g_samp_clamp_pt   : register(s5, space0); // (0x0092, 0x00c00000, 0x14000000, 0)
SamplerComparisonState g_samp_shadow_cmp : register(s6, space0); // (0x3092, 0x00c00000, 0x18500000, 0)
#endif

ByteAddressBuffer       heap_bab(uint i)    { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4>          heap_buf(uint i)    { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture1D<float4>       heap_tex1d(uint i)  { Texture1D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<float4>       heap_tex2d(uint i)  { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2D<uint4>        heap_tex2du(uint i) { Texture2D<uint4> r = ResourceDescriptorHeap[i]; return r; }
Texture2DArray<float4>  heap_tex2da(uint i) { Texture2DArray<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture3D<float4>       heap_tex3d(uint i)  { Texture3D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture3D<uint4>        heap_tex3du(uint i) { Texture3D<uint4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture2D<float4>     heap_rw2d(uint i)   { RWTexture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
RWTexture3D<float4>     heap_rw3d(uint i)   { RWTexture3D<float4> r = ResourceDescriptorHeap[i]; return r; }

uint table_word(uint base, uint off) { return g_tables.Load(min(((base + off) >> 5u) << 2u, 2147483584u)); }
uint table_slot(uint base, uint off) { return min(table_word(base, off), NULL_SLOT); }

ByteAddressBuffer open_cb(uint table_base, uint table_off, out uint byte_base)
{
    uint w = table_word(table_base, table_off);
    bool hi = (w >> 31u) != 0u;
    byte_base = min(hi ? (w << 4u) : 0u, 2147418112u);
    return heap_bab(min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT));
}

ByteAddressBuffer open_raw(uint table_base, uint table_off, out uint byte_base)
{
    uint w = table_word(table_base, table_off);
    bool hi = (w >> 31u) != 0u;
    uint shift = hi ? (w << 4u) : g_shifts.Load(min(w, 2097151u) << 2u);
    byte_base = min(shift, 2147418112u);
    return heap_bab(min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT));
}

float  ld1(ByteAddressBuffer b, uint base, uint off)  { return asfloat(b.Load(base + off)); }
uint   ld1u(ByteAddressBuffer b, uint base, uint off) { return b.Load(base + off); }
float2 ld2(ByteAddressBuffer b, uint base, uint off)  { return asfloat(b.Load2(base + off)); }
uint2  ld2u(ByteAddressBuffer b, uint base, uint off) { return b.Load2(base + off); }
float3 ld3(ByteAddressBuffer b, uint base, uint off)  { return asfloat(b.Load3(base + off)); }
uint3  ld3u(ByteAddressBuffer b, uint base, uint off) { return b.Load3(base + off); }
float4 ld4(ByteAddressBuffer b, uint base, uint off)  { return asfloat(b.Load4(base + off)); }

float f16_lo(uint w) { return f16tof32(w); }
float f16_hi(uint w) { return f16tof32(w >> 16u); }

float mul_legacy(float a, float b)
{
    return (min(abs(a), abs(b)) == 0.0f) ? 0.0f : (a * b);
}

float3 mul_legacy_s3(float s, float3 v)
{
    float as = abs(s);
    return float3(
        (min(as, abs(v.x)) == 0.0f) ? 0.0f : (s * v.x),
        (min(as, abs(v.y)) == 0.0f) ? 0.0f : (s * v.y),
        (min(as, abs(v.z)) == 0.0f) ? 0.0f : (s * v.z));
}

float3 mul_legacy_v3(float3 a, float3 b)
{
    return float3(mul_legacy(a.x, b.x), mul_legacy(a.y, b.y), mul_legacy(a.z, b.z));
}

float med3_f32(float x, float a, float b)
{
    return max(min(x, a), min(max(x, a), b));
}

float max_zero(float x)
{
    return (x > 0.0f) ? x : 0.0f;
}

// Exact match for v_cmp_class_f32(x, 0x204) ? abs(x) : x (-inf -> +inf flip; quiet/signaling NaN sign clear irrelevant).
float flip_neg_inf(float x)
{
    return (x == asfloat(0xff800000u)) ? asfloat(0x7f800000u) : x;
}

// Exact PC-relative constant table across all 32 binaries (28 data dwords + endpgm + s_code_end icache pad).
static const uint k_code_table_len[32] = {
    78u, 78u, 70u, 75u, 74u, 72u, 78u, 65u, 70u, 68u, 78u, 67u, 66u, 64u, 70u, 73u,
    78u, 76u, 70u, 75u, 74u, 72u, 78u, 65u, 70u, 68u, 78u, 67u, 66u, 64u, 70u, 73u
};

static const uint k_code_table[78] = {
    0x00000000u, 0x00000002u, 0x00000001u, 0x00000003u, 0x00000000u, 0x00000000u, 0x00000000u,
    0x3f000000u, 0x00000000u, 0x00000000u, 0x00000000u, 0x3f000000u, 0x00000000u, 0x00000000u,
    0x00000000u, 0x3f000000u, 0x3f000000u, 0x3f000000u, 0x00000000u, 0x3f000000u, 0x00000000u,
    0x3f000000u, 0x00000000u, 0x3f000000u, 0x3f000000u, 0x3f000000u, 0x3f000000u, 0x3f000000u,
    0x00000000u, 0x00000000u, 0x00000000u, 0xbf810000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u,
    0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u,
    0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u,
    0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u,
    0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u,
    0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u,
    0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u, 0xbf9f0000u,
    0xbf9f0000u
};

uint code_table_load_u32(int idx, uint byte_bias)
{
    uint elem = (((uint(idx) << 2u) + byte_bias) >> 2u);
    return k_code_table[min(elem, k_code_table_len[CLASS_ID] - 1u)];
}

float code_table_load_f32(int idx, uint byte_bias)
{
    return asfloat(code_table_load_u32(idx, byte_bias));
}

void ray_sphere_intersect(float3 o, float3 d, float r, float dd, float inv_2dd, bool dd_nonzero,
                          out float t_lo, out float t_hi, out bool hit)
{
    float b = 2.0f * dot(o, d);
    float c = dot(o, o) - (r * r);
    float disc = mad(b, b, -(c * (4.0f * dd)));
    hit = dd_nonzero && !(disc < 0.0f);
    float s = sqrt(disc);
    t_lo = mul_legacy(-b - s, inv_2dd);
    t_hi = mul_legacy(s - b, inv_2dd);
}

struct CsmSelect
{
    uint   cascade;
    float3 uvz;
    float  metric;
};

float csm_cascade_metric(float3 p, bool z_clamp)
{
    float m = max(abs(p.x), abs(p.y));
    float mz = max(0.0f, abs(p.z - 0.5f) - 0.400000006f) * 5.00000048f;
    return z_clamp ? max(mz, m) : m;
}

CsmSelect select_csm_cascade(
    float3 ls, ByteAddressBuffer cb_csm, uint csm_b,
    float thresh, bool z_clamp, bool csm0_en, bool need_c3_metric)
{
    uint   ci;
    float3 p_sel;
    float  m_sel;

    float3 p = mad(ld3(cb_csm, csm_b, 144u), ls, ld3(cb_csm, csm_b, 208u));
    float  m = csm_cascade_metric(p, z_clamp);
    if ((thresh > m) && csm0_en)
    {
        ci = 0u; p_sel = p; m_sel = m;
    }
    else
    {
        p = mad(ld3(cb_csm, csm_b, 160u), ls, ld3(cb_csm, csm_b, 224u));
        m = csm_cascade_metric(p, z_clamp);
        if (thresh > m)
        {
            ci = 1u; p_sel = p; m_sel = m;
        }
        else
        {
            p = mad(ld3(cb_csm, csm_b, 176u), ls, ld3(cb_csm, csm_b, 240u));
            m = csm_cascade_metric(p, z_clamp);
            if (thresh > m)
            {
                ci = 2u; p_sel = p; m_sel = m;
            }
            else
            {
                p = mad(ld3(cb_csm, csm_b, 192u), ls, ld3(cb_csm, csm_b, 256u));
                ci = 3u; p_sel = p; m_sel = need_c3_metric ? csm_cascade_metric(p, z_clamp) : 0.0f;
            }
        }
    }

    CsmSelect r;
    r.cascade = ci;
    r.uvz = float3(0.5f + p_sel.x, 0.25f * ((float(ci) + 0.5f) + p_sel.y), p_sel.z);
    r.metric = m_sel;
    return r;
}

#if GATHER_BIT1
float eval_cloud_type(
    ByteAddressBuffer cb_vol, uint vol_b, uint base_off,
    float cw_i, float cld_h, float2 n0, float2 n1, float2 n2,
    bool use_oct2, bool use_atten, float atten)
{
    float4 vol_2384 = ld4(cb_vol, vol_b, 2384u);
    float4 p0 = ld4(cb_vol, vol_b, base_off + 0u);
    float4 p1 = ld4(cb_vol, vol_b, base_off + 16u);
    float4 p2 = ld4(cb_vol, vol_b, base_off + 32u);
    float4 p3 = ld4(cb_vol, vol_b, base_off + 48u);
    float4 p4 = ld4(cb_vol, vol_b, base_off + 64u);

    float h_t = saturate(mad(cld_h, p2.w, p2.z));
    float w_x = mad(p1.x - p0.x, h_t, p0.x);
    float w_y = mad(p1.y - p0.y, h_t, p0.y);
    float w_w = mad(p1.w - p0.w, h_t, p0.w);

    float m0 = mad(p4.x, n0.y, mul_legacy(p3.x, n0.x));
    float m1 = mad(p4.y, n1.y, mul_legacy(p3.y, n1.x));
    float n_sum = mad(m0, w_x, mul_legacy(m1, w_y));
#ifndef CAIPI_FAST_FOG
    if (use_oct2)
    {
        float w_z = mad(p1.z - p0.z, h_t, p0.z);
        float m2 = mad(p4.z, n2.y, mul_legacy(p3.z, n2.x));
        n_sum = mad(m2, w_z, n_sum);
    }
#endif

    float base_c = mad(p4.w - p3.w, cw_i, p3.w);
    float env_w  = mul_legacy(w_w, saturate(mul_legacy(p2.x, cw_i)));
    float raw_d  = max_zero(mul_legacy(env_w, base_c + n_sum));

    float diff, scaled_d;
    if (use_atten)
    {
        diff     = mad(-raw_d, atten, cw_i);
        scaled_d = mul_legacy(atten, raw_d);
    }
    else
    {
        diff     = cw_i - raw_d;
        scaled_d = raw_d;
    }

    float edge_t = saturate(mad(abs(diff), vol_2384.y, vol_2384.x));
    float scl    = mad(vol_2384.w - vol_2384.z, edge_t, vol_2384.z);
    return max_zero(mul_legacy(scl, scaled_d));
}
#endif

[numthreads(8, 4, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    const uint table_a = ud[1].x;
    const uint table_b = ud[1].y;
    const uint tile_id = gid.x + ud[1].w;

    uint vol_b, cam_b, glo_b, proj_b, frox_b, atm_b;
    ByteAddressBuffer cb_vol  = open_cb(table_a, 3232u, vol_b);
    ByteAddressBuffer cb_cam  = open_raw(table_b, 64u, cam_b);
    ByteAddressBuffer cb_glo  = open_raw(table_a, 288u, glo_b);
    ByteAddressBuffer cb_proj = open_cb(table_b, 640u, proj_b);
    ByteAddressBuffer cb_frox = open_raw(table_a, 256u, frox_b);
    ByteAddressBuffer cb_atm  = open_cb(table_a, 3168u, atm_b);

    uint3 vol_hdr = ld3u(cb_vol, vol_b, 2412u);

    // Decode work tile -> 2D half-res pixel coordinate (px, py).
    uint tile_idx = min((vol_hdr.y * vol_hdr.z) * uint(CLASS_ID) + tile_id, 134217727u);
    uint packed_xy = asuint(heap_buf(table_slot(table_b, 32u)).Load(tile_idx).x);
    uint px = ((packed_xy << 3u) & 2040u) + gtid.x;
    uint py = (((packed_xy >> 8u) & 255u) << 2u) + gtid.y;

    Texture2D<float4> tex_depth_sub = heap_tex2d(table_slot(table_b, 160u));
    float2 center_ds = tex_depth_sub.Load(int3(px, py, 0)).xy;
    float center_depth = center_ds.y;

    bool is_froxel_owner;
    {
        uint bx = (px / 3u) * 3u;
        uint by = (py / 3u) * 3u;
        float max_d = 0.0f;
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 0u, by + 0u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 1u, by + 0u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 2u, by + 0u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 0u, by + 1u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 1u, by + 1u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 2u, by + 1u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 0u, by + 2u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 1u, by + 2u, 0)).y);
        max_d = max(max_d, tex_depth_sub.Load(int3(bx + 2u, by + 2u, 0)).y);
        is_froxel_owner = (center_depth == max_d);
    }

    // state_bits: px(12b) | py(12b) | frox_owner(b24) | split_valid(b25) | hit_split(b26) | stop_flag(b27)
    //             | above_gnd_vis(b28) | csm_hit(b29) | csm_attempted(b30)
    uint state_bits = (px & 4095u) | ((py & 4095u) << 12u) | (is_froxel_owner ? (1u << 24u) : 0u);

    uint sub_id = uint(center_ds.x);
    uint fx = (px << 1u) | ((sub_id == 1u || sub_id == 2u) ? 1u : 0u);
    uint fy = (py << 1u) | ((sub_id == 2u || sub_id == 3u) ? 1u : 0u);

    float2 inv_full_res = ld2(cb_vol, vol_b, 432u);
    float2 uv = float2((float(fx) + 0.5f) * inv_full_res.x, (float(fy) + 0.5f) * inv_full_res.y);

    float2 ndc = float2(mad(uv.x, 2.0f, -1.0f), mad(uv.y, -2.0f, 1.0f));
    float3 cam_col0 = ld3(cb_cam, cam_b, 16u);
    float3 cam_col1 = ld3(cb_cam, cam_b, 28u);
    float3 cam_col2 = ld3(cb_cam, cam_b, 40u);
    float3 rd = float3(
        mad(cam_col0.x, ndc.x, mad(ndc.y, cam_col0.y, cam_col0.z)),
        mad(cam_col1.x, ndc.x, mad(ndc.y, cam_col1.y, cam_col1.z)),
        mad(cam_col2.x, ndc.x, mad(ndc.y, cam_col2.y, cam_col2.z)));

    float2 cam_tile_scl = ld2(cb_cam, cam_b, 68u);
    uint2  mask_dim     = ld2u(cb_glo, glo_b, 900u);
    uint mx = min(mask_dim.x - 1u, uint(uv.x * cam_tile_scl.x));
    uint my_raw = uint(uv.y * cam_tile_scl.y);
    uint my = min(mask_dim.y - 1u, my_raw >> 4u);
    uint tile_mask = heap_tex2du(table_slot(table_a, 2272u)).Load(int3(mx, my, 0)).x;

    float ray_start = 0.0f;
    if ((tile_mask & (1u << (my_raw & 15u))) != 0u)
    {
        float4 g = heap_tex2d(table_slot(table_b, 128u)).GatherRed(g_samp_clamp_lin, uv);
        float gmin = min(min(g.x, g.y), min(g.z, g.w));
        if (gmin > 0.0f)
        {
            float2 cam_d = ld2(cb_cam, cam_b, 8u);
            ray_start = max(0.0f, mul_legacy(cam_d.x, 1.0f / ((cam_d.y + 1.0f) - gmin)));
        }
    }

    float3 cam_origin = ld3(cb_proj, proj_b, 192u);
    float  cam_far_56 = ld1(cb_cam, cam_b, 56u);
    float  rd_len2 = dot(rd, rd);
    float  ray_far;
    {
        float3 cam_neg  = -cam_origin;
        float4 frox_592 = ld4(cb_frox, frox_b, 592u);
        float3 vol_992  = ld3(cb_vol, vol_b, 992u);
        float3 vol_2324 = ld3(cb_vol, vol_b, 2324u);
        float4 atm_32   = ld4(cb_atm, atm_b, 32u);
        bool   rd_nz    = (rd_len2 != 0.0f);
        float  inv_2dd  = 1.0f / (rd_len2 + rd_len2);

        float t1_lo, t1_hi; bool hit1;
        ray_sphere_intersect(
            float3(cam_neg.x - frox_592.z, cam_neg.y - frox_592.w, cam_neg.z + vol_2324.y),
            rd, vol_992.y + vol_2324.y, rd_len2, inv_2dd, rd_nz, t1_lo, t1_hi, hit1);
        if (!hit1) { t1_lo = -1.0f; t1_hi = -1.0f; }

        float t2_lo_km, t2_hi_km; bool hit2;
        ray_sphere_intersect(
            float3(mul_legacy(0.00100000005f, cam_neg.x) - atm_32.y,
                   mul_legacy(0.00100000005f, cam_neg.y) - atm_32.z,
                   atm_32.x + (mul_legacy(0.00100000005f, cam_neg.z) - atm_32.w)),
            rd, atm_32.x, rd_len2, inv_2dd, rd_nz, t2_lo_km, t2_hi_km, hit2);
        float t2_hi = hit2 ? mul_legacy(1000.0f, t2_hi_km) : -1000.0f;
        float t2_lo = hit2 ? mul_legacy(1000.0f, t2_lo_km) : -1000.0f;

        if ((t2_lo > 0.0f) && (t2_hi > 0.0f) && (center_depth > cam_far_56))
            ray_far = min(center_depth, min(t2_lo, t2_hi));
        else
            ray_far = ((t1_lo > 0.0f) || (t1_hi > 0.0f)) ? min(center_depth, max(t1_lo, t1_hi)) : 0.0f;
    }

    uint dith_b;
    ByteAddressBuffer cb_dith = open_cb(table_a, 3200u, dith_b);
    float2 dith_res = ld2(cb_dith, dith_b, 8u);
    float  ray_end = min(ld1(cb_vol, vol_b, 2056u), ray_far);

    float bn_raw = heap_tex2da(table_slot(table_a, 2400u)).Load(int4(fx & 63u, fy & 63u, 0, 0)).x;
    int frame_phase = int(code_table_load_u32(int(ld1(cb_vol, vol_b, 1200u)), 0u));
    float jitter = frac(bn_raw + mul_legacy(0.25f, float(frame_phase)));
    jitter = (jitter >= 1.0f) ? 0.99999994f : jitter;

    uint occ_x = uint(mul_legacy(dith_res.x, uv.x));
    uint occ_y = uint(mul_legacy(dith_res.y, uv.y));
    float max_density_dist = heap_tex2d(table_slot(table_b, 192u)).Load(int3(occ_x, occ_y, 0)).x;

    float split_depth = asfloat(0xffffffffu);
    if ((vol_hdr.x & 512u) != 0u)
    {
        split_depth = heap_tex2d(table_slot(table_b, 256u)).Load(int3(px, py, 0)).x;
        if (asuint(split_depth) != 0xffffffffu)
            state_bits |= (1u << 25u);
    }

    float min_trans_cut = ld1(cb_vol, vol_b, 1048u);

    float3 acc_scatter = 0.0f;
    float3 acc_trans   = 1.0f;
    float3 spl_scatter = 0.0f;
    float3 spl_trans   = 1.0f;
    float  max_dens    = 0.0f;
    float  w_sum       = 0.0f;
    float  wt_sum      = 0.0f;
#if GATHER_BIT1
    float3 vel_sum     = 0.0f;
    float  vel_w_sum   = 0.0f;
#endif
    float  eff_depth   = ray_start;
    float  ray_t       = ray_start;
    uint   step_i      = 0u;

    if ((min_trans_cut < 1.0f) && (ray_start <= ray_end))
    {
        float3 rd_dir = mul_legacy_s3(rsqrt(rd_len2), rd);
        float3 sun_dir = ld3(cb_vol, vol_b, 1168u);

        float cos_th = clamp(mad(sun_dir.z, rd_dir.z, mad(sun_dir.x, rd_dir.x, mul_legacy(sun_dir.y, rd_dir.y))), -1.0f, 1.0f);
        float abs_c = abs(cos_th);
        float ac_poly = mad(abs_c, mad(abs_c, mad(abs_c, -0.0187292993f, 0.0742610022f), -0.212114394f), 1.57072878f);
        float ac_sr = sqrt(1.0f - abs_c);
        float ac_pos = ac_sr * ac_poly;
        float ac_neg = mad(-ac_sr, ac_poly, 3.14159274f);
        float ang_fwd = !(abs_c >= 0.0f) ? ac_neg : ac_pos;
        float ang_full = !((-0.0f) >= cos_th) ? ac_neg : ac_pos;

        uint phase_slot = table_slot(table_a, 1088u);
        float2 vol_1136 = ld2(cb_vol, vol_b, 1136u);
        float3 phase_tex = heap_tex2d(phase_slot).SampleLevel(
            g_samp_clamp_lin, float2((cos_th > 0.0f) ? 0.4375f : 0.5625f, saturate(mul_legacy(2.86478901f, ang_fwd))), 0.0f).xyz;
        float3 glory_rgb = mul_legacy_s3((cos_th > 0.0f) ? vol_1136.x : vol_1136.y, phase_tex);
        float phase_v = saturate(mul_legacy(1.9098593f, ang_full - 0.52359879f));

        float c2_p1 = mad(cos_th, cos_th, 1.0f);
        float neg_2c = -(cos_th + cos_th);
        float2 vol_2560_xy = ld2(cb_vol, vol_b, 2560u);
        float atm_g = ld1(cb_atm, atm_b, 108u);
        float gc2 = vol_2560_xy.x * vol_2560_xy.x;
        float ga2 = atm_g * atm_g;
        float phase_ray = mul_legacy(0.0596831031f, c2_p1);
        float phase_mie = mul_legacy(
            mul_legacy(mul_legacy(mul_legacy(0.119366206f, 1.0f - ga2), 1.0f / (2.0f + ga2)), c2_p1),
            1.0f / exp2(mul_legacy(1.5f, log2(mad(neg_2c, atm_g, 1.0f + ga2)))));
        float phase_cld = mul_legacy(vol_2560_xy.y,
            mul_legacy(0.0795774683f, mul_legacy(1.0f - gc2, 1.0f / exp2(mul_legacy(1.5f, log2(mad(vol_2560_xy.x, neg_2c, 1.0f + gc2)))))));

#if GATHER_BIT0
        float loc_z_min, loc_inv_z_rng;
        {
            float loc_z_tex = heap_tex2d(table_slot(table_a, 1728u)).Load(int3(occ_x, occ_y, 0)).y;
            float cam_52    = ld1(cb_cam, cam_b, 52u);
            float2 dith_16  = ld2(cb_dith, dith_b, 16u);
            float loc_z_max = med3_f32(loc_z_tex, cam_52, dith_16.y);
            loc_z_min     = dith_16.x;
            loc_inv_z_rng = 1.0f / (loc_z_max - dith_16.x);
        }
#endif

#if GATHER_BIT1
        // Jendersie & d'Eon analytic droplet-size Draine + HG cloud phase function.
        float phase_vol_cld;
        {
            float d_cld = ld1(cb_vol, vol_b, 2028u);
            float g_hg  = exp2(mul_legacy(-0.142908603f, 1.0f / (d_cld - 1.67154002f)));
            float g_dr  = exp2(-0.618820965f - mul_legacy(3.18372488f, 1.0f / (d_cld + 3.91029000f)));
            float a_dr  = exp2(5.22961092f - mul_legacy(11.9640970f, 1.0f / (d_cld + 5.52825022f)));
            float w_dr  = exp2(-0.960673332f - mul_legacy(0.864296913f, 1.0f / (d_cld - 0.641583025f)));

            float g_hg2 = g_hg * g_hg;
            float ph_hg = mul_legacy(mul_legacy(0.0795774683f, 1.0f - g_hg2),
                1.0f / exp2(mul_legacy(1.5f, log2(mad(neg_2c, g_hg, 1.0f + g_hg2)))));

            float g_dr2 = g_dr * g_dr;
            float dr_base = mul_legacy(mul_legacy(0.0795774683f, 1.0f - g_dr2),
                1.0f / exp2(mul_legacy(1.5f, log2(mad(neg_2c, g_dr, 1.0f + g_dr2)))));
            float dr_num  = mul_legacy(dr_base, mad(cos_th * cos_th, a_dr, 1.0f));
            float dr_den  = 1.0f + mul_legacy(1.0f + (g_dr2 + g_dr2), mul_legacy(0.333333343f, a_dr));
            phase_vol_cld = mad(w_dr, mad(dr_num, 1.0f / dr_den, -ph_hg), ph_hg);
        }
#endif

        uint csm_b;
        ByteAddressBuffer cb_csm = open_cb(table_b, 608u, csm_b);
        bool csm_enabled = (ld1u(cb_csm, csm_b, 60u) != 0u);
        float csm_ang_base = 1.0f, csm_ang_scale = 0.0f;
        if (csm_enabled)
        {
            uint view_b;
            ByteAddressBuffer cb_view = open_raw(table_b, 0u, view_b);
            float3 view_fwd = ld3(cb_view, view_b, 272u);
            float v_dot = mad(rd_dir.z, -view_fwd.z, mad(rd_dir.x, -view_fwd.x, mul_legacy(rd_dir.y, -view_fwd.y)));
            float ang_t = saturate(1.0f + mul_legacy(-0.318309873f, mad(mad(v_dot * v_dot, -0.698131025f, -0.872663975f), v_dot, 1.57079637f)));
            float max_s_m2 = ld1(cb_vol, vol_b, 2852u) - 2.0f;
            csm_ang_base  = mad(ang_t, max_s_m2, 2.0f);
            csm_ang_scale = mad(-ang_t, max_s_m2, -1.0f);
        }

        uint sl_ray3d  = table_slot(table_a, 2784u);
        uint sl_mie3d  = table_slot(table_a, 1280u);
        uint sl_scat3d = table_slot(table_a, 2560u);
        uint sl_ext3d  = table_slot(table_a, 2944u);
        uint sl_amb3d  = table_slot(table_a, 2656u);

        float step_bias = ld1(cb_vol, vol_b, 2324u);
        float step_dt = 0.100000001f;

        for (; step_i < 10000u; )
        {
            float dt = min(step_dt, max(0.00999999978f, ray_end - ray_t));
            float unjit_t  = mad(dt, jitter, ray_t);
            float sample_t = min(unjit_t, ray_end);
            float3 rel_p = mad(sample_t, rd, -cam_origin);

            // Phase 1: Cascaded Shadow Map sampling.
            float3 csm_val = 0.0f;
            state_bits = (state_bits & ~(7u << 28u)) | (1u << 28u);
            if (csm_enabled && (unjit_t < ld1(cb_vol, vol_b, 2568u)))
            {
                state_bits |= (1u << 30u);
                float3 csm_m0 = ld3(cb_csm, csm_b, 0u);
                float3 csm_m1 = ld3(cb_csm, csm_b, 16u);
                float3 csm_m2 = ld3(cb_csm, csm_b, 32u);
                float  border = ld1(cb_csm, csm_b, 376u);
                float  csm_thresh = 0.5f - (border + border);
                bool   csm_zclamp = (ld1u(cb_csm, csm_b, 452u) != 0u);
                bool   csm0_en = (ld1u(cb_glo, glo_b, 1324u) == 0x3f800000u);

                float dist_blend = saturate(mul_legacy(0.0714285746f, ray_t - 16.0f));
                float csm_n = max(1.0f, round(mad(csm_ang_scale, dist_blend, csm_ang_base)));
#ifdef CAIPI_FAST_FOG
                csm_n = min(csm_n, 2.0f);
#endif

                if (csm_n > 1.0f)
                {
                    float inv_n = 1.0f / csm_n;
                    float3 p0_w = mad(ray_t, rd, -cam_origin) + cam_origin;
                    float3 d_w  = dt * rd;
                    float3 ls0  = mad(csm_m2, p0_w.z, mad(csm_m1, p0_w.y, mul_legacy_s3(p0_w.x, csm_m0)));
                    float3 ls_d = mad(csm_m2, d_w.z,  mad(csm_m1, d_w.y,  mul_legacy_s3(d_w.x,  csm_m0)));

                    float3 ls_first = mad(mul_legacy(jitter, inv_n), ls_d, ls0);
                    CsmSelect s_first = select_csm_cascade(ls_first, cb_csm, csm_b, csm_thresh, csm_zclamp, csm0_en, true);

                    if (!(s_first.uvz.z < 0.0f) && !(s_first.uvz.z > 1.0f) && (abs(s_first.metric) <= 0.5f))
                    {
                        float3 tint = 1.0f;
                        {
                            float3 wp_mid = rel_p + cam_origin;
                            float3 ls_mid = mad(csm_m2, wp_mid.z, mad(csm_m1, wp_mid.y, mul_legacy_s3(wp_mid.x, csm_m0)));
                            CsmSelect mid_sel = select_csm_cascade(ls_mid, cb_csm, csm_b, csm_thresh, csm_zclamp, csm0_en, false);
                            if (heap_tex2d(table_slot(table_a, 1600u)).SampleLevel(g_samp_clamp_pt, mid_sel.uvz.xy, 0.0f).x < mid_sel.uvz.z)
                                tint = heap_tex2d(table_slot(table_a, 1344u)).SampleLevel(g_samp_clamp_lin, mid_sel.uvz.xy, 0.0f).xyz;
                        }

                        float3 ls_last = mad(mul_legacy((csm_n - 1.0f) + jitter, inv_n), ls_d, ls0);
                        CsmSelect s_last = select_csm_cascade(ls_last, cb_csm, csm_b, csm_thresh, csm_zclamp, csm0_en, false);

                        Texture2D<float4> tex_sh_cmp = heap_tex2d(table_slot(table_a, 640u));
                        float sh_sum = tex_sh_cmp.SampleCmpLevelZero(g_samp_shadow_cmp, s_first.uvz.xy, s_first.uvz.z);
                        float n_mid = csm_n - 1.0f;
                        if (n_mid > 1.0f)
                        {
                            float inv_mid = 1.0f / n_mid;
                            if (s_first.cascade == s_last.cascade)
                            {
                                float3 d_uvz = s_last.uvz - s_first.uvz;
                                for (uint ki = 1u; (ki <= 4096u) && (float(ki) < n_mid); ++ki)
                                {
                                    float3 u = mad(mul_legacy(float(ki), inv_mid), d_uvz, s_first.uvz);
                                    sh_sum += tex_sh_cmp.SampleCmpLevelZero(g_samp_shadow_cmp, u.xy, u.z);
                                }
                            }
                            else
                            {
                                float3 ls_span = mul_legacy_s3(mul_legacy(n_mid, inv_n), ls_d);
                                for (uint ki = 1u; (ki <= 4096u) && (float(ki) < n_mid); ++ki)
                                {
                                    float3 ls_k = mad(mul_legacy(float(ki), inv_mid), ls_span, ls_first);
                                    CsmSelect sk = select_csm_cascade(ls_k, cb_csm, csm_b, csm_thresh, csm_zclamp, csm0_en, false);
                                    sh_sum += tex_sh_cmp.SampleCmpLevelZero(g_samp_shadow_cmp, sk.uvz.xy, sk.uvz.z);
                                }
                            }
                        }
                        sh_sum += tex_sh_cmp.SampleCmpLevelZero(g_samp_shadow_cmp, s_last.uvz.xy, s_last.uvz.z);
                        csm_val = mul_legacy_s3(mul_legacy(sh_sum, inv_n), tint);
                        state_bits |= (1u << 29u);
                    }
                }
                else
                {
                    float3 wp_mid = rel_p + cam_origin;
                    float3 ls_mid = mad(csm_m2, wp_mid.z, mad(csm_m1, wp_mid.y, mul_legacy_s3(wp_mid.x, csm_m0)));
                    CsmSelect mid_sel = select_csm_cascade(ls_mid, cb_csm, csm_b, csm_thresh, csm_zclamp, csm0_en, true);
                    if (!(mid_sel.uvz.z < 0.0f) && !(mid_sel.uvz.z > 1.0f) && (abs(mid_sel.metric) <= 0.5f))
                    {
                        state_bits |= (1u << 29u);
                        float2 sh_rng = heap_tex2d(table_slot(table_a, 2144u)).SampleLevel(g_samp_clamp_pt, mid_sel.uvz.xy, 0.0f).xy;
                        if (mid_sel.uvz.z > sh_rng.y)
                        {
                            csm_val = 0.0f;
                        }
                        else
                        {
                            float3 tint = 1.0f;
                            if (heap_tex2d(table_slot(table_a, 1600u)).SampleLevel(g_samp_clamp_pt, mid_sel.uvz.xy, 0.0f).x < mid_sel.uvz.z)
                                tint = heap_tex2d(table_slot(table_a, 1344u)).SampleLevel(g_samp_clamp_lin, mid_sel.uvz.xy, 0.0f).xyz;
                            if (mid_sel.uvz.z < sh_rng.x)
                                csm_val = tint;
                            else
                                csm_val = mul_legacy_s3(heap_tex2d(table_slot(table_a, 640u)).SampleCmpLevelZero(g_samp_shadow_cmp, mid_sel.uvz.xy, mid_sel.uvz.z), tint);
                        }
                    }
                }
            }

            // Phase 2: Atmosphere, 3D fog, BIT1 volumetric clouds, ground fog, BIT3 haze, BIT2 sheet, BIT0 local volumes.
            float3 vol_992 = ld3(cb_vol, vol_b, 992u);
            float  planet_r_m = ld1(cb_vol, vol_b, 2328u);
            float2 frox_xy = ld2(cb_frox, frox_b, 600u);
            float  r_m = length(float3(rel_p.x - frox_xy.x, rel_p.y - frox_xy.y, rel_p.z + planet_r_m));
            float  alt_m = r_m - planet_r_m;
            float  cloud_h = saturate(mul_legacy(alt_m - vol_992.x, vol_992.z));

            float horizon_vis, vol_scale;
            {
                uint atm_b_loc;
                ByteAddressBuffer cb_atm_loc = open_cb(table_a, 3168u, atm_b_loc);
                float atm_r_km = ld1(cb_atm_loc, atm_b_loc, 32u);
                float3 p_km = float3(mul_legacy(0.00100000005f, rel_p.x), mul_legacy(0.00100000005f, rel_p.y), mad(0.00100000005f, rel_p.z, atm_r_km));
                float r_km = length(p_km);
                if ((atm_r_km + 0.0500000007f) >= r_km)
                {
                    float clamped_alt = med3_f32(r_km - atm_r_km, 0.0500000007f, ld1(cb_atm_loc, atm_b_loc, 80u) - atm_r_km);
                    p_km = mul_legacy_s3(atm_r_km + clamped_alt, mul_legacy_s3(1.0f / r_km, p_km));
                }
                float sun_proj = mad(sun_dir.z, p_km.z, mad(sun_dir.x, p_km.x, mul_legacy(sun_dir.y, p_km.y)));
                float3 perp = mad(-sun_proj, sun_dir, p_km);
                horizon_vis = max((sun_proj > 0.0f) ? 1.0f : 0.0f, saturate(length(perp) + (1.0f - atm_r_km)));

                float3 atm_180 = ld3(cb_atm_loc, atm_b_loc, 180u);
                float2 atm_192 = ld2(cb_atm_loc, atm_b_loc, 192u);
                float3 atm_224 = ld3(cb_atm_loc, atm_b_loc, 224u);
                float dist_u = saturate(mul_legacy(atm_224.x, sample_t));
                float gain_num = mul_legacy(atm_180.z, atm_180.y - dist_u);
                float gain_curve;
                if (atm_180.y > dist_u)
                    gain_curve = mul_legacy(mul_legacy(atm_180.y, dist_u), 1.0f / (gain_num + dist_u));
                else
                    gain_curve = mad(mul_legacy(1.0f - atm_180.y, dist_u - 1.0f), 1.0f / ((1.00000095f - dist_u) - gain_num), 1.0f);
                vol_scale = mul_legacy(
                    mul_legacy(9.99999975e-05f, mad(atm_180.x - 1.0f, saturate(gain_curve), 1.0f)),
                    mad(atm_192.y - atm_192.x, saturate(mad(r_m, atm_224.y, atm_224.z)), atm_192.x));
            }

            float3 uvw3d = float3(uv, sqrt(mul_legacy(ld1(cb_vol, vol_b, 2060u), sample_t)));
            float3 fog_rad;
            {
                float3 fog_in = mul_legacy_s3(phase_ray, heap_tex3d(sl_ray3d).SampleLevel(g_samp_clamp_tri, uvw3d, 0.0f).xyz);
                fog_in += mul_legacy_s3(phase_mie, heap_tex3d(sl_mie3d).SampleLevel(g_samp_clamp_tri, uvw3d, 0.0f).xyz);
                fog_in = mad(fog_in, horizon_vis, heap_tex3d(sl_amb3d).SampleLevel(g_samp_clamp_tri, uvw3d, 0.0f).xyz);
                fog_rad = mul_legacy_s3(vol_scale, mul_legacy_v3(ld3(cb_vol, vol_b, 2592u), fog_in));
            }
            float3 fog_s = mul_legacy_s3(vol_scale, heap_tex3d(sl_scat3d).SampleLevel(g_samp_clamp_tri, uvw3d, 0.0f).xyz);
            float3 fog_e = mul_legacy_s3(vol_scale, heap_tex3d(sl_ext3d).SampleLevel(g_samp_clamp_tri, uvw3d, 0.0f).xyz);
            float  fog_max_s = max(fog_s.x, max(fog_s.y, fog_s.z));

            float3 tot_ext     = fog_e;
            float3 tot_scat    = 0.0f;
            float3 comb_glory  = 0.0f;
            float2 comb_det    = 0.0f;
            float  comb_max_s  = 0.0f;
            float  fog_cld_max = fog_max_s;

#if GATHER_BIT1
            float  cld_dens    = 0.0f;
            float3 cld_scat    = 0.0f;
            float  cld_vel_w   = 0.0f;
            float3 cld_vel_vec = 0.0f;

            if ((cloud_h > 0.0f) && (cloud_h < ld1(cb_vol, vol_b, 2848u)))
            {
                float cld_uv_scl = ld1(cb_vol, vol_b, 1008u);
                float4 cld_map = heap_tex3d(table_slot(table_a, 832u)).SampleLevel(
                    g_samp_cld_vol, float3(mad(cld_uv_scl, rel_p.xy, 0.5f), cloud_h), 0.0f);

                if ((cld_map.x > 0.0f) || (cld_map.y > 0.0f) || (cld_map.z > 0.0f) || (cld_map.w > 0.0f))
                {
                    float world_dist = length(rel_p + cam_origin);
                    float h_ramp = saturate(mul_legacy(32.0f, cloud_h));
                    float4 cw = float4(
                        mul_legacy(h_ramp, cld_map.x),
                        mul_legacy(h_ramp, cld_map.y),
                        mul_legacy(h_ramp, cld_map.z),
                        mul_legacy(h_ramp, cld_map.w));

                    float3 vol_2624_xyz = ld3(cb_vol, vol_b, 2624u);
                    float cld_w_amp = saturate(mad(world_dist, vol_2624_xyz.x, vol_2624_xyz.y));
                    float2 cld_warp = 0.0f;
                    uint sl_768 = table_slot(table_a, 768u);
                    if (cld_w_amp > 0.0f)
                    {
                        float2 w_smp = heap_tex3d(sl_768).SampleLevel(
                            g_samp_wrap_lin, mad(vol_2624_xyz.z, rel_p, ld3(cb_vol, vol_b, 2016u)), 0.0f).xy;
                        float cw_sum = (cw.x + cw.y) + (cw.z + cw.w);
                        float4 vol_2608 = ld4(cb_vol, vol_b, 2608u);
                        float cw_dot = mad(vol_2608.z, cw.z, mad(vol_2608.w, cw.w, mad(vol_2608.x, cw.x, mul_legacy(vol_2608.y, cw.y))));
                        cld_w_amp = mul_legacy(mul_legacy(cw_dot, 1.0f / cw_sum), cld_w_amp);
                        cld_warp = float2(mul_legacy(w_smp.x - 0.5f, cld_w_amp), mul_legacy(w_smp.y - 0.5f, cld_w_amp));
                    }

                    float3 cwp = float3(rel_p.x + cld_warp.x, rel_p.y + cld_warp.y, rel_p.z + cld_warp.x);
                    float3 off0 = ld3(cb_vol, vol_b, 1968u);
                    float3 off1 = ld3(cb_vol, vol_b, 1984u);
                    float3 scl012 = ld3(cb_vol, vol_b, 2400u);

                    float2 n_oct1 = heap_tex3d(sl_768).SampleLevel(g_samp_wrap_tri, mad(scl012.y, cwp, off1), 0.0f).xy;
                    float2 n_oct0 = heap_tex3d(sl_768).SampleLevel(g_samp_wrap_tri, mad(scl012.x, cwp, off0), 0.0f).xy;
                    float2 n_oct2 = 0.5f;
#ifndef CAIPI_FAST_FOG
                    if (world_dist < abs(ld1(cb_vol, vol_b, 2052u)))
                    {
                        float3 off2 = ld3(cb_vol, vol_b, 2000u);
                        n_oct2 = heap_tex3d(sl_768).SampleLevel(g_samp_wrap_tri, mad(scl012.z, cwp, off2), 0.0f).xy;
                    }
#endif

                    n_oct0 = mad(n_oct0, 2.0f, -1.0f);
                    n_oct1 = mad(n_oct1, 2.0f, -1.0f);
                    n_oct2 = mad(n_oct2, 2.0f, -1.0f);

                    float d_acc = 0.0f;
                    if (cw.x > 0.0f) d_acc = eval_cloud_type(cb_vol, vol_b, 2976u, cw.x, cloud_h, n_oct0, n_oct1, n_oct2, true, false, 1.0f);
                    if (cw.y > 0.0f) d_acc = max(d_acc, eval_cloud_type(cb_vol, vol_b, 3088u, cw.y, cloud_h, n_oct0, n_oct1, n_oct2, true, false, 1.0f));
                    if (cw.z > 0.0f) d_acc = max(d_acc, eval_cloud_type(cb_vol, vol_b, 3200u, cw.z, cloud_h, n_oct0, n_oct1, n_oct2, true, false, 1.0f));
                    if (cw.w > 0.0f) d_acc = max(d_acc, eval_cloud_type(cb_vol, vol_b, 3312u, cw.w, cloud_h, n_oct0, n_oct1, n_oct2, true, false, 1.0f));
                    cld_dens = saturate(d_acc);
                }

                float3 cld_glory_k = ld3(cb_vol, vol_b, 656u);
                float3 cld_scat_k  = ld3(cb_vol, vol_b, 848u);
                float3 cld_ext_k   = ld3(cb_vol, vol_b, 944u);
                float3 cld_wind    = ld3(cb_vol, vol_b, 1952u);

                cld_scat = mul_legacy_s3(cld_dens, cld_scat_k);
                tot_ext  = mad(cld_ext_k, cld_dens, tot_ext);
                float cld_max_s = max(cld_scat.x, max(cld_scat.y, cld_scat.z));
                comb_glory  = mul_legacy_s3(cld_max_s, cld_glory_k);
                fog_cld_max += cld_max_s;

                cld_vel_w   = length(mul_legacy_s3(cld_max_s, cld_ext_k));
                cld_vel_vec = mul_legacy_s3(cld_vel_w, -cld_wind);
            }
#endif

            // Ground / low-altitude fog layer.
            if (rel_p.z < ld1(cb_glo, glo_b, 1756u))
            {
                float2 warp_p = ld2(cb_vol, vol_b, 2624u);
                float warp_amp = mul_legacy(ld1(cb_vol, vol_b, 1980u), saturate(mad(sample_t, warp_p.x, warp_p.y)));
                float2 warp_xy = 0.0f;
                if (warp_amp > 0.0f)
                {
                    float3 w_off = ld3(cb_vol, vol_b, 2032u);
                    float  w_scl = ld1(cb_vol, vol_b, 2648u);
                    float2 w_s = heap_tex3d(table_slot(table_a, 768u)).SampleLevel(g_samp_wrap_lin, mad(w_scl, rel_p, w_off), 0.0f).xy;
                    warp_xy = float2(mul_legacy(w_s.x - 0.5f, warp_amp), mul_legacy(w_s.y - 0.5f, warp_amp));
                }
                float3 wp = float3(rel_p.x + warp_xy.x, rel_p.y + warp_xy.y, rel_p.z + warp_xy.x);
                float2 hm_scl = ld2(cb_vol, vol_b, 528u);
                float2 hm_off = ld2(cb_vol, vol_b, 544u);
                float3 hm = heap_tex2d(table_slot(table_a, 800u)).SampleLevel(
                    g_samp_border_tri, float2(mad(hm_scl.x, wp.x, hm_off.x), mad(-hm_scl.y, wp.y, 1.0f - hm_off.y)), 0.0f).xyz;

                if (ray_t > cam_far_56)
                {
                    if ((hm.y > 0.0f) && (wp.z < hm.y))
                        state_bits |= (1u << 27u);
                    else
                        state_bits &= ~(1u << 27u);
                }
                if (rel_p.z < (hm.y - ld1(cb_vol, vol_b, 2864u)))
                    state_bits &= ~(1u << 28u);

                float gnd_dens = mul_legacy(saturate(mul_legacy(hm.x - wp.z, 1.0f / (ld1(cb_vol, vol_b, 2684u) + 1.00000001e-07f))), hm.z);
                if (gnd_dens > 0.0f)
                {
                    tot_scat    = mul_legacy_s3(gnd_dens, ld3(cb_vol, vol_b, 816u));
                    tot_ext     = mad(ld3(cb_vol, vol_b, 912u), gnd_dens, tot_ext);
                    comb_max_s  = max(tot_scat.x, max(tot_scat.y, tot_scat.z));
                    comb_glory  = mad(ld3(cb_vol, vol_b, 624u), comb_max_s, comb_glory);
                    float2 gdet = ld2(cb_vol, vol_b, 720u);
                    comb_det    = float2(mul_legacy(gdet.x, comb_max_s), mul_legacy(gdet.y, comb_max_s));
                }
            }

#if GATHER_BIT3
            // BIT3: Dual-cubic height-dependent atmospheric haze layer.
            {
                float3 vol_1056 = ld3(cb_vol, vol_b, 1056u);
                float3 vol_1072 = ld3(cb_vol, vol_b, 1072u);
                float h_t0 = saturate(1.0f + mul_legacy(-(alt_m - vol_1056.x), vol_1056.y));
                float h_t1 = saturate(1.0f + mul_legacy(-(alt_m - vol_1072.x), vol_1072.y));
                float haze_d = mad(vol_1072.z, mul_legacy(h_t1 * h_t1, h_t1), mul_legacy(vol_1056.z, mul_legacy(h_t0 * h_t0, h_t0)));

                float3 vol_800 = ld3(cb_vol, vol_b, 800u);
                float3 haze_s  = mul_legacy_s3(haze_d, vol_800);
                float  haze_max_s = max(haze_s.x, max(haze_s.y, haze_s.z));
                tot_ext    = mad(ld3(cb_vol, vol_b, 896u), haze_d, tot_ext);
                tot_scat   = mad(vol_800, haze_d, tot_scat);
                comb_max_s += haze_max_s;
                comb_det   = mad(ld2(cb_vol, vol_b, 704u), haze_max_s, comb_det);
                comb_glory = mad(ld3(cb_vol, vol_b, 608u), haze_max_s, comb_glory);
            }
#endif

#if GATHER_BIT2
            // BIT2: High-altitude 2D cloud sheet + height-field shadow boost.
            {
                float sheet_h = saturate(1.0f + mul_legacy(-alt_m, 1.0f / vol_992.x));
                float2 sh_drift = ld2(cb_vol, vol_b, 2120u);
                float  sh_scl   = ld1(cb_vol, vol_b, 1008u);
                float2 sh_xy    = mad(sh_drift, sheet_h, rel_p.xy);
                float  sh_cov   = heap_tex2d(table_slot(table_a, 1024u)).SampleLevel(
                    g_samp_wrap_lin, mad(sh_xy, sh_scl, 0.5f), 0.0f).x;

                float sheet_d = 0.0f, sheet_raw = 0.0f;
                if ((sh_cov < 0.0f) || (sh_cov > 0.0f))
                {
                    float3 sh_off = ld3(cb_vol, vol_b, 2128u);
                    float3 sh_uvw = float3(
                        mul_legacy(0.00200000009f, sh_xy.x + sh_off.x),
                        mul_legacy(0.00200000009f, sh_xy.y + sh_off.y),
                        mul_legacy(0.00100000005f, rel_p.z + sh_off.z));
                    float sh_n = saturate(4.0f * (heap_tex3d(table_slot(table_a, 1376u)).SampleLevel(g_samp_wrap_tri, sh_uvw, 0.0f).x - 0.75f));
                    float sh_top  = ld1(cb_vol, vol_b, 2108u) - 0.0500000007f;
                    float sh_fade = saturate(1.0f + mul_legacy(20.0f, -(cloud_h - sh_top)));
                    float sh_w    = mul_legacy(sh_fade, sh_cov);
                    float sh_amp  = ld1(cb_vol, vol_b, 2716u);
                    sheet_d   = max_zero(mad(sh_w, sh_amp, -sh_n));
                    sheet_raw = mul_legacy(sh_amp, sh_w);
                }

                float2 sh_det = ld2(cb_vol, vol_b, 736u);
                if (sheet_raw > 0.0f)
                {
                    float2 vol_2736 = ld2(cb_vol, vol_b, 2736u);
                    if (!(vol_2736.x <= 0.0f))
                    {
                        float2 b_uv = float2(
                            mad(ld1(cb_frox, frox_b, 148u), rel_p.x, ld1(cb_frox, frox_b, 160u)),
                            mad(ld1(cb_frox, frox_b, 152u), rel_p.y, ld1(cb_frox, frox_b, 164u)));
                        float b_edg = saturate(mul_legacy(-4.0f, (max(abs(b_uv.x - 0.5f), abs(b_uv.y - 0.5f)) - 0.5f)));
                        if (b_edg > 0.0f)
                        {
                            float dz = rel_p.z - heap_tex2d(table_slot(table_a, 2880u)).SampleLevel(g_samp_clamp_pt, b_uv, 0.0f).x;
                            if (dz > 0.0f)
                            {
                                float inv_neg = flip_neg_inf(1.0f / (-vol_2736.x));
                                float h_att   = saturate(mul_legacy(inv_neg, dz - vol_2736.x));
                                sheet_d = mad(vol_2736.y, mul_legacy(mul_legacy(b_edg, sheet_raw), h_att), sheet_d);
                                float det_m = mad(mul_legacy(-0.25f, b_edg), h_att, 1.25f);
                                sh_det = float2(mul_legacy(sh_det.x, det_m), mul_legacy(sh_det.y, det_m));
                            }
                        }
                    }
                }

                float3 sh_glory = ld3(cb_vol, vol_b, 640u);
                float3 sh_scat  = ld3(cb_vol, vol_b, 832u);
                float3 sh_ext   = ld3(cb_vol, vol_b, 928u);
                float2 sh_gl_f  = ld2(cb_vol, vol_b, 2636u);

                float3 sh_s = mul_legacy_s3(sheet_d, sh_scat);
                float  sh_max_s = max(sh_s.x, max(sh_s.y, sh_s.z));
                float  sh_gx_w  = mul_legacy(saturate(mad(sample_t, sh_gl_f.x, sh_gl_f.y)), sh_max_s);

                tot_scat   = mad(sh_scat, sheet_d, tot_scat);
                tot_ext    = mad(sh_ext,  sheet_d, tot_ext);
                comb_max_s += sh_max_s;
                comb_det   = mad(sh_det, sh_max_s, comb_det);
                comb_glory = float3(
                    mad(sh_glory.x, sh_gx_w,  comb_glory.x),
                    mad(sh_glory.y, sh_max_s, comb_glory.y),
                    mad(sh_glory.z, sh_max_s, comb_glory.z));
            }
#endif

            float2 vol_1152 = ld2(cb_vol, vol_b, 1152u);
            float4 vol_496  = ld4(cb_vol, vol_b, 496u);
            float4 vol_512  = ld4(cb_vol, vol_b, 512u);
            float total_d = comb_max_s + fog_cld_max;
            float occ_num = total_d;
            float g_acc   = mad(vol_1152.y, comb_max_s, mul_legacy(vol_1152.x, fog_max_s));
            float det_w   = mul_legacy(vol_512.w, comb_max_s);

#if GATHER_BIT0
            float loc_amb_blend = 0.0f;
            {
                float loc_z_norm = saturate(mul_legacy(sample_t - loc_z_min, loc_inv_z_rng));
                if (loc_z_norm < asfloat(0x3f800001u))
                {
                    uint z_base = uint(mul_legacy(32.0f, loc_z_norm)) * 6u;
                    Texture3D<uint4> tex_cluster3d = heap_tex3du(table_slot(table_a, 1856u));
                    uint summary = tex_cluster3d.Load(int4(occ_x, occ_y, z_base + 5u, 0)).x;
                    if (summary != 0u)
                    {
                        uint min_w = firstbitlow(summary);
                        uint max_w = min(firstbithigh(summary), 31u);
                        float3 world_p_loc = rel_p + cam_origin;
                        Buffer<float4> buf_loc = heap_buf(table_slot(table_a, 160u));

                        for (uint wi = min_w; wi <= max_w; ++wi)
                        {
                            uint wmask = tex_cluster3d.Load(int4(occ_x, occ_y, z_base + wi, 0)).x;
                            for (uint bi = 0u; (bi < 32u) && (wmask != 0u); ++bi)
                            {
                                uint bit_i = firstbitlow(wmask);
                                wmask ^= (1u << bit_i);
                                uint vol_idx = (wi << 5u) + bit_i;
                                uint vol_off = (vol_idx * 9u + 2u) << 4u;

                                float3 loc_sc_c = buf_loc.Load(min((vol_idx << 1u), 134217727u)).xyz;
                                float3 loc_ex_c = buf_loc.Load(min((vol_idx << 1u) | 1u, 134217727u)).xyz;

                                float3 vol_ctr = ld3(cb_dith, dith_b, vol_off + 0u);
                                uint   w3      = ld1u(cb_dith, dith_b, vol_off + 12u);
                                uint4  h1      = cb_dith.Load4(dith_b + vol_off + 16u);
                                float4 m_c0    = ld4(cb_dith, dith_b, vol_off + 80u);
                                float4 m_c1    = ld4(cb_dith, dith_b, vol_off + 96u);
                                float4 m_c2    = ld4(cb_dith, dith_b, vol_off + 112u);
                                float4 tap     = ld4(cb_dith, dith_b, vol_off + 128u);

                                float3 dv = world_p_loc - vol_ctr;
                                float lx = mad(m_c2.x, dv.z, mad(m_c1.x, dv.y, mul_legacy(m_c0.x, dv.x)));
                                float ly = mad(m_c2.y, dv.z, mad(m_c1.y, dv.y, mul_legacy(m_c0.y, dv.x)));
                                float lz = mad(m_c2.z, dv.z, mad(m_c1.z, dv.y, mul_legacy(m_c0.z, dv.x)));

                                float tap_z = ((tap.z < 0.0f) || (tap.z > 0.0f)) ? tap.z : 9.99999975e-05f;
                                float inv_2tz = 1.0f / (tap_z + tap_z);
                                float qb = mad(-tap.z, ly, mad(tap.y, lz, 1.0f));
                                float qdisc = mad(tap_z, mul_legacy(4.0f, ly), qb * qb);
                                float q_y = mul_legacy(sqrt(qdisc) - qb, inv_2tz);
                                float q_z = mul_legacy(lz, 1.0f / mad(q_y, tap.z, 1.0f));
                                float q_x = mul_legacy(lx, 1.0f / mad(tap.x, q_z, mad(q_y, tap.w, 1.0f)));

                                float3 d3;
                                if (((h1.w >> 2u) & 1u) == 1u)
                                {
                                    float r_q = length(float3(q_y, q_z, q_x));
                                    d3 = float3(r_q, r_q, r_q);
                                }
                                else
                                {
                                    d3 = float3(abs(q_y), abs(q_z), abs(q_x));
                                }

                                float f_z = saturate(exp2(mul_legacy(f16_hi(w3),   log2(saturate(mad(m_c0.w, -d3.z, m_c0.w))))));
                                float f_x = saturate(exp2(mul_legacy(f16_lo(w3),   log2(saturate(mad(m_c1.w, -d3.x, m_c1.w))))));
                                float f_y = saturate(exp2(mul_legacy(f16_hi(h1.w), log2(saturate(mad(m_c2.w, -d3.y, m_c2.w))))));

                                float opac_u8 = float(ld1u(cb_dith, dith_b, vol_off + 76u) & 255u);
                                float raw_alpha = mul_legacy(opac_u8, mul_legacy(mul_legacy(mul_legacy(0.00392156886f, f_z), f_x), f_y));
                                float er_alpha  = raw_alpha;

                                float n_bias  = f16_lo(h1.y);
                                float n_scale = f16_hi(h1.y);
                                if (!((n_bias == 0.0f) || (10000.0f <= n_scale)))
                                {
                                    uint4 nx4 = cb_dith.Load4(dith_b + vol_off + 32u);
                                    float3 n_uvw = float3(
                                        mad(f16_hi(nx4.x), q_x, f16_lo(nx4.x)),
                                        mad(f16_hi(nx4.w), q_y, f16_hi(nx4.y)),
                                        mad(f16_lo(nx4.w), q_z, f16_lo(nx4.y)));
                                    float n_s = heap_tex3d(table_slot(table_a, 1376u)).SampleLevel(g_samp_wrap_tri, n_uvw, 0.0f).x;
                                    float n_v = saturate(mad(n_s, n_scale, n_bias));
                                    float inv_nv = flip_neg_inf(1.0f / n_v);
                                    er_alpha = saturate(mul_legacy(inv_nv, (raw_alpha - 1.0f) + n_v));
                                }

                                float3 loc_sc = mul_legacy_s3(er_alpha, loc_sc_c);
                                float3 loc_ex = mul_legacy_s3(er_alpha, loc_ex_c);
                                float  loc_ms = max(loc_sc.x, max(loc_sc.y, loc_sc.z));

                                uint w_dw   = ld1u(cb_dith, dith_b, vol_off + 40u);
                                uint w_det  = ld1u(cb_dith, dith_b, vol_off + 60u);
                                float l_occ = mul_legacy(f16_lo(h1.x), loc_ms);
                                float l_g   = mul_legacy(f16_hi(h1.z), loc_ms);
                                float l_gx  = mul_legacy(mul_legacy(0.00392156886f, float(h1.z & 255u)), loc_ms);
                                float l_gy  = mul_legacy(mul_legacy(0.00392156886f, float((h1.z >> 8u) & 255u)), loc_ms);
                                float l_dx  = mul_legacy(f16_hi(w_det), loc_ms);
                                float l_dy  = mul_legacy(f16_lo(w_det), loc_ms);
                                float l_dw  = mul_legacy(f16_lo(w_dw), loc_ms);

                                if ((h1.w & 3u) != 0u)
                                {
                                    float one_m_a = 1.0f - raw_alpha;
                                    loc_sc = mul_legacy_s3(raw_alpha, loc_sc - tot_scat);
                                    loc_ex = mul_legacy_s3(raw_alpha, loc_ex - tot_ext);
                                    l_occ  = mul_legacy(raw_alpha, l_occ - occ_num);
                                    l_g    = mul_legacy(raw_alpha, l_g   - g_acc);
                                    l_gy   = mul_legacy(raw_alpha, l_gy  - comb_glory.y);
                                    l_gx   = mul_legacy(raw_alpha, l_gx  - comb_glory.x);
                                    l_dx   = mul_legacy(raw_alpha, l_dx  - comb_det.x);
                                    l_dy   = mul_legacy(raw_alpha, l_dy  - comb_det.y);
                                    l_dw   = mul_legacy(raw_alpha, l_dw  - det_w);
                                    loc_ms = mul_legacy(raw_alpha, loc_ms - total_d);

                                    fog_s        = mul_legacy_s3(one_m_a, fog_s);
                                    comb_glory.z = mul_legacy(one_m_a, comb_glory.z);
#if GATHER_BIT1
                                    cld_scat     = mul_legacy_s3(one_m_a, cld_scat);
#endif
                                }

                                tot_scat     += loc_sc;
                                tot_ext      += loc_ex;
                                comb_det     += float2(l_dx, l_dy);
                                det_w        += l_dw;
                                comb_glory.x += l_gx;
                                comb_glory.y += l_gy;
                                occ_num      += l_occ;
                                g_acc        += l_g;
                                total_d      += loc_ms;

                                float amb_tgt = mul_legacy(0.0322580636f, float((h1.w >> 3u) & 31u));
                                float amb_str = mul_legacy(0.0322580636f, float((h1.w >> 8u) & 31u));
                                float amb_d   = mad(amb_str, loc_amb_blend - amb_tgt, amb_tgt - loc_amb_blend);
                                loc_amb_blend = mad(amb_d, raw_alpha, loc_amb_blend);
                            }
                        }
                    }
                }
            }
#endif

            float base_occ = 1.0f;
            if (total_d > 0.0f)
            {
                float inv_td = 1.0f / total_d;
                g_acc      = mul_legacy(inv_td, g_acc);
                base_occ   = mul_legacy(inv_td, occ_num);
                det_w      = mul_legacy(inv_td, det_w);
                comb_det   = float2(mul_legacy(inv_td, comb_det.x), mul_legacy(inv_td, comb_det.y));
                comb_glory = mul_legacy_s3(inv_td, comb_glory);
            }

            // Optional 3D animated detail-noise erosion.
            float det_fade = saturate(mad(vol_496.x, ray_t, vol_496.y));
            if ((det_fade < 1.0f) && ((comb_det.x < 0.0f) || (comb_det.x > 0.0f)) && ((comb_det.y < 0.0f) || (comb_det.y > 0.0f)))
            {
                float2 det_scl = ld2(cb_vol, vol_b, 488u);
                float3 wp_s = float3(mul_legacy(det_scl.x, rel_p.x), mul_legacy(det_scl.x, rel_p.y), mul_legacy(det_scl.y, rel_p.z));
                float3 drift = mul_legacy_s3(det_w, vol_512.xyz);
                int det_base = asint(vol_496.z) * 3;
                float3 det_off0 = float3(code_table_load_f32(det_base + 0, 16u), code_table_load_f32(det_base + 1, 16u), code_table_load_f32(det_base + 2, 16u));
                float3 det_off1 = float3(code_table_load_f32(det_base + 3, 16u), code_table_load_f32(det_base + 4, 16u), code_table_load_f32(det_base + 5, 16u));

                Texture3D<float4> tex_det3d = heap_tex3d(table_slot(table_a, 1376u));
                float n0 = tex_det3d.SampleLevel(g_samp_wrap_tri, mad(det_off0, det_w, mad(wp_s, 4.0f, -mul_legacy_s3(vol_496.w, drift))), 0.0f).x;
                float n1 = tex_det3d.SampleLevel(g_samp_wrap_tri, mad(det_off1, det_w, mad(wp_s, 4.0f, -mul_legacy_s3(vol_496.w - 1.0f, drift))), 0.0f).x;
                float ns = saturate(mul_legacy(mad(vol_496.w, n1 - n0, n0 - comb_det.x), 1.0f / comb_det.y));
                float ns2 = ns * ns;
                float s3_2n = mad(-2.0f, ns, 3.0f);
                float ss = mul_legacy(ns2, s3_2n);
                float erode = mad(mad(-ns2, s3_2n, 1.0f), det_fade, ss);

                tot_scat = mul_legacy_s3(erode, tot_scat);
                tot_ext  = mul_legacy_s3(erode, tot_ext);
            }

            // Finalize sun_vis & cld_csm_vis, and evaluate 2D cloud shadow map.
            float2 vol_2968 = ld2(cb_vol, vol_b, 2968u);
            float  csm_fade = mul_legacy(saturate(mad(ray_t, vol_2968.x, vol_2968.y)), base_occ);
            bool   csm_hit  = (state_bits & (1u << 29u)) != 0u;
            float3 shadow_rgb = csm_enabled ? (csm_hit ? csm_val : float3(base_occ, base_occ, base_occ))
                                            : float3(csm_fade, csm_fade, csm_fade);
            float3 sun_vis = mad(ld1(cb_vol, vol_b, 2572u), shadow_rgb - csm_fade, csm_fade);
#if GATHER_BIT1
            bool   csm_att = (state_bits & (1u << 30u)) != 0u;
            float3 cld_csm_vis = csm_att ? (csm_hit ? csm_val : float3(base_occ, base_occ, base_occ))
                                         : float3(1.0f, 1.0f, 1.0f);
#endif

            float cld_shadow, cld_trans, cld_trans_raw, csh_edge;
            {
                float3 world_p = rel_p + cam_origin;
                float4 r0 = ld4(cb_csm, csm_b, 528u);
                float4 r1 = ld4(cb_csm, csm_b, 544u);
                float4 r2 = ld4(cb_csm, csm_b, 560u);
                float3 csh_uvz = float3(
                    r0.w + mad(r0.z, world_p.z, mad(r0.y, world_p.y, mul_legacy(r0.x, world_p.x))),
                    r1.w + mad(r1.z, world_p.z, mad(r1.y, world_p.y, mul_legacy(r1.x, world_p.x))),
                    r2.w + mad(r2.z, world_p.z, mad(r2.y, world_p.y, mul_legacy(r2.x, world_p.x))));
                float2 csh_ndc = mad(csh_uvz.xy, 2.0f, -1.0f);
                csh_edge = 1.0f;
                float3 csh_smp = 0.0f;
                if (!(abs(csh_ndc.x) > 1.0f) && !(abs(csh_ndc.y) > 1.0f))
                {
                    csh_smp = heap_tex2d(table_slot(table_a, 2048u)).SampleLevel(g_samp_clamp_lin, csh_uvz.xy, 1.0f).xyz;
                    csh_edge = saturate(mul_legacy(10.0f, max(abs(csh_ndc.x), abs(csh_ndc.y)) - 0.899999976f));
                }
                float2 vol_1092 = ld2(cb_vol, vol_b, 1092u);
                float opt_d = min(csh_smp.z, max_zero(mad(csh_smp.y, csh_uvz.z, -csh_smp.x)));
                cld_trans_raw = exp2(mul_legacy(-1.44269502f, opt_d)) + vol_1092.x;
                cld_trans  = saturate(cld_trans_raw);
                cld_shadow = mad(vol_1092.y - cld_trans, csh_edge, cld_trans);
            }

            float glo_clamp = ld1(cb_glo, glo_b, 1224u);
            float3 fog_sun = mul_legacy_s3(saturate(mul_legacy(1.33333337f, cld_shadow - 0.25f)), mul_legacy_v3(fog_rad, sun_vis));
            fog_sun = float3(
                med3_f32(fog_sun.x, 0.0f, glo_clamp),
                med3_f32(fog_sun.y, 0.0f, glo_clamp),
                med3_f32(fog_sun.z, 0.0f, glo_clamp));

            // Phase 3: Sky / ambient irradiance + 3D GI probe blend (+ BIT1 3D cloud ambient).
            float  above_gnd_vis = ((state_bits & (1u << 28u)) != 0u) ? 1.0f : 0.0f;
            float3 amb_base, amb_fog;
            float  amb_len;
#if GATHER_BIT1
            float3 cld_amb_3d = 0.0f;
#endif
            {
                uint env_b;
                ByteAddressBuffer cb_env = open_raw(table_a, 192u, env_b);
                float3 frox_1996 = ld3(cb_frox, frox_b, 1996u);
                float2 sky_uv = mad(frox_1996.z, rel_p.xy + cam_origin.xy, frox_1996.xy);
                float3 sky_hi = heap_tex2da(table_slot(table_a, 992u)).SampleLevel(g_samp_clamp_lin, float3(sky_uv, 0.0f), 0.0f).xyz;
                float3 sky_lo = heap_tex2da(table_slot(table_a, 1152u)).SampleLevel(g_samp_clamp_lin, float3(sky_uv, 0.0f), 0.0f).xyz;

                float env_8 = ld1(cb_env, env_b, 8u);
                float h_blend = saturate(mul_legacy(ld1(cb_vol, vol_b, 2156u), rel_p.z));
                float3 sky_b = mul_legacy_s3(env_8, mul_legacy_s3(0.886227548f, sky_lo));
                float3 sky_d = mul_legacy_s3(env_8, mul_legacy_s3(0.886227548f, sky_hi - sky_lo));
                float3 sky_col = mad(sky_d, h_blend, sky_b);
                float3 amb_irrad = mul_legacy_s3(base_occ, sky_col);
                amb_len = length(amb_irrad);

                float2 frox_1024 = ld2(cb_frox, frox_b, 1024u);
                float gi_z = mul_legacy(frox_1024.x, log2(mad(frox_1024.y, unjit_t, 1.0f)));
                if (gi_z < 1.0f)
                {
                    float inv_gi_n = 1.0f / float(ld1u(cb_frox, frox_b, 1012u));
                    float env_0 = ld1(cb_env, env_b, 0u);
                    float gi_w = saturate(mul_legacy(19.9999962f, gi_z - 0.949999988f));
                    float3 gi_raw = heap_tex3d(table_slot(table_a, 2528u)).SampleLevel(g_samp_clamp_lin, float3(uv, max_zero(gi_z - inv_gi_n)), 0.0f).xyz;
                    float3 gi_s = float3(max_zero(mul_legacy(0.886227548f, gi_raw.x)), max_zero(mul_legacy(0.886227548f, gi_raw.y)), max_zero(mul_legacy(0.886227548f, gi_raw.z)));
                    amb_irrad = mul_legacy_s3(base_occ, mad(mad(-env_0, gi_s, sky_col), gi_w, mul_legacy_s3(env_0, gi_s)));
                }

                amb_base = mul_legacy_s3(mul_legacy(ld1(cb_vol, vol_b, 2584u), above_gnd_vis), amb_irrad);
                amb_fog  = mul_legacy_s3(ld1(cb_vol, vol_b, 2604u), amb_base);

#if GATHER_BIT1
                if (cld_dens > 0.0f)
                {
                    float cld_uv_scl = ld1(cb_vol, vol_b, 1008u);
                    float3 cld_a_s = heap_tex3d(table_slot(table_a, 3104u)).SampleLevel(
                        g_samp_cld_vol, float3(mad(cld_uv_scl, rel_p.xy, 0.5f), cloud_h), 0.0f).xyz;
                    cld_amb_3d = mul_legacy_s3(env_8, cld_a_s);
                }
#endif
            }

            // Ground bounce texture.
            float  csm_occ = csm_enabled ? 1.0f : base_occ;
            float3 fog_sc_part, gnd_csm;
            {
                float4 vol_2224 = ld4(cb_vol, vol_b, 2224u);
                float3 vol_2196 = ld3(cb_vol, vol_b, 2196u);
                float4 vol_2240 = ld4(cb_vol, vol_b, 2240u);
                float gnd_lod = max_zero(ld1(cb_vol, vol_b, 2380u) + (1.0f + log2(mul_legacy(rel_p.z, 1.0f / ld1(cb_vol, vol_b, 2216u)))));
                float3 gnd_tex = heap_tex2d(table_slot(table_a, 2112u)).SampleLevel(g_samp_border_tri, mad(vol_2224.zw, rel_p.xy, vol_2224.xy), gnd_lod).xyz;
                float gnd_alt_att = exp2(mul_legacy(vol_2196.z, log2(saturate(1.0f - mad(vol_2196.y, rel_p.z, vol_2196.x)))));
                float gnd_dist_w = mad(vol_2240.w - vol_2240.z, saturate(mad(length(rel_p + cam_origin), vol_2240.x, vol_2240.y)), vol_2240.z);
                float3 gnd_lit = mul_legacy_s3(gnd_dist_w, mul_legacy_s3(gnd_alt_att, mad(ld3(cb_vol, vol_b, 2176u), gnd_tex, ld3(cb_vol, vol_b, 2884u))));

                float4 vol_2256 = ld4(cb_vol, vol_b, 2256u);
                if (vol_2256.z != -1.0f)
                {
                    float u = saturate(mul_legacy(mad(vol_2256.z, length(rel_p.xy - vol_2256.xy), -vol_2256.w), 1.0f / (1.0f - vol_2256.w)));
                    gnd_lit = mul_legacy_s3(mad(u * u, mad(-2.0f, u, 3.0f), 9.99999975e-05f), gnd_lit);
                }

                float3 src_fog = mad(mul_legacy_s3(above_gnd_vis, gnd_lit), csm_occ, amb_fog);
                fog_sc_part = mul_legacy_v3(src_fog, fog_s);
                gnd_csm     = mul_legacy_s3(csm_occ, gnd_lit);
            }

            // Anisotropic phase + glory + sun direct/multi scatter (+ BIT0 loc_mod + BIT1 self-shadowed cloud scatter).
            float3 src_haz;
#if GATHER_BIT1
            float3 cld_sc_part = 0.0f;
#endif
            {
                float tot_max_s = max(tot_scat.x, max(tot_scat.y, tot_scat.z));
                float g_eff = mul_legacy(saturate(mul_legacy(-2.0f, mad(ld1(cb_vol, vol_b, 2376u), tot_max_s, -1.0f))), g_acc);
                float hg_phase = mul_legacy(0.0795774683f, mul_legacy(mad(-g_eff, g_eff, 1.0f),
                    1.0f / exp2(mul_legacy(1.5f, log2(mad(neg_2c, g_eff, mad(g_eff, g_eff, 1.0f)))))));

                float3 glory_add = 0.0f;
                if (comb_glory.x > 0.0f)
                    glory_add = mul_legacy_s3(comb_glory.x, heap_tex2d(phase_slot).SampleLevel(g_samp_clamp_lin, float2(mul_legacy(0.3125f, comb_glory.y), phase_v), 0.0f).xyz);
                if (comb_glory.z > 0.0f)
                    glory_add = mad(mul_legacy_s3(comb_glory.z, glory_rgb), saturate(mul_legacy(1.25f, cloud_h)), glory_add);

                uint sun_b;
                ByteAddressBuffer cb_sun = open_raw(table_a, 352u, sun_b);
                float3 alt_tint = heap_tex1d(table_slot(table_a, 2848u)).SampleLevel(
                    g_samp_clamp_lin, exp2(mul_legacy(0.25f, log2(mul_legacy(0.000125000006f, rel_p.z)))), 0.0f).xyz;

                float4 vol_1104 = ld4(cb_vol, vol_b, 1104u);
                float3 loc_mod  = 1.0f;
#if GATHER_BIT0
                {
                    uint view_b_loc;
                    ByteAddressBuffer cb_view_loc = open_raw(table_b, 0u, view_b_loc);
                    loc_mod = mad(ld3(cb_view_loc, view_b_loc, 328u) - 1.0f, loc_amb_blend, 1.0f);
                }
#endif
                float3 sun_tinted_alt = mul_legacy_v3(mul_legacy_v3(vol_1104.xyz, loc_mod), alt_tint);
                float  gl_w           = saturate(2.0f * (cld_shadow - 0.5f));
                float3 dir_phase      = mad(gl_w, glory_add, hg_phase);
                float  sun_240        = ld1(cb_sun, sun_b, 240u);
                float4 sun_144        = ld4(cb_sun, sun_b, 144u);

                float3 sun_dir_vis = mul_legacy_s3(sun_240, mul_legacy_v3(mul_legacy_s3(cld_shadow, sun_vis), sun_tinted_alt));
                float3 sun_direct  = mul_legacy_v3(sun_dir_vis, dir_phase);

                float3 multi_base = mul_legacy_v3(sun_144.xyz,
                    mul_legacy_s3(amb_len, mul_legacy_v3(mul_legacy_s3(mul_legacy(above_gnd_vis, phase_cld), sun_vis), loc_mod)));
                float  multi_w    = mad(0.5f, 1.0f - cld_shadow, cld_shadow);
                float3 sun_multi  = mul_legacy_s3(multi_w, multi_base);

                src_haz = mad(sun_direct + gnd_csm, above_gnd_vis, sun_multi + amb_base);

#if GATHER_BIT1
                if (cld_dens > 0.0f)
                {
                    float max_tr_cur = max(acc_trans.x, max(acc_trans.y, acc_trans.z));
                    float sh_dist_f  = saturate(1.0f + mul_legacy(0.000199999995f, -unjit_t));
#ifdef CAIPI_FAST_FOG
                    int   n_sh_steps = int(max(2.0f, mul_legacy(mul_legacy(4.0f, sh_dist_f), sqrt(max_tr_cur))));
#else
                    int   n_sh_steps = int(max(4.0f, mul_legacy(mul_legacy(8.0f, sh_dist_f), sqrt(max_tr_cur))));
#endif

                    float3 cld_sh_tr = 1.0f;
                    if (n_sh_steps > 0)
                    {
                        float3 sh_sun_dir = ld3(cb_vol, vol_b, 1184u);
                        float  att0 = ld1(cb_vol, vol_b, 3072u);
                        float  att1 = ld1(cb_vol, vol_b, 3184u);
                        float  att2 = ld1(cb_vol, vol_b, 3296u);
                        float  att3 = ld1(cb_vol, vol_b, 3408u);
                        float  inv_nsh = 1.0f / float(n_sh_steps);
                        float  prev_sh_t = 0.0f;

                        for (int si = 0; (si < 64) && (si < n_sh_steps); ++si)
                        {
                            float u_sh = mul_legacy(float(si) + 0.5f, inv_nsh);
                            float cur_sh_t = mul_legacy(500.0f, u_sh * u_sh);
                            float3 sh_p = mad(sh_sun_dir, cur_sh_t, rel_p);
                            float sh_r = length(float3(sh_p.x - frox_xy.x, sh_p.y - frox_xy.y, sh_p.z + planet_r_m));
                            float sh_h = saturate(mul_legacy((sh_r - planet_r_m) - vol_992.x, vol_992.z));

                            if ((sh_h > 0.0f) && (sh_h < 1.0f))
                            {
                                float3 sh_ext = 0.0f;
                                float cld_uv_scl = ld1(cb_vol, vol_b, 1008u);
                                float4 sh_map = heap_tex3d(table_slot(table_a, 832u)).SampleLevel(
                                    g_samp_cld_vol, float3(mad(cld_uv_scl, sh_p.xy, 0.5f), sh_h), 0.0f);

                                if ((sh_map.x > 0.0f) || (sh_map.y > 0.0f) || (sh_map.z > 0.0f) || (sh_map.w > 0.0f))
                                {
                                    float3 off0  = ld3(cb_vol, vol_b, 1968u);
                                    float3 off1  = ld3(cb_vol, vol_b, 1984u);
                                    float2 scl01 = ld2(cb_vol, vol_b, 2400u);
                                    uint   sl_768 = table_slot(table_a, 768u);

                                    float2 sn0 = mad(heap_tex3d(sl_768).SampleLevel(g_samp_wrap_tri, mad(scl01.x, sh_p, off0), 2.0f).xy, 2.0f, -1.0f);
                                    float2 sn1 = mad(heap_tex3d(sl_768).SampleLevel(g_samp_wrap_tri, mad(scl01.y, sh_p, off1), 2.0f).xy, 2.0f, -1.0f);

                                    float sh_ramp = saturate(mul_legacy(32.0f, sh_h));
                                    float4 scw = float4(
                                        mul_legacy(sh_ramp, sh_map.x),
                                        mul_legacy(sh_ramp, sh_map.y),
                                        mul_legacy(sh_ramp, sh_map.z),
                                        mul_legacy(sh_ramp, sh_map.w));

                                    float sd = 0.0f;
                                    if (scw.x > 0.0f) sd = eval_cloud_type(cb_vol, vol_b, 2976u, scw.x, sh_h, sn0, sn1, 0.0f, false, true, att0);
                                    if (scw.y > 0.0f) sd = max(sd, eval_cloud_type(cb_vol, vol_b, 3088u, scw.y, sh_h, sn0, sn1, 0.0f, false, true, att1));
                                    if (scw.z > 0.0f) sd = max(sd, eval_cloud_type(cb_vol, vol_b, 3200u, scw.z, sh_h, sn0, sn1, 0.0f, false, true, att2));
                                    if (scw.w > 0.0f) sd = max(sd, eval_cloud_type(cb_vol, vol_b, 3312u, scw.w, sh_h, sn0, sn1, 0.0f, false, true, att3));
                                    sh_ext = mul_legacy_s3(saturate(sd), ld3(cb_vol, vol_b, 944u));
                                }

                                float dt_sh = cur_sh_t - prev_sh_t;
                                float3 step_sh_tr = exp2(mul_legacy_s3(mul_legacy(-1.44269502f, dt_sh), sh_ext));
                                cld_sh_tr = mul_legacy_v3(step_sh_tr, cld_sh_tr);
#ifdef CAIPI_FAST_FOG
                                if (max(cld_sh_tr.x, max(cld_sh_tr.y, cld_sh_tr.z)) < 0.02f)
                                    break;
#else
                                if ((cld_sh_tr.x == 0.0f) || (cld_sh_tr.y == 0.0f) || (cld_sh_tr.z == 0.0f))
                                    break;
#endif
                            }
                            prev_sh_t = cur_sh_t;
                        }
                    }

                    float3 sh_adj  = cld_sh_tr - 0.00999999978f;
                    float3 sh_tr_n = saturate(mul_legacy_s3(1.01010096f, sh_adj));
                    float3 sh_inv  = float3(
                        saturate(1.0f + mul_legacy(-1.01010096f, sh_adj.x)),
                        saturate(1.0f + mul_legacy(-1.01010096f, sh_adj.y)),
                        saturate(1.0f + mul_legacy(-1.01010096f, sh_adj.z)));
                    float3 sh_ms_w = mad(0.5f, sh_inv, sh_tr_n);

                    float csh_self = saturate(mul_legacy(1.11111116f, (cld_trans - 0.100000001f) + mul_legacy(saturate(1.0f - cld_trans_raw), csh_edge)));
                    float3 dir_vis = mul_legacy_s3(csh_self, cld_csm_vis);
                    float3 amb_csm = mad(abs(vol_1104.w), mad(csh_self, cld_csm_vis, -1.0f), 1.0f);
                    float3 amb_vis = mad(0.75f, mad(-amb_csm, sh_tr_n, 1.0f), mul_legacy_v3(amb_csm, sh_tr_n));

                    float3 vol_2080 = ld3(cb_vol, vol_b, 2080u);
                    float3 vol_2096 = ld3(cb_vol, vol_b, 2096u);
                    float cld_cur_ms = max(cld_scat.x, max(cld_scat.y, cld_scat.z));
                    float k_dir = saturate(mad(cld_cur_ms, vol_2080.x, vol_2096.x));
                    float k_iso = saturate(mad(cld_cur_ms, vol_2080.y, vol_2096.y));
                    float k_amb = saturate(mad(cld_cur_ms, vol_2080.z, vol_2096.z));

                    float3 cld_sun_col = mul_legacy_v3(mul_legacy_s3(sun_144.w, sun_tinted_alt), sh_tr_n);
                    float  cld_ph_c    = mad(0.318309873f, k_iso, mul_legacy(k_dir, phase_vol_cld));
                    float3 cld_dir_ph  = cld_ph_c + mul_legacy_s3(gl_w, glory_add);

                    float3 cld_src = mul_legacy_v3(sh_ms_w, multi_base);
                    cld_src = mad(mul_legacy_v3(cld_sun_col, cld_dir_ph), dir_vis, cld_src);
                    cld_src = mad(mul_legacy_s3(k_amb, cld_amb_3d), amb_vis, cld_src);
                    cld_sc_part = mul_legacy_v3(cld_src, cld_scat);
                }
#endif
            }

            float3 base_sc_part = fog_sc_part;
            float3 comb_s_rgb   = tot_scat + fog_s;
#if GATHER_BIT1
            base_sc_part += cld_sc_part;
            comb_s_rgb   += cld_scat;
#endif
            float3 step_S = mad(mul_legacy(above_gnd_vis, csm_occ), fog_sun, mad(src_haz, tot_scat, base_sc_part));

            float  step_max_s = max(comb_s_rgb.x, max(comb_s_rgb.y, comb_s_rgb.z));
            float3 safe_ext   = max(9.99999997e-07f, tot_ext);
            float  next_t     = ray_t + dt;

            // Foreground/transparent split plane integration.
            if ((ray_t < split_depth) && (split_depth < next_t))
            {
                float dt_sp = split_depth - ray_t;
                float3 sp_tr  = exp2(mul_legacy_s3(mul_legacy(-1.44269502f, dt_sp), tot_ext));
                float3 sp_int = mul_legacy_v3(1.0f - sp_tr, step_S) / safe_ext;
                spl_scatter = mad(sp_int, acc_trans, acc_scatter);
                spl_trans   = mul_legacy_v3(sp_tr, acc_trans);
                state_bits |= (1u << 26u);
            }

            // Analytical Beer-Lambert step integration.
            float3 st_tr  = exp2(mul_legacy_s3(mul_legacy(-1.44269502f, dt), tot_ext));
            float3 st_int = mul_legacy_v3(1.0f - st_tr, step_S) / safe_ext;
            acc_scatter = mad(st_int, acc_trans, acc_scatter);
            acc_trans   = mul_legacy_v3(st_tr, acc_trans);

            float w_step = max(9.99999996e-13f, max(st_int.x, max(st_int.y, st_int.z)));
            wt_sum += w_step * ray_t;
            w_sum  += w_step;
#if GATHER_BIT1
            float3 step_vel = (cld_vel_w > 0.0f) ? mul_legacy_s3(1.0f / cld_vel_w, cld_vel_vec) : 0.0f;
            vel_sum   = mad(step_vel, w_step, vel_sum);
            vel_w_sum += w_step;
#endif
            float t_r2 = acc_trans.x * acc_trans.x;
            eff_depth = mad(t_r2 * t_r2, ray_t - eff_depth, eff_depth);

            // Adaptive step size from 3D density/step accelerator volumes.
            float next_dt = dt;
            float step_norm = saturate(mul_legacy(next_t, 1.0f / ld1(cb_vol, vol_b, 1052u)));
            if (step_norm < 1.0f)
            {
                float3 vol_2448 = ld3(cb_vol, vol_b, 2448u);
                float4 v2464    = ld4(cb_vol, vol_b, 2464u);
                uint3  v2480_u  = ld3u(cb_vol, vol_b, 2480u);
                float  v2480_w  = ld1(cb_vol, vol_b, 2492u);
                float3 v2504    = ld3(cb_vol, vol_b, 2504u);

                float3 dim_f = float3(v2480_u);
                float z_log = mul_legacy(v2464.w, log2(mad(v2464.z, next_t, 1.0f)));
                float s_a = heap_tex3d(table_slot(table_a, 1120u)).SampleLevel(g_samp_clamp_lin, float3(uv, z_log), 0.0f).x;

                int ix = int(min(dim_f.x - 1.0f, floor(mul_legacy(dim_f.x, uv.x))));
                int iy = int(min(dim_f.y - 1.0f, floor(mul_legacy(dim_f.y, uv.y))));
                int iz = int(min(dim_f.z - 1.0f, floor(mul_legacy(dim_f.z, z_log))));
                float s_b = heap_tex3d(table_slot(table_a, 1696u)).Load(int4(ix, iy, iz, 0)).x;

                float base_s = mad(saturate(mul_legacy(v2464.y, exp2(mul_legacy(v2464.x, next_t)) - 1.0f)),
                                   mad(mad(step_norm, vol_2448.y - 1.0f, 1.0f), vol_2448.x, -0.100000001f),
                                   0.100000001f);
                float bias_s = saturate(mad(-saturate(1.0f - step_bias), step_norm, s_a));
                step_bias = max_zero(step_bias - bias_s);

                float dt_a = mul_legacy(mad(vol_2448.z - 1.0f, bias_s, 1.0f), base_s);
                float z_cell = max_zero(mad(-v2504.z, exp2(mul_legacy(v2504.x, mul_legacy(v2480_w, float(iz)))) - 1.0f, next_t));
                float max_tr = max(acc_trans.x, max(acc_trans.y, acc_trans.z));
                float dt_b = mul_legacy(mad(0.100000001f, 1.0f - max_tr, 1.0f), s_b - z_cell);
                next_dt = min(dt_a, dt_b);
            }
#ifdef CAIPI_FAST_FOG_STEP
            step_dt = max(0.125f, next_dt * 1.25f);
#else
            step_dt = max(0.100000001f, next_dt);
#endif

            // Write froxel slices for the owning pixel of each 3x3 cell.
            if ((state_bits & (1u << 24u)) != 0u)
            {
                float prev_t_cur = (step_i == 0u) ? 0.0f : ray_t;
                float2 frox_ab = ld2(cb_frox, frox_b, 592u);
                float inv_fz = 1.0f / ld1(cb_frox, frox_b, 576u);
                float f_log_s = mul_legacy(68.0f, frox_ab.x);
                int z0 = int(mul_legacy(f_log_s, log2(mad(saturate(mul_legacy(prev_t_cur, inv_fz)), frox_ab.y, 1.0f))));
                int z1 = int(mul_legacy(f_log_s, log2(mad(saturate(mul_legacy(next_t, inv_fz)), frox_ab.y, 1.0f))));
                if (z0 < z1)
                {
                    uint cx = (state_bits & 4095u) / 3u;
                    uint cy = ((state_bits >> 12u) & 4095u) / 3u;
                    RWTexture3D<float4> rw_sc = heap_rw3d(table_slot(table_b, 384u));
                    RWTexture3D<float4> rw_tr = heap_rw3d(table_slot(table_b, 352u));
                    int z = z0;
                    for (uint fi = 0u; (fi < 4096u) && (z < z1); ++fi, ++z)
                    {
                        rw_sc[uint3(cx, cy, uint(z))] = float4(acc_scatter, 0.0f);
                        rw_tr[uint3(cx, cy, uint(z))] = float4(acc_trans, 1.0f);
                    }
                }
            }

            if (next_t <= max_density_dist)
                max_dens = max(max_dens, step_max_s);

            ++step_i;
            ray_t = next_t;

            bool opaque = (acc_trans.x <= min_trans_cut) && (acc_trans.y <= min_trans_cut) && (acc_trans.z <= min_trans_cut);
            if (opaque || (next_t > ray_end) || ((state_bits & (1u << 27u)) != 0u))
                break;
        }
    }

    uint out_px = state_bits & 4095u;
    uint out_py = (state_bits >> 12u) & 4095u;
    float final_t    = ray_t;
    float frox_end_t = (step_i != 0u) ? ray_t : 0.0f;
    float step_count = float(step_i);

    // Fill remaining froxel slices up to slice 68.
    if ((state_bits & (1u << 24u)) != 0u)
    {
        float2 frox_ab = ld2(cb_frox, frox_b, 592u);
        float inv_fz = 1.0f / ld1(cb_frox, frox_b, 576u);
        float f_log_s = mul_legacy(68.0f, frox_ab.x);
        int z_start = int(mul_legacy(f_log_s, log2(mad(saturate(mul_legacy(frox_end_t, inv_fz)), frox_ab.y, 1.0f))));
        if (z_start < 68)
        {
            uint cx = out_px / 3u;
            uint cy = out_py / 3u;
            int z_cap = int(mul_legacy(f_log_s, log2(mad(saturate(mul_legacy(ray_end, inv_fz)), frox_ab.y, 1.0f))));
            RWTexture3D<float4> rw_sc = heap_rw3d(table_slot(table_b, 384u));
            RWTexture3D<float4> rw_tr = heap_rw3d(table_slot(table_b, 352u));
            int z = z_start;
            for (uint fi = 0u; (fi < 4096u) && (z < 68); ++fi, ++z)
            {
                rw_sc[uint3(cx, cy, uint(z))] = float4(acc_scatter, 0.0f);
                rw_tr[uint3(cx, cy, uint(z))] = float4(acc_trans, (z > z_cap) ? 0.0f : 1.0f);
            }
        }
    }

    float inv_tr_rng = flip_neg_inf(1.0f / (1.0f - min_trans_cut));
    float3 tot_tr = saturate(mul_legacy_s3(inv_tr_rng, acc_trans - min_trans_cut));
    float3 sp_tr  = saturate(mul_legacy_s3(inv_tr_rng, spl_trans - min_trans_cut));

    // Optional terrain-hit compositing.
    uint env_b_end;
    ByteAddressBuffer cb_env_end = open_raw(table_a, 192u, env_b_end);
    float2 vol_2576 = ld2(cb_vol, vol_b, 2576u);

    if (((state_bits & (1u << 27u)) != 0u) && (final_t > cam_far_56))
    {
        float2 p_hit = mad(final_t, rd.xy, -cam_origin.xy);
        float2 g_scl = ld2(cb_glo, glo_b, 1760u);
        float2 g_off = ld2(cb_glo, glo_b, 1772u);
        float3 g_col = heap_tex2d(table_slot(table_a, 608u)).SampleLevel(g_samp_clamp_lin, mad(g_scl, p_hit, g_off), 0.0f).xyz;
        float3 g_rad = mul_legacy_s3(ld1(cb_env_end, env_b_end, 8u), g_col);
        float  g_fade = max(0.0500000007f, saturate(mad(final_t, vol_2576.x, vol_2576.y)));
        acc_scatter = mad(mul_legacy_v3(g_rad, tot_tr), g_fade, acc_scatter);
        float g_max = max(g_rad.x, max(g_rad.y, g_rad.z));
        wt_sum += g_max * final_t;
        w_sum  += g_max;
        tot_tr  = 0.0f;
        eff_depth = final_t;
    }

    bool use_split_out = ((state_bits & (1u << 25u)) == 0u) || ((state_bits & (1u << 26u)) != 0u);
    float3 fg_tr = use_split_out ? sp_tr : tot_tr;
    float3 fg_sc = use_split_out ? spl_scatter : acc_scatter;
    float  fallback_d = (eff_depth > ray_start) ? min(eff_depth, center_depth) : center_depth;

    float far_half = ld1(cb_vol, vol_b, 2332u);
    if (center_depth < (far_half + far_half))
    {
        float near_fade = max(0.0500000007f, saturate(mad(center_depth, vol_2576.x, vol_2576.y)));
        tot_tr = mul_legacy_s3(near_fade, tot_tr);
    }

    // Reproject effective scatter depth (+ BIT1 cloud wind velocity) for temporal motion vector output.
    float mean_d   = (w_sum > 0.0f) ? mul_legacy(wt_sum, 1.0f / w_sum) : wt_sum;
    float reproj_d = ((w_sum < 0.0f) || (w_sum > 0.0f)) ? mean_d : fallback_d;
    float3 reproj_rel = mad(reproj_d, rd, -cam_origin);
#if GATHER_BIT1
    float3 mean_vel = (vel_w_sum > 0.0f) ? mul_legacy_s3(1.0f / vel_w_sum, vel_sum) : 0.0f;
    reproj_rel += mean_vel;
#endif
    float3 reproj_w = reproj_rel + cam_origin;

    uint proj_b_end;
    ByteAddressBuffer cb_proj_end = open_cb(table_b, 640u, proj_b_end);
    float4 prj0 = ld4(cb_proj_end, proj_b_end, 416u);
    float4 prj1 = ld4(cb_proj_end, proj_b_end, 432u);
    float4 prj2 = ld4(cb_proj_end, proj_b_end, 448u);
    float4 prj3 = ld4(cb_proj_end, proj_b_end, 464u);

    float clip_x = mad(prj2.x, reproj_w.z, mad(prj1.x, reproj_w.y, mul_legacy(prj0.x, reproj_w.x))) + prj3.x;
    float clip_y = mad(prj2.y, reproj_w.z, mad(prj1.y, reproj_w.y, mul_legacy(prj0.y, reproj_w.x))) + prj3.y;
    float clip_w = mad(prj2.w, reproj_w.z, mad(prj1.w, reproj_w.y, mul_legacy(prj0.w, reproj_w.x))) + prj3.w;
    float inv_cw = 1.0f / clip_w;
    float2 motion = float2(
        mad(0.5f,  mul_legacy(clip_x, inv_cw), 0.5f - uv.x),
        mad(-0.5f, mul_legacy(clip_y, inv_cw), 0.5f - uv.y));

    float env_4 = ld1(cb_env_end, env_b_end, 4u);
    float3 out_tot_sc = mul_legacy_s3(env_4, acc_scatter);
    float3 out_fg_sc  = mul_legacy_s3(env_4, fg_sc);
    float  fg_fade    = max(0.0500000007f, saturate(mad(split_depth, vol_2576.x, vol_2576.y)));
    float3 out_fg_tr  = mul_legacy_s3(fg_fade, fg_tr);
    float  mean_w     = mul_legacy(w_sum, 1.0f / max(1.0f, step_count));

    // Write all 8 RWTexture2D outputs at half-res (out_px, out_py).
    uint2 out_xy = uint2(out_px, out_py);
    heap_rw2d(table_slot(table_b, 512u))[out_xy] = float4(out_tot_sc, 0.0f);
    heap_rw2d(table_slot(table_b, 448u))[out_xy] = float4(out_fg_sc, 0.0f);
    heap_rw2d(table_slot(table_b, 320u))[out_xy] = float4(tot_tr, 0.0f);
    heap_rw2d(table_slot(table_b, 288u))[out_xy] = float4(out_fg_tr, 0.0f);
    heap_rw2d(table_slot(table_b, 480u))[out_xy] = float4(motion.x, motion.y, mean_d, mean_w);

    RWTexture2D<float4> rw_576 = heap_rw2d(table_slot(table_b, 576u));
    float4 prev_576 = rw_576[out_xy];
    rw_576[out_xy] = float4(max(9.99999997e-07f, max_dens), prev_576.yzw);

    float tot_luma = mad(0.0720999986f, out_tot_sc.z,
                     mad(0.212500006f, out_tot_sc.x,
                         mul_legacy(0.715399981f, out_tot_sc.y)));
    RWTexture2D<float4> rw_416 = heap_rw2d(table_slot(table_b, 416u));
    float4 prev_416 = rw_416[out_xy];
    rw_416[out_xy] = float4(mad(prev_416.x, max(tot_tr.x, max(tot_tr.y, tot_tr.z)), tot_luma), prev_416.yzw);

    heap_rw2d(table_slot(table_b, 544u))[out_xy] = float4(0.0f, 0.0f, 0.0f, 0.0f);
}
#endif
