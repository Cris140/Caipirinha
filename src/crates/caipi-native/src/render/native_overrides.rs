//! Verified native GPU shader overrides embedded directly in the binary.
//!
//! Adapted from Tequila v0.8.1 (`recompdev/tequila`, `native/crates/tequila-pc/src/render/pack.rs`,
//! GPL-3.0-or-later): 122 live-verified usual-form DXIL overrides (compute, mesh, pixel, quad-mask)
//! compiled cleanly for PC/NVIDIA execution.
//!
//! Safety guarantees:
//! * Each entry verifies its exact `expected_binds` BLAKE3 digest against `render.pack`'s serialized
//!   `VSH5` bindings (so an incompatible pack entry is silently skipped).
//! * Respects `CAIPI_PC_NATIVE_SHADERS=0` (or `off`/`false`/`no`) as an instant rollback switch.
//! * Never overrides a shader with a DXR 1.1 override while Soft RT mode (`CAIPI_SOFT_RT`) is active.
//! * Explicit swap folders (`CAIPI_PC_RENDER_SWAP`) and on-the-fly retranslation always win over these.
use std::sync::OnceLock;

use super::desc::Stage;

pub(super) struct BuiltinNative {
    pub(super) hash: u64,
    pub(super) stage: Stage,
    pub(super) expected_binds: &'static str,
    pub(super) nvidia_only: bool,
    pub(super) dxil: &'static [u8],
}

