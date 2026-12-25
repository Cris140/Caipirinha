// 2dc364df5d3278b8 (CS_FinalGather_0_1_1_0).
// Its bindings are this tree's (lists_bindings.hlsli): the code's root CBVs, root SRVs and
// space2 table views are read from the table entries its sidecars name, and its alignment
// biases (ud[1].w) are the shifts and heap offsets the lists give.
//
// Not exact: no `precise`, so the host compiler may fuse and reorder the arithmetic, and the
// code is a hand reading of the console program, not a translation of it. Kept out of
// shaders/replace (README.md beside it): used only from a replacement folder holding its .dxil.
//
// Interface (this tree's lists translation of the program):
// - b0 space0: user data, 8 dwords: ud[1].x = table 0, ud[1].y = table 1,
//   ud[1].z = the first group in x of this part of the dispatch (Other(260))
// - t252 / t253 space1: the table lists and the raw views' shifts
// - s0.. space0: immediate samplers (the console words beside each)
//
// Description:
// 2dc364df5d3278b8, compute: Screen-Space Radiance Probe GI sampling (reservoir resampling,
// L2 SH irradiance with bent-normal cone clamping, distant sky fallback, and octahedral specular probes).
// #1 compute shader in Sprint 6 (0.278 ms avg / 0.482 ms max, 18/24 windows).
//
// Optimizations vs translated DXIL (3,021 IR insts, 103 raw loads, 151 selects, 126 branches):
// - Native [WaveSize(32)] [numthreads(8, 4, 1)] (1 exact Ampere wave per thread group).
// - Collapses 3x duplicated probe-grid reservoir loops (~900 IR insts) into a single unified 6-pass loop
//   with loop-invariant grid/depth/shift terms hoisted outside.
// - Collapses 3x duplicated 27-FMad L2 SH evaluators (~600 IR insts) into a single unified [loop] evaluator.
// - Collapses 2x duplicated octahedral specular probe atlas samplers into one [loop] sharing the probe
//   tangent basis, tile coordinates, and atlas metadata.
// - Coalesces tab1 descriptor table loads and buffer loads (giBuf, cbMain, probeBuf).
// - Unifies depth==0 and tile-skip early-clear paths and simplifies heightfield tint + RGB9E5 packing.

#include "lists_bindings.hlsli"

SamplerState s0 : register(s0, space0); // (0x00000092, 0x00c00000, 0x14500000, 0)
SamplerState s1 : register(s1, space0); // (0x000001b6, 0x00c00000, 0x18500000, 0)

#ifdef CAIPI_DIRECT
// Direct bindings (2dc364df5d3278b8.compute.direct beside the container): the host binds root SRVs
// t128.. space1 at these table entries' bytes, as the translator's direct constants
// read them; the lists no longer
// read these entries. Each reads zeros past its view's bytes, as the lists read them; the
// rows and offsets the code reads are all below the bytes the sidecar names.
ByteAddressBuffer d_cbMain : register(t128, space1); // table 1, entry 18, 32 rows
uint4 cbMain_d(uint row) { return d_cbMain.Load4(min(row, 31u) << 4u); }
ByteAddressBuffer d_cbTile : register(t129, space1); // table 0, entry 123, 181 rows
uint4 cbTile_d(uint row) { return d_cbTile.Load4(min(row, 180u) << 4u); }
ByteAddressBuffer d_cbCam : register(t130, space1); // table 1, entry 17, 13 rows
uint4 cbCam_d(uint row) { return d_cbCam.Load4(min(row, 12u) << 4u); }
ByteAddressBuffer camBuf : register(t131, space1); // table 1, entry 3, 96 bytes
ByteAddressBuffer giBuf : register(t132, space1); // table 0, entry 28, 2048 bytes
ByteAddressBuffer envBuf : register(t133, space1); // table 0, entry 31, 1792 bytes
ByteAddressBuffer expBuf : register(t134, space1); // table 0, entry 23, 16 bytes
uint srv_bias(uint k) { return 0u; } // the root SRVs start at their views' first bytes
#else
// The root CBVs: the constant views at these table entries, read as raw bytes.
uint4 cbMain_d(uint row) { return cbv_row(ud[1].y, 18u, row); } // b128: table 1, entry 18 (byte 576), 32 rows
uint4 cbTile_d(uint row) { return cbv_row(ud[1].x, 123u, row); } // b129: table 0, entry 123 (byte 3936), 181 rows
uint4 cbCam_d(uint row) { return cbv_row(ud[1].y, 17u, row); } // b130: table 1, entry 17 (byte 544), 13 rows

// The root SRVs (t128..): the buffer views at these entries, read as raw bytes at offsets
// fixed in the code; srv_bias(k) is where root SRV t<128 + k>'s first byte lies in them.
#define camBuf           heap_raw(bytes_slot(ud[1].y, 3u)) // t128: table 1, entry 3
#define giBuf            heap_raw(bytes_slot(ud[1].x, 28u)) // t129: table 0, entry 28
#define envBuf           heap_raw(bytes_slot(ud[1].x, 31u)) // t130: table 0, entry 31
#define expBuf           heap_raw(bytes_slot(ud[1].x, 23u)) // t131: table 0, entry 23
uint srv_bias(uint k)
{
    if (k == 0u) return raw_base(ud[1].y, 3u);
    if (k == 1u) return raw_base(ud[1].x, 28u);
    if (k == 2u) return raw_base(ud[1].x, 31u);
    return raw_base(ud[1].x, 23u);
}
#endif // CAIPI_DIRECT

// The raw table SRVs (t0.. space2): buffer views read as raw bytes at offsets the code
// computes; tsrv_bias(k) is where view k's first byte lies in them.
#define probeBuf         heap_raw(bytes_slot(ud[1].x, 35u)) // table 0, entry 35
#define shBuf            heap_raw(bytes_slot(ud[1].x, 33u)) // table 0, entry 33
uint tsrv_bias(uint k)
{
    if (k == 0u) return raw_base(ud[1].x, 35u);
    return raw_base(ud[1].x, 33u);
}

