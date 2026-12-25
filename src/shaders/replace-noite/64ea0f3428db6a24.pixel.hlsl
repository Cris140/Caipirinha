// 64ea0f3428db6a24, pixel: PS_PropFoliageDeferredTo_GBuffer (490a951c), the pixel stage of mesh
// adc5c689b0552cc2 (MS_VS_PropFoliageDeferred, which stays the translation). See
// prop_foliage_gbuffer.hlsli for the program, the interface and every change.
#define FOLIAGE_JITTER_TABLE_B_OFF 0xc0u
#define FOLIAGE_CAMERA_TABLE_B_OFF 0x140u
#include "prop_foliage_gbuffer.hlsli"
