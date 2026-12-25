// Tile-local statistics for the wave32 Quarter and Eighth shadow tracers.
// Quarter lanes vary in bits 0,1,2,4 (two 16-lane tiles).
// Eighth lanes vary in bits 0,1,2 (four 8-lane tiles).
// No groupshared memory or group barrier: the translated ray walk can return
// early on a lane. Never read an inactive lane in the sparse-wave fallback.

uint shadow_tile_mask(uint lane, bool quarter)
{
    return quarter ? (0x00ff00ffu << (lane & 8u)) : (0xffu << (lane & 24u));
}

uint shadow_tile_leader(bool quarter)
{
    uint lane = WaveGetLaneIndex();
    return firstbitlow(WaveActiveBallot(true).x & shadow_tile_mask(lane, quarter));
}

// bounds = (visibility min, visibility max, class min, class max).
// sums = (quantized sum of squares, quantized sum).
void shadow_tile_merge(inout uint4 bounds, inout uint2 sums, uint4 peer_bounds, uint2 peer_sums)
{
    bounds = uint4(min(bounds.x, peer_bounds.x), max(bounds.y, peer_bounds.y),
                   min(bounds.z, peer_bounds.z), max(bounds.w, peer_bounds.w));
    sums += peer_sums;
}

void shadow_tile_step(inout uint4 bounds, inout uint2 sums, uint peer)
{
    uint4 peer_bounds = WaveReadLaneAt(bounds, peer);
    uint2 peer_sums = WaveReadLaneAt(sums, peer);
    shadow_tile_merge(bounds, sums, peer_bounds, peer_sums);
}

void shadow_tile_reduce(inout uint4 bounds, inout uint2 sums, bool quarter)
{
    uint lane = WaveGetLaneIndex();
    uint live = WaveActiveBallot(true).x;
    // All lanes follow the same branch. Full waves use a short butterfly
    // whose partners stay in the tile. The original integer quantization
    // and unsigned accumulation are preserved.
    if (live == 0xffffffffu)
    {
        shadow_tile_step(bounds, sums, lane ^ 1u);
        shadow_tile_step(bounds, sums, lane ^ 2u);
        shadow_tile_step(bounds, sums, lane ^ 4u);
        if (quarter)
            shadow_tile_step(bounds, sums, lane ^ 16u);
    }
    else
    {
        uint4 local_bounds = bounds;
        uint2 local_sums = sums;
        uint members = shadow_tile_mask(lane, quarter);
        bounds = uint4(0xffffffffu, 0u, 0xffffffffu, 0u);
        sums = uint2(0u, 0u);
        // The ballot is wave-uniform; all remaining lanes visit every live
        // peer in the same order, but accumulate only their own tile.
        while (live != 0u)
        {
            uint peer = firstbitlow(live);
            uint4 peer_bounds = WaveReadLaneAt(local_bounds, peer);
            uint2 peer_sums = WaveReadLaneAt(local_sums, peer);
            if ((members & (1u << peer)) != 0u)
                shadow_tile_merge(bounds, sums, peer_bounds, peer_sums);
            live &= live - 1u;
        }
    }
}
