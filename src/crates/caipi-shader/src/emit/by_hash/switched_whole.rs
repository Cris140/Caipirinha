// The entries of `by_hash::SWITCHED_WHOLE`: data only, read by the code there (an entry is a
// switch and an entry of `by_hash::WHOLE`'s kind); not part of the translator's identity
// (`crate::sources`): each program's cache key takes what applies to it
// (`crate::emit::rules_for`), and the switches are in `crate::SWITCHES`.
&[
    // CS_RayPrePass_Opaque_SSR and CS_RayPrePass_Alpha, the screen-space reflections' ray
    // pre-passes (car paint and glass). Both run in their stripped forms on a host of
    // 32-lane waves ([`STRIPPED_GONE`]: 54 and 20 skips left out), and their masks came out in
    // 4x4 stair-steps that showed as small square blocks in the reflections on paint and glass,
    // with the reciprocal fix in. Run as the console runs them, every skip kept and the two
    // host waves exchanging, the squares were gone in every capture (RTX 4080, native Windows
    // D3D12, 1968x1104 drawn, DLSS to 2560x1440); with both passes left out the squares went
    // too and so did nearly every reflection, and with the ray-traced reflection traces left out
    // instead the squares stayed. The idle-LDS-read rule they also carry still holds for the
    // forms tried after this one.
    //
    // Behind CAIPI_REFLECTION_SQUARES_FIX, on unless `0`/`off`: the wave-wide form
    // adds group barriers (some inside branches), and an RTX 5060 laptop A/B measured -1.9 fps
    // at p50 (one paired run each way, noisy). Off, both programs have no rule here and
    // translate in their stripped forms as before.
    (Switch::ReflectionSquaresFix, 0x7168_dd78_1ca7_efb9, Rule::WaveWide),
    (Switch::ReflectionSquaresFix, 0xd2b1_69b8_2f67_ec5b, Rule::WaveWide),
    // CS_ShadowRenderTiledCascadesCB and CS_ShadowRenderTiledCascadesAlphaCB, the sun's tiled
    // cascade shadows without PPPC. Without a rule they run on a host of 32-lane waves in the
    // exact form without skips, the two host waves of a console wave exchanging their wave-wide
    // values through LDS at two group barriers a round (about half of their cost at 4K); in lane
    // pairs each host thread carries two console lanes and those values are the whole console
    // wave's, with no exchange. Measured: an RTX 5080 at 4K 0.80 -> <= 0.33 ms for the pass,
    // an RTX 3090 Ti -0.98 ms a frame (ABBA). Unlike the tiled shadow programs `WHOLE` gives
    // lane pairs, these two move values between lanes (DPP rows, `v_permlanex16_b32`,
    // `v_readlane_b32`), and lane
    // pairs in them were reported as dark tile-sized blocks on foliage, fences and clothes on
    // 32-lane hosts, with the pairing as it was before the ballot fix (a ballot's second dword
    // read as 0 inside a per-lane region). So here behind CAIPI_SHADOW_PAIRS, off unless
    // `1`/`on`, and only with CAIPI_PAIR_BALLOT_FIX on (`force` pairs them without it, to
    // reproduce the old blocks): off, both have no rule here and run as before. Both stay in
    // `STRIPPED_GONE`: should lane pairs refuse one, its stripped form keeps its marks.
    (Switch::ShadowPairs, 0x922e_1d0e_e1e1_9a85, Rule::LanePairs), // CS_ShadowRenderTiledCascadesAlphaCB
    (Switch::ShadowPairs, 0xbe6c_e5d8_49d5_1127, Rule::LanePairs), // CS_ShadowRenderTiledCascadesCB
    // The same two, behind CAIPI_SHADOW_WAVE32 (off unless `1`/`on`; after the lane pairs' entries,
    // so CAIPI_SHADOW_PAIRS on wins): each host wave of 32 lanes as a wave of its own, with no
    // exchange and none of its group barriers, as both once ran (the entries of
    // `STRIPPED_GONE` say so of them). Not exact: what the console takes over its wave of 64 –
    // "some lane's sample is below 0", which runs the loop of extra samples, "every lane holds the
    // first lane's value", the least and greatest depth ratio, and in the AlphaCB variant "every
    // lane's three weights are 1.0" – each half of 32 lanes takes over its own lanes, so a console
    // wave's pixels may be filtered two ways. What that can show: shadow edges a little sharper or
    // softer per part of a 16 x 16 tile, a faint seam inside tiles at cascade or shadow edges.
    // Off, both have no rule here and run as before (the exact form).
    (Switch::ShadowWave32, 0x922e_1d0e_e1e1_9a85, Rule::HalfWaves), // CS_ShadowRenderTiledCascadesAlphaCB
    (Switch::ShadowWave32, 0xbe6c_e5d8_49d5_1127, Rule::HalfWaves), // CS_ShadowRenderTiledCascadesCB
]
