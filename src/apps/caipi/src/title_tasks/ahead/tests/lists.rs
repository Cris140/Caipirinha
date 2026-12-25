//! For each site a list as its loop walks it: junk wherever the loop does not
//! look, items it skips among those it takes, and nothing mapped behind the
//! last (or before the first, where the loop goes down).

use super::*;

pub(super) static ALL: [Lists; SITES.len()] = [
    Lists { name: "programs", count: 4, lay: programs },
    Lists { name: "copied", count: 6, lay: copied },
    Lists { name: "lights", count: LONG, lay: lights },
    Lists { name: "wearers", count: LONG, lay: wearers },
    Lists { name: "worn", count: LONG, lay: worn },
    Lists { name: "weights", count: LONG, lay: weights },
    Lists { name: "resources", count: LONG, lay: resources },
    Lists { name: "blocks", count: 1, lay: blocks },
    Lists { name: "materials", count: LONG, lay: materials },
    Lists { name: "fragments", count: LONG, lay: fragments },
    Lists { name: "parts", count: LONG, lay: parts },
    Lists { name: "models", count: LONG, lay: models },
    Lists { name: "skeletons", count: LONG + 1, lay: skeletons },
    Lists { name: "draws", count: LONG, lay: draws },
    Lists { name: "nodes", count: LONG, lay: nodes },
    Lists { name: "boxes", count: LONG, lay: boxes },
    Lists { name: "visible 1", count: LONG, lay: |w, i| visible(w, i, R13, Ok(RDI)) },
    Lists { name: "attachments", count: LONG + 1, lay: attachments },
    Lists { name: "visible 2", count: LONG, lay: |w, i| visible(w, i, R15, Err(0xd0)) },
    Lists { name: "groups", count: LONG, lay: groups },
    Lists { name: "shown", count: LONG, lay: shown },
    Lists { name: "visible 3", count: LONG, lay: |w, i| visible(w, i, R14, Ok(R10)) },
    Lists { name: "movement", count: LONG + 1, lay: movement },
    Lists { name: "blended", count: 1, lay: blended },
    Lists { name: "linked 1", count: 2, lay: linked },
    Lists { name: "linked 2", count: 2, lay: linked },
    Lists { name: "vertices", count: LONG, lay: vertices },
    Lists { name: "sorted boxes", count: LONG, lay: sorted_boxes },
    Lists { name: "conditions", count: LONG, lay: conditions },
    Lists { name: "lamps", count: LONG, lay: lamps },
    Lists { name: "members", count: LONG + 1, lay: members },
    Lists { name: "requests", count: LONG, lay: requests },
    Lists { name: "records", count: LONG, lay: records },
    Lists { name: "glows", count: LONG, lay: glows },
    Lists { name: "rows", count: LONG, lay: rows },
    Lists { name: "counters", count: LONG, lay: counters },
    Lists { name: "asked", count: LONG, lay: asked },
    Lists { name: "items", count: LONG, lay: items },
    Lists { name: "collected", count: LONG, lay: collected },
    Lists { name: "fading", count: LONG, lay: fading },
    Lists { name: "marked", count: LONG, lay: marked },
    Lists { name: "mounted", count: LONG, lay: mounted },
    Lists { name: "scenes", count: 33, lay: scenes },
    Lists { name: "meshes 1", count: LONG, lay: meshes },
    Lists { name: "meshes 2", count: LONG, lay: meshes },
    Lists { name: "taken boxes", count: LONG, lay: taken_boxes },
];

/// The items of a list: more than any stub looks ahead, twice.
const LONG: usize = 27;

/// Registers, and a stack of junk.
fn frame<const N: usize>(regs: [(u8, usize); N]) -> Frame {
    let mut frame = Frame::new();
    frame.stack = [JUNK; 64];
    for (reg, value) in regs {
        frame.regs[usize::from(reg)] = value as u64;
    }
    frame
}

