// 7c649c422f6208e4, pixel: PS_Composite, the final picture's full-screen pass (one triangle from vertex program
// 7affbd5bbaa830f3, which stays the translation; no depth test, no blend; writes SV_Target0 only, console 0x163c
// exp mrt0). Night of 19/12 rewrite, read from the console listing (`caipi shader-info --disasm`), with the
// section names of another reading of the same program (whose code is not used: it changes NaN cases and
// the med3s).
//
// What it does, in console order:
//   scene colour (B+0x4c0) x vertical and horizontal three-stop grading gradients (constants 0x290-0x31c and the
//   texels (2,0) and (3,0) of B+0x80); optional blur blend (0x50, B+0x480) by the vignette falloff (0x250-0x28c);
//   x exposure (A+0x80 dword 0); vignette tint (0x260); then on 0x514 either the 3D-LUT path (local exposure
//   from a bilateral grid 0x3c0 / B+0x4a0 / B+0x3a0 / texel (4,0); bloom B+0x4e0 at a blue-noise jitter;
//   optional power curve 0x524; optional per-channel 1D LUT 0x500 / B+0x2c0; 3D LUT B+0x240; depth-weighted
//   3D LUTs B+0x300 and B+0xc0 with mask B+0x460 when the dword at B+0x60 is >= 1; display 3D LUT B+0x3e0), or the
//   legacy path (auto exposure from B+0x100, 1D LUT B+0x1c0, constants 0x380-0x42c, buffer B+0; rational curve
//   from buffer B+0x20); then the colour overlay 0x220 / 1D B+0xa0; sRGB encode from B+0x500 when 0x514 is 0;
//   the scotopic tint 0x450/0x460; the lens overlay 0x480 / B+0x420; the blue-noise dither (A+0x2a0 at the pixel
//   & 63, layer A+0xc0 dword 0x5f0 & 31) and the SDR clamp (B+0x500 dword 0x0c == 0).
//
// Interface: the translation's (README "The one rule"), as the offline translation with the game's switches prints
// it: user data b0 space0, 12 dwords (8 table A, 9 table B); root SRVs t128 (B+0x540), t129 (B+0x500), t130
// (B+0x520) space1, the translation's direct constant views (CAIPI_DIRECT_CONSTANTS, on by default: read at fixed
// offsets, no bias, no list), and t252 (lists), t253 (shifts) space1; immediate samplers s0 (depth, point), s1
// (most), s2 (bloom). Only offsets the translation itself reads are read through t128..t130 (their bound `end`):
// t128 up to 0x550, t129 0x00-0x3f, t130 0x40-0x4f. Signature: SV_Position (reg 0, xy, noperspective), TEXCOORD0
// (reg 1, xyz, linear), TEXCOORD1 (reg 2, x, linear); SV_Target0 float4.
//
// The NVIDIA user-zero row (USER_ZERO, Other(266), lower.rs user_at): on NVIDIA the translation reads its user-data
// row at 2 + dword 10, a zero the host sets, so the driver cannot know the row when it compiles (stale root
// constants at rows named in the code: objects black or flashing). Here the row is min(2 + ud[2].z, 2): unknown to
// the driver the same way, 2 where the dword is the host's zero, and never past the 12 dwords where a host does not
// list the dword (it is then not filled).
//
// Exactness: the result per pixel is the translation's under the game's switches, up to floating-point
// reassociation (no `precise`, as the niveis files):
// - CAIPI_IEEE_MUL: every v_mul_legacy / v_mad_legacy / v_mac_legacy is the plain product;
// - CAIPI_FLOAT_LITE: v_max / v_min the host's max / min; v_med3 the min/max median of its operands in the
//   console's order, med3(a, b, c) = max(min(a, b), min(max(a, b), c)) (what the translation emits, NaN case
//   included);
// - clamp modifiers saturate; v_rcp 1/x, v_log log2, v_exp exp2, v_sqrt sqrt; implicit-LOD image_sample is Sample,
//   image_sample_lz SampleLevel 0, image_load Load.
// - the twelve v_readfirstlane are each lane's own value: they read sums, products and maxima of constants and of
//   the fixed texels (2,0) and (3,0), the same in every lane (the old file's header proves it per site); the
//   translation's WaveReadLaneFirst and helper-lane selects are left out.
// - the auto-exposure block (0x5b4-0x8d4) is only read by the legacy path (0x1138); it is computed there.
// - the falloff of 0x250-0x28c (0x424-0x4b0, again 0x8f8-0x984 with the same operands) is computed once.
// - the blue-noise texel (0xb5c and 0x1590 load the same texel, A+0xc0 dword 0x5f0 read twice) is read once.
//
// Optimizations (the gain is latency: the translation is bound on memory and texture waits, LGSB 42 / TEXTHR 34):
// 1. Every constant row once, at the top, one Load4 a row, so their latencies overlap (the translation reads 0x3c0,
//    0x400-0x438, 0x220-0x24c, 0x450-0x49c, 0x500's view ... at their branches, each a round trip).
// 2. Every table list word (t252) once, at the top, in parallel: the translation reads each just before its use,
//    which puts list -> descriptor -> fetch in series for each of the ~20 views.
// 3. The fetches whose coordinates do not depend on the colour are issued before the colour chain, each under its
//    own uniform condition (the console's branch flag, read at the top): depth, scene, the texels, exposure, noise
//    layer and texel, B+0x60's count, blur, average, texel (4,0), bloom, mask, the 1-D vignette and the lens
//    overlay. What stays in series is what needs the colour: bilateral grid, 1D LUT, and the four 3D LUTs.
// 4. No wave operations (above).

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };

