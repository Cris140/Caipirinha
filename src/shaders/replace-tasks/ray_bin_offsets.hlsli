// CS_GenerateRayBinOffsets, for the two programs of that name (2809db6c31de483d and 9d1d228b02e56a96, beside
// this): each tile's rays, sorted into eight bins, become jobs of 32 rays. For every bin of every tile: where
// its rays begin in the tile, and a run of jobs in the job list, taken from the list's counter.
//
// Adapted from GPL-3.0 code of another project. The console program gives a tile to a lane, and the lane
// writes its tile's jobs one after another; a frame has a handful of tiles with hundreds of jobs in each bin,
// so most lanes wait for the few. The original has the whole wave write each tile's run. The translation adds
// the console's 64-lane wave: two host waves that meet at some forty group barriers.
//
// The order is the console's: bins in turn, in each the tiles in turn, each run whole. The counter is
// added to once, by all the group's jobs, where the console adds once a bin: with no other group between
// two bins every number is the same, and with one between them it is an order the console could have had.
// (With no counter at all the console would start every bin at job 0. The title always has one.)
//
// Everything is an integer: the output is the translation's, bit for bit. The one exception is a tile
// with more than 4096 jobs in one bin, where the translation gives up (`CAIPI_LOOP_LIMIT`) and the console
// does not.
//
// RAY_BIN_WAVES: the waves of 32 the group is made of. 2 is the console's group of 64 lanes (the original's
// paired form); with more, one console group's work is shared by more lanes.
//
// The file that includes this has the user data and says, before it does:
// - TABLE: the table's user-data dword; FIRST_GROUP: the first group of a dispatch in parts
// - ENTRY_RAYS, ENTRY_JOBS, ENTRY_COUNTER, ENTRY_OFFSETS: the table's entries, rays in each bin, jobs (out),
//   the jobs' counter, the bins' first rays (out)
// - g_tables, g_shifts; uint tile_count(); uint first_ray(uint tile)

#ifndef CAIPI_RAY_BIN_OFFSETS_INCLUDED
#define CAIPI_RAY_BIN_OFFSETS_INCLUDED

#ifndef RAY_BIN_WAVES
#define RAY_BIN_WAVES 16
#endif

static const uint LANES = 32u * RAY_BIN_WAVES;
static const uint TILES = 64u; // a console group's
static const uint BINS = 8u;
static const uint RUNS = TILES * BINS; // in the console's order: run = bin * TILES + tile

groupshared uint g_waves;
groupshared uint g_rays[RUNS];
// Of each 32 runs: their jobs, and how many have any.
groupshared uint g_jobs[RUNS / 32u];
groupshared uint g_some[RUNS / 32u];
// The runs with jobs, in no matter what order: first ray, first job (from g_first), jobs, what the last
// job has in its top bits (the rays past a multiple of 32).
groupshared uint4 g_runs[RUNS];
groupshared uint g_first;
groupshared uint g_count;

// The heap slot of the table's view at `entry`, with the translation's clamps.
uint list_word(uint entry)
{
    return g_tables.Load(min(((TABLE + (entry << 5u)) >> 5u) << 2u, 2147483584u));
}

// (The translation reads and writes these views through float handles, bits as they are.)
Buffer<float4>      in_view(uint entry)  { Buffer<float4> r = ResourceDescriptorHeap[min(list_word(entry), NULL_SLOT)]; return r; }
RWBuffer<float4>    out_view(uint entry) { RWBuffer<float4> r = ResourceDescriptorHeap[min(list_word(entry), NULL_SLOT)]; return r; }
static const uint LAST_ELEMENT = 134217727u;

// Adds the group's jobs to the counter (a raw view, from its slot's shift).
uint reserve(uint jobs)
{
    uint slot = list_word(ENTRY_COUNTER);
    RWByteAddressBuffer counter = ResourceDescriptorHeap[min(slot, NULL_SLOT)];
    uint first = 0u;
    if (jobs != 0u) {
        counter.InterlockedAdd(g_shifts.Load(min(slot, 2097151u) << 2u), jobs, first);
    }
    return first;
}

[WaveSize(32)]
[numthreads(LANES, 1, 1)]
void main(uint3 group : SV_GroupID)
{
    uint first_tile = (group.x + FIRST_GROUP) * TILES;
    uint tiles = tile_count();
    if (first_tile >= tiles) {
        return; // (the group's tiles follow one another: none of them is there)
    }
    // The waves of the group in some order, and the lanes of each in theirs.
    uint in_wave = WaveGetLaneIndex();
    g_waves = 0u;
    GroupMemoryBarrierWithGroupSync();
    uint wave;
    InterlockedAdd(g_waves, in_wave == 0u ? 1u : 0u, wave);
    uint lane = WaveReadLaneFirst(wave) * 32u + in_wave;

    Buffer<float4> counts = in_view(ENTRY_RAYS);
    for (uint r = lane; r < RUNS; r += LANES) {
        uint tile = first_tile + r % TILES;
        uint rays = 0u;
        if (tile < tiles) {
            rays = asuint(counts[min(tile * BINS + r / TILES, LAST_ELEMENT)].x);
        }
        g_rays[r] = rays;
        uint jobs = (rays + 31u) >> 5u;
        uint all = WaveActiveSum(jobs);
        uint some = WaveActiveCountBits(jobs != 0u);
        if (in_wave == 0u) {
            g_jobs[r / 32u] = all;
            g_some[r / 32u] = some;
        }
    }
    GroupMemoryBarrierWithGroupSync();

    RWBuffer<float4> offsets = out_view(ENTRY_OFFSETS);
    for (uint r = lane; r < RUNS; r += LANES) {
        uint tile = first_tile + r % TILES;
        uint rays = g_rays[r];
        uint offset = 0u;
        for (uint before = r % TILES; before < r; before += TILES) {
            offset += g_rays[before];
        }
        if (tile < tiles) {
            offsets[min(tile * BINS + r / TILES, LAST_ELEMENT)] = asfloat(offset).xxxx;
        }
        uint jobs = (rays + 31u) >> 5u;
        uint first = 0u;
        uint at = 0u;
        for (uint b = 0u; b < r / 32u; ++b) {
            first += g_jobs[b];
            at += g_some[b];
        }
        first += WavePrefixSum(jobs);
        at += WavePrefixCountBits(jobs != 0u);
        if (jobs != 0u) {
            g_runs[at] = uint4(first_ray(tile) + offset, first, jobs, rays << 27u);
        }
    }
    if (lane == 0u) {
        uint jobs = 0u;
        uint count = 0u;
        for (uint b = 0u; b < RUNS / 32u; ++b) {
            jobs += g_jobs[b];
            count += g_some[b];
        }
        g_count = count;
        g_first = reserve(jobs);
    }
    GroupMemoryBarrierWithGroupSync();

    // Every lane of the group on every run.
    RWBuffer<float4> list = out_view(ENTRY_JOBS);
    uint runs = g_count;
    uint start = g_first;
    for (uint n = 0u; n < runs; ++n) {
        uint4 run = g_runs[n];
        for (uint j = lane; j < run.z; j += LANES) {
            uint job = ((run.x + (j << 5u)) & 0x07ffffffu) | (j + 1u == run.z ? run.w : 0u);
            list[min(start + run.y + j, LAST_ELEMENT)] = asfloat(job).xxxx;
        }
    }
}

#endif
