// eae3498e6553afa8, compute: CS_CalcRasterClassificationListCounts. Counts, per group of 1024 of the
// screen's 16 x 16 tiles, how many tiles are in each of the 25 classes, and writes the 25 counts; the
// writer b8f3f7979d6bbc50 (its replacement beside this file) then sorts the tiles into the lists those
// counts size. One thread a tile, 1024 a group (16 console waves of 64).
//
// The console program (addresses are its listing's) runs the same code as b8f3 up to 0x284: the tile
// gid = (s6 << 10) + v0, its x and y by the console's division (0x4c-0xbc), the live test (16 x < f17,
// 16 y < f18 and gid < s9, 0xc4-0x130; a console wave with no live lane ends, 0x134), the word (0x128)
// and the mask of its classes (0x13c-0x284). Then:
// - 0x278-0xf30: thread 0, if live, clears group-shared dwords 0-799; a barrier (0xf38);
// - 0xf3c-0xfa4: per class c, the first live lane of each console wave w writes the wave's count of live
//   lanes in c to dword w + 32 c; a barrier (0xfac);
// - 0xfb0-0x1028: thread 0, if live, sums each class over the 16 waves into dword 800 + c (and leaves the
//   exclusive sums in dwords w + 32 c, which nothing reads after);
// - 0x1030-0x1238: thread 0, if live, alone, stores dword 800 + c to table 1 +0x40's raw view at element s6
//   (its stride 100), byte 4 c, for c = 0..24. The program writes memory there alone.
// So the output is, when thread 0 is live, the group's count of live tiles in each class; when thread 0 is
// not live, nothing is written. This file writes the same and nothing else.
//
// What b8f3 and this file must agree on (else the lists overlap and the sun shows in flickering 16 x 16
// squares): which tiles are live and their classes. Those parts below are b8f3's, line for line: the
// constants, the edges, the division, the live test, the word and the classes; and thread 0's test made by
// every thread for itself from gid = s6 << 10. The numbering of the threads does not matter here (b8f3's
// does, for positions in a list): each count is over all 1024 threads of the group.
//
// The interface is the translation's, as b8f3's: user data b0 space0 (ud[1].x table 0, .y table 1, .z the
// first group of this part, Other(260)); t252, t253 space1; views from the heap typed as the translation's
// handles (table 0 +0x780 RWBuffer<float4>, read .x; table 1 +0x0 a raw SRV; +0x40 a raw UAV, written; +0x60
// the constant view read as raw bytes, as in b8f3). [numthreads(1024, 1, 1)] and [WaveSize(32)] as the
// translation.
//
// What the translation had and this file does not (the cost: ~0.22-0.24 ms a frame on a 3090, 5 groups):
// - thread 0's 800 clears and 400 dependent sums in series, with the barriers of the 64-lane emulation
//   around each; here 25 threads clear 25 counters and each host wave adds its count per class present in
//   it (WaveActiveBitOr of the masks, then one InterlockedAdd a class by the wave's first lane);
// - the 25 stores of one lane; here thread c stores class c;
// - the whole group's work when thread 0 is not live: it writes nothing then, so the group returns at once
//   (the test is the same in every thread of the group).
// This file is written from the console listing and b8f3.
//
// Not established (as in b8f3): the format of table 0 +0x780's host view carrying the word's bits through
// RWBuffer<float4>; the strides (100) are the translation's.
//
// Undo: delete eae3498e6553afa8.compute.dxil from the shader-replace folder (and its heap-2097152 copy).

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };   // ud[1].x table 0, .y table 1, .z Other(260)

ByteAddressBuffer table_lists : register(t252, space1);
ByteAddressBuffer view_shifts : register(t253, space1);

static const uint MAX_BYTE = 2147483584u;
static const uint MAX_ELEMENT = 134217727u;

// The group's count of live tiles per class (the console's dwords 800-824).
groupshared uint counts[25];

// The heap slot of the list entry for byte b of a table (its user-data dword's value).
uint list_word(uint table, uint b) { return table_lists.Load(((table + b) >> 5u) << 2u); }
// The bytes the raw view at slot e begins before the title's view.
uint view_shift(uint e) { return view_shifts.Load(min(e, 2097151u) << 2u); }

// n / d and n % d as the console divides (0x4c-0xbc); b8f3's.
void divide(uint n, uint d, out uint q, out uint r)
{
    precise float rd = 1.0f / float(d);
    precise float rds = 4294966784.0f * rd;
    uint e = uint(rds);
    q = uint((uint64_t(n) * uint64_t(e + uint((uint64_t(e) * uint64_t((0u - d) * e)) >> 32ull))) >> 32ull);
    r = n - q * d;
    if (d <= r) { r -= d; q += 1u; }
    if (d <= r) { r -= d; q += 1u; }
}