/// An object of `len` bytes with these words in it.
fn holding<const N: usize>(w: &World, len: usize, words: [(usize, usize); N]) -> usize {
    let at = w.object(len);
    for (offset, value) in words {
        w.put(at + offset, value);
    }
    at
}

/// A list of [`LONG`] of what `item` gives.
fn list<T: Copy>(w: &World, item: impl Fn(usize) -> T) -> usize {
    let at = w.object(LONG * size_of::<T>());
    (0..LONG).for_each(|k| w.put(at + k * size_of::<T>(), item(k)));
    at
}

/// 32 bits whose upper half is junk.
fn low(value: usize) -> usize {
    0xcccc_cccc_0000_0000 | value
}

fn programs(w: &World, i: usize) -> Frame {
    let program = if i == 1 { 0 } else { w.object(0x20) };
    let state = if i == 2 { 0 } else { holding(w, 8, [(0, if i == 3 { 0 } else { w.object(0x30) })]) };
    frame([(RCX, holding(w, 0x48, [(8, program), (0x40, state)]))])
}

fn copied(w: &World, i: usize) -> Frame {
    let len = [0x100, 0x140, 0x200, 0x240, 0x400, 0x900][i];
    frame([(RSI, w.object(len)), (RDI, w.object(len)), (RBP, low(len)), (RBX, w.object(0x80)), (RAX, w.object(0xd))])
}

/// Eight arrays of eight rows each, their pointers in an object of `len`
/// bytes.
fn arrays(w: &World, len: usize, fields: [(usize, usize); 7]) -> usize {
    let at = holding(w, len, [(0, w.object(8 * 12))]);
    fields.iter().for_each(|&(field, wide)| w.put(at + field, w.object(8 * wide)));
    at
}

fn light_shape(w: &World) -> usize {
    arrays(w, 0x132, [(0x10, 4), (0x20, 4), (0x40, 4), (0x50, 2), (0x60, 2), (0x70, 2), (0x80, 2)])
}

fn lights(w: &World, i: usize) -> Frame {
    let records = w.object(LONG * 0x20);
    for k in 0..LONG {
        let record = records + k * 0x20;
        let block = arrays(w, 0x98, [(0x10, 4), (0x40, 1), (0x50, 1), (0x60, 4), (0x30, 1), (0x90, 1), (0x80, 4)]);
        let places = holding(w, 0x18, [(0, w.object(9 * 16)), (0x10, w.object(9 * 4))]);
        let row = k % 8;
        w.put(block + 0x88, 8u16);
        w.put(w.word(block + 0x80) + row * 4, (k % 9) as u16);
        w.put(record + 0x1c, low(row) as u32);
        w.put(record, block);
        w.put(record + 8, light_shape(w));
        w.put(record + 0x10, places);
        match k % 6 {
            1 => w.put(record, 0usize),
            2 => w.put(record + 8, 0usize),
            3 => w.put(record + 0x10, 0usize),
            // A block of fewer rows.
            4 => {
                w.put(block + 0x88, row as u16);
                w.put(block + 0x80, JUNK);
            }
            _ => {}
        }
    }
    let mut frame = frame([(RBX, records), (R12, i * 0x20)]);
    frame.put(0x138, LONG as u64 * 0x20);
    frame
}

fn wearers(w: &World, i: usize) -> Frame {
    let people = list(w, |k| match k % 4 {
        1 => 0,
        2 => holding(w, 0x20, [(0x18, 0)]),
        _ => holding(w, 0x20, [(0x18, w.object(8))]),
    });
    let locals = holding(w, 0x30, [(0, people), (0x28, LONG * 8)]);
    frame([(RBP, locals + 8), (RBX, i * 8)])
}

