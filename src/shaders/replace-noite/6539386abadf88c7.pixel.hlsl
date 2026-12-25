// 6539386abadf88c7, pixel: PS_PropFoliageDeferredTo_GBuffer (33e09f97), the pixel stage of mesh
// 89a622617919c92a (MSNC_VS_PropFoliageSkinDeferred, which stays the translation). See
// prop_foliage_gbuffer.hlsli for the program, the interface and every change.
#define FOLIAGE_JITTER_TABLE_B_OFF 0xe0u
#define FOLIAGE_CAMERA_TABLE_B_OFF 0x180u
#include "prop_foliage_gbuffer.hlsli"
