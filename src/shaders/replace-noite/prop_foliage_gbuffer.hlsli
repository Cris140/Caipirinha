// PS_PropFoliageDeferredTo_GBuffer: the G-buffer pass of foliage props (palms, bushes, hedges), shared by
//   - 6539386abadf88c7.pixel.hlsl (mesh 89a622617919c92a; jitter buffer at table B +0xe0),
//   - 64ea0f3428db6a24.pixel.hlsl (mesh adc5c689b0552cc2; jitter buffer at table B +0xc0).
// The two console programs differ only in that one offset (the translations differ in one literal).
//
// An earlier form of this file was retired for two reasons, both fixed here:
//   1. its user data was read at rows the code names, which NVIDIA drivers serve stale in pixel programs
//      of mesh pipelines (black objects, red flashing foliage, model swaps). Here every user-data
//      read adds the host's zero dword to its row, exactly as this tree's translation does on NVIDIA
//      (caipi_shader::emit::USER_ZERO, lower.rs user_at): ud[4].y (dword 17, Other(0x10a)) read at its
//      fixed row, then rows 2 and 3 read at 2 + zero and 3 + zero.
//   2. it kept the title's per-frame interleaved-gradient-noise dither. This tree translates with
//      CAIPI_DITHER_FIXED=0.33 (+ _SELECT=1, _COVERAGE=0.05): the noise of the kill at console 0xcdc
//      (v_cmpx_gt_f32 noise, alpha*fade; the other side a v_mul_legacy_f32, so not the cables' coverage
//      form, and a v_cmpx, so not the select form) is the constant 0.33 (0x3EA8F5C3; the translation's
//      `fcmp ogt float 0x3FD51EB860000000`, checked offline with CAIPI_DITHER_DEBUG: "FIXED at 0.33 against
//      [v_mul_legacy_f32]"). Here: kill where 0.33 > alpha * fade. The noise's inputs (frame index A +0x6e0
//      [0x5f0], uv.y * 10 and its fade scaling) feed nothing else and are gone, as in the translation.
//   Also the earlier form's math differed from the translation where the translation keeps IEEE products
//   (CAIPI_IEEE_MUL=1): its safe_normalize (plain rsqrt products here), its falloff special cases
//   (w = t, t * t, 1: here always exp2(falloff * log2(t)), as console and translation), its grazing
//   cutoff shortcut when the exponent is 0 (here the full formula, as both of the translation's copies),
//   and its rcp of the voxel size (here the translation's correctly rounded reciprocal, rcp_rounded).
//
// Interface: the translation's on NVIDIA (README "The one rule"):
//   - user data b0 space0, 20 dwords: dword 8 table A (root parameter 0), 9 table B (1), 14 root constant
//     4/1 (the material's byte offset), 17 USER_ZERO (Other(266)); the offline translator (not NVIDIA)
//     shows 16 dwords without dword 17, the game on the 3090 has it (rows 2 + z, 3 + z: the 18/12 dump);
//   - t252 space1 (table lists), t253 space1 (raw view shifts);
//   - no direct constants: in game this program's host declares no t128/t129 (the 19/12 K2 run refused
//     the first version for binding t128), so both constant views are read through the lists as the
//     translation does (CAIPI_DIRECT_CONSTANTS=0 offline gives the same reads): the material's (table C,
//     dword 10, entry 0) and the camera's (table B entry 12 at +0x180 for 6539, entry 10 at +0x140 for
//     64ea); a constant view's raw view is the heap view slot for a top-bit word (base word << 4), else
//     the word's own slot (base 0, no shift);
//   - no immediate samplers: SamplerDescriptorHeap[82] (albedo), [75] (normal), [67] (spec), the
//     console's sampler-heap offsets 0x520, 0x4b0, 0x430 over 16, as the translation folds them;
//   - textures from the heap at the material's indices & 0x7ffffff, clamped to the title's slots
//     (TITLE_LIMIT, as heap_handle / ResourceHeap clamp); raw views from the lists: slot
//     min(top bit ? HEAP_VIEW_SLOT : word, NULL_SLOT), base top bit ? word << 4 : t253[min(word, 2097151)],
//     offsets max(off, off + base), and min(.., 2^31 - 64) where the offset is computed.
//   Signature: the translation's ISG1 (SV_Position 0 xyzw .. TEXCOORD6 9 xyzw, SV_Barycentrics) and OSG1
//   (SV_Target0 xyzw, SV_Target1 xyzw written xyz, SV_Target2 xy), 32-bit outputs.
//
// What changes against the translation (1,762 DXIL instructions, 28 quadReadLaneAt/quadOp, 3
// waveReadLaneFirst, killed lanes kept alive by hand to the end):
//   - native discard at both kills (console 0x264/0x3d0 and 0xcdc): a quad with no live lane leaves there;
//     killed lanes go on as helpers for the derivatives, as the console's WQM keeps them;
//   - the fixed-dither kill moved before the normal and spec samples: with a constant threshold it reads
//     neither (alpha, opacity from the voxel occlusion and the distance fade, title constants), so
//     quads the dither empties skip both samples and the G-buffer math; the surviving lanes' values are
//     unchanged (helpers still sample for their implicit derivatives);
//   - coarse derivatives native (ddx_coarse / ddy_coarse) for the console's ds_swizzle quad reads
//     (lane 1 - lane 0, lane 2 - lane 0);
//   - the voxel-occlusion loop skipped by helper lanes (it feeds only the kill's opacity);
//   - its descriptors and constants read once, the volume record as 4 x Load4 + Load;
//   - taps whose weight is exactly 0 skipped: with falloff > 0 and d2 >= 2.25 + 20 ulp, sqrt(d2) >= 1.5,
//     t = 0, log2(t) = -inf, w = exp2(-inf) = +0, which adds nothing to either sum (a whole row when its
//     dx^2 + dy^2 is already past);
//   - the three waveReadLaneFirst of the voxel size (uniform values) are each lane's own;
//   - each list word, slot and constant read once (the program writes no memory).
// Arithmetic: fused multiply-adds as mad in the translation's order, plain IEEE products (CAIPI_IEEE_MUL),
// ordered compares where the console compares floats; no `precise` (reassociation accepted).

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[5]; };

ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

