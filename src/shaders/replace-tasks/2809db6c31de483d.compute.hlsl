// 2809db6c31de483d (CS_GenerateRayBinOffsets), adapted from GPL-3.0 code of another
// project: what it does and why its output is the translation's is said in ray_bin_offsets.hlsli.
//
// Interface (the lists translation of the program, and the .direct and .user files beside this):
// - b0 space0: ud[1].y = the table at root parameter 1, ud[1].z = the first group of a dispatch in parts
// - t252 / t253 space1: the table lists and the raw views' shifts
// - t128 space1: the table's entry 4, the constants
// - the table's entries: 0 rays in each bin, 1 jobs (out), 2 the jobs' counter, 3 the bins' first rays (out)

#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0, space0) { uint4 ud[2]; };
ByteAddressBuffer g_constants : register(t128, space1);
ByteAddressBuffer g_tables : register(t252, space1);
ByteAddressBuffer g_shifts : register(t253, space1);

#define TABLE (ud[1].y)
#define FIRST_GROUP (ud[1].z)
static const uint ENTRY_RAYS = 0u;
static const uint ENTRY_JOBS = 1u;
static const uint ENTRY_COUNTER = 2u;
static const uint ENTRY_OFFSETS = 3u;

// The screen's tiles, across and down.
uint tile_count()
{
    return g_constants.Load(144u) * g_constants.Load(148u);
}

// Each tile has whole pages of 32768 rays.
uint first_ray(uint tile)
{
    return (tile * g_constants.Load(500u)) << 15u;
}

#include "ray_bin_offsets.hlsli"
