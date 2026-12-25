//! Programs of ours in the place of a few of the engine's that `render.pack` does not have: what it ends a frame with on a screen in HDR
//! (`shaders/hdr_output.hlsl`). Without them such a screen stays black.
//!
//! The pack goes before: what it has is taken from there.
use super::bindings::{Bindings, Constants, RawBuffer, StaticSampler};
use super::desc::Stage;
use super::plan::{Source, TableView};

/// The code of program `hash` of `stage`, and what it reads.
pub(super) fn program(hash: u64, stage: Stage) -> Option<(&'static [u8], Bindings)> {
    const CORNERS: &[u8] = include_bytes!("../../shaders/hdr_corners.dxil");
    const PICTURE: &[u8] = include_bytes!("../../shaders/hdr_picture.dxil");
    const INTERFACE: &[u8] = include_bytes!("../../shaders/hdr_interface.dxil");
    const MARKS: &[u8] = include_bytes!("../../shaders/hdr_marks.dxil");
    // (Two shapes: a texture, and an array of them.)
    const ONE: u8 = 2;
    const MANY: u8 = 7;
    const POINT: u32 = 0;
    const LINEAR: u32 = 0x15;
    const WRAP: u32 = 1;
    const CLAMP: u32 = 3;
    Some(match (hash, stage) {
        // VS_Blit, for each of the three below: the same three lines.
        (0x8652_ce39_74dd_e3c4 | 0x88f4_3720_8de7_0cbf | 0xf272_259e_344b_d8d9, Stage::Vertex) => (CORNERS, nothing(Stage::Vertex)),
        // PS_BlitHDRACES
        (0x76cf_2130_6691_cd0c, Stage::Pixel) => {
            let screen = RawBuffer { register: 128, slot: 0, entry: 0, max_bytes: 104 };
            let reads = pixel(&[(2, ONE), (1, MANY)], &[3, 4], (POINT, CLAMP));
            (PICTURE, Bindings { words: vec![(0, Source::RawShifts)], raw_srvs: vec![screen], ..reads })
        }
        // PS_BlitUISDRToBackbuffer
        (0x6cf6_4d35_bc43_3830, Stage::Pixel) => (INTERFACE, pixel(&[(1, ONE), (0, MANY)], &[2, 3], (POINT, CLAMP))),
        // PS_BlitCalibration
        (0x8714_1c47_c344_3436, Stage::Pixel) => (MARKS, pixel(&[(0, ONE), (1, ONE)], &[2], (LINEAR, WRAP))),
        _ => return None,
    })
}

fn nothing(stage: Stage) -> Bindings {
    Bindings {
        stage,
        words: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        system: false,
        cbvs: Vec::new(),
        raw_srvs: Vec::new(),
        structures: Vec::new(),
        srvs: Vec::new(),
        bundle: 0,
        uavs: Vec::new(),
        samplers: Vec::new(),
        halves: Vec::new(),
        slot_entries: Vec::new(),
    }
}

/// `t0..`, space 2: textures at these entries of the engine's first table, with their shapes. `b128..`, space 1: constants at these.
fn pixel(textures: &[(u32, u8)], constants: &[u32], (filter, address): (u32, u32)) -> Bindings {
    let sampler = StaticSampler { filter, address: [address; 3], lod_bias: 0.0, max_anisotropy: 1, comparison: 1, border: 0, min_lod: 0.0, max_lod: 12.0 };
    Bindings {
        static_samplers: vec![sampler],
        srvs: (0..).zip(textures).map(|(t, &(entry, shape))| (t, TableView { shift_index: u8::MAX, slot: 0, entry, shape })).collect(),
        cbvs: (128..).zip(constants).map(|(register, &entry)| Constants { register, slot: 0, entry }).collect(),
        ..nothing(Stage::Pixel)
    }
}

/// All of them, for tests.
#[cfg(test)]
pub(super) const PAIRS: [[u64; 2]; 3] =
    [[0x8652_ce39_74dd_e3c4, 0x76cf_2130_6691_cd0c], [0x88f4_3720_8de7_0cbf, 0x6cf6_4d35_bc43_3830], [0xf272_259e_344b_d8d9, 0x8714_1c47_c344_3436]];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_is_there_for_its_stage_only() {
        for [vertex, pixel] in PAIRS {
            assert!(program(vertex, Stage::Vertex).is_some_and(|(code, _)| code.starts_with(b"DXBC")));
            assert!(program(pixel, Stage::Pixel).is_some_and(|(code, _)| code.starts_with(b"DXBC")));
            assert!(program(vertex, Stage::Pixel).is_none() && program(pixel, Stage::Vertex).is_none() && program(pixel, Stage::Quad).is_none());
        }
        assert!(program(1, Stage::Pixel).is_none());
    }
}