static const uint RAW_LIMIT = 2147483584u;
static const uint SHIFT_LAST = 2097151u;
static const float DITHER_T = asfloat(0x3EA8F5C3u);    // CAIPI_DITHER_FIXED=0.33
static const float SKIP_D2 = asfloat(0x40100014u);     // 2.25 + 20 ulp

uint list_word(uint table, uint byte_off)
{
    return g_tables.Load(((table + byte_off) >> 5u) << 2u);
}

// A raw view of a table entry, as the translation opens it.
ByteAddressBuffer open_raw(uint table, uint byte_off, out uint base)
{
    uint w = list_word(table, byte_off);
    bool hi = (w >> 31u) != 0u;
    base = hi ? (w << 4u) : g_shifts.Load(min(w, SHIFT_LAST) << 2u);
    ByteAddressBuffer b = ResourceDescriptorHeap[min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT)];
    return b;
}

// A constant view of a table entry, as the translation opens it (no shift, no clamp).
ByteAddressBuffer open_cbv(uint table, uint byte_off, out uint base)
{
    uint w = list_word(table, byte_off);
    bool hi = (w >> 31u) != 0u;
    base = hi ? (w << 4u) : 0u;
    ByteAddressBuffer b = ResourceDescriptorHeap[min(hi ? HEAP_VIEW_SLOT : w, NULL_SLOT)];
    return b;
}

uint at_lit(uint base, uint off) { return max(off, off + base); }                // literal offset
uint at_var(uint base, uint off) { return min(max(off, off + base), RAW_LIMIT); } // computed offset

uint title_slot(uint idx) { return min(min(idx & 0x07ffffffu, TITLE_LIMIT), NULL_SLOT); }

bool nonzero(float x) { return x < 0.0f || x > 0.0f; }   // v_cmp_lg_f32 (ordered)

// The translation's correctly rounded reciprocal (caipi-shader lower.rs rcp_rounded): r = 1 / a, then
// corrected by one ulp where the hardware's quotient is off, for a normal a (exponent 1..251).
float rcp_rounded(float a)
{
    float rf = 1.0f / a;
    uint ab = asuint(a);
    uint r0 = asuint(rf);
    uint ma = (ab & 0x7fffffu) | 0x800000u;
    uint e1 = ((ab >> 23u) & 255u) - 1u;
    bool normal = e1 <= 250u;
    int d = int(ma * ((r0 & 0x7fffffu) | 0x800000u));
    float inv = (asfloat(r0 & 0x7fffffffu) * asfloat(ab & 0x7f800000u)) * asfloat(0x34000000u);
    int off = int(round(float(d) * inv));
    uint rb = r0 - uint(off);
    int d2 = int((ma * ((rb & 0x7fffffu) | 0x800000u)) << 1u);
    rb -= (d2 > int(ma)) ? 1u : 0u;
    rb += (d2 < -int(ma)) ? 1u : 0u;
    return asfloat(normal ? rb : r0);
}