[numthreads(1024, 1, 1)]
[WaveSize(32)]
void main(uint3 group_id : SV_GroupID, uint t : SV_GroupIndex)
{
    uint4 u = ud[1u];
    uint table0 = u.x;
    uint table1 = u.y;
    uint group = group_id.x + u.z;              // s6

    // 0x2c-0x48: table 1 +0x60, constants: s8 = .x, s9 = .y (the count), s10 = .z (tiles in a row).
    uint ce = list_word(table1, 96u);
    bool ce_heap = (ce >> 31u) != 0u;
    ByteAddressBuffer cv = ResourceDescriptorHeap[min(ce_heap ? HEAP_VIEW_SLOT : ce, NULL_SLOT)];
    uint4 k = cv.Load4(min(ce_heap ? (ce << 4u) : 0u, MAX_BYTE));
    uint count = k.y;
    uint width = k.z;

    // 0xc4-0xdc: table 1 +0x0, the floats at bytes 68 and 72.
    uint se = list_word(table1, 0u);
    uint ss = view_shift(se);
    ByteAddressBuffer sv = ResourceDescriptorHeap[min(se, NULL_SLOT)];
    float edge_x = asfloat(sv.Load(68u + ss));
    float edge_y = asfloat(sv.Load(72u + ss));

    // Thread 0's test (gid = s6 << 10), made by every thread for itself: only a live thread 0 clears,
    // sums and stores (0x28c, 0xfb4, 0x1034). Not live: nothing is written, so the group ends here.
    uint first = group << 10u;
    uint x0, y0;
    divide(first, width, y0, x0);
    bool live0 = edge_x > float(x0 << 4u) && edge_y > float(y0 << 4u) && first < count;
    if (!live0)
        return;

    if (t < 25u)
        counts[t] = 0u;

    // The thread's tile and the live test (0x24, 0x4c-0x130).
    uint gid = first + t;
    uint x, y;
    divide(gid, width, y, x);
    bool in_x = edge_x > float(x << 4u);
    bool in_y = edge_y > float(y << 4u);

    // 0x110-0x128: a live thread reads its word, element 2 s9 + gid of table 0 +0x780's typed buffer;
    // 0x13c-0x284: its classes, at most two, as a mask (none unless bit 0 is set).
    uint mask = 0u;
    if (in_x && in_y && gid < count)
    {
        RWBuffer<float4> words = ResourceDescriptorHeap[min(list_word(table0, 1920u), NULL_SLOT)];
        uint word = asuint(words[min((count << 1u) + gid, MAX_ELEMENT)].x);
        if ((word & 1u) != 0u)
        {
            bool b10 = ((word >> 10u) & 1u) != 0u;
            bool b11 = ((word >> 11u) & 1u) != 0u;
            bool b13 = ((word >> 13u) & 1u) != 0u;
            bool a = (word & 0x200u) == 0u && ((word & 16u) | ((k.x >> 8u) & 1u)) != 0u;   // 0x158, 0x16c, 0x1c8
            uint c0;
            if ((word & 2u) == 0u)                  // 0x1d0
            {
                if (b11) c0 = b10 ? 15u : (a ? 12u : 10u);                                    // 0x1dc, 0x1e4
                else c0 = b10 ? 6u : (a ? 3u : 1u);                                           // 0x1f0, 0x1f8
            }
            else
            {
                if (b11) c0 = a ? (b10 ? 14u : 11u) : (b10 ? 13u : 9u);                       // 0x20c-0x220
                else c0 = a ? (b10 ? 5u : 2u) : (b10 ? 4u : 0u);                              // 0x22c, 0x234
            }
            mask = 1u << c0;                        // 0x260, 0x274
            if ((word & 0x2004u) != 0u)             // 0x194, 0x1b4, 0x244
            {
                uint c1 = (((word >> 6u) & 1u) | 18u) + (b13 ? 2u : 0u);                      // 0x248-0x258
                mask |= 1u << c1;                   // 0x27c, 0x284
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();          // the counters cleared (0xf38)

    // 0xf3c-0xfa4 and 0xfb0-0x1028: the counts over the group, each host wave adding its own per class.
    uint present = WaveActiveBitOr(mask);
    while (present != 0u)
    {
        uint c = firstbitlow(present);
        present &= present - 1u;
        uint n = WaveActiveCountBits((mask & (1u << c)) != 0u);
        if (WaveIsFirstLane())
            InterlockedAdd(counts[c], n);
    }
    GroupMemoryBarrierWithGroupSync();          // 0xfac

    // 0x103c-0x1238: class c's count at table 1 +0x40's raw view, element s6 (stride 100), byte 4 c.
    if (t < 25u)
    {
        uint be = list_word(table1, 64u);
        uint bs = view_shift(be);
        RWByteAddressBuffer bv = ResourceDescriptorHeap[min(be, NULL_SLOT)];
        uint off = group * 100u + (t << 2u);
        uint off_s = off + bs;
        bv.Store(min(off_s < bs ? off : off_s, MAX_BYTE), counts[t]);
    }
}