ByteAddressBuffer lists : register(t252, space1);   // the tables' lists of view slots
ByteAddressBuffer shifts : register(t253, space1);  // per slot, the raw view's shift

SamplerState s_point : register(s0, space0);   // console {0x92, 0xc00000, 0x14000000, 0}: the depth read (0xec)
SamplerState s_lin : register(s1, space0);     // console {0x92, 0xc00000, 0x14500000, 0}
SamplerState s_bloom : register(s2, space0);   // console {0x92, 0xc00000, 0x18500000, 0}: the bloom (0xbbc)

Texture2D<float4> tex2d(uint i) { Texture2D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture1D<float4> tex1d(uint i) { Texture1D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture3D<float4> tex3d(uint i) { Texture3D<float4> r = ResourceDescriptorHeap[i]; return r; }
Texture2DArray<float4> tex2darr(uint i) { Texture2DArray<float4> r = ResourceDescriptorHeap[i]; return r; }
Buffer<float4> typed(uint i) { Buffer<float4> r = ResourceDescriptorHeap[i]; return r; }
ByteAddressBuffer raw(uint i) { ByteAddressBuffer r = ResourceDescriptorHeap[i]; return r; }

// The list word of the descriptor at byte `off` of table `t`, and the view slot the translation takes from it.
uint word_at(uint t, uint off) { return lists.Load(((t + off) >> 5u) << 2u); }
uint slot_of(uint w) { return min(w, NULL_SLOT); }
// A buffer view read as raw bytes: with the top bit of its word, its bytes lie in the heap view at word << 4;
// otherwise in the raw view at the slot, from the slot's shift.
uint raw_slot(uint w) { return min((w >> 31u) != 0u ? HEAP_VIEW_SLOT : w, NULL_SLOT); }
uint raw_base(uint w) { return (w >> 31u) != 0u ? (w << 4u) : shifts.Load(min(w, 2097151u) << 2u); }
// The byte at `k` past a raw view's base, as the translation bounds it (no wrap: max(k, base + k)).
uint raw_at(uint base, uint k) { return max(k, base + k); }

// The constant views B+0x540 (the program's constants, console s[52:55]), B+0x500 (s[60:63]) and B+0x520
// (s[12:15] at 0xaf8), read through the lists as the translation does in game (the host declares no direct
// constants for this program: 12 dwords, raw SRVs t252/t253 only, play-E3-1.log 17/12): the heap view at the
// word << 4 for a top-bit word, else the word's own slot from byte 0; offsets bounded as the translation's.
uint cbv_slot(uint w) { return min((w >> 31u) != 0u ? HEAP_VIEW_SLOT : w, NULL_SLOT); }
uint cbv_base(uint w) { return (w >> 31u) != 0u ? (w << 4u) : 0u; }
uint cbv_at(uint base, uint off) { return min(base + off, 2147483584u); }
#define row(off) asfloat(c540.Load4(cbv_at(b540, (off))))

// v_med3_f32 as the translation gives it under CAIPI_FLOAT_LITE.
float med3(float a, float b, float c) { return max(min(a, b), min(max(a, b), c)); }

// The vignette falloff (0x424-0x4b0): distance from rows 0x250, 0x270, 0x280, through 1 - 2^(-10 d) or
// 0.99805 + 2^(10 (d - 2)).
float vignette_falloff(float2 uv, float4 r250, float4 r270, float4 r280)
{
    float2 d = uv - r250.xy;
    float a = r250.z * mad(r270.y, d.y, r270.x * d.x);
    float b = r250.w * mad(r270.w, d.y, r270.z * d.x);
    float dist = max(0.0f, r280.w * mad(a, a, mad(b, b, -r280.x)));
    // The console's two arms run under EXEC (0x470 v_cmpx_gt_f32 1.0, 0x484 the other lanes): each lane's own
    // choice, made here a select of both (two exp2 for no divergent branch).
    const float near = 1.0f - exp2(-10.0f * dist);
    const float far = 0.9980499744415283203125f + ((0.0f < dist + -1.0f) ? exp2(10.0f * (dist + -2.0f)) : 0.0f);
    return (1.0f > dist) ? near : far;
}

// The 1D LUT of 0xc54-0xe28 for one channel: linear outside [p.x, p.y] (below first, as the console tests
// 0xc70 v_cmp_gt p.x > x before 0xc74 p.y < x), the LUT inside. The console's lane branches become a select: the
// LUT read has no derivative (image_sample_lz), so reading it in every lane and keeping it only inside gives the
// same values, with no divergent branch.
float lut1d_channel(float x, float4 p, float2 slopes, float2 uvmad, Texture1D<float4> lut)
{
    const float inside = lut.SampleLevel(s_lin, mad(uvmad.x, x, uvmad.y), 0.0f).x;
    const float below = mad(slopes.x, x - p.x, p.z);
    const float above = mad(slopes.y, x - p.y, p.w);
    return (p.x > x) ? below : ((p.y < x) ? above : inside);
}

// v_bfi_b32 0x7fffffff, 1.0, x with v_cmp_lg_f32 0, x: +-1 by the sign of x, 0 for a zero (or NaN).
float sign_or_zero(float x) { return (x < 0.0f || x > 0.0f) ? asfloat((asuint(x) & 0x80000000u) | 0x3f800000u) : 0.0f; }

// The exposure curve step of 0x75c-0x790 / 0x890-0x8c4 (rows 0x420-0x42c).
float exposure_clamp(float v, float4 r420)
{
    v = med3(v, r420.x, r420.y);
    v = mad(r420.w * abs(v), sign_or_zero(v), v);
    return med3(r420.z + v, r420.x, r420.y);
}

struct PSInput
{
    noperspective float4 pos : SV_Position;
    linear float4 tc0 : TEXCOORD0;
    linear float tc1 : TEXCOORD1;
};

float4 main(PSInput inp) : SV_Target0
{
    const uint4 u = ud[min(2u + ud[2].z, 2u)];
    const uint tA = u.x;
    const uint tB = u.y;
    const float2 uv = inp.tc0.xy;
    const float tcz = inp.tc0.z;

    // ---- constants (B+0x540), each row once ----
    const uint w540 = word_at(tB, 0x540u);
    const uint w500 = word_at(tB, 0x500u);
    const uint w520 = word_at(tB, 0x520u);
    const ByteAddressBuffer c540 = raw(cbv_slot(w540));
    const ByteAddressBuffer c500 = raw(cbv_slot(w500));
    const ByteAddressBuffer c520 = raw(cbv_slot(w520));
    const uint b540 = cbv_base(w540);
    const uint b500 = cbv_base(w500);
    const uint b520 = cbv_base(w520);
    const float4 r000 = row(0x000);   // .z 0x008, .w 0x00c: depth linearization
    const float4 r040 = row(0x040);   // .x bloom weight, .y jitter scale
    const float4 r050 = row(0x050);   // .x blur blend flag/bias, .y blur blend scale
    const float4 r180 = row(0x180);   // dither weights
    const float4 r210 = row(0x210);
    const float4 r220 = row(0x220);   // .w 0x22c colour overlay weight
    const float4 r230 = row(0x230);
    const float4 r240 = row(0x240);
    const float4 r250 = row(0x250);
    const float4 r260 = row(0x260);   // .w 0x26c vignette weight
    const float4 r270 = row(0x270);
    const float4 r280 = row(0x280);
    const float4 r290 = row(0x290);
    const float4 r2a0 = row(0x2a0);
    const float4 r2b0 = row(0x2b0);
    const float4 r2c0 = row(0x2c0);
    const float4 r2d0 = row(0x2d0);
    const float4 r2e0 = row(0x2e0);
    const float4 r2f0 = row(0x2f0);
    const float4 r300 = row(0x300);
    const float4 r310 = row(0x310);
    const float4 r320 = row(0x320);   // .x gradient floor
    const float4 r380 = row(0x380);
    const float4 r390 = row(0x390);
    const float4 r3c0 = row(0x3c0);   // .x local exposure flag
    const float4 r3d0 = row(0x3d0);
    const float4 r3e0 = row(0x3e0);
    const float4 r3f0 = row(0x3f0);
    const float4 r400 = row(0x400);
    const float4 r410 = row(0x410);   // .x auto-exposure from the buffer at B+0
    const float4 r420 = row(0x420);
    const float4 r430 = row(0x430);
    const float4 r450 = row(0x450);
    const float4 r460 = row(0x460);
    const float4 r480 = row(0x480);   // .w 0x48c lens overlay weight
    const float4 r490 = row(0x490);
    const float4 r500 = row(0x500);   // .x 1D LUT flag, .yz its coordinate
    const float4 r510 = row(0x510);   // .y 0x514 3D-LUT path, .w 0x51c power exponent
    const float4 r520 = row(0x520);   // .x pivot, .y 0x524 power flag, .z 0x528 display LUT size
    const float4 r530 = row(0x530);
    const float4 r540 = row(0x540);
    const float2 jit = asfloat(c520.Load2(cbv_at(b520, 0x40u)));             // B+0x520 0x40, 0x44
    const uint sdrWord = c500.Load(cbv_at(b500, 0x0cu));                       // B+0x500 0x0c
    const float4 srgbK = asfloat(c500.Load4(cbv_at(b500, 0x2cu)));             // B+0x500 0x2c-0x38

    const bool path3d = asuint(r510.y) != 0u;
    const bool blurOn = asuint(r050.x) != 0u;
    const bool vigOn = asuint(r260.w) != 0u;
    const bool localOn = path3d && asuint(r3c0.x) != 0u;
    const bool powOn = asuint(r520.y) != 0u;
    const bool lut1dOn = asuint(r500.x) != 0u;
    const bool aeBuf = asuint(r410.x) != 0u;
    const bool overlayOn = asuint(r220.w) != 0u;
    const bool lensOn = asuint(r480.w) != 0u;
    const bool isSDR = sdrWord == 0u;

    // ---- list words, each once ----
    const uint wDepth = word_at(tB, 0x400);
    const uint wScene = word_at(tB, 0x4c0);
    const uint wTexels = word_at(tB, 0x080);
    const uint wExpo = word_at(tA, 0x080);
    const uint wFrame = word_at(tA, 0x0c0);
    const uint wNoise = word_at(tA, 0x2a0);
    const uint wBlur = word_at(tB, 0x480);
    const uint wGrid = word_at(tB, 0x4a0);
    const uint wAvg = word_at(tB, 0x3a0);
    const uint wBloom = word_at(tB, 0x4e0);
    const uint wLut1 = word_at(tB, 0x2c0);
    const uint wLutA = word_at(tB, 0x240);
    const uint wTone = word_at(tB, 0x060);
    const uint wLutB = word_at(tB, 0x300);
    const uint wMask = word_at(tB, 0x460);
    const uint wLutC = word_at(tB, 0x0c0);
    const uint wLutF = word_at(tB, 0x3e0);
    const uint wVig = word_at(tB, 0x0a0);
    const uint wLens = word_at(tB, 0x420);

    // ---- fetches that do not need the colour ----
    const float depth = tex2d(slot_of(wDepth)).SampleLevel(s_point, uv, 0.0f).x;          // 0xec
    const float3 scene = tex2d(slot_of(wScene)).Sample(s_lin, uv).xyz;                   // 0x170
    Texture2D<float4> texels = tex2d(slot_of(wTexels));
    const float3 t20 = texels.Load(int3(2, 0, 0)).xyz;                                    // 0x184
    const float3 t30 = texels.Load(int3(3, 0, 0)).xyz;                                    // 0x2b0
    const float expScale = asfloat(raw(raw_slot(wExpo)).Load(raw_base(wExpo)));           // 0x50c
    const uint layer = raw(raw_slot(wFrame)).Load(raw_at(raw_base(wFrame), 0x5f0u)) & 31u; // 0xb00, 0x155c
    const uint ix = uint(int(inp.pos.x)) & 63u;
    const uint iy = uint(int(inp.pos.y)) & 63u;
    Texture2DArray<float4> noiseTex = tex2darr(slot_of(wNoise));
    const float noiseA = mad(noiseTex.Load(int4(ix, iy, layer, 0)).x, 2.0f, -1.0f);       // 0xb5c, 0x1590
    // B+0x60 is read in the 3D-LUT path only (0xe4c), so only there: its dword 0 (0xec0) and 0x10-0x34.
    const uint toneBase = raw_base(wTone);
    ByteAddressBuffer toneBuf = raw(raw_slot(wTone));
    bool toneOn = false;
    [branch] if (path3d) { toneOn = int(toneBuf.Load(toneBase)) >= 1; }

    float3 blur = 0.0f;
    [branch] if (blurOn) { blur = tex2d(slot_of(wBlur)).Sample(s_lin, uv).xyz; }          // 0x4e8
    float2 t40 = 0.0f;
    float avgLog = 0.0f;
    [branch] if (localOn)
    {
        t40 = texels.Load(int3(4, 0, 0)).yz;                                              // 0x9fc
        avgLog = tex2d(slot_of(wAvg)).Sample(s_lin, uv).x;                                // 0xa98
    }
    float3 bloom = 0.0f;
    [branch] if (path3d)
    {
        // 0xb64: the same texel with x and y swapped; the jittered bloom read (0xbbc).
        const float noiseB = mad(noiseTex.Load(int4(iy, ix, layer, 0)).x, 2.0f, -1.0f);
        const float2 buv = float2(mad(jit.x * r040.y, noiseA, uv.x), mad(jit.y * r040.y, noiseB, uv.y));
        bloom = tex2d(slot_of(wBloom)).Sample(s_bloom, buv).xyz;
    }
    float3 mask = 0.0f;
    float4 toneA = 0.0f, toneB = 0.0f;
    float2 toneC = 0.0f;
    [branch] if (toneOn)
    {
        mask = tex2d(slot_of(wMask)).Sample(s_lin, uv).xyz;                               // 0xf94
        toneA = asfloat(toneBuf.Load4(raw_at(toneBase, 0x10u)));
        toneB = asfloat(toneBuf.Load4(raw_at(toneBase, 0x20u)));
        toneC = asfloat(toneBuf.Load2(raw_at(toneBase, 0x30u)));
    }
    float vigW = 0.0f;
    [branch] if (overlayOn)
    {
        // 0x1228-0x1294: radius from rows 0x210-0x24c, the 1-D texture's .w.
        float2 d = uv - r210.xy;
        float a = r210.z * mad(r230.y, d.y, r230.x * d.x);
        float b = r210.w * mad(r230.w, d.y, r230.z * d.x);
        float rad = saturate(mad(a, a, mad(b, b, -r240.x)) * r240.w);
        vigW = r220.w * tex1d(slot_of(wVig)).Sample(s_lin, rad).w;
    }
    float3 lens = 0.0f;
    [branch] if (lensOn)
    {
        // 0x14c4-0x1530.
        float invY = 1.0f / mad(r490.y - r490.x, uv.x, r490.x);
        float invX = 1.0f / mad(r490.z - r490.w, uv.y, r490.w);
        float2 luv = float2(mad(r480.z * (uv.x + -0.5f), invX, 0.5f - r480.x),
                            mad(r480.z * (uv.y + -0.5f), invY, 0.5f - r480.y));
        lens = tex2d(slot_of(wLens)).Sample(s_lin, luv).xyz;
    }

    // ---- grading gradients (0x138-0x404) ----
    const float tY1 = saturate(saturate(r2c0.x * saturate(uv.y - r2a0.w)) - r2b0.w);
    const float tY0 = saturate(r290.w + saturate(r2c0.y * uv.y));
    const float3 yA = max(r320.x, mad(r2c0.z, t20.x, r290.xyz));
    const float3 yB = max(r320.x, mad(r2c0.w, t20.y, r2a0.xyz));
    const float3 yC = max(r320.x, mad(r2d0.x, t20.z, r2b0.xyz));
    const float3 yMid = mad(r310.z, mad(yC + yA, 0.5f, -yB), yB);
    const float3 yLow = mad(yMid - yA, tY0, yA);
    const float3 yHigh = mad(yC - yMid, tY1, yMid);
    const float3 gradY = mad(yHigh - yLow, uv.y, yLow);

    const float tX1 = saturate(saturate(r300.y * saturate(uv.x - r2f0.x)) - r300.x);
    const float tX0 = saturate(r2e0.x + saturate(r300.z * uv.x));
    const float3 xA = max(r320.x, mad(r300.w, t30.x, r2d0.yzw));
    const float3 xB = max(r320.x, mad(r310.x, t30.y, r2e0.yzw));
    const float3 xC = max(r320.x, mad(r310.y, t30.z, r2f0.yzw));
    const float3 xMid = mad(r310.w, mad(xC + xA, 0.5f, -xB), xB);
    const float3 xLow = mad(xMid - xA, tX0, xA);
    const float3 xHigh = mad(xC - xMid, tX1, xMid);
    const float3 gradX = mad(xHigh - xLow, uv.x, xLow);

    float3 color = (gradY * scene) * gradX;

    // ---- vignette falloff, blur blend (0x408-0x508) ----
    float vigWeight = 0.0f;
    [branch] if (vigOn) { vigWeight = r260.w * vignette_falloff(uv, r250, r270, r280); }
    [branch] if (blurOn)
    {
        const float t = saturate(mad(saturate(vigWeight), r050.y, r050.x));
        color = mad(blur - color, t, color);
    }

    // ---- exposure and luminance (0x50c-0x54c) ----
    color = expScale * color;
    const float luma = mad(0.07209999859333038330078125f, color.z,
                           mad(0.2125000059604644775390625f, color.x, 0.7153999805450439453125f * color.y));
    const float lumaTerm = 0.039999999105930328369140625f * (1.0f / (0.039999999105930328369140625f + luma));

    // ---- vignette tint (0x8d8-0x9b0) ----
    [branch] if (vigOn) { color = mad(mad(r260.xyz, color, -color), vigWeight, color); }

    [branch] if (path3d)
    {
        // ---- local exposure (0x9c0-0xaf4) ----
        float localExp = 1.0f;
        [branch] if (localOn)
        {
            const float logExp = log2(tcz);
            const float logLuma = log2(9.99999993922529e-09f + luma);
            const float logMin = log2(9.99999993922529e-09f + t40.x);
            const float logMax = log2(9.99999993922529e-09f + t40.y);
            const float logSum = logExp + logLuma;
            const float gridZ = mad(0.96875f * (logLuma - logMin), 1.0f / max(9.99999993922529e-09f, logMax - logMin), 0.015625f);
            const float2 grid = tex3d(slot_of(wGrid)).Sample(s_lin, float3(uv, gridZ)).xy;
            const float bilat = (0.001000000047497451305389404296875f > grid.y) ? avgLog : grid.x * (1.0f / grid.y);
            const float baseLog = mad(r3d0.x, avgLog - bilat, bilat + logExp);
            const float t1 = 2.4739310741424560546875f + baseLog;
            localExp = exp2(mad((0.0f < t1) ? r3c0.z : r3c0.y, t1, mad(r3c0.w, logSum - baseLog, -2.4739310741424560546875f - logSum)));
        }

        // ---- bloom (0xb34-0xbf4) ----
        color = mad(r040.x, expScale * bloom, localExp * color);
        color = max(0.0f, color * tcz);

        // ---- power curve (0xbfc-0xc44) ----
        [branch] if (powOn)
        {
            const float inv = 1.0f / r520.x;
            color = r520.x * exp2(r510.w * log2(color * inv));
        }

        // ---- per-channel 1D LUT (0xc48-0xe30) ----
        [branch] if (lut1dOn)
        {
            Texture1D<float4> lut = tex1d(slot_of(wLut1));
            color.x = lut1d_channel(color.x, r530, r540.xy, r500.yz, lut);
            color.y = lut1d_channel(color.y, r530, r540.xy, r500.yz, lut);
            color.z = lut1d_channel(color.z, r530, r540.xy, r500.yz, lut);
        }

        // ---- 3D LUT B+0x240 (0xe34-0xeb4) ----
        const float3 c0 = mad(0.069264076650142669677734375f, log2(0.00310505204834043979644775390625f + color),
                              0.5922052860260009765625f);
        color = tex3d(slot_of(wLutA)).SampleLevel(s_lin, c0, 0.0f).xyz;

        // ---- depth-weighted 3D LUTs (0xed4-0x1024) ----
        [branch] if (toneOn)
        {
            const float ld = r000.z * (1.0f / ((r000.w + 1.0f) - depth));
            const float3 l2 = tex3d(slot_of(wLutB)).SampleLevel(s_lin, mad(0.96969699859619140625f, color, 0.01515151560306549072265625f), 0.0f).xyz;
            const float w1 = saturate(((toneA.z > ld) ? saturate((ld - toneA.x) * toneA.y)
                                                      : saturate(1.0f - toneA.w * (ld - toneA.z))) + toneB.x);
            color = mad(l2 - color, w1, color);
            const float3 l3 = tex3d(slot_of(wLutC)).SampleLevel(s_lin, mad(0.96969699859619140625f, color, 0.01515151560306549072265625f), 0.0f).xyz;
            const float w2 = saturate(((toneB.w > ld) ? saturate((ld - toneB.y) * toneB.z)
                                                      : saturate(1.0f - toneC.x * (ld - toneB.w))) + toneC.y);
            const float maskLuma = mad(0.072200000286102294921875f, mask.z,
                                       mad(0.2125999927520751953125f, mask.x, 0.715200006961822509765625f * mask.y));
            color = mad((l3 - color) * w2, maskLuma, color);
        }

        // ---- display 3D LUT B+0x3e0 (0x1028-0x1120) ----
        const float invDim = 1.0f / r520.z;
        const float lscale = (r520.z + -1.0f) * invDim;
        const float lbias = 0.5f * invDim;
        const float3 e = log2(mad(0.180000007152557373046875f, exp2(14.0f * (color + -0.4183773100376129150390625f)),
                                  1.0000000116860974230803549289703e-07f));
        const float3 cf = mad(lscale, mad(0.071428574621677398681640625f, e, 0.59508669376373291015625f), lbias);
        color = tex3d(slot_of(wLutF)).SampleLevel(s_lin, cf, 0.0f).xyz;
    }
    else
    {
        // ---- auto exposure (0x514-0x8d4; read only here) ----
        float2 wts;
        [branch] if (aeBuf) { wts = typed(slot_of(word_at(tB, 0x000))).Load(0u).xy; }      // 0x558, 0x58c
        else { wts = r3e0.zw; }                                                            // 0x3e8, 0x3ec
        wts = saturate(wts);
        float autoExp = tcz;
        [branch] if ((asuint(wts.x) | asuint(wts.y)) != 0u)
        {
            const float3 avgRGB = expScale * tex2d(slot_of(word_at(tB, 0x100))).Sample(s_lin, uv).xyz;   // 0x5f4
            float avgLuma = mad(0.07209999859333038330078125f, avgRGB.z,
                                mad(0.2125000059604644775390625f, avgRGB.x, 0.7153999805450439453125f * avgRGB.y));
            avgLuma = med3(avgLuma, r430.y, r430.z);
            float logA, logP;
            [branch] if (aeBuf)
            {
                logA = log2(r400.x * (1.0f / max(9.99999974737875e-07f, avgLuma)));
                logP = log2(r400.x * (1.0f / max(9.99999974737875e-07f, luma)));
                float la, lp;
                [branch] if (asuint(r400.w) == 0u)
                {
                    Texture1D<float4> lut = tex1d(slot_of(word_at(tB, 0x1c0)));
                    const float inv = 1.0f / (r3f0.y - r3f0.x);
                    la = med3(lut.SampleLevel(s_lin, (med3(logA, r3f0.x, r3f0.y) - r3f0.x) * inv, 0.0f).x, r3f0.z, r3f0.w);
                    lp = med3(lut.SampleLevel(s_lin, (med3(logP, r3f0.x, r3f0.y) - r3f0.x) * inv, 0.0f).x, r3f0.z, r3f0.w);
                }
                else
                {
                    la = r400.z;
                    lp = r400.z;
                }
                logA = mad(r400.y, la, logA);
                logP = mad(r400.y, lp, logP);
            }
            else
            {
                logA = mad(r380.y, 0.693147182464599609375f * log2(r380.w + avgLuma), r380.z + mad(r390.x, avgLuma, -10.0f));
                logP = mad(r380.y, 0.693147182464599609375f * log2(r380.w + luma), r380.z + mad(r390.x, luma, -10.0f));
            }
            const float e1 = mad(wts.x, exposure_clamp(logA, r420) - inp.tc1, inp.tc1);
            autoExp = exp2(mad(wts.y, exposure_clamp(logP, r420) - e1, e1));
        }

        // ---- rational curve, buffer B+0x20 (0x112c-0x11f4) ----
        Buffer<float4> film = typed(slot_of(word_at(tB, 0x020)));
        const float3 b0 = film.Load(0u).xyz;
        const float4 b1 = film.Load(1u);
        const float3 c = max(0.0f, color * autoExp);
        const float3 num = mad(mad(c, b0.x, b1.x), c, b1.y);
        const float3 den = mad(mad(c, b0.x, b0.y), c, b1.z);
        color = saturate(mad(num, 1.0f / den, -b1.w) * b0.z);
    }

    // ---- colour overlay (0x11f8-0x1354) ----
    [branch] if (overlayOn)
    {
        const float k = r240.z;
        const bool gt1 = k > 1.0f;
        [branch] if (!(k <= 1.0f)) { color = color * (1.0f / (k + color)); }
        const float3 tint = gt1 ? float3(med3(r220.x, 0.0f, 0.5f), med3(r220.y, 0.0f, 0.5f), med3(r220.z, 0.0f, 0.5f))
                                : r220.xyz;
        color = mad(tint - color, vigW, color);
        [branch] if (gt1) { color = (k * color) * (1.0f / max(9.99999974737875e-07f, 1.0f - color)); }
    }

    // ---- sRGB encode when the 3D-LUT path is off (0x1360-0x13dc) ----
    [branch] if (!path3d)
    {
        const float3 lin = srgbK.x * color;
        const float3 pw = mad(exp2(srgbK.y * log2(color)), srgbK.z, -srgbK.w);
        color = select(0.003130800090730190277099609375f > color, lin, pw);
    }

    // ---- scotopic tint (0x13e0-0x14ac), unconditional as in the console ----
    {
        const float lx = mad(0.1606999933719635009765625f, color.z,
                             mad(0.324400007724761962890625f, color.y, 0.514900028705596923828125f * color.x));
        const float ly = max(0.0f, mad(0.06419999897480010986328125f, color.z,
                                       mad(0.67040002346038818359375f, color.y, 0.265399992465972900390625f * color.x)));
        const float lz = max(0.0f, mad(0.85039997100830078125f, color.z,
                                       mad(0.1247999966144561767578125f, color.y, 0.02480000071227550506591796875f * color.x)));
        const float sw = saturate(mad(lumaTerm, r460.x, r460.y));
        const float ss = r450.w * (mad(mad(lz + ly, 1.0f / max(0.00999999977648258209228515625f, lx), 1.0f),
                                       1.33000004291534423828125f, -1.67999994754791259765625f) * ly);
        color = mad(mad(ss, r450.xyz, -color), sw, color);
    }

    // ---- lens overlay (0x14b0-0x1554) ----
    [branch] if (lensOn) { color = mad(r480.w, lens - color, color); }

    // ---- dither, luminance, SDR clamp (0x1558-0x163c) ----
    const float outLuma = mad(0.07209999859333038330078125f, color.z,
                              mad(0.2125000059604644775390625f, color.x, 0.7153999805450439453125f * color.y));
    float n = noiseA;
    [branch] if (!isSDR) { n = (1.0f - sqrt(1.0f - abs(noiseA))) * sign_or_zero(noiseA); }
    float4 o = float4(mad(r180.xyz, n, color), outLuma);
    [branch] if (isSDR) { o = saturate(o); }
    return o;
}