fn worn(w: &World, i: usize) -> Frame {
    let wearer = w.object(0x18 + LONG * 8);
    for k in 0..LONG {
        let method = w.image + 0x11_6200 + usize::from(k % 6 == 1) * 0x10;
        let table = holding(w, 0xd8, [(0xd0, method)]);
        let meshes = holding(w, 0x10, [(8, w.object(0x90))]);
        let part = holding(w, 0x78, [(0, table), (0x18, 1), (0x70, meshes)]);
        w.put(part + 0x3c, (k % 2) as u8);
        match k % 6 {
            // Of another method, whose object may be shorter.
            1 => w.put(wearer + 0x18 + k * 8, holding(w, 8, [(0, table)])),
            2 => {
                w.put(part + 0x18, 0usize);
                w.put(part + 0x70, JUNK);
            }
            3 => {
                w.put(part + 0x3c, 2u8);
                w.put(part + 0x70, JUNK);
            }
            4 => w.put(part + 0x70, 0usize),
            _ => {}
        }
        if k % 6 != 1 {
            w.put(wearer + 0x18 + k * 8, part);
        }
    }
    frame([(R14, wearer), (RBP, i * 8), (R13, LONG * 8)])
}

fn weights(w: &World, i: usize) -> Frame {
    w.global(0x0752_89b0, w.object(10 * 24));
    let instances = list(w, |k| (k * 7 % 10) as u32);
    frame([(R13, instances), (RSI, i * 4), (R12, LONG * 4)])
}

fn resources(w: &World, i: usize) -> Frame {
    let all = list(w, |k| holding(w, 0xff, [(0x10, if k % 3 == 1 { 0 } else { w.object(0x18) })]));
    frame([(R15, all), (R14, i), (RSI, LONG)])
}

fn blocks(w: &World, _: usize) -> Frame {
    frame([(RAX, w.object(0xc0)), (R14, w.object(0x2c))])
}

fn materials(w: &World, i: usize) -> Frame {
    let all = holding(w, 0x10, [(8, list(w, |_| w.object(8)))]);
    w.put(all + 4, LONG as u32);
    frame([(RDI, all), (RBX, i)])
}

fn fragments(w: &World, i: usize) -> Frame {
    // Null, with nothing in it, and there.
    let empty = |k: usize| k % 4 == 1 || k % 4 == 2;
    let of = |k: usize| if empty(k) { JUNK as usize } else { w.object(8) };
    let fragments = list(w, |k| {
        let fragment = holding(w, 0x10, [(8, if k % 4 == 3 { 0 } else { w.object(8) })]);
        w.put(fragment + 4, u32::from(!empty(k)));
        if k % 4 == 1 { 0 } else { fragment }
    });
    w.global(0x0898_2178, list(w, of));
    w.global(0x0898_2198, list(w, |k| [JUNK as usize, of(k)]));
    w.global(0x0898_21b8, list(w, |k| [JUNK as usize, of(k)]));
    let mut frame = frame([(RAX, fragments), (RBX, i)]);
    frame.put(0xb0, low(LONG) as u64);
    frame
}

fn parts(w: &World, i: usize) -> Frame {
    let all = w.placed(LONG * 8, true);
    (0..LONG).for_each(|k| w.put(all + k * 8, if k % 3 == 1 { 0 } else { w.object(0x40) }));
    frame([(RAX, all), (RCX, i * 8)])
}

/// A list of visible objects for the views in `mask`: some of other views,
/// some with no entity, both with junk where that would be, and some with no
/// model.
fn visible_objects(w: &World, mask: u64) -> usize {
    let all = w.object(LONG * 32);
    for k in 0..LONG {
        let entry = all + k * 32;
        let model = holding(w, 0x28, [(0x20, w.object(8))]);
        let entity = holding(w, 0x30, [(0x20, w.object(0x88)), (0x28, if k % 6 == 3 { 0 } else { model })]);
        w.put(model, w.object(8));
        w.put(entry, entity);
        w.put(entry + 0x10, mask << 8 | 0xcc);
        w.put(entry + 0xc, 0xffu8);
        match k % 6 {
            1 => {
                w.put(entry, JUNK);
                w.put(entry + 0x10, !mask << 8 | 0xff);
            }
            2 => {
                w.put(entry, JUNK);
                w.put(entry + 0xc, 0xfeu8);
            }
            _ => {}
        }
    }
    all
}