pub(super) const BUILTIN_NATIVE: &[BuiltinNative] = &[
    BuiltinNative { hash: 0x0c02_8454_b585_43f0, stage: Stage::Compute, expected_binds: "92a48d1eeb3d5a39", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/0c028454b58543f0.compute.dxil") },
    BuiltinNative { hash: 0x191e_caed_66ee_a3b1, stage: Stage::Compute, expected_binds: "6866917a4b866c6d", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/191ecaed66eea3b1.compute.dxil") },
    BuiltinNative { hash: 0x3711_fdad_4565_38a1, stage: Stage::Pixel, expected_binds: "29de5d2dc6a5a9cc", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/3711fdad456538a1.pixel.dxil") },
    BuiltinNative { hash: 0x3711_fdad_4565_38a1, stage: Stage::Quad, expected_binds: "2b5a498b7e774c44", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/3711fdad456538a1.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x422b_8982_321f_5205, stage: Stage::Compute, expected_binds: "1de968086fdc61b2", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/422b8982321f5205.compute.dxil") },
    BuiltinNative { hash: 0x488b_335d_556e_f168, stage: Stage::Pixel, expected_binds: "da0336e6bc753d99", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/488b335d556ef168.pixel.dxil") },
    BuiltinNative { hash: 0x488b_335d_556e_f168, stage: Stage::Quad, expected_binds: "8b0a24977a5f5db1", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/488b335d556ef168.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x4e65_e428_0be4_7b4b, stage: Stage::Compute, expected_binds: "20c79870cda5e15e", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/4e65e4280be47b4b.compute.dxil") },
    BuiltinNative { hash: 0x565c_c0b3_8920_b229, stage: Stage::Compute, expected_binds: "f32b219eb8071872", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/565cc0b38920b229.compute.dxil") },
    BuiltinNative { hash: 0x64ea_0f34_28db_6a24, stage: Stage::Pixel, expected_binds: "2c31cb2df531d714", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/64ea0f3428db6a24.pixel.dxil") },
    BuiltinNative { hash: 0x64ea_0f34_28db_6a24, stage: Stage::Quad, expected_binds: "420737f8a32d2ece", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/64ea0f3428db6a24.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x6539_386a_badf_88c7, stage: Stage::Pixel, expected_binds: "fe1dde6629a58531", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/6539386abadf88c7.pixel.dxil") },
    BuiltinNative { hash: 0x6539_386a_badf_88c7, stage: Stage::Quad, expected_binds: "d7b4eda29c838200", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/6539386abadf88c7.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x84ca_b312_955c_0693, stage: Stage::Compute, expected_binds: "abc0ab29a968e087", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/84cab312955c0693.compute.dxil") },
    BuiltinNative { hash: 0x84fa_3f0e_36ec_63f4, stage: Stage::Pixel, expected_binds: "452d6c98eec1dfd0", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/84fa3f0e36ec63f4.pixel.dxil") },
    BuiltinNative { hash: 0x84fa_3f0e_36ec_63f4, stage: Stage::Quad, expected_binds: "0a57d7f7de663c1c", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/84fa3f0e36ec63f4.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x93cb_d0fb_e56c_13e3, stage: Stage::Compute, expected_binds: "9abbfed6490d9af0", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/93cbd0fbe56c13e3.compute.dxil") },
    BuiltinNative { hash: 0xadb3_ace5_98f9_5ee2, stage: Stage::Mesh, expected_binds: "f70a7a1b8bf530f5", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/adb3ace598f95ee2.mesh.dxil") },
    BuiltinNative { hash: 0xb0e2_93b1_b8fa_5a77, stage: Stage::Pixel, expected_binds: "a937d07d0dd4171d", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b0e293b1b8fa5a77.pixel.dxil") },
    BuiltinNative { hash: 0xb0e2_93b1_b8fa_5a77, stage: Stage::Quad, expected_binds: "690d85ca459f05a4", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b0e293b1b8fa5a77.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xb7a8_1f5b_96f4_ca93, stage: Stage::Mesh, expected_binds: "efd5dfb6620129fb", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b7a81f5b96f4ca93.mesh.dxil") },
    BuiltinNative { hash: 0xbad0_1f53_f532_48e5, stage: Stage::Compute, expected_binds: "90df2d24e640da1e", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/bad01f53f53248e5.compute.dxil") },
    BuiltinNative { hash: 0xc7fe_ccae_4e01_e454, stage: Stage::Compute, expected_binds: "2ee5fe0806bc1171", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/c7feccae4e01e454.compute.dxil") },
    BuiltinNative { hash: 0xc962_201c_ddbd_d7dd, stage: Stage::Mesh, expected_binds: "04bbb28c82742bd2", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/c962201cddbdd7dd.mesh.dxil") },
    BuiltinNative { hash: 0xcb6a_dcc6_da26_13ff, stage: Stage::Compute, expected_binds: "d566036a86e08a74", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/cb6adcc6da2613ff.compute.dxil") },
    BuiltinNative { hash: 0xda22_b2ad_fd4f_76d3, stage: Stage::Mesh, expected_binds: "61c30b48f019d267", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/da22b2adfd4f76d3.mesh.dxil") },
    BuiltinNative { hash: 0xe535_cfd7_baac_93b8, stage: Stage::Compute, expected_binds: "fb593a8f3ae485e7", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/e535cfd7baac93b8.compute.dxil") },
    BuiltinNative { hash: 0xe5e9_af2b_bd2c_006a, stage: Stage::Pixel, expected_binds: "98e705dc77e77434", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/e5e9af2bbd2c006a.pixel.dxil") },
    BuiltinNative { hash: 0xe5e9_af2b_bd2c_006a, stage: Stage::Quad, expected_binds: "9b1b8957a1868ca4", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/e5e9af2bbd2c006a.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xe6d8_226a_6870_f577, stage: Stage::Compute, expected_binds: "7a24bd7ee69b7b4a", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/e6d8226a6870f577.compute.dxil") },
    BuiltinNative { hash: 0xea2e_adde_5509_0b27, stage: Stage::Mesh, expected_binds: "57c21e5923ad785c", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/ea2eadde55090b27.mesh.dxil") },
    BuiltinNative { hash: 0x60aa_3af5_24b8_e3d4, stage: Stage::Pixel, expected_binds: "8ae30cb0c62db5f3", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/60aa3af524b8e3d4.pixel.dxil") },
    BuiltinNative { hash: 0x60aa_3af5_24b8_e3d4, stage: Stage::Quad, expected_binds: "410568fb87aa797b", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/60aa3af524b8e3d4.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x3e28_ebd6_128b_d351, stage: Stage::Compute, expected_binds: "d4d08c5482fc8bc2", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/3e28ebd6128bd351.compute.dxil") },
    BuiltinNative { hash: 0x8f9e_b68d_0c6d_d5cf, stage: Stage::Compute, expected_binds: "777c2c08cbe46f6c", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/8f9eb68d0c6dd5cf.compute.dxil") },
    BuiltinNative { hash: 0x983a_4ff5_b7f5_e8b6, stage: Stage::Pixel, expected_binds: "901e7579600f1d27", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/983a4ff5b7f5e8b6.pixel.dxil") },
    BuiltinNative { hash: 0x983a_4ff5_b7f5_e8b6, stage: Stage::Quad, expected_binds: "f194a2880e21e106", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/983a4ff5b7f5e8b6.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x9c4c_292a_e0e2_57c9, stage: Stage::Pixel, expected_binds: "5d0047155bd35ac8", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/9c4c292ae0e257c9.pixel.dxil") },
    BuiltinNative { hash: 0x9c4c_292a_e0e2_57c9, stage: Stage::Quad, expected_binds: "06a36192e6f188fe", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/9c4c292ae0e257c9.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x1171_43a2_78e9_a631, stage: Stage::Compute, expected_binds: "d71e40b2de2bb58e", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/117143a278e9a631.compute.dxil") },
    BuiltinNative { hash: 0x982f_3ccc_d5c0_4294, stage: Stage::Compute, expected_binds: "f7d06c11442b0b9f", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/982f3cccd5c04294.compute.dxil") },
    BuiltinNative { hash: 0xdf11_dcd0_12cd_7382, stage: Stage::Compute, expected_binds: "9772f888c069e84f", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/df11dcd012cd7382.compute.dxil") },
    BuiltinNative { hash: 0x8bbc_bda6_008e_aa37, stage: Stage::Compute, expected_binds: "830e17076b798c16", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/8bbcbda6008eaa37.compute.dxil") },
    BuiltinNative { hash: 0x8cb2_7ccf_2d50_c606, stage: Stage::Compute, expected_binds: "2c0323276486eb40", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/8cb27ccf2d50c606.compute.dxil") },
    BuiltinNative { hash: 0xb2b1_ea29_bc39_87db, stage: Stage::Compute, expected_binds: "fa5a6bc03b9325fb", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b2b1ea29bc3987db.compute.dxil") },
    BuiltinNative { hash: 0x18bb_b989_c875_c8fb, stage: Stage::Mesh, expected_binds: "1ba8627acbc9b0ea", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/18bbb989c875c8fb.mesh.dxil") },
    BuiltinNative { hash: 0x6578_e645_5aa7_bedc, stage: Stage::Pixel, expected_binds: "a8809bcb3b243728", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/6578e6455aa7bedc.pixel.dxil") },
    BuiltinNative { hash: 0x6578_e645_5aa7_bedc, stage: Stage::Quad, expected_binds: "0f6ebaef4838ba9c", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/6578e6455aa7bedc.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x6800_ca45_31a4_15e8, stage: Stage::Pixel, expected_binds: "802c373505807087", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/6800ca4531a415e8.pixel.dxil") },
    BuiltinNative { hash: 0x6800_ca45_31a4_15e8, stage: Stage::Quad, expected_binds: "a00ff4bc84da1c5b", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/6800ca4531a415e8.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x6e3d_d0a7_22db_7fbd, stage: Stage::Pixel, expected_binds: "c46ed00c8333c195", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/6e3dd0a722db7fbd.pixel.dxil") },
    BuiltinNative { hash: 0x6e3d_d0a7_22db_7fbd, stage: Stage::Quad, expected_binds: "b5b74876f8672744", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/6e3dd0a722db7fbd.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x7923_14ea_e4f7_da77, stage: Stage::Mesh, expected_binds: "57c21e5923ad785c", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/792314eae4f7da77.mesh.dxil") },
    BuiltinNative { hash: 0x7bde_fdfd_e461_f6e3, stage: Stage::Pixel, expected_binds: "424d2e3960730684", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/7bdefdfde461f6e3.pixel.dxil") },
    BuiltinNative { hash: 0x7bde_fdfd_e461_f6e3, stage: Stage::Quad, expected_binds: "06273df02bf5ba90", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/7bdefdfde461f6e3.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x3b47_1c12_2be7_9b3e, stage: Stage::Compute, expected_binds: "2b5799969c905409", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/3b471c122be79b3e.compute.dxil") },
    BuiltinNative { hash: 0x6bb4_93a3_9685_ddcc, stage: Stage::Compute, expected_binds: "f531441bff707250", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/6bb493a39685ddcc.compute.dxil") },
    BuiltinNative { hash: 0x2f03_a2df_1050_3cef, stage: Stage::Compute, expected_binds: "262d988e35347c52", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/2f03a2df10503cef.compute.dxil") },
    BuiltinNative { hash: 0x7188_3e40_620a_567a, stage: Stage::Compute, expected_binds: "94e130c7c81d1449", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/71883e40620a567a.compute.dxil") },
    BuiltinNative { hash: 0x731a_3917_1b56_8298, stage: Stage::Compute, expected_binds: "4ec1b60230b04c14", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/731a39171b568298.compute.dxil") },
    BuiltinNative { hash: 0xd9fc_b8a4_425f_c59b, stage: Stage::Pixel, expected_binds: "6ff7a4ff3230dc13", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/d9fcb8a4425fc59b.pixel.dxil") },
    BuiltinNative { hash: 0xd9fc_b8a4_425f_c59b, stage: Stage::Quad, expected_binds: "18a7f39701bc0114", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/d9fcb8a4425fc59b.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x0a5e_cfee_6b79_e13b, stage: Stage::Compute, expected_binds: "c75631e35cc7a611", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/0a5ecfee6b79e13b.compute.dxil") },
    BuiltinNative { hash: 0x5a51_983c_7d66_607b, stage: Stage::Compute, expected_binds: "6b90a23f876ee2f5", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/5a51983c7d66607b.compute.dxil") },
    BuiltinNative { hash: 0x5cf0_0dc3_9042_edaf, stage: Stage::Compute, expected_binds: "f30d50412d8d8f93", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/5cf00dc39042edaf.compute.dxil") },
    BuiltinNative { hash: 0x9146_291b_38ea_9ce1, stage: Stage::Compute, expected_binds: "0e5f8ae5df1a1bca", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/9146291b38ea9ce1.compute.dxil") },
    BuiltinNative { hash: 0x2dc3_64df_5d32_78b8, stage: Stage::Compute, expected_binds: "ef24d1d76677f6a5", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/2dc364df5d3278b8.compute.dxil") },
    BuiltinNative { hash: 0xf0c9_1b4d_2578_f5bf, stage: Stage::Compute, expected_binds: "9ae29088f7ee485c", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/f0c91b4d2578f5bf.compute.dxil") },
    BuiltinNative { hash: 0x940c_2635_dc13_12f4, stage: Stage::Compute, expected_binds: "75a5d4d05edec7b7", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/940c2635dc1312f4.compute.dxil") },
    BuiltinNative { hash: 0x41b1_fbed_3ee9_b8ff, stage: Stage::Mesh, expected_binds: "6ff622d7dfe76b91", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/41b1fbed3ee9b8ff.mesh.dxil") },
    BuiltinNative { hash: 0xb36c_288f_ccc7_67b0, stage: Stage::Pixel, expected_binds: "e8a59a624a5e5615", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b36c288fccc767b0.pixel.dxil") },
    BuiltinNative { hash: 0xb36c_288f_ccc7_67b0, stage: Stage::Quad, expected_binds: "d689bb90d49978ec", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b36c288fccc767b0.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xd4f7_cbbb_f181_e452, stage: Stage::Pixel, expected_binds: "f2ed702b30a30473", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/d4f7cbbbf181e452.pixel.dxil") },
    BuiltinNative { hash: 0xd4f7_cbbb_f181_e452, stage: Stage::Quad, expected_binds: "f8e43aa648f034b1", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/d4f7cbbbf181e452.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x4ee6_e34d_8e00_8c63, stage: Stage::Mesh, expected_binds: "6ff622d7dfe76b91", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/4ee6e34d8e008c63.mesh.dxil") },
    BuiltinNative { hash: 0x488b_12f5_81b3_7bfc, stage: Stage::Compute, expected_binds: "c421ea068c211d30", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/488b12f581b37bfc.compute.dxil") },
    BuiltinNative { hash: 0x48e7_4d16_cbfa_45e3, stage: Stage::Pixel, expected_binds: "42fdd800ffe05c54", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/48e74d16cbfa45e3.pixel.dxil") },
    BuiltinNative { hash: 0x48e7_4d16_cbfa_45e3, stage: Stage::Quad, expected_binds: "734ee5d5ecc0cbad", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/48e74d16cbfa45e3.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x5b6e_ed17_c131_f881, stage: Stage::Compute, expected_binds: "99f67003c4a64cfc", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/5b6eed17c131f881.compute.dxil") },
    BuiltinNative { hash: 0x59b1_ba49_4f18_c894, stage: Stage::Pixel, expected_binds: "48147ecfac45a228", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/59b1ba494f18c894.pixel.dxil") },
    BuiltinNative { hash: 0x59b1_ba49_4f18_c894, stage: Stage::Quad, expected_binds: "7e6f96ca65c68795", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/59b1ba494f18c894.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xb8ca_32a6_899b_87fb, stage: Stage::Pixel, expected_binds: "1dfd52153e507035", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b8ca32a6899b87fb.pixel.dxil") },
    BuiltinNative { hash: 0xb8ca_32a6_899b_87fb, stage: Stage::Quad, expected_binds: "529db6e87b8570ad", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/b8ca32a6899b87fb.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x36f0_4a4e_d0ad_1d9b, stage: Stage::Compute, expected_binds: "2791dba4c01ecdd3", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/36f04a4ed0ad1d9b.compute.dxil") },
    BuiltinNative { hash: 0x6697_dff1_5287_e544, stage: Stage::Compute, expected_binds: "980e2c557a80231a", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/6697dff15287e544.compute.dxil") },
    BuiltinNative { hash: 0x9037_76ba_469c_8bac, stage: Stage::Mesh, expected_binds: "6dcbfb955968451d", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/903776ba469c8bac.mesh.dxil") },
    BuiltinNative { hash: 0x9b75_e0fb_dd13_c3aa, stage: Stage::Pixel, expected_binds: "c156ded8e9844d5e", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/9b75e0fbdd13c3aa.pixel.dxil") },
    BuiltinNative { hash: 0x9b75_e0fb_dd13_c3aa, stage: Stage::Quad, expected_binds: "53c680083aabbd19", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/9b75e0fbdd13c3aa.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xf22a_76fc_b967_ee59, stage: Stage::Compute, expected_binds: "85660be026024c58", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/f22a76fcb967ee59.compute.dxil") },
    BuiltinNative { hash: 0xa53a_7977_fe76_2268, stage: Stage::Compute, expected_binds: "450b4f6d387f2093", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/a53a7977fe762268.compute.dxil") },
    BuiltinNative { hash: 0x39f0_e9ae_b156_a61c, stage: Stage::Compute, expected_binds: "358419ff40c52b2e", nvidia_only: true, dxil: include_bytes!("../../shaders/native_overrides/39f0e9aeb156a61c.compute.dxil") },
    BuiltinNative { hash: 0x3e69_92c0_64c7_2c10, stage: Stage::Mesh, expected_binds: "57c21e5923ad785c", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/3e6992c064c72c10.mesh.dxil") },
    BuiltinNative { hash: 0x15c3_4c90_6ac8_b908, stage: Stage::Pixel, expected_binds: "2d59a54e2c6fd7f7", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/15c34c906ac8b908.pixel.dxil") },
    BuiltinNative { hash: 0x15c3_4c90_6ac8_b908, stage: Stage::Quad, expected_binds: "c4a714c739ed6113", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/15c34c906ac8b908.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x1702_071f_810b_ed34, stage: Stage::Pixel, expected_binds: "8ae1c9f9b46b7775", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/1702071f810bed34.pixel.dxil") },
    BuiltinNative { hash: 0x1702_071f_810b_ed34, stage: Stage::Quad, expected_binds: "b042e4a383356aa8", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/1702071f810bed34.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x612d_f297_5f09_11b8, stage: Stage::Pixel, expected_binds: "163559cc203d0dea", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/612df2975f0911b8.pixel.dxil") },
    BuiltinNative { hash: 0x612d_f297_5f09_11b8, stage: Stage::Quad, expected_binds: "a1ab0962dc21d6de", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/612df2975f0911b8.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x6495_2657_564a_c80b, stage: Stage::Pixel, expected_binds: "54cdbeb7fb4d735a", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/64952657564ac80b.pixel.dxil") },
    BuiltinNative { hash: 0x6495_2657_564a_c80b, stage: Stage::Quad, expected_binds: "ef9a96d2905aed7a", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/64952657564ac80b.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x0d9d_1c59_733d_6340, stage: Stage::Mesh, expected_binds: "70d04ed6ba0cf474", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/0d9d1c59733d6340.mesh.dxil") },
    BuiltinNative { hash: 0x0e67_2d60_a143_115e, stage: Stage::Pixel, expected_binds: "73bba4ee9baf1eb2", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/0e672d60a143115e.pixel.dxil") },
    BuiltinNative { hash: 0x0e67_2d60_a143_115e, stage: Stage::Quad, expected_binds: "68f77d3562399819", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/0e672d60a143115e.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x2ee0_26ab_4e20_bbd5, stage: Stage::Mesh, expected_binds: "8e7ba5cea4cf663d", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/2ee026ab4e20bbd5.mesh.dxil") },
    BuiltinNative { hash: 0x321d_411b_20a3_5ef9, stage: Stage::Mesh, expected_binds: "6243898db34608ec", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/321d411b20a35ef9.mesh.dxil") },
    BuiltinNative { hash: 0x573d_1857_e903_fab5, stage: Stage::Pixel, expected_binds: "bc2092d74ff1fcac", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/573d1857e903fab5.pixel.dxil") },
    BuiltinNative { hash: 0x573d_1857_e903_fab5, stage: Stage::Quad, expected_binds: "f42cabc3002da2bd", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/573d1857e903fab5.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0x5c62_24a6_bc3a_4066, stage: Stage::Compute, expected_binds: "26d9d6d93414a1d9", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/5c6224a6bc3a4066.compute.dxil") },
    BuiltinNative { hash: 0x5cde_73a5_84c9_955a, stage: Stage::Mesh, expected_binds: "796bde05973fe1f7", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/5cde73a584c9955a.mesh.dxil") },
    BuiltinNative { hash: 0x6802_9c67_dca0_1425, stage: Stage::Compute, expected_binds: "b5db60922ed8f5ae", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/68029c67dca01425.compute.dxil") },
    BuiltinNative { hash: 0x9e67_b86c_ed35_7358, stage: Stage::Pixel, expected_binds: "c7de3aec975cb4c8", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/9e67b86ced357358.pixel.dxil") },
    BuiltinNative { hash: 0x9e67_b86c_ed35_7358, stage: Stage::Quad, expected_binds: "341fdd456031a0d9", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/9e67b86ced357358.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xbfad_8c67_43ac_5977, stage: Stage::Compute, expected_binds: "3847137fa5548efd", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/bfad8c6743ac5977.compute.dxil") },
    BuiltinNative { hash: 0xc944_3dc5_23f5_1e29, stage: Stage::Pixel, expected_binds: "0dab370b0cb23469", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/c9443dc523f51e29.pixel.dxil") },
    BuiltinNative { hash: 0xc944_3dc5_23f5_1e29, stage: Stage::Quad, expected_binds: "308f379835fde5ee", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/c9443dc523f51e29.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xc94c_4c7b_5775_cc2b, stage: Stage::Pixel, expected_binds: "cef1ee4c8b4bb564", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/c94c4c7b5775cc2b.pixel.dxil") },
    BuiltinNative { hash: 0xc94c_4c7b_5775_cc2b, stage: Stage::Quad, expected_binds: "cf9fd3ef6ca52bf6", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/c94c4c7b5775cc2b.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xca2e_b17e_bc82_d5bf, stage: Stage::Mesh, expected_binds: "1f074af35dc199ca", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/ca2eb17ebc82d5bf.mesh.dxil") },
    BuiltinNative { hash: 0xe5a6_ec76_5799_0b89, stage: Stage::Pixel, expected_binds: "a5d7b90b4626ae78", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/e5a6ec7657990b89.pixel.dxil") },
    BuiltinNative { hash: 0xe5a6_ec76_5799_0b89, stage: Stage::Quad, expected_binds: "7e298cd268871ac2", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/e5a6ec7657990b89.quad-mask-pixel.dxil") },
    BuiltinNative { hash: 0xe819_d0b3_1c21_3166, stage: Stage::Pixel, expected_binds: "5ffd2b5aba98ac49", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/e819d0b31c213166.pixel.dxil") },
    BuiltinNative { hash: 0xe819_d0b3_1c21_3166, stage: Stage::Quad, expected_binds: "c5e2251f43c92423", nvidia_only: false, dxil: include_bytes!("../../shaders/native_overrides/e819d0b31c213166.quad-mask-pixel.dxil") },
];

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("CAIPI_PC_NATIVE_SHADERS")
            .ok()
            .is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("PC renderer: CAIPI_PC_NATIVE_SHADERS=0: embedded GPU shader overrides disabled");
        } else {
            tracing::info!(count = BUILTIN_NATIVE.len(), "PC renderer: embedded verified GPU shader overrides active");
        }
        !off
    })
}

/// Returns a verified embedded DXIL override for `(hash, stage)` when enabled and its interface matches
/// `render.pack`'s entry (exact `VSH5` bindings digest, or identical `PSV0` resource signature and `ISG1`/`OSG1`/`PSG1` stage I/O).
pub(super) fn lookup(hash: u64, stage: Stage, bindings_bytes: &[u8], packed: &[u8]) -> Option<&'static [u8]> {
    if !enabled() {
        return None;
    }
    let shader = BUILTIN_NATIVE
        .iter()
        .find(|s| s.hash == hash && s.stage == stage && (!s.nvidia_only || super::card::is_nvidia()))?;
    if super::soft_rt::on() && super::pack::dxil_uses_dxr11(shader.dxil) {
        return None;
    }
    let digest = blake3::hash(bindings_bytes).to_hex();
    let matches = shader.expected_binds == &digest[..16]
        || (super::renewed::same_interface(packed, shader.dxil) && super::renewed::same_stage_io(packed, shader.dxil));
    matches.then_some(shader.dxil)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_embedded_override_is_a_valid_dxbc_container() {
        assert_eq!(BUILTIN_NATIVE.len(), 122);
        for s in BUILTIN_NATIVE {
            assert!(s.dxil.len() >= 32 && &s.dxil[0..4] == b"DXBC", "{:016x} {:?}", s.hash, s.stage);
            let declared_len = u32::from_le_bytes(s.dxil[24..28].try_into().unwrap()) as usize;
            assert_eq!(declared_len, s.dxil.len(), "{:016x} {:?}", s.hash, s.stage);
            assert_eq!(s.expected_binds.len(), 16, "{:016x} {:?}", s.hash, s.stage);
        }
    }

    #[test]
    fn verify_overrides_against_local_render_pack() {
        let pack_path = std::path::Path::new(r"G:\Caipirinha\Caipi\bin\native\render.pack");
        if !pack_path.is_file() {
            return;
        }
        let pack = super::super::pack::Pack::open(pack_path).expect("open render.pack");
        let gpu = super::super::testgpu::Gpu::get();
        let (mut psv_exact, mut io_ok, mut io_diff, mut pso_ok, mut pso_fail) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let (mut by_stage_ok, mut by_stage_skip) = ([0usize; 5], [0usize; 5]);
        for s in BUILTIN_NATIVE {
            let (bbytes, packed) = pack.raw_usual(s.hash, s.stage).expect("present in render.pack");
            let b = super::super::bindings::Bindings::read(bbytes).expect("read bindings");
            let same = super::super::renewed::same_interface(packed, s.dxil);
            if !same {
                by_stage_skip[s.stage as usize] += 1;
                continue;
            }
            psv_exact += 1;
            let io_match = super::super::renewed::same_stage_io(packed, s.dxil);
            if io_match {
                io_ok += 1;
                by_stage_ok[s.stage as usize] += 1;
            } else {
                io_diff += 1;
                println!("IO_DIFF {:016x} {:?}", s.hash, s.stage);
            }
            if s.stage == Stage::Compute && io_match && let Some(gpu) = gpu.as_ref() {
                let sig = super::super::rootsig::build(&[(Stage::Compute, &b)], false).expect("rootsig");
                let rs: windows::Win32::Graphics::Direct3D12::ID3D12RootSignature = unsafe {
                    gpu.device.CreateRootSignature(0, &sig.bytes)
                }.expect("CreateRootSignature");
                let desc = windows::Win32::Graphics::Direct3D12::D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(rs)),
                    CS: windows::Win32::Graphics::Direct3D12::D3D12_SHADER_BYTECODE {
                        pShaderBytecode: s.dxil.as_ptr().cast(),
                        BytecodeLength: s.dxil.len(),
                    },
                    ..Default::default()
                };
                let res: Result<windows::Win32::Graphics::Direct3D12::ID3D12PipelineState, _> = unsafe {
                    gpu.device.CreateComputePipelineState(&desc)
                };
                let _ = std::mem::ManuallyDrop::into_inner(desc.pRootSignature);
                match res {
                    Ok(_) => pso_ok += 1,
                    Err(e) => {
                        pso_fail += 1;
                        println!("PSO_FAIL {:016x}: {e}", s.hash);
                    }
                }
            }
        }
        println!("verify: total={} psv_exact={psv_exact} io_ok={io_ok} io_diff={io_diff} compute_pso_ok={pso_ok} compute_pso_fail={pso_fail}", BUILTIN_NATIVE.len());
        println!("by_stage_ok (Q,V,P,C,M)={by_stage_ok:?}  by_stage_skip={by_stage_skip:?}");
        if let Some(gpu) = gpu.as_ref() {
            let complaints = gpu.complaints();
            if !complaints.is_empty() {
                println!("GPU complaints ({}): {:?}", complaints.len(), &complaints[..complaints.len().min(5)]);
            }
        }
        assert_eq!(pso_fail, 0, "compute PSO failures");
    }
}