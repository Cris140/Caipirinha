// What the engine draws at the end of a frame for a screen in HDR, which `render.pack` does not have (src/render/own.rs):
// its picture as the screen takes it (`picture`), the interface into that (`interface`), and the marks of its calibration (`marks`).
//
//   dxc -T vs_6_6 -E corners -Fo hdr_corners.dxil hdr_output.hlsl
//   dxc -T ps_6_6 -E picture -Fo hdr_picture.dxil hdr_output.hlsl
//   dxc -T ps_6_6 -E interface_ -Fo hdr_interface.dxil hdr_output.hlsl
//   dxc -T ps_6_6 -E marks -Fo hdr_marks.dxil hdr_output.hlsl
//
// They compute what the engine's own do, step by step. Constants are given by their bits where the engine's are no round numbers.
#define F(bits) asfloat(bits##u)

struct In { float3 at : POSITION; float4 colour : COLOR; float2 uv : TEXCOORD; };
struct Out { float4 at : SV_Position; float4 colour : COLOR; float2 uv : TEXCOORD; };

Out corners(In i) {
    Out o;
    o.at = float4(i.at, 1.0);
    o.colour = i.colour;
    o.uv = i.uv;
    return o;
}

// Where raw buffers begin behind a multiple of 16 bytes, two bits each, in steps of four.
cbuffer Words : register(b0, space0) { uint shifts; };
cbuffer Look : register(b128, space1) { float4 look[4096]; };
cbuffer Noise : register(b129, space1) { float4 noise[4096]; };
ByteAddressBuffer screen : register(t128, space1);
Texture2D<float4> first : register(t0, space2);
Texture2DArray<float4> grain : register(t1, space2);
Texture2D<float4> second : register(t1, space2);
SamplerState s : register(s0, space0);

float of_screen(uint at) { return asfloat(screen.Load((shifts & 3) * 4 + at)); }
uint word_of_screen(uint at) { return screen.Load((shifts & 3) * 4 + at); }

// Hides the steps between colours.
float grained(float2 at) {
    uint4 how = asuint(noise[2]);
    if (how.x == 0)
        return 0.0;
    uint slice = how.y != 0 ? asuint(noise[5].w) & 31 : 31;
    float n = grain.Load(int4(uint2(at) & 63, slice, 0)).r * 2.0 - 1.0;
    if (how.z != 0)
        n = n == 0.0 ? 0.0 : (1.0 - sqrt(1.0 - abs(n))) * sign(n);
    return noise[2].w * n;
}

static const float3 LIGHT = float3(F(0x3e8b6190), F(0x3f2c909e), F(0x3d5be98b));

// The engine's curve for a screen: a power with a straight piece at its beginning.
float bent(float x, float g, float o) {
    float ends = pow(o * g / ((1.0 + o) * (g - 1.0)), g);
    return x < ends ? x * pow((g - 1.0) / o, g - 1.0) * pow((1.0 + o) / g, g) : pow(x, 1.0 / g) * (1.0 + o) - o;
}

float4 picture(Out i) : SV_Target {
    float4 from = first.SampleLevel(s, i.uv, 0.0);
    float grey = look[7].z, bright = look[8].w, contrast = look[9].y;
    float3 c = max(0.0, contrast * (bright * from.rgb - grey) + grey);

    // The brightest is brought down to what the screen has.
    float most = look[5].y, knee = most * look[5].w;
    float l = dot(c, LIGHT);
    float above = max(0.0, l - knee);
    float shown = min(l, knee) + above / (above / max(1e-6, most - knee) * look[6].x + 1.0);
    c *= shown / max(1e-6, l);

    float3 xyz = float3(
        dot(c, float3(F(0x3f299698), F(0x3e093866), F(0x3e1fefaa))),
        dot(c, float3(F(0x3e8b6190), F(0x3f2c909e), F(0x3d5be98b))),
        dot(c, float3(F(0xbbb6aba3), F(0x3b850fdf), F(0x3f8152ca))));
    if (word_of_screen(0x5c) != 0)
        xyz = float3(
            dot(xyz, float3(F(0x3f7cbab6), F(0xbbc851d3), F(0x3c82b07f))),
            dot(xyz, float3(F(0xbbf8fbaa), F(0x3f803cf3), F(0x3baea773))),
            dot(xyz, float3(F(0x3b495d2c), F(0xbba6fbed), F(0x3f8a747e))));
    c = float3(
        dot(xyz, float3(of_screen(0x00), of_screen(0x04), of_screen(0x08))),
        dot(xyz, float3(of_screen(0x0c), of_screen(0x10), of_screen(0x14))),
        dot(xyz, float3(of_screen(0x18), of_screen(0x1c), of_screen(0x20))));

    uint curve = word_of_screen(0x58);
    if (curve == 0) {
        c = pow(saturate(c), 1.0 / of_screen(0x50));
    } else if (curve == 1) {
        float g = of_screen(0x50), o = of_screen(0x54);
        c = saturate(c);
        c = float3(bent(c.r, g, o), bent(c.g, g, o), bent(c.b, g, o));
    } else if (curve == 2) {
        float least = of_screen(0x48), greatest = of_screen(0x4c);
        c = max(0.0, c * (greatest - least) + least);
        float3 again = float3(
            dot(c, float3(of_screen(0x24), of_screen(0x28), of_screen(0x2c))),
            dot(c, float3(of_screen(0x30), of_screen(0x34), of_screen(0x38))),
            dot(c, float3(of_screen(0x3c), of_screen(0x40), of_screen(0x44))));
        c = float3(
            dot(again, float3(F(0x404f6c0b), F(0xbfc4c8f7), F(0xbeff49e9))),
            dot(again, float3(F(0xbf78205e), F(0x3ff01fb7), F(0x3d2a35ae))),
            dot(again, float3(F(0x3d63dc4e), F(0xbe50df4e), F(0x3f874ad6)))) / min(80.0, greatest);
    } else if (curve == 3) {
        float3 p = pow(max(0.0, c) * 1e-4, 0.1593017578125);
        c = pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
    }
    return float4(c + grained(i.at.xy), from.a);
}