fn visible(w: &World, i: usize, entry: u8, views: Result<u8, usize>) -> Frame {
    const MASK: u64 = 0b100;
    let all = visible_objects(w, MASK);
    w.global(0x0957_f170, all + LONG * 32);
    let mut frame = frame([(entry, all + i * 32)]);
    match views {
        Ok(reg) => frame.regs[usize::from(reg)] = MASK,
        Err(offset) => frame.put(offset, MASK),
    }
    frame
}

fn models(w: &World, i: usize) -> Frame {
    // This loop looks at no views.
    let all = visible_objects(w, 1);
    for k in (1..LONG).step_by(6) {
        w.put(all + k * 32 + 0xc, 0u8);
    }
    let here = holding(w, 0x30, [(0x28, holding(w, 8, [(0, w.object(8))]))]);
    frame([(RDI, all + (i + 1) * 32), (RSI, all + LONG * 32), (RDX, here)])
}

fn marked(w: &World, i: usize) -> Frame {
    let all = visible_objects(w, 0b10);
    frame([(RBX, all + (i + 1) * 32), (R8, all), (RAX, LONG), (RDI, 0b10)])
}

/// A pool at `rva` of [`LONG`] items of `stride` bytes, all junk, each fifth
/// dead: where they are. With `empty` it has none.
fn pool(w: &World, stride: usize, empty: bool) -> (usize, usize) {
    const ALIVE: u32 = 0x8000_0001;
    let items = w.object(LONG * stride);
    let words = list(w, |k| if k % 5 == 1 { 0x8000_0000 } else { ALIVE | 0x40 });
    let pool = holding(w, 0x34, [(0, if empty { 0 } else { items }), (0x28, words)]);
    w.put(pool + 8, stride as u32);
    w.put(pool + 0x30, ALIVE);
    (pool, items)
}

/// The job of a kind: in `[holder]` the numbers of the items in the pool at
/// `rva`, each once in another order. `fill` makes the item with this number,
/// and its owner is `owner`'s, marked, or none.
fn job(
    w: &World,
    [holder, index, count]: [u8; 3],
    i: usize,
    rva: usize,
    stride: usize,
    fill: impl Fn(usize, usize),
    owner: impl Fn(usize) -> usize,
) -> Frame {
    let (pool, items) = pool(w, stride, i == LONG);
    w.global(rva, pool);
    for k in (0..LONG).filter(|k| k % 5 != 1) {
        w.put(items + k * stride + 8, if k % 5 == 2 { 0x5 } else { owner(k) | 0x3 });
        fill(k, items + k * stride);
    }
    let numbers = list(w, |k| (k * 10 % LONG) as u16);
    frame([(holder, holding(w, 8, [(0, numbers)])), (index, i % LONG), (count, LONG)])
}

/// The address a 16-byte object of `len` bytes is at: marks fit below it.
fn marked_object<const N: usize>(w: &World, len: usize, words: [(usize, usize); N]) -> usize {
    assert_eq!(len % 16, 0);
    holding(w, len, words)
}

fn skeletons(w: &World, i: usize) -> Frame {
    let fill = |k: usize, item: usize| {
        let bones = if k % 5 == 3 { 0 } else { holding(w, 0xa8, [(0xa0, w.object(0x120))]) };
        w.put(item + 0x30, bones);
    };
    let owner = |_| marked_object(w, 0xe0, [(0xd8, w.object(0x18))]);
    job(w, [R12, RBX, R13], i, 0x099a_ad80, 0x40, fill, owner)
}

fn movement(w: &World, i: usize) -> Frame {
    let owner = |k| marked_object(w, 0x30, [(0x20, if k % 5 == 3 { 0 } else { w.object(0x88) })]);
    job(w, [R15, R12, R13], i, 0x099a_b2f0, 0x4f0, |_, _| {}, owner)
}