struct PSInput
{
    noperspective float4 svPos       : SV_Position;     // 0 xyzw
    linear float4        tc0         : TEXCOORD0;       // 1 xyzw
    linear float3        tc1         : TEXCOORD1;       // 2 xyz
    linear float         color3      : COLOR3;          // 2 w
    linear float3        tc11        : TEXCOORD11;      // 3 xyz
    linear float3        tc2         : TEXCOORD2;       // 4 xyz
    linear float3        tc3         : TEXCOORD3;       // 5 xyz
    linear float3        tc4         : TEXCOORD4;       // 6 xyz
    nointerpolation uint tc5         : TEXCOORD5;       // 7 x
    nointerpolation uint isFrontFace : SV_IsFrontFace;  // 7 y
    linear float4        color1      : COLOR1;          // 8 xyzw
    linear float4        tc6         : TEXCOORD6;       // 9 xyzw
    linear float3        bary        : SV_Barycentrics; // not read (declared by the translation)
};

void main(PSInput inp, out float4 rt0 : SV_Target0, out float4 rt1 : SV_Target1, out float2 rt2 : SV_Target2)
{
    // User data as the translation reads it on NVIDIA: the zero at its row, the others at row + zero.
    const uint zero = ud[4].y;
    const uint4 row2 = ud[2u + zero];
    const uint tabA = row2.x;
    const uint tabB = row2.y;
    const uint tabC = row2.z;
    const uint matOff = ud[3u + zero].z;

    const float2 uv = inp.tc0.xy;

    // Material: texture indices at A +0xac0 (also the voxel bit fields' buffer).
    uint matBase;
    ByteAddressBuffer matBuf = open_raw(tabA, 0xac0u, matBase);
    const uint albedoIdx = matBuf.Load(at_var(matBase, matOff));
    const uint specIdx   = matBuf.Load(at_var(matBase, matOff + 4u));
    const uint normIdx   = matBuf.Load(at_var(matBase, matOff + 8u));

    Texture2D<float4> albedoTex = ResourceDescriptorHeap[title_slot(albedoIdx)];
    SamplerState sampAlbedo = SamplerDescriptorHeap[82];
    const float4 albedo = albedoTex.Sample(sampAlbedo, uv);

    // Material constants (table C entry 0): 0x20 tint, 0x84 normal scale / grazing roughness / alpha scale,
    // 0x98 fade enable, 0x9c base cutoff, 0xa0 grazing exponent, 0xa4 max cutoff.
    uint matCBase;
    ByteAddressBuffer matC = open_cbv(tabC, 0u, matCBase);
    const uint4 m90 = matC.Load4(matCBase + 144u);
    const float4 mA0 = asfloat(matC.Load4(matCBase + 160u));
    const float grazingExp = mA0.x;
    const float maxCutoff  = mA0.y;
    const float baseCutoff = asfloat(m90.w);

    // Kill 1 (console 0x13c-0x3d4): alpha against a cutoff raised at grazing angles. Both of the
    // translation's copies (exponent not 0; exponent 0 and base cutoff not 0) compute the same formula.
    [branch]
    if (nonzero(grazingExp) || nonzero(baseCutoff))
    {
        const float3 p = inp.tc11;
        const float3 dx = ddx_coarse(p);   // lane 1 - lane 0
        const float3 dy = ddy_coarse(p);   // lane 2 - lane 0
        float cy = mad(dx.z, dy.x, -(dx.x * dy.z));
        float cx = mad(dx.y, dy.z, -(dx.z * dy.y));
        float cz = mad(dx.x, dy.y, -(dx.y * dy.x));
        float r = rsqrt(mad(cz, cz, mad(cx, cx, cy * cy)));
        cy *= r; cx *= r; cz *= r;
        r = rsqrt(mad(cz, cz, mad(cx, cx, cy * cy)));
        cy *= r; cx *= r; cz *= r;
        const float rv = rsqrt(mad(p.z, p.z, mad(p.x, p.x, p.y * p.y)));
        const float vy = p.y * rv, vx = p.x * rv, vz = p.z * rv;
        const float nd = mad(-vz, cz, mad(-vx, cx, -(vy * cy)));
        const float thresh = min(maxCutoff, baseCutoff + (1.0f - exp2(grazingExp * log2(abs(nd)))));
        if (thresh > saturate(albedo.a))
            discard;
    }

    // Object metadata: B +0x60 [20] -> A +0xb20 [idx * 48 + 36] -> A +0x320 record of 76 bytes.
    uint propBase;
    ByteAddressBuffer propBuf = open_raw(tabB, 0x60u, propBase);
    const uint propIdx = propBuf.Load(at_lit(propBase, 20u));
    uint objTblBase;
    ByteAddressBuffer objTbl = open_raw(tabA, 0xb20u, objTblBase);
    const uint objOff = (objTbl.Load(at_var(objTblBase, propIdx * 48u + 36u)) & 0xffffu) * 76u;
    uint cfgBase;
    ByteAddressBuffer cfgBuf = open_raw(tabA, 0x120u, cfgBase);
    const uint voxFlags = cfgBuf.Load(at_lit(cfgBase, 40u));
    uint objBase;
    ByteAddressBuffer objBuf = open_raw(tabA, 0x320u, objBase);
    const uint objFlags = objBuf.Load(at_var(objBase, objOff + 72u));

    // Voxel occlusion (console 0x438-0x8c0): feeds only the kill's opacity, so helpers skip it.
    float voxOcc = 1.0f;
    [branch]
    if ((voxFlags & 1u) == 1u && (objFlags & 16u) == 0u && !IsHelperLane())
    {
        uint camBase;
        ByteAddressBuffer camC = open_cbv(tabB, FOLIAGE_CAMERA_TABLE_B_OFF, camBase);
        const float3 cam = asfloat(camC.Load4(camBase + 192u).xyz);
        const float3 rel = inp.tc4 - cam;
        const uint volCount = min(objBuf.Load(at_var(objBase, objOff)), 128u);   // translation's cap
        [branch]
        if (volCount != 0u)
        {
            uint descBase;
            ByteAddressBuffer descBuf = open_raw(tabA, 0x8e0u, descBase);
            const float maxDist = max(asfloat(cfgBuf.Load(at_lit(cfgBase, 32u))), 0.0f);

            bool found = false;
            uint fBits = 0u;
            uint3 fDims = uint3(0u, 0u, 0u);
            float3 fGrid = float3(0.0f, 0.0f, 0.0f);
            float fSdf = 1.0f;

            [loop]
            for (uint k = 0u; k < volCount; ++k)
            {
                const uint volOff = objBuf.Load(at_var(objBase, objOff + 4u + (k << 2u))) * 84u;
                const uint bits = descBuf.Load(at_var(descBase, volOff));
                const float4 r0 = asfloat(descBuf.Load4(at_var(descBase, volOff + 4u)));
                const float4 r1 = asfloat(descBuf.Load4(at_var(descBase, volOff + 20u)));
                const float4 r2 = asfloat(descBuf.Load4(at_var(descBase, volOff + 36u)));
                const uint4 dm = descBuf.Load4(at_var(descBase, volOff + 52u));
                const float3 bMax = asfloat(descBuf.Load4(at_var(descBase, volOff + 68u)).xyz);
                const float3 bMin = asfloat(dm.yzw);
                const uint3 dims = uint3(dm.x & 1023u, (dm.x >> 10u) & 1023u, (dm.x >> 20u) & 1023u);
                const float3 fd = float3(dims);
                const float3 vs = (bMax - bMin) * (1.0f / fd);

                const float3 d = rel - float3(r0.w, r1.w, r2.w);
                const float3 local = mad(r2.xyz, d.z, mad(r1.xyz, d.y, r0.xyz * d.x));
                const float3 g = (local - bMin) * float3(rcp_rounded(vs.x), rcp_rounded(vs.y), rcp_rounded(vs.z));

                float sdf;
                if (g.x >= 0.0f && g.y >= 0.0f && g.z >= 0.0f && g.x < fd.x && g.y < fd.y && g.z < fd.z)
                {
                    const float3 e = vs * min(fd - g, g);
                    sdf = 0.0f - min(min(e.x, e.y), e.z);
                }
                else
                {
                    const float3 c = max(min(g, 0.0f), min(max(g, 0.0f), fd));   // v_med3_f32 g, 0, dims
                    const float3 q = vs * (g - c);
                    sdf = sqrt(mad(q.z, q.z, mad(q.y, q.y, q.x * q.x)));
                }
                if (bits != 0xffffffffu && sdf <= maxDist)
                {
                    found = true;
                    fBits = bits;
                    fDims = dims;
                    fGrid = g;
                    fSdf = sdf;
                    break;
                }
            }

            [branch]
            if (found && 0.0f >= fSdf)
            {
                const float falloff = asfloat(cfgBuf.Load(at_lit(cfgBase, 12u)));
                const bool skipZero = falloff > 0.0f;   // then a tap past 1.5 voxels weighs exactly 0
                const int3 cell = int3(floor(fGrid));
                const float3 fo = 0.5f - fGrid;
                const float K = asfloat(0xbf2aaaabu);   // -2/3
                float occ = 0.0f;
                float wsum = 0.0f;
                [loop]
                for (int ox = -1; ox <= 1; ++ox)
                {
                    const int cx = cell.x + ox;
                    const bool inX = uint(cx) < fDims.x;
                    const float tx = fo.x + float(cx);
                    const float dx2 = tx * tx;
                    [loop]
                    for (int oy = -1; oy <= 1; ++oy)
                    {
                        const int cy = cell.y + oy;
                        const bool inXY = inX && uint(cy) < fDims.y;
                        const float ty = fo.y + float(cy);
                        const float dxy2 = mad(ty, ty, dx2);
                        if (skipZero && dxy2 >= SKIP_D2)
                            continue;
                        [loop]
                        for (int oz = -1; oz <= 1; ++oz)
                        {
                            const int cz = cell.z + oz;
                            const float tz = fo.z + float(cz);
                            const float d2 = mad(tz, tz, dxy2);
                            if (skipZero && d2 >= SKIP_D2)
                                continue;
                            const float t = saturate((sqrt(d2) + -1.5f) * K);
                            const float w = exp2(falloff * log2(t));
                            if (inXY && uint(cz) < fDims.z)
                            {
                                const uint bit = (uint(cz) * fDims.y + uint(cy)) * fDims.x + uint(cx);
                                const uint word = matBuf.Load(at_var(matBase, fBits + ((bit >> 3u) & 0x1ffffffcu)));
                                if ((word & (1u << (bit & 31u))) != 0u)
                                    occ = w + occ;
                            }
                            wsum = w + wsum;
                        }
                    }
                }
                voxOcc = mad(-occ, 1.0f / wsum, 1.0f);
            }
        }
    }

    // Distance fade (console 0xbec-0xc40) and the fixed-dither kill (0xc44-0xcdc).
    uint frmBase;
    ByteAddressBuffer frmBuf = open_raw(tabA, 0x6e0u, frmBase);
    float opacity = voxOcc * inp.color3;
    float mvScale = 1.0f;
    [branch]
    if ((objFlags & 2u) == 0u && m90.z != 0u)
    {
        const float2 fr = asfloat(frmBuf.Load2(at_lit(frmBase, 0x5e8u)));
        const float ft = saturate(fr.y * (inp.svPos.w - fr.x));
        opacity = ft * opacity;
        mvScale = (ft * ft) * ft;
    }
    const float4 m80 = asfloat(matC.Load4(matCBase + 128u));   // .y normal scale, .z grazing roughness, .w alpha scale
    {
        uint dcBase;
        ByteAddressBuffer dcBuf = open_raw(tabA, 0x640u, dcBase);
        const float fadeW = asfloat(dcBuf.Load(at_lit(dcBase, 0x260u)));
        const float alphaMul = asfloat(dcBuf.Load(at_lit(dcBase, 0x26cu)));
        uint diBase;
        ByteAddressBuffer diBuf = open_raw(tabB, 0x20u, diBase);
        const uint inv = diBuf.Load(at_lit(diBase, 0x20u));
        const float invOp = 1.0f - opacity;
        const float fade = (inv != 0u) ? (fadeW * invOp) : mad(-fadeW, invOp, 1.0f);
        const float alphaVal = saturate((m80.w * albedo.a) * alphaMul);
        if (DITHER_T > alphaVal * fade)
            discard;
    }

    // Normal and spec/roughness/tint maps (implicit derivatives: helpers still run).
    Texture2D<float4> normTex = ResourceDescriptorHeap[title_slot(normIdx)];
    Texture2D<float4> specTex = ResourceDescriptorHeap[title_slot(specIdx)];
    SamplerState sampNorm = SamplerDescriptorHeap[75];
    SamplerState sampSpec = SamplerDescriptorHeap[67];
    const float2 nrm = normTex.Sample(sampNorm, uv).xy;
    const float4 spec = specTex.Sample(sampSpec, uv);

    const float2 m20 = asfloat(matC.Load2(matCBase + 32u));      // .x tint strength, .y luma scale

    float ny = mad(nrm.y, 2.0f, -1.0f);
    float nx = mad(nrm.x, 2.0f, -1.0f);
    const float nz = sqrt(max(asfloat(0x38d1b717u), mad(-nx, nx, mad(-ny, ny, 1.0f))));
    if (m80.y < 1.0f || m80.y > 1.0f)   // v_cmp_lg_f32 s0, 1.0
    {
        ny = m80.y * ny;
        nx = m80.y * nx;
    }
    const float face = (inp.isFrontFace != 0u) ? 1.0f : -1.0f;
    const float3 vtx = face * inp.tc1;
    const float3 Nu = mad(nx, inp.tc2, mad(ny, inp.tc3, vtx * nz));
    const float rn = rsqrt(mad(Nu.z, Nu.z, mad(Nu.x, Nu.x, Nu.y * Nu.y)));
    const float3 N = Nu * rn;

    // Specular anti-aliasing from the normal's coarse derivatives, raised at grazing angles.
    const float3 dNx = ddx_coarse(N);
    const float3 dNy = ddy_coarse(N);
    const float var = mad(dNy.z, dNy.z, mad(dNy.x, dNy.x, dNy.y * dNy.y))
                    + mad(dNx.z, dNx.z, mad(dNx.x, dNx.x, dNx.y * dNx.y));
    const float mipBias = asfloat(frmBuf.Load(at_lit(frmBase, 0x620u)));
    const float specAA = sqrt(min(asfloat(0x3e3851ecu), (asfloat(0x3e22f983u) * var) * (mipBias + 1.0f)));

    const float rvw = rsqrt(mad(inp.tc4.z, inp.tc4.z, mad(inp.tc4.x, inp.tc4.x, inp.tc4.y * inp.tc4.y)));
    const float3 V = inp.tc4 * rvw;
    const float f1 = saturate(1.0f - mad(-N.z, V.z, mad(N.x, -V.x, -(N.y * V.y))));
    const float f2 = f1 * f1;
    float f8 = f2 * f2;
    f8 = f8 * f8;
    const float f10 = f8 * f2;
    const float baseRough = mad(f10, mad(m80.z + 1.0f, spec.y, -spec.y), spec.y);
    const float rough = saturate(baseRough + specAA);

    // Albedo tinted by the vertex colour.
    const float luma = mad(asfloat(0x3d93a92au), albedo.b, mad(asfloat(0x3e59999au), albedo.r, asfloat(0x3f372474u) * albedo.g));
    const float tintLuma = m20.y * luma;
    const float tintMask = m20.x * (spec.w * inp.color1.w);
    const float3 rgb = mad(mad(tintLuma, inp.color1.rgb, -albedo.rgb), tintMask, albedo.rgb);

    // Motion vector.
    uint jitBase;
    ByteAddressBuffer jitBuf = open_raw(tabB, FOLIAGE_JITTER_TABLE_B_OFF, jitBase);
    const float2 jit = asfloat(jitBuf.Load2(at_lit(jitBase, 0x44u)));
    const float iw = 1.0f / inp.tc6.w;
    const float2 mv = mad(jit, 0.5f, mad(inp.tc6.xy, iw, -inp.svPos.xy)) * mvScale;

    // Octahedral normal.
    const float il = 1.0f / ((abs(N.y) + abs(N.x)) + abs(N.z));
    const float ox_ = N.x * il;
    const float oy_ = N.y * il;
    const float nn = saturate(N.z * -il);
    const float encX = mad(mad(N.x, il, (ox_ >= 0.0f) ? nn : -nn), 0.5f, 0.5f);
    const float encY = mad(mad(N.y, il, (oy_ >= 0.0f) ? nn : -nn), 0.5f, 0.5f);

    rt0 = float4(rgb, 1.0f - rough);
    rt1.xyz = float3(encX, encY, 1.0f - spec.x);
    rt2 = mv;
}