// The views the translation takes as slots alone, with the
// translation's types: integer where it reads (or writes) the view as integers.
#define tileListBuf      heap_buf(view_slot(ud[1].y, 1u)) // table 1, entry 1
#define depthTex         heap_tex(view_slot(ud[1].x, 86u)) // table 0, entry 86
#define tileMaskTex      heap_utex(view_slot(ud[1].x, 56u)) // table 0, entry 56
#define altDepthTex      heap_tex(view_slot(ud[1].x, 94u)) // table 0, entry 94
#define gbufNormRoughTex heap_tex(view_slot(ud[1].y, 5u)) // table 1, entry 5
#define gbufMatTex       heap_utex(view_slot(ud[1].x, 58u)) // table 0, entry 58
#define noiseBuf         heap_buf(view_slot(ud[1].x, 48u)) // table 0, entry 48
#define hfTexA           heap_tex(view_slot(ud[1].x, 52u)) // table 0, entry 52
#define hfTexB           heap_tex(view_slot(ud[1].x, 107u)) // table 0, entry 107
#define bentNormTex      heap_tex(view_slot(ud[1].x, 100u)) // table 0, entry 100
#define skyMapTex        heap_tex(view_slot(ud[1].x, 92u)) // table 0, entry 92
#define probeAgeBuf      heap_buf(view_slot(ud[1].x, 46u)) // table 0, entry 46
#define giFlagsTex       heap_utex(view_slot(ud[1].y, 8u)) // table 1, entry 8
#define probeAtlasTex    heap_tex(view_slot(ud[1].x, 79u)) // table 0, entry 79
#define gbufSpecNormTex  heap_tex(view_slot(ud[1].y, 10u)) // table 1, entry 10
#define probeColorBuf    heap_buf(view_slot(ud[1].y, 0u)) // table 1, entry 0
#define uavTab1_352      heap_rw(view_slot(ud[1].y, 11u)) // table 1, entry 11
#define uavTab1_384      heap_rw(view_slot(ud[1].y, 12u)) // table 1, entry 12
#define uavTab1_416      heap_rw(view_slot(ud[1].y, 13u)) // table 1, entry 13
#define uavTab1_448      heap_rw(view_slot(ud[1].y, 14u)) // table 1, entry 14
#define uavTab1_480      heap_rw(view_slot(ud[1].y, 15u)) // table 1, entry 15
#define uavTab1_512      heap_rw(view_slot(ud[1].y, 16u)) // table 1, entry 16

static const uint RAW_MAX_OFFSET = 2147483584u;
static const uint BUF_MAX_INDEX  = 134217727u;

static const float INV_PI = 0.318309873f;

uint raw_off(uint base_off, uint off)
{
    uint sum = base_off + off;
    return min(select(sum < base_off, off, sum), RAW_MAX_OFFSET);
}

float3 decode_oct24(float3 rgb)
{
    uint3 n8 = uint3(255.0f * rgb);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 e = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    float nz = 1.0f - abs(e.x) - abs(e.y);
    float t  = saturate(-nz);
    float2 xy = e + select(e >= 0.0f, -t, t);
    return normalize(float3(xy, nz));
}

float3 decode_norm8x3(uint w)
{
    float3 n = mad(0.00784313772f, float3(w & 255u, (w >> 8u) & 255u, (w >> 16u) & 255u), -1.0f);
    return normalize(n);
}