fn attachments(w: &World, i: usize) -> Frame {
    const COLUMNS: usize = 0x13;
    w.global(0x0abb_dfe4, COLUMNS as u32);
    let rows = w.object(LONG * COLUMNS * 2);
    (0..LONG * COLUMNS).for_each(|cell| w.put(rows + cell * 2, (cell % 7) as u16));
    w.global(0x0abb_dff0, rows);
    let pieces = w.object(COLUMNS * 0x10);
    for kind in 0..COLUMNS {
        w.put(pieces + kind * 0x10, w.object(7 * 0xc0));
        w.put(pieces + kind * 0x10 + 8, 0xc0u32);
    }
    w.global(0x0abb_e000, pieces);
    let fill = |k: usize, item: usize| {
        let count = k % 6;
        let parts = w.object(count.max(1) * 0x28);
        (0..count).for_each(|part| w.put(parts + part * 0x28 + 8, w.object(0x18)));
        w.put(item + 0x6c, count as u32);
        w.put(item + 0x70, if count == 0 { JUNK as usize } else { parts });
    };
    let owner = |k| {
        let entity = marked_object(w, 0xa0, [(0x20, w.object(0x38)), (0x28, w.object(0x28))]);
        // Of kind 2, with its row; or of another, which has none.
        w.put(entity + 0x9c, if k % 5 == 3 { 0xcc06_0000u32 | 0x1_ffff } else { 0xcc04_0000 | k as u32 });
        entity
    };
    job(w, [R13, R14, R15], i, 0x099a_b2e0, 0x78, fill, owner)
}

fn draws(w: &World, i: usize) -> Frame {
    let all = list(w, |_| [w.object(0x98), w.object(0x12c), JUNK as usize, JUNK as usize]);
    let scene = holding(w, 0x30, [(0x28, all)]);
    w.put(scene + 0x24, LONG as u32);
    frame([(R15, scene), (R14, i), (RSI, i * 0x20 + 0x1e)])
}

fn nodes(w: &World, i: usize) -> Frame {
    let stack = w.placed(LONG * 8, true);
    (0..LONG).for_each(|k| w.put(stack + k * 8, w.object(8)));
    frame([(RSI, holding(w, 0xd0, [(0xc8, stack)])), (RDI, low(i + 1))])
}

fn boxes(w: &World, i: usize) -> Frame {
    let all = list(w, |k| {
        holding(w, 0x30, [(0x20, w.object(0x60)), (0x28, if k % 3 == 1 { 0 } else { w.object(0x12b) })])
    });
    frame([(RSI, all), (RDI, i * 8), (R13, LONG * 8)])
}

fn groups(w: &World, i: usize) -> Frame {
    let all = list(w, |k| {
        let mask = if k % 4 == 3 { 0 } else { w.object(0x200) };
        let shape = match k % 4 {
            1 => JUNK as usize,
            2 => 0,
            _ => holding(w, 0xb0, [(0xa8, mask)]),
        };
        let object = holding(w, 0x31, [(0x20, shape)]);
        w.put(object + 0x30, if k % 4 == 1 { 2 + (k / 4 % 2) as u8 } else { 1 });
        let bits = 0xff00_0000_0000_0000 | (k as u64 % 32) << 48;
        [object as u64, JUNK, JUNK, bits]
    });
    frame([(RCX, all), (RAX, low(LONG)), (R15, low(i)), (R14, low(1)), (R12, low(64))])
}

fn shown(w: &World, i: usize) -> Frame {
    let all = list(w, |k| {
        let part = |len, null| if k % 3 == null { 0 } else { w.object(len) };
        [holding(w, 0xf0, [(0xe0, part(0xf8, 1)), (0xe8, part(0xa0, 2))]), JUNK as usize, JUNK as usize]
    });
    frame([(R12, all), (R15, i * 3), (RBX, low(LONG - i))])
}

fn blended(w: &World, _: usize) -> Frame {
    frame([(RAX, w.object(0x200)), (RSI, w.object(0x244))])
}

