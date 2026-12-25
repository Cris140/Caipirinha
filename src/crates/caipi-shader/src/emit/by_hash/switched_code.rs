// The entries of `by_hash::SWITCHED_CODE`: data only, read by the code there (an entry is a
// switch and a rule of `by_hash::CODE`'s kind); not part of the translator's identity
// (`crate::sources`): each program's cache key takes what applies to it
// (`crate::emit::rules_for`), and the switches are in `crate::SWITCHES`.
&[
    // CS_ShadowTileBalanceRTCost 7b2c3c1db2298f44 (the first 16 hex digits of its container's
    // BLAKE3): its tile loop bounded by its own array. CAIPI_TILE_BALANCE_CLAMP, on unless
    // `0`/`off`.
    //
    // The program (wave64, 8x6 threads, no LDS) fills a 12-entry register array, v11..v22,
    // from slices 1 to 12 of a volume texture (`v_movreld_b32 v11` at 0x10a0 and before), then
    // reads a range from slice 0: lo in v28 (0x1104, 0x111c), hi in v29 (0x1110, 0x1128). Lanes
    // whose packed range is all ones leave at 0x113c. The loop is `for i in lo..=hi` with i in
    // v28: its entry test is `v_cmp_gt_u32 vcc, v28, v29` at 0x114c (lo > hi: no round, through
    // VCC into the `s_or_b64` at 0x1170 and the `s_and_saveexec_b64` at 0x1178), each round
    // reads entry i (`v_movrels_b32 v56, v11` at 0x14e4, M0 = i) and walks its bits (0x1510 to
    // 0x2bfc), then i += 1 (0x2c0c) and the lanes with i > hi leave (`v_cmpx_gt_u32 exec, v28,
    // v29` at 0x2c14). The results are stored after the loop (0x2c94, 0x2cc8). On data the
    // console's array holds the loop runs at most 12 rounds, i = 0..=11. On the PC some lanes
    // read ranges far past 11 (the ends are 16 bits) and go round until the loop limit of a
    // compute program (4,096 rounds, `Lower::count_iteration`), reading registers past the
    // array (and 0 past the program's last); a lane the limit stops leaves the program without
    // storing. Measured: 0.4-0.9 ms of card time a frame on an RTX 5080 (-0.88 ms on a
    // 2080 Ti replay).
    //
    // The rule makes hi min(hi, 11) before the entry test, and moves the test down 8
    // instructions into the place of a move that changes nothing:
    //   0x114c  v_cmp_gt_u32 vcc, v28, v29  ->  v_min_u32 v29, 11, v29
    //   0x116c  v_mov_b32 v42, v32          ->  v_cmp_gt_u32 vcc, v28, v29
    // v42 holds v32's 0 already: `v_mov_b32 v32, 0` at 0x1118, `v_mov_b32 v42, v32` at 0x112c,
    // and nothing between 0x112c and 0x116c reads or writes v42, while EXEC there is a part of
    // EXEC at 0x112c. Between 0x114c and 0x116c nothing reads v29, writes v28 or EXEC, or reads
    // or writes VCC, so VCC at 0x1170 is the compare's, of the same lanes. The all-ones
    // test of the packed range (0x1134-0x113c) still sees hi as read. Later v29 is read by the
    // loop's own test at 0x2c14, and by the entry read at 0x14e4 only as entry 18, past the
    // array, until 0x2c7c writes it again; i changes in the loop by its i += 1 alone. So for
    // every range with hi <= 11 the program is the title's to the bit; for any other, the
    // lanes go round at most 12 times (none if lo > 11), read no entry past the array, and
    // leave the loop by its own test, storing their results as every lane does. On the
    // console the code is as valid and does the same.
    //
    // Not done: the other variant, the program's loop limit at 1,024 rounds, drew the sun
    // shadow in 16x16 tile staircases.
    (
        Switch::TileBalanceClamp,
        Code {
            len: 11648,
            fnv: 0xeb7c_72a6_9ce3_49c3,
            from: 0x114c,
            to: 0x1150,
            every_host: true,
            words: &[
                0x263A_3A8B, // 114c v_min_u32 v29, 11, v29 (v_cmp_gt_u32 vcc, v28, v29 in the title's code)
            ],
        },
    ),
    (
        Switch::TileBalanceClamp,
        Code {
            len: 11648,
            fnv: 0xeb7c_72a6_9ce3_49c3,
            from: 0x116c,
            to: 0x1170,
            every_host: true,
            words: &[
                0x7D88_3B1C, // 116c v_cmp_gt_u32 vcc, v28, v29 (v_mov_b32 v42, v32 in the title's code)
            ],
        },
    ),
]
