// 9d1d228b02e56a96 (CS_GenerateRayBinOffsets, for squares of rays that the constants count), adapted from
// GPL-3.0 code of another project, which has it for 2809db6c31de483d alone: this program is that one with
// other views, another count of tiles and another place of a tile's rays. What it does and why its output is
// the translation's is said in ray_bin_offsets.hlsli.
//
// Interface (the lists translation of the program, and the .user file beside this):
// - b0 space0: ud[1].xy = the tables at root parameters 0 and 1, ud[1].z = the root constant that picks the
//   count of tiles, ud[2].z = the first group of a dispatch in parts
// - t252 / t253 space1: the table lists and the raw views' shifts
// - table 0, entry 129: the constants
// - table 1: 0 rays in each bin, 1 the jobs' counter, 2 the bins' first rays (out), 3 jobs (out)

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[3]; };
ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

#define TABLE (ud[1].y)
#define FIRST_GROUP (ud[2].z)
static const uint ENTRY_RAYS = 0u;
static const uint ENTRY_JOBS = 3u;
static const uint ENTRY_COUNTER = 1u;
static const uint ENTRY_OFFSETS = 2u;

// A dword of the constants, which their list dword names as a slot or, with its top bit set, as bytes of
// the heap view (the translation's reads and clamps).
uint constant(uint offset)
{
    uint word = g_tables.Load(min(((ud[1].x + 4128u) >> 5u) << 2u, 2147483584u));
    bool in_heap = (word >> 31u) != 0u;
    ByteAddressBuffer view = ResourceDescriptorHeap[min(in_heap ? HEAP_VIEW_SLOT : word, NULL_SLOT)];
    return view.Load(min((in_heap ? word << 4u : 0u) + offset, 2147483584u));
}

uint tile_count()
{
    return constant(((ud[1].z + 49u) << 4u) | 8u);
}

// Each tile is a square of rays.
uint first_ray(uint tile)
{
    uint side = constant(180u);
    return tile * side * side;
}

#include "ray_bin_offsets.hlsli"