fn linked(w: &World, i: usize) -> Frame {
    frame([(R15, holding(w, 0x14, [(0, if i == 0 { w.object(0x14) } else { 0 })]))])
}

fn vertices(w: &World, i: usize) -> Frame {
    let meshes = w.object(LONG * 64);
    (0..LONG).for_each(|k| w.put(meshes + k * 64 + 0x28, if k % 3 == 1 { 0 } else { w.object(0x84) }));
    let of = w.object(0x14);
    w.put(of + 0x10, LONG as u32);
    frame([(R14, meshes + i * 64), (RSI, i), (R13, of)])
}

fn sorted_boxes(w: &World, i: usize) -> Frame {
    w.global(0x0898_2238, w.object(LONG * 64));
    w.global(0x0898_2264, LONG as u32);
    w.global(0x0898_2268, list(w, |k| (LONG - 1 - k) as u16));
    frame([(RAX, i)])
}

fn conditions(w: &World, i: usize) -> Frame {
    let rule = holding(w, 0x1a, [(0x10, list(w, |_| holding(w, 8, [(0, w.object(0x28))])))]);
    w.put(rule + 0x18, LONG as u16);
    frame([(RDI, rule), (RCX, low(i))])
}

fn lamps(w: &World, i: usize) -> Frame {
    let all = list(w, |k| {
        let part = |null| if k % 3 == null { 0 } else { w.object(0xa8) };
        holding(w, 0xf0, [(0xe0, part(1)), (0xe8, part(2))])
    });
    w.global(0x0849_bc90, all);
    frame([(RBX, i), (RDI, LONG)])
}

fn members(w: &World, i: usize) -> Frame {
    const STRIDE: usize = 0xc40;
    let (pool, items) = pool(w, STRIDE, i == LONG);
    w.global(0x0a04_ec10, pool);
    for k in (0..LONG).filter(|k| k % 5 != 1) {
        for (n, field) in [0xc28, 0xc30, 0xc38].into_iter().enumerate() {
            w.put(items + k * STRIDE + field, if k % 5 == n + 2 { 0 } else { w.object(8) });
        }
    }
    let numbers = list(w, |k| 0xccce_0000 | (k * 10 % LONG) as u32);
    let mut frame = frame([(R14, numbers + i % LONG * 4)]);
    frame.put(0x20, (numbers + LONG * 4) as u64);
    frame
}

fn requests(w: &World, i: usize) -> Frame {
    let all = list(w, |k| holding(w, 8, [(0, if k % 3 == 1 { 0 } else { w.object(8) })]));
    frame([(RBX, holding(w, 8, [(0, all)])), (R15, i), (RDI, low(LONG))])
}

fn records(w: &World, i: usize) -> Frame {
    let all = w.object(LONG * 0x50);
    (0..LONG).for_each(|k| w.put(all + k * 0x50 + 0x1c, (k % 3) as u8));
    frame([(R13, all + i * 0x50 + 0x40)])
}

fn glows(w: &World, i: usize) -> Frame {
    let all = list(w, |k| [light_shape(w), low(k % 8) << 32 | 0xcccc_cccc]);
    let mut frame = frame([(RSI, all + i * 0x10)]);
    frame.put(0x58, (all + LONG * 0x10) as u64);
    frame
}

fn rows(w: &World, i: usize) -> Frame {
    let rows = list(w, |k| [(LONG - 1 - k) as u16, 0xcccc, 0xcccc, 0xcccc, 0xcccc]);
    let of = holding(w, 0x1f0, [(0x1d8, rows), (0x1e8, w.object(LONG * 64))]);
    frame([(RSI, of), (R12, i * 10), (R15, LONG * 10)])
}

fn counters(w: &World, i: usize) -> Frame {
    let of = holding(w, 0x48, [(0x40, list(w, |_| w.object(0xca)))]);
    w.put(of + 0x3c, LONG as u32);
    frame([(RCX, of), (RDX, i)])
}

