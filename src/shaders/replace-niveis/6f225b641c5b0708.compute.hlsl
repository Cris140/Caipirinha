// 6f225b641c5b0708, compute: CS_TransmissionVolumetrics_Tiled_LocalLights.
// Same march, light masks and slice writes as the full grid, with one group per local entry
// from 1aa247ed3653b616. Keep all 64 lanes at the group meetings even if only one 32-lane half has work.
// Reads user-data dword 6 (the side of the depth comparison) and dword 8 (the first group of a split
// dispatch): check the in-game interface (play.log "shader replaced") before trusting it.
#define TV_TILED_LOCAL_LIGHTS
#include "water_transmission.hlsli"