float3 reconstruct_ray(float2 ndc, float4 cam8, float4 cam24, float3 cam40)
{
    return float3(
        mad(cam8.z,  ndc.x, mad(cam8.w,  ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
}

uint pack_rgb9e5(float3 rgb)
{
    float3 c = min(max(rgb, 0.0f), 65408.0f);
    float maxC = max(1.52587891e-05f, max(c.x, max(c.y, c.z)));
    uint e = (asuint(maxC) + 125845504u) & 2139095040u;
    float bias = asfloat(e);
    uint r = asuint(bias + c.x) & 511u;
    uint g = asuint(bias + c.y);
    uint b = asuint(bias + c.z);
    return ((e << 4u) + 268435456u) | (b << 18u) | (g << 9u) | r;
}

float hash24_to_unit(uint seed)
{
    uint h = seed & 16777215u;
    h = h * 12616645u + 1013904223u;
    h ^= (h >> 12u);
    h = (h & 16777215u) * 12616645u + 1289706101u;
    h ^= (h >> 12u);
    h = (h & 16777215u) * 12616645u + 1640531513u;
    h = (h & 16777215u) ^ (h >> 12u);
    return (float)h * 5.96046448e-08f;
}

struct SHBasis
{
    float b0, b1, b2, b3, b4, b5, b6, b7, b8;
};

float3 eval_probe_sh(uint shBase, int probeIdx, SHBasis b)
{
    uint elemOff = asuint(probeIdx) * 56u;
    uint4 u0 = shBuf.Load4(raw_off(shBase, elemOff));
    uint4 u1 = shBuf.Load4(raw_off(shBase, elemOff + 16u));
    uint4 u2 = shBuf.Load4(raw_off(shBase, elemOff + 32u));
    uint2 u3 = shBuf.Load2(raw_off(shBase, elemOff + 48u));

#ifdef CAIPI_FP16_SH
    float16_t3 r0 = float16_t3(asfloat16(uint16_t(u0.x)),        asfloat16(uint16_t(u0.x >> 16u)), asfloat16(uint16_t(u0.y)));
    float16_t3 r1 = float16_t3(asfloat16(uint16_t(u0.y >> 16u)), asfloat16(uint16_t(u0.w >> 16u)), asfloat16(uint16_t(u1.y >> 16u)));
    float16_t3 r2 = float16_t3(asfloat16(uint16_t(u0.z)),        asfloat16(uint16_t(u0.z >> 16u)), asfloat16(uint16_t(u0.w)));
    float16_t3 r3 = float16_t3(asfloat16(uint16_t(u1.x)),        asfloat16(uint16_t(u1.x >> 16u)), asfloat16(uint16_t(u1.y)));
    float16_t3 r4 = float16_t3(asfloat16(uint16_t(u1.z)),        asfloat16(uint16_t(u1.z >> 16u)), asfloat16(uint16_t(u1.w)));
    float16_t3 r5 = float16_t3(asfloat16(uint16_t(u2.x)),        asfloat16(uint16_t(u2.x >> 16u)), asfloat16(uint16_t(u2.y)));
    float16_t3 r6 = float16_t3(asfloat16(uint16_t(u2.z)),        asfloat16(uint16_t(u2.z >> 16u)), asfloat16(uint16_t(u2.w)));
    float16_t3 r7 = float16_t3(asfloat16(uint16_t(u1.w >> 16u)), asfloat16(uint16_t(u2.y >> 16u)), asfloat16(uint16_t(u2.w >> 16u)));
    float16_t3 r8 = float16_t3(asfloat16(uint16_t(u3.x)),        asfloat16(uint16_t(u3.x >> 16u)), asfloat16(uint16_t(u3.y)));

    float16_t3 acc16 = r0 * (float16_t)b.b0;
    acc16 = mad(r1, (float16_t)b.b1, acc16);
    acc16 = mad(r2, (float16_t)b.b2, acc16);
    acc16 = mad(r3, (float16_t)b.b3, acc16);
    acc16 = mad(r4, (float16_t)b.b4, acc16);
    acc16 = mad(r5, (float16_t)b.b5, acc16);
    acc16 = mad(r6, (float16_t)b.b6, acc16);
    acc16 = mad(r7, (float16_t)b.b7, acc16);
    acc16 = mad(r8, (float16_t)b.b8, acc16);
    float3 acc = (float3)acc16;
    return select(isfinite(acc), max(0.0f, acc), 0.0f);
#else
    float3 r0 = float3(f16tof32(u0.x),       f16tof32(u0.x >> 16u), f16tof32(u0.y));
    float3 r1 = float3(f16tof32(u0.y >> 16u), f16tof32(u0.w >> 16u), f16tof32(u1.y >> 16u));
    float3 r2 = float3(f16tof32(u0.z),       f16tof32(u0.z >> 16u), f16tof32(u0.w));
    float3 r3 = float3(f16tof32(u1.x),       f16tof32(u1.x >> 16u), f16tof32(u1.y));
    float3 r4 = float3(f16tof32(u1.z),       f16tof32(u1.z >> 16u), f16tof32(u1.w));
    float3 r5 = float3(f16tof32(u2.x),       f16tof32(u2.x >> 16u), f16tof32(u2.y));
    float3 r6 = float3(f16tof32(u2.z),       f16tof32(u2.z >> 16u), f16tof32(u2.w));
    float3 r7 = float3(f16tof32(u1.w >> 16u), f16tof32(u2.y >> 16u), f16tof32(u2.w >> 16u));
    float3 r8 = float3(f16tof32(u3.x),       f16tof32(u3.x >> 16u), f16tof32(u3.y));

    float3 acc = r0 * b.b0;
    acc = mad(r1, b.b1, acc);
    acc = mad(r2, b.b2, acc);
    acc = mad(r3, b.b3, acc);
    acc = mad(r4, b.b4, acc);
    acc = mad(r5, b.b5, acc);
    acc = mad(r6, b.b6, acc);
    acc = mad(r7, b.b7, acc);
    acc = mad(r8, b.b8, acc);
    return max(0.0f, acc);
#endif
}

[WaveSize(32)]
[numthreads(8, 4, 1)]
void main(uint3 gid : SV_GroupID, uint3 gtid : SV_GroupThreadID)
{
    const uint groupId = gid.x + ud[1].z;

    // 1. Load main CBV and resolve tile-dispatched pixel coordinate.
    uint4 cbMain496 = cbMain_d(31);
    const int   maxLayers        = asint(cbMain496.y);
    const uint  checkerboardMode = cbMain496.z;
    const float bentPowDefault   = asfloat(cbMain496.w);

    uint shiftAmt = select(checkerboardMode != 0u, 2u, 3u);
    uint maskAmt  = select(checkerboardMode != 0u, 2u, 6u);
    uint tileWord = WaveReadLaneFirst(asuint(tileListBuf[min(groupId >> shiftAmt, BUF_MAX_INDEX)].x));

    uint localX = ((groupId << 3u) & 8u) + gtid.x;
    uint localY = ((groupId & maskAmt) << 1u) + gtid.y;
    uint pixX   = (tileWord & 65535u) + localX;
    uint pixY   = (tileWord >> 16u) + select(checkerboardMode != 0u, ((tileWord + localX) & 1u) + (localY << 1u), localY);
    const uint2 pix = uint2(pixX, pixY);

    float4 screenParams = asfloat(cbMain_d(1));
    if (((float)pixX > screenParams.x - 1.0f) | ((float)pixY > screenParams.y - 1.0f))
    {
        return;
    }

    uint2 cbMain32zw = cbMain_d(2).zw; // +32 .zw
    const uint frameIndex = cbMain32zw.x;
    const uint packFlag   = cbMain32zw.y;

    // 2. Depth == 0 or optional 16x16 tile skip mask -> unified early clear.
    float depth = depthTex.Load(int3(pix, 0)).x;

    bool doClear = (depth == 0.0f);
    if (!doClear)
    {
        uint2 tileEnable = cbTile_d(157).zw; // +2512 .zw
        if ((tileEnable.x != 0u) & (tileEnable.y != 0u))
        {
            doClear = (asuint(tileMaskTex.Load(int3(pix >> 4u, 0)).x) != 0u);
        }
    }

    if (doClear)
    {
        if (packFlag != 0u)
        {
            RWTexture2D<float4> outDiffP = uavTab1_480;
            outDiffP[pix] = 0.0f;
        }
        else
        {
            RWTexture2D<float4> outDiffU = uavTab1_448;
            outDiffU[pix] = 0.0f;
        }
        return;
    }

    // 3. Load G-buffer, camera basis, blue noise, and heightfield tint.
    const float2 uv = saturate((float2(pix) + 0.5f) * screenParams.zw);

    const uint camBias = srv_bias(0u);
    float4 cam8  = asfloat(camBuf.Load4(camBias + 8u));
    float4 cam24 = asfloat(camBuf.Load4(camBias + 24u));
    float3 cam40 = asfloat(camBuf.Load3(camBias + 40u));
    float4 cam68 = asfloat(camBuf.Load4(camBias + 68u));

    float2 fullPixF = cam68.xy * uv;
    uint2  fullPix  = uint2(fullPixF);
    float2 fullNdc  = float2(
        mad(cam68.z + cam68.z, (float)fullPix.x + 0.5f, -1.0f),
        mad(-(cam68.w + cam68.w), (float)fullPix.y + 0.5f, 1.0f));
    float3 rayDir   = reconstruct_ray(fullNdc, cam8, cam24, cam40);
    float3 viewDir  = normalize(rayDir);

    bool useAltDepth = (cbMain_d(20).y & 1u) != 0u;
    float fullDepth = useAltDepth
        ? abs(altDepthTex.Load(int3(fullPix, 0)).x)
        : depthTex.Load(int3(fullPix, 0)).x;

    float linearZ    = cam8.x / ((cam8.y + 1.0f) - fullDepth);
    float invLinearZ = 1.0f / linearZ;
    float3 posRel    = rayDir * linearZ;

    float3 camNegPos = asfloat(cbCam_d(12).xyz);
    float3 worldPos  = posRel - camNegPos;

    float4 normRough = gbufNormRoughTex.Load(int3(pix, 0));
    float3 N = decode_oct24(normRough.xyz);
    float  roughLin = (float)(((uint)(255.0f * normRough.w)) & 127u) * 0.00787401572f;
    float  roughSq  = max(0.00100000005f, roughLin * roughLin);

    bool  isFoliage   = ((asuint(gbufMatTex.Load(int3(fullPix, 0)).y) >> 3u) & 1u) != 0u;
    float foliageMask = select(isFoliage, 1.0f, 0.0f);

    // 128x128x8 blue noise volume.
    uint noiseIdx = (pixX & 127u) | ((pixY << 7u) & 16256u) | ((frameIndex << 14u) & 114688u);
    uint noiseWord = asuint(noiseBuf[noiseIdx].x);
    float2 bnXY = ((float2(noiseWord & 255u, (noiseWord >> 8u) & 255u) + 0.5f) * 0.00390625f) * 2.0f - 1.0f;
    uint   bnZBits = asuint(((float)((noiseWord >> 16u) & 255u) + 0.5f) * 0.00390625f);

    // Load GI grid & environment heightfield parameters.
    const uint giBias  = srv_bias(1u);
    const uint envBias = srv_bias(2u);

    float  hfMinZ = asfloat(envBuf.Load(envBias + 1744u));
    float3 hfP0   = asfloat(envBuf.Load3(envBias + 1756u)); // maxZ, scaleX, scaleY
    float2 hfBias = asfloat(envBuf.Load2(envBias + 1772u));

    uint3  gridMeta = giBuf.Load3(giBias + 1796u); // gridW, gridH, cellSize
    const uint  gridW = gridMeta.x;
    const uint  gridH = gridMeta.y;
    const float cellSizeF = (float)gridMeta.z;

    float4 gi1944 = asfloat(giBuf.Load4(giBias + 1944u)); // fogSlope, fogBias, hfFadeRange, hfStrength
    float4 gi1960 = asfloat(giBuf.Load4(giBias + 1960u)); // tintA.rgb, tintB.r
    float4 gi1976 = asfloat(giBuf.Load4(giBias + 1976u)); // tintB.g, tintB.b, unused, hfHeightBias

    float2 hfUV = mad(hfP0.yz, worldPos.xy, hfBias);
    float hfTex0 = hfTexA.SampleLevel(s0, hfUV, 0.0f).x;
    float hfTex1 = hfTexB.SampleLevel(s0, hfUV, 0.0f).x;

    float invHfRange = 1.0f / gi1944.z;
    invHfRange = select(isinf(invHfRange), abs(invHfRange), invHfRange);
    float hfDelta = mad(-(hfP0.x - hfMinZ), hfTex0, worldPos.z - hfMinZ) - gi1976.w;
    float tHeight = saturate(mad(-gi1944.z, hfTex1, hfDelta) * invHfRange);
    float tDist   = max(0.0f, (1.0f - foliageMask) - saturate(mad(linearZ, gi1944.x, gi1944.y)));
    float3 tintC  = lerp(gi1960.xyz, float3(gi1960.w, gi1976.xy), tDist);
    float  tMask  = saturate(hfTex1 * gi1944.w);
    float3 hfTint = lerp(1.0f, tintC, tMask * (1.0f - tHeight));

    // Jittered probe-grid coordinate with surface-plane attenuation.
    float  jitterScale = asfloat(cbMain_d(6).z); // +96 .z
    float2 jitterDir   = bnXY * jitterScale;
    uint2  jitPix      = uint2(mad(cellSizeF, jitterDir, fullPixF));
    float2 jitNdc      = float2(
        mad(cam68.z + cam68.z, (float)jitPix.x + 0.5f, -1.0f),
        mad(-(cam68.w + cam68.w), (float)jitPix.y + 0.5f, 1.0f));
    float3 jitRay   = reconstruct_ray(jitNdc, cam8, cam24, cam40);
    float  jitDepth = useAltDepth
        ? abs(altDepthTex.Load(int3(jitPix, 0)).x)
        : depthTex.Load(int3(jitPix, 0)).x;
    float  jitZ     = cam8.x / ((cam8.y + 1.0f) - jitDepth);
    float3 jitPos   = jitRay * jitZ;

    float negPlaneD = -dot(posRel, N);
    float relPlaneD = abs(dot(jitPos, N) + negPlaneD) * invLinearZ;
    float jitAtten  = mad(exp2(-10000.0f * (relPlaneD * relPlaneD)), 0.75f, 0.25f);
    float2 gridPos  = mad(jitAtten, jitterDir, fullPixF / cellSizeF);

    // 4. Unified 6-pass probe-grid reservoir sampling (2x2 footprint + 2 fallback neighbors).
    const uint probeBase = tsrv_bias(0u);

    int4   topIdx    = int4(-1, -1, -1, -1);
    float4 topWeight = 0.0f;
    int    bestFallbackIdx   = -1;
    float  bestFallbackScore = 0.0f;
    int    risIdx            = -1;
    float  risWeightSum      = 0.0f;

    if (maxLayers > 0)
    {
        const int    maxGridX   = (int)gridW - 1;
        const int    maxGridY   = (int)gridH - 1;
        const uint   gridStride = gridW * gridH;
        const float2 gridSizeF  = float2((float)gridW, (float)gridH);
        const float  invSafeZ   = 1.0f / max(9.99999975e-06f, linearZ);
#ifdef CAIPI_FAST_FG
        const int    layerCap   = min(maxLayers, 8);
#else
        const int    layerCap   = min(maxLayers, 4096);
#endif

        const int2   baseCell = int2(gridPos - 0.5f);
        const int2   curCell  = int2(gridPos);
        const float2 cellDiff = (0.5f - gridPos) + floor(gridPos);
        const int    stepX    = select(cellDiff.x < 0.0f, -1, select(cellDiff.x > 0.0f, 1, 0));
        const int    stepY    = select(cellDiff.y < 0.0f, -1, select(cellDiff.y > 0.0f, 1, 0));

        [loop]
        for (uint pass = 0u; pass < 6u; ++pass)
        {
            if ((pass >= 4u) & (risWeightSum != 0.0f))
            {
                break;
            }

            int cx = select(pass < 4u, baseCell.x + (int)(pass >> 1u), select(pass == 4u, curCell.x + stepX, curCell.x));
            int cy = select(pass < 4u, baseCell.y + (int)(pass & 1u),  select(pass == 4u, curCell.y,         curCell.y + stepY));
            uint cellIdx = (uint)clamp(cy, 0, maxGridY) * gridW + (uint)clamp(cx, 0, maxGridX);

            [loop]
            for (int layer = 0; layer < layerCap; ++layer)
            {
                uint probeIdx = (uint)layer * gridStride + cellIdx;
                uint3 pRaw = probeBuf.Load3(raw_off(probeBase, probeIdx * 12u));
                float pZ = asfloat(pRaw.y);
                if (pZ < 0.0f)
                {
                    break;
                }

                uint pWord0 = pRaw.x;
                float2 pUV  = (float2(pWord0 & 8191u, (pWord0 >> 13u) & 8191u) + 0.5f) * cam68.zw;
                float2 pNdc = float2(mad(pUV.x, 2.0f, -1.0f), mad(pUV.y, -2.0f, 1.0f));
                float3 pPos = reconstruct_ray(pNdc, cam8, cam24, cam40) * pZ;
                float3 pN   = decode_norm8x3(pRaw.z);

                float2 dGrid = mad(gridSizeF, pUV, -gridPos);
                float wSpatial = exp2(-2.88539004f * dot(dGrid, dGrid));
                float ndot     = max(0.0f, dot(pN, N));
                float pPlaneD  = abs(dot(pPos, N) + negPlaneD) * invLinearZ;
                float wPlane   = exp2(-500000.0f * (pPlaneD * pPlaneD));
                float absDz    = abs(pZ - linearZ);
                float wDepth   = saturate(mad(-1.33333337f, absDz * invSafeZ, 1.0f));
                float w        = ((ndot * ndot) * wSpatial) * wPlane * wDepth;

                float fbScore = max(0.5f, ndot) / (absDz + 1.0f);
                if (fbScore > bestFallbackScore)
                {
                    bestFallbackScore = fbScore;
                    bestFallbackIdx   = (int)probeIdx;
                }

                if (w > 0.0f)
                {
                    risWeightSum += w;
                    float u = hash24_to_unit(probeIdx + bnZBits);
                    if (u < (w / risWeightSum))
                    {
                        risIdx = (int)probeIdx;
                    }

#ifdef CAIPI_FAST_FG
                    uint  minSlot = (topWeight.y < topWeight.x) ? 1u : 0u;
                    float minW    = min(topWeight.x, topWeight.y);
                    float key     = u * w;
                    if (key > minW)
                    {
                        topIdx.xy    = select(uint2(0u, 1u) == minSlot, (int)probeIdx, topIdx.xy);
                        topWeight.xy = select(uint2(0u, 1u) == minSlot, w,             topWeight.xy);
                    }
#else
                    uint  minSlot = 0u;
                    float minW    = topWeight.x;
                    if (topWeight.y < minW) { minSlot = 1u; minW = topWeight.y; }
                    if (topWeight.z < minW) { minSlot = 2u; minW = topWeight.z; }
                    if (topWeight.w < minW) { minSlot = 3u; minW = topWeight.w; }

                    float key = exp2(log2(u) / w);
                    if (key > minW)
                    {
                        topIdx    = select(uint4(0u, 1u, 2u, 3u) == minSlot, (int)probeIdx, topIdx);
                        topWeight = select(uint4(0u, 1u, 2u, 3u) == minSlot, w,             topWeight);
                    }
#endif
                }

                if ((pWord0 & 0x80000000u) == 0u)
                {
                    break;
                }
            }
        }
    }

    const bool noProbeFound  = (risWeightSum == 0.0f);
    const int  selectedProbe = select(risIdx != -1, risIdx, bestFallbackIdx);

    // 5. 5-tap bent-normal cross filter (1-tap center under CAIPI_FAST_FG) and cone-clamped L2 SH basis.
    float3 bnC = mad(bentNormTex.Load(int3(pixX, pixY, 0)).xyz, 2.0f, -1.0f);
#ifdef CAIPI_FAST_FG
    float3 bentVec = bnC;
    float  bentLen = length(bentVec);
#else
    float3 bnR = mad(bentNormTex.Load(int3(pix, 0), int2( 1,  0)).xyz, 2.0f, -1.0f);
    float3 bnL = mad(bentNormTex.Load(int3(pix, 0), int2(-1,  0)).xyz, 2.0f, -1.0f);
    float3 bnD = mad(bentNormTex.Load(int3(pix, 0), int2( 0,  1)).xyz, 2.0f, -1.0f);
    float3 bnU = mad(bentNormTex.Load(int3(pix, 0), int2( 0, -1)).xyz, 2.0f, -1.0f);

    float wR = select(dot(bnR, N) > 0.0f, 0.800000012f, 0.0f);
    float wL = select(dot(bnL, N) > 0.0f, 0.800000012f, 0.0f);
    float wD = select(dot(bnD, N) > 0.0f, 0.800000012f, 0.0f);
    float wU = select(dot(bnU, N) > 0.0f, 0.800000012f, 0.0f);

    float invBnW   = 1.0f / (1.0f + wR + wL + wD + wU);
    float3 bnAvg   = (bnC + wR * bnR + wL * bnL + wD * bnD + wU * bnU) * invBnW;
    float bnLenAvg = (length(bnC) + wR * length(bnR) + wL * length(bnL) + wD * length(bnD) + wU * length(bnU)) * invBnW;
    float3 bentVec = normalize(bnAvg) * bnLenAvg;
    float  bentLen = length(bentVec);
#endif

    float4 cbMain224 = asfloat(cbMain_d(14));
    float3 shDir   = N;
    float  aoFinal = bentLen;
    float  coneCos = -1.0f;
    if (bentLen < 1.0f)
    {
        float camScale = asfloat(cbCam_d(5).y); // +80 .y
        float distT    = saturate(0.0500000007f * camScale * cam68.y * invLinearZ);
        float pExp     = lerp(cbMain224.x, select(isFoliage, cbMain224.y, bentPowDefault), distT);
        aoFinal        = exp2(pExp * log2(max(bentLen, 1e-6f)));

        float aoWeight = asfloat(cbMain_d(13).w); // +208 .w
        float aoBlend  = mad(aoWeight, aoFinal - 1.0f, 1.0f);
        coneCos        = saturate(1.0f - aoBlend);
        if (aoBlend > 0.0f && bentLen > 1e-5f)
        {
            float3 bentUnit = bentVec / max(aoFinal, 1e-6f);
            shDir = normalize(lerp(bentUnit, N, aoBlend));
        }
    }

    float c2 = coneCos * coneCos;
    float oneMinusC2 = 1.0f - c2;
    float z1 = 0.488602519f * mad(-c2, coneCos, 1.0f);
    float z2 = mad(3.0f, mad(-c2, c2, 1.0f), -2.0f * oneMinusC2);

    SHBasis shB;
    shB.b0 = 0.886227012f * oneMinusC2;
    shB.b1 = (2.09439516f * shDir.x) * z1;
    shB.b2 = (2.09439516f * shDir.y) * z1;
    shB.b3 = (2.09439516f * shDir.z) * z1;
    shB.b4 = (0.858085513f * shDir.x * shDir.z) * z2;
    shB.b5 = (0.858085513f * shDir.y * shDir.z) * z2;
    shB.b6 = (0.858085513f * shDir.x * shDir.y) * z2;
    shB.b7 = (0.429042757f * (shDir.x * shDir.x - shDir.y * shDir.y)) * z2;
    shB.b8 = mad(shDir.z * shDir.z, 0.743123889f, -0.247707963f) * z2;

    // 6. Unified L2 SH evaluation across top-4 probes (plus single-probe fallback if sum == 0).
    const uint shBase = tsrv_bias(1u);

    float3 shAcc      = 0.0f;
    float  shWSum     = 0.0f;
    float3 fallbackSh = 0.0f;

#ifdef CAIPI_FAST_FG
    // Top-2 SH probes + fallback (cuts shBuf reads and L2 SH math in half).
    [loop]
    for (uint k = 0u; k < 3u; ++k)
    {
        bool isFallback = (k == 2u);
        int pid = select(k == 0u, topIdx.x, select(k == 1u, topIdx.y, selectedProbe));
        float pw = select(k == 0u, topWeight.x, select(k == 1u, topWeight.y, 0.0f));
#else
    [loop]
    for (uint k = 0u; k < 5u; ++k)
    {
        bool isFallback = (k == 4u);
        int pid = select(k == 0u, topIdx.x,
                  select(k == 1u, topIdx.y,
                  select(k == 2u, topIdx.z,
                  select(k == 3u, topIdx.w, selectedProbe))));
        float pw = select(k == 0u, topWeight.x,
                   select(k == 1u, topWeight.y,
                   select(k == 2u, topWeight.z,
                   select(k == 3u, topWeight.w, 0.0f))));
#endif
        bool active = select(isFallback, shWSum == 0.0f, (pw > 0.0f) & (pid != -1));
        if (active)
        {
            float3 rgb = eval_probe_sh(shBase, pid, shB);
            if (isFallback)
            {
                fallbackSh = rgb;
            }
            else
            {
                float3 comp = select(rgb > 1.0f, sqrt(rgb), rgb);
                shAcc  = mad(comp, pw, shAcc);
                shWSum += pw;
            }
        }
    }

    float2 expCur = asfloat(expBuf.Load2(srv_bias(3u)));

    float3 diffIrr;
    if (shWSum > 0.0f)
    {
        float3 avg = shAcc / shWSum;
        float3 expanded = select(avg > 1.0f, avg * avg, avg);
        diffIrr = (expanded * INV_PI) * expCur.x;
    }
    else
    {
        diffIrr = (fallbackSh * INV_PI) * expCur.x;
    }

    // 7. Distant ambient tint and sky fallback.
    float4 cbMain416  = asfloat(cbMain_d(26));
    float  cbMain464z = asfloat(cbMain_d(29).z); // +464 .z
    float  distFade   = lerp(
        saturate(mad(linearZ, cbMain416.x, cbMain416.y)),
        saturate(mad(linearZ, cbMain416.z, cbMain416.w)),
        cbMain464z);

    float3 ambientTint = asfloat(giBuf.Load3(giBias + 2016u));
    diffIrr = mad(ambientTint, distFade * foliageMask, diffIrr);

    float skyWeight = asfloat(giBuf.Load(giBias + 1860u));
    if (skyWeight > 0.0f)
    {
        float2 cbMain432  = asfloat(cbMain_d(27).xy);
        float  skyExp     = asfloat(giBuf.Load(giBias + 1868u));
        float  skyLodMax  = asfloat(cbTile_d(138).w); // +2208 .w
        float4 skyUVXform = asfloat(cbTile_d(139));
        float3 envSkyTint = asfloat(envBuf.Load3(envBias + 1276u));

        float hTerm  = exp2(skyExp * log2(saturate(mad(worldPos.z, cbMain432.x, cbMain432.y))));
        float skyLod = skyLodMax * saturate(1.0f - hTerm);
        float2 skyUV = mad(skyUVXform.zw, worldPos.xy, skyUVXform.xy);

        float3 skySample = skyMapTex.SampleLevel(s1, skyUV, skyLod).xyz;

        float4 skyCircle = asfloat(cbTile_d(141));
        float3 skyAdd    = asfloat(cbTile_d(180).yzw); // +2880 .yzw

        float skyGain  = skyWeight * (distFade * aoFinal);
        float nzBias   = 0.100000001f - N.z;
        float nzWeight = mad(saturate(1.0f - nzBias), hTerm, saturate(nzBias));
        float3 skyContrib = (mad(skySample, skyGain, skyAdd) * envSkyTint) * nzWeight;

        float radialFade = 1.0f;
        if (skyCircle.z != -1.0f)
        {
            float dist2D = length(worldPos.xy - skyCircle.xy);
            float t = saturate(mad(skyCircle.z, dist2D, -skyCircle.w) / (1.0f - skyCircle.w));
            radialFade = mad(t * t, mad(-2.0f, t, 3.0f), 9.99999975e-05f);
        }
        diffIrr = mad(skyContrib, radialFade, diffIrr);
    }

    float3 diffFinal = (diffIrr * hfTint) * expCur.y;
    if (packFlag != 0u)
    {
        RWTexture2D<float4> outDiffP = uavTab1_480;
        outDiffP[pix] = asfloat(pack_rgb9e5(diffFinal)).xxxx;
    }
    else
    {
        RWTexture2D<float4> outDiffU = uavTab1_448;
        outDiffU[pix] = float4(diffFinal, 0.0f);
    }

    // 8. Store GI roughness/probe-age metadata.
    const uint probeMetaIdx = min(asuint(selectedProbe), BUF_MAX_INDEX);
    uint  ageByte = asuint(probeAgeBuf[probeMetaIdx].y);
    float agePow  = asfloat(cbMain_d(8).x);
    float ageVal  = exp2(agePow * log2(mad(-0.00392156886f, (float)ageByte, 1.0f)));

    float bentDotN = saturate(1.17647052f * dot(shDir * bentLen, N));
    uint  metaWord = select(noProbeFound, 128u, 0u) | ((uint)(7.0f * bentDotN) << 4u) | (uint)(15.0f * ageVal);
    RWTexture2D<float4> outMetaTex = uavTab1_352;
    outMetaTex[pix] = float4(asfloat(metaWord), 0.0f, 0.0f, 0.0f);

    // 9. Specular octahedral probe atlas lookups (unified [loop] sharing tangent basis & probe header).
    uint giFlags = asuint(giFlagsTex.Load(int3(pix, 0)).y);
    const uint lobes = giFlags & 12u;
    const bool doSpec1 = (lobes & 4u) != 0u;
    const bool isEvenPix = ((pixX | pixY) & 1u) == 0u;

    RWTexture2D<float4> outSpec1Tex = uavTab1_384;
    if (!doSpec1)
    {
        outSpec1Tex[pix] = 0.0f;
    }

    uint3 selProbeRaw = 0u;
    if ((lobes != 0u) | isEvenPix)
    {
        selProbeRaw = probeBuf.Load3(raw_off(probeBase, asuint(selectedProbe) * 12u));
    }

    // 10. Half-resolution 6-5-5 probe depth-offset output (even pixels only).
    // Done BEFORE the specular lobe loop so cam40, cam68, posRel.z, probeMetaIdx and
    // selProbeRaw.xy die before the heavy specular registers open.
    if (isEvenPix)
    {
        float2 pNdc = float2(
            mad(cam68.z + cam68.z, (float)(selProbeRaw.x & 8191u) + 0.5f, -1.0f),
            mad(-(cam68.w + cam68.w), (float)((selProbeRaw.x >> 13u) & 8191u) + 0.5f, 1.0f));
        float pRayZ = mad(cam40.x, pNdc.x, mad(cam40.y, pNdc.y, cam40.z));
        float dz    = mad(-pRayZ, asfloat(selProbeRaw.y), posRel.z);

        float invRange = asfloat(cbTile_d(172).w); // +2752 .w
        uint p16 = asuint(probeColorBuf[probeMetaIdx].x);

        float c0 = saturate((float)(p16 & 63u) * 0.0158730168f);
        c0 = saturate(mad(invRange, c0, dz) / invRange);

        // Truncating 31 * (v * float(1/31)) loses one only for 17, 21, 25, 29 (bit pattern 1xx01).
        uint roundDown = p16 & (p16 >> 4u) & ~(p16 >> 1u) & 0x0840u;
        uint packed16 = (uint)(63.0f * c0) | ((p16 & 0xffc0u) - roundDown);
        RWTexture2D<float4> outHalfTex = uavTab1_512;
        outHalfTex[pix >> 1u] = asfloat(packed16).xxxx;
    }

    if (lobes != 0u)
    {
        float2 invAtlasSize = asfloat(giBuf.Load2(giBias + 1812u));
        float  mipScale     = asfloat(cbMain_d(16).y); // +256 .y
        float3 pN           = decode_norm8x3(selProbeRaw.z);

        // Shared Frisvad/Duff tangent basis and atlas tile origin for both specular lobes.
        float s        = select(pN.z >= 0.0f, 1.0f, -1.0f);
        float invDenom = 1.0f / (pN.z + s);
        float a        = pN.y * invDenom;
        float b        = pN.x * invDenom;
        float ab       = a * pN.x;
        float3 basisX  = float3(mad(b, s * pN.x, -1.0f), s * ab, s * pN.x);
        float3 basisY  = float3(ab, mad(a, pN.y, -s), pN.y);
        float2 tileXY  = float2((float)((asuint(selectedProbe) << 3u) & 2040u), (float)((asuint(selectedProbe) >> 5u) & 134217720u));

        // Consume requested lobes without skipping dead iterations.
        [loop]
        for (uint pending = lobes; ; pending = 8u)
        {
            bool first = (pending & 4u) != 0u;
            float3 surfN = N;
            float  rSq   = roughSq;
            if (first)
            {
                float4 specNR = gbufSpecNormTex.Load(int3(pix, 0));
                surfN = decode_oct24(specNR.xyz);
                rSq   = max(0.00100000005f, specNR.w * specNR.w);
            }

            float3 R  = mad(surfN, -2.0f * dot(viewDir, surfN), viewDir);
            float  lx = dot(R, basisX);
            float  ly = dot(R, basisY);
            float  lz = dot(R, pN);

            float ax = abs(lx);
            float ay = abs(ly);
            float t  = min(ax, ay) / (max(ax, ay) + 5.42101086e-20f);
            float poly = mad(t, -0.0251390971f, 0.0419038832f);
            poly = mad(poly, t, 0.08817707f);
            poly = mad(poly, t, -0.247333735f);
            poly = mad(poly, t, 0.00615720171f);
            poly = mad(poly, t, 0.636226535f);
            float phi = select(ax < ay, mad(-poly, t, 0.999995947f), mad(poly, t, 4.06758545e-06f));

            float r  = sqrt(1.0f - abs(lz));
            float v  = r * phi;
            float u  = mad(r, -phi, r);
            float eu = asfloat(asuint(select(lz < 0.0f, 1.0f - v, u)) ^ (asuint(lx) & 0x80000000u));
            float ev = asfloat(asuint(select(lz < 0.0f, 1.0f - u, v)) ^ (asuint(ly) & 0x80000000u));
            float2 octUV = mad(float2(eu + ev, eu - ev), 0.5f, 0.5f);

            float mipF    = min(2.0f, log2(mad(8.0f, max(0.0f, mad(mipScale, rSq, -0.125f)), 1.0f)));
            float mip0    = floor(mipF);
            float mip1    = mip0 + 1.0f;
            float mipFrac = frac(mipF);

            // Fold exact power-of-two scale (8.0f) into reciprocal.
            float res0 = (float)(8u >> (uint)mip0);
            float2 uv0 = mad(clamp(octUV * res0, 0.5f, res0 - 0.5f), 8.0f / res0, tileXY) * invAtlasSize;
            float3 s0rgb = probeAtlasTex.SampleLevel(s0, uv0, mip0).xyz;

            float res1 = res0 * 0.5f;
            float2 uv1 = mad(clamp(octUV * res1, 0.5f, res1 - 0.5f), 8.0f / res1, tileXY) * invAtlasSize;
            float3 s1rgb = probeAtlasTex.SampleLevel(s0, uv1, mip1).xyz;

            float3 specRGB = lerp(s0rgb, s1rgb, mipFrac);
            if (first)
            {
                float x     = min(10.0f, 0.0199999996f * linearZ);
                float exP   = exp2(1.44269502f * x);
                float exN   = exp2(-1.44269502f * x);
                float th    = saturate((exP - exN) / (exP + exN));
                float aoExp = max(cbMain224.z, cbMain224.w * (th * th));
                float aoScale = exp2(log2(saturate(bentDotN)) * aoExp);
                outSpec1Tex[pix] = float4(specRGB * aoScale, 0.0f);
            }
            else
            {
                RWTexture2D<float4> outSpec2Tex = uavTab1_416;
                outSpec2Tex[pix] = float4(specRGB, 0.0f);
            }
            if (pending != 12u)
                break;
        }
    }
}