fn asked(w: &World, i: usize) -> Frame {
    let all = list(w, |k| if k % 3 == 1 { 0 } else { w.object(8) });
    frame([(R13, all), (R12, i * 8), (RBP, LONG * 8)])
}

fn items(w: &World, i: usize) -> Frame {
    let (pool, _) = pool(w, 0xc48, false);
    frame([(RSI, pool), (RDI, low(i))])
}

fn collected(w: &World, i: usize) -> Frame {
    // Nothing is mapped before the block.
    let block = w.placed(0x10 + LONG * 16, true);
    (0..LONG).for_each(|k| w.put(block + 0x10 + k * 16, w.object(0x48)));
    let here = block + 0x10 + i * 16;
    frame([(R8, here), (RAX, here + 0x10), (RCX, holding(w, 0x10, [(8, block)])), (RDX, w.object(8))])
}

fn fading(w: &World, i: usize) -> Frame {
    let all = list(w, |k| {
        let from = if k % 3 == 1 { 0 } else { w.object(0x98) };
        let object = if k % 3 == 2 { 0 } else { holding(w, 0x88, [(0x80, from)]) };
        [object, JUNK as usize, JUNK as usize, JUNK as usize]
    });
    frame([(RDI, all + i * 32), (RSI, all + LONG * 32)])
}

fn mounted(w: &World, i: usize) -> Frame {
    let all = list(w, |k| {
        let light = holding(w, 0xfa, [(0xe0, if k % 3 == 1 { 0 } else { w.object(0x108) })]);
        w.put(light + 0xf9, if k % 2 == 0 { 0x80u8 } else { 0 });
        light
    });
    frame([(RBX, all), (R14, i * 8), (RDI, LONG * 8)])
}

/// Bit `i` of the first word of a page of 32 objects; at 32, of a pool with
/// none.
fn scenes(w: &World, i: usize) -> Frame {
    const STRIDE: usize = 0x118;
    const BITS: u32 = 0b0000_1111_0000_0001_0110_1111_1011_1110;
    let words = holding(w, 8, [(0, 0)]);
    w.put(words + 4, BITS);
    let objects = w.object(64 * STRIDE);
    let alive = w.object(64 * 4);
    for k in 0..64 {
        let object = objects + k * STRIDE;
        let there = k >= 32 && BITS >> (k - 32) & 1 != 0 && k % 5 != 1;
        w.put(alive + k * 4, if there { 7u32 } else { 5 });
        if there {
            w.put(object + 0x20, w.object(0x38));
            w.put(object + 0x110, w.object(0x98));
        }
    }
    let pool = holding(w, 0x34, [(0, if i == 32 { 0 } else { objects }), (0x28, alive)]);
    w.put(pool + 8, STRIDE as u32);
    w.put(pool + 0x30, 7u32);
    frame([(RBX, words), (R14, 1), (R13, i % 32), (R12, 32), (RDI, pool)])
}

fn meshes(w: &World, i: usize) -> Frame {
    let all = list(w, |k| {
        let part = |len, null| if k % 3 == null { 0 } else { w.object(len) };
        [holding(w, 0x2a0, [(8, part(0x58, 1)), (0x298, part(8, 2))]), JUNK as usize]
    });
    frame([(RBX, holding(w, 8, [(0, all)])), (R14, i * 16 + 0xc), (RSI, low(LONG - i)), (RDI, w.object(0x18c))])
}

fn taken_boxes(w: &World, i: usize) -> Frame {
    let rows = w.object(LONG * 80);
    (0..LONG).for_each(|k| w.put(rows + k * 80 + 0x28, if k % 3 == 1 { 0 } else { w.object(0x138) }));
    w.global(0x0898_2228, rows);
    let numbers = list(w, |k| 0xcccc_0000 | (k * 10 % LONG) as u32);
    let mut frame = frame([(RSI, numbers), (R10, i)]);
    frame.put(0xd8, LONG as u64);
    frame
}
