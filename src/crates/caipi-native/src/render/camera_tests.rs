//! The camera for Ray Reconstruction, found in what is bound for the program that has it.
use super::*;
use crate::outside::heard;
use crate::render::recorder::camera::{AT, PROGRAM, WORDS};

const LOOKS: &str = "
    cbuffer c : register(b129, space1) { float4 rows[13]; };
    RWByteAddressBuffer o : register(u4, space1);
    [numthreads(1, 1, 1)] void main() { o.Store3(0, asuint(rows[12].xyz)); }";

#[test]
fn the_camera_is_read_where_it_is_bound_and_nowhere_else() {
    let Some(code) = compiled("cs_6_6", LOOKS) else { return };
    let (root, entry) = AT;
    let data = Data { stage: COMPUTE, roots: [vec![129], vec![], vec![ROOT_UAV]], cbvs: vec![[129, u32::from(root), entry]], ..Data::default() };
    let object = Object { programs: vec![(5, PROGRAM)], parts: vec![] };
    let Some(mut d) = Desk::new("camera", &[(PROGRAM, 3, 0, data.written(), code)], &[object]) else { return };
    // A table with it, one with nothing bound at that entry, and one that ends before it.
    let tables = [d.layout(entry as u16 + 4, &[], &[], &[(2, entry)]), d.layout(entry as u16 + 4, &[], &[], &[(2, 0)]), d.layout(2, &[], &[], &[(2, 0)])];
    let program = d.m.take(0x130);
    put(program + 0x108, [0xffu8, 0xff, root, 0xff]);
    put(program + 0x10e, [CONSTANTS, 1]);
    put(program + 0x112, [ROOT_UAV, 1]);
    put(program + 0x120, 1usize);
    d.set(at::PROGRAM, program);
    let (.., unordered) = Pipe::Compute.values();
    d.set(unordered, RESULTS);
    heard::RAYS.set(true);
    for (i, table) in tables.into_iter().enumerate() {
        let at = [10.0 + i as f32, 20.0, 30.0];
        // (More than is told: the position is the last of it.)
        let words: Vec<u32> = (0..64).map(|i| if (48..51).contains(&i) { at[i - 48].to_bits() } else { i as u32 }).collect();
        d.arena_words(0x400, &words);
        d.constants(2, ARENA + 0x400, 512);
        put(program + 0xe8 + 16, table);
        d.raise(engine::DISPATCH_MASK);
        heard::CAMERA.set(None);
        // SAFETY: the context is as the engine leaves it before a dispatch, and this is its thread.
        unsafe { d.rec.dispatch([1, 1, 1], None) };
        let there = i == 0;
        assert_eq!(heard::CAMERA.take(), there.then(|| words[..WORDS].to_vec()), "table {i}");
        if there {
            assert_eq!(d.results(3), at.map(f32::to_bits), "the program itself sees the same");
        }
    }
    // (Not `quiet`: a table without what the program reads is told of.)
    d.rec.segment();
}