float4 interface_(Out i) : SV_Target {
    float4 from = first.SampleLevel(s, i.uv, 0.0);
    float3 c = asuint(noise[3].y) != 0
        ? select(from.rgb > F(0x3d25aee6), pow(max(0.0, (from.rgb + F(0x3d6147ae)) * F(0x3f72a76f)), F(0x4019999a)), from.rgb * F(0x3d9e8391))
        : pow(max(0.0, from.rgb), F(0x400ccccd));

    // From an ordinary screen's colours into those the engine works in.
    float3 xyz = float3(
        dot(c, float3(F(0x3ed324e6), F(0x3eb7154a), F(0x3e38cff8))),
        dot(c, float3(F(0x3e59be0e), F(0x3f37154a), F(0x3d93d993))),
        dot(c, float3(F(0x3c9e5bab), F(0x3df41c5d), F(0x3f735616))));
    xyz = float3(
        dot(xyz, float3(F(0x3f81aaf8), F(0x3bc80f0d), F(0xbc7548ed))),
        dot(xyz, float3(F(0x3bfc416f), F(0x3f7f87be), F(0xbba4e3ba))),
        dot(xyz, float3(F(0xbb3a3546), F(0x3b9985f8), F(0x3f6cac7e))));
    float3 wide = float3(
        dot(xyz, float3(F(0x3f866035), 0.0, F(0xb8cc6e2d))),
        dot(xyz, float3(F(0xbefde6fe), F(0x3fafc8b8), F(0x3dc93212))),
        dot(xyz, float3(F(0x332bcc77), 0.0, F(0x3f7dc2b3))));
    c = float3(
        dot(wide, float3(F(0x3fb9c8c5), F(0xbe722fe4), F(0xbe5c163b))),
        dot(wide, float3(F(0xbd9cc848), F(0x3f968eb5), F(0xbdcc22e6))),
        dot(wide, float3(F(0x3c084061), F(0xbbc5abdc), F(0x3f7f6a55))));

    // How bright it is to be, without what the picture's own step does to it afterwards.
    float grey = look[7].z, bright = look[8].w, contrast = look[9].y;
    float l = dot(c, LIGHT);
    float t = saturate((l - look[6].w) / (1.0 - look[6].w));
    float light = lerp(look[6].z, look[5].x, t * t * (3.0 - 2.0 * t)) * l;
    light = (light - grey) / max(1e-6, contrast) + grey;
    c *= light / (max(1e-6, l) * max(1e-6, bright));

    float alpha = pow(max(0.0, from.a), noise[3].x);
    return float4(c + grained(i.at.xy), alpha);
}

float4 marks(Out i) : SV_Target {
    float a = first.SampleLevel(s, i.uv, 0.0).a, b = second.SampleLevel(s, i.uv, 0.0).a;
    // (Four numbers of the buffer the other two have their grain from.)
    float4 to = look[3];
    float v = pow(pow(max(0.0, to.y), to.z), 1.0 / to.w);
    v = lerp(to.x, v, a);
    return float4((v - b * v).xxx, 1.0);
}
