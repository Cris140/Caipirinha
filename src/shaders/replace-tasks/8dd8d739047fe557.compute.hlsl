// 8dd8d739047fe557 (CS_GenerateShaderBinOffsets): for each shader record with rays, where its rays begin
// among all the records' rays, and the record on the list of the shader that shades it, with that shader's
// indirect arguments: the most groups any of its records needs, and how many records it has. Twice: for the
// rays, and for a second kind of them where the title asks.
//
// By the pattern of 2809db6c31de483d beside this, in its form of two waves (RAY_BIN_WAVES 2); the project
// that one is adapted from has no program for this. The translation makes the console's 64-lane wave of two
// host waves that meet at a group barrier for each wave-wide value, some thirty of them. What the halves need
// of each other is two sums and the two places the group got: three barriers.
//
// Everything is an integer (the console divides by the groups' size through a float reciprocal that its
// next steps make exact). The output is the translation's bit for bit but in one place that is free on the
// console too: in which order the records of one shader come to be on its list.
//
// Interface (the lists translation of the program, and the .user file beside this):
// - b0 space0: ud[1].xy = the tables at root parameters 0 and 1; ud[1].zw, ud[2].xy = the root constants:
//   shaders (the last two have no records of their own), rays in a group, whether there is a second
//   kind of rays, records; ud[2].z = the first group of a dispatch in parts
// - t252 / t253 space1: the table lists and the raw views' shifts
// - table 0, entry 36: the records (116 bytes, the shader in the top ten bits of the first dword)
// - table 1: 1 and 0 rays of each record (the first and the second kind), 2 the counters of both, 7 and 5
//   where they begin (out), 4 and 6 the arguments (32 bytes a shader), 8 and 3 the lists (out)

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

groupshared uint g_waves;
groupshared uint2 g_sums[2];
groupshared uint2 g_first;

// The translation's clamps.
static const uint LAST_ELEMENT = 134217727u;
static const uint RAW_LIMIT = 2147483584u;

uint list_word(uint table, uint entry)
{
    return g_tables.Load(min(((table + (entry << 5u)) >> 5u) << 2u, RAW_LIMIT));
}

// (The translation reads and writes these views through float handles, bits as they are.)
Buffer<float4>       in_view(uint entry)  { Buffer<float4> r = ResourceDescriptorHeap[min(list_word(ud[1].y, entry), NULL_SLOT)]; return r; }
RWBuffer<float4>     out_view(uint entry) { RWBuffer<float4> r = ResourceDescriptorHeap[min(list_word(ud[1].y, entry), NULL_SLOT)]; return r; }

struct Raw
{
    uint slot;
    uint shift;
    // A byte of the view: one past what 32 bits hold lies past any view's end.
    uint at(uint offset) { return min(max(offset, offset + shift), RAW_LIMIT); }
};

Raw raw_view(uint table, uint entry)
{
    uint word = list_word(table, entry);
    Raw raw;
    raw.slot = min(word, NULL_SLOT);
    raw.shift = g_shifts.Load(min(word, 2097151u) << 2u);
    return raw;
}

// The first dword of the record at byte `offset`. Their list dword names their view by its slot or, with its
// top bit set, by its bytes in the heap view, as the translation takes it.
uint record_word(uint offset)
{
    uint word = list_word(ud[1].x, 36u);
    Raw raw = raw_view(ud[1].x, 36u);
    if ((word >> 31u) != 0u) {
        raw.slot = min(HEAP_VIEW_SLOT, NULL_SLOT);
        raw.shift = word << 4u;
    }
    ByteAddressBuffer records = ResourceDescriptorHeap[raw.slot];
    return records.Load(raw.at(offset));
}

// Puts record `i`, with `rays` of them, on the list of `shader`.
void enlist(uint i, uint rays, uint shader, uint arguments, uint list)
{
    Raw raw = raw_view(ud[1].y, arguments);
    RWByteAddressBuffer args = ResourceDescriptorHeap[raw.slot];
    uint size = ud[1].w;
    uint before;
    args.InterlockedMax(raw.at(shader << 5u), (rays + size - 1u) / size);
    args.InterlockedAdd(raw.at((shader << 5u) + 4u), 1u, before);
    out_view(list)[min(before + shader * ud[2].y, LAST_ELEMENT)] = asfloat(i).xxxx;
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID)
{
    uint records = ud[2].y;
    uint first = (group.x + ud[2].z) << 6u;
    if (first >= records) {
        return; // (the group's records follow one another: none of them is there)
    }
    // The halves of the console's wave in some order, and the lanes of each in theirs.
    uint in_wave = WaveGetLaneIndex();
    g_waves = 0u;
    GroupMemoryBarrierWithGroupSync();
    uint wave;
    InterlockedAdd(g_waves, in_wave == 0u ? 1u : 0u, wave);
    uint half = WaveReadLaneFirst(wave);
    uint i = first + half * 32u + in_wave;
    bool second = ud[2].x != 0u;

    uint2 rays = 0u;
    if (i < records) {
        uint at = min(i, LAST_ELEMENT);
        rays.x = asuint(in_view(1u)[at].x);
        if (second) {
            rays.y = asuint(in_view(0u)[at].x);
        }
    }
    uint2 begin = WavePrefixSum(rays);
    uint2 sum = WaveActiveSum(rays);
    if (in_wave == 0u) {
        g_sums[half] = sum;
    }
    GroupMemoryBarrierWithGroupSync();
    if (half == 1u) {
        begin += g_sums[0];
    } else if (in_wave == 0u) {
        Raw raw = raw_view(ud[1].y, 2u);
        RWByteAddressBuffer counters = ResourceDescriptorHeap[raw.slot];
        uint2 all = g_sums[0] + g_sums[1];
        uint2 place = 0u;
        // (Of a group without rays too: its records say where the counter stood.)
        counters.InterlockedAdd(raw.shift, all.x, place.x);
        if (second) {
            counters.InterlockedAdd(raw.at(4u), all.y, place.y);
        }
        g_first = place;
    }
    GroupMemoryBarrierWithGroupSync();
    if (i >= records) {
        return;
    }
    begin += g_first;

    uint at = min(i, LAST_ELEMENT);
    out_view(7u)[at] = asfloat(begin.x).xxxx;
    if (second) {
        out_view(5u)[at] = asfloat(begin.y).xxxx;
    }
    if (all(rays == 0u)) {
        return;
    }
    // The last two records are those of no shader: they have the last two places.
    uint shader;
    if (i == records - 1u) {
        shader = ud[1].z - 1u;
    } else if (i == records - 2u) {
        shader = ud[1].z - 2u;
    } else {
        shader = record_word(i * 116u) >> 22u;
    }
    if (rays.x != 0u) {
        enlist(i, rays.x, shader, 4u, 8u);
    }
    if (rays.y != 0u) {
        enlist(i, rays.y, shader, 6u, 3u);
    }
}
