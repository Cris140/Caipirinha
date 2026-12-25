//! Moves the work every thread of a mesh group does alike out of the pass loop of a mesh
//! program run in passes of a smaller host group (`lower.rs`, `mesh_group_of`), to the end of
//! the entry block, so it runs once per group instead of once per pass. Pass bit
//! `opt::HOIST` (512), which `CAIPI_MESH_HOIST` turns on (off by default),
//! run after the passes over the module.
//!
//! A program that writes memory (a store, an atomic, or any call with an effect but the mesh
//! outputs) is left as it is: a read moved out of the loop could then see memory before a
//! store of the same pass or of an earlier one.
//!
//! The analysis, over the finished module, by the classes of `opt::Effect`:
//! - group uniformity: a fixpoint with thread ids varying, the group id not, a phi at the join
//!   of a branch on a varying condition varying. A wave or quad operation (`Effect::Lanes`) is
//!   varying whatever its operands, as its result depends on which lanes run it, but for those
//!   whose result for group-uniform operands does not ([`LANES_ALIKE`]: the first lane's value,
//!   any or all true, all equal, the lane count), which are as varying as their operands;
//! - the hoistable closure: group-uniform, not a phi, every instruction operand in the closure,
//!   and of class `Pure` (arithmetic, handles, inputs, constant buffers, loads of a constant
//!   table), `Reads` (buffer and texture reads, which no store of the program can change) or
//!   one of [`LANES_ALIKE`]. The pass counter is a phi, so nothing made of it is in the closure:
//!   every value of the closure is the same in every pass.
//!
//! What moves from a block every pass runs (one that dominates each block that starts the next
//! pass): the whole closure. From any other block (under a condition, in an inner loop) only
//! what touches no memory and no descriptor ([`speculatable`]: arithmetic, compares, selects,
//! casts, the math of `dx.op`, the wave operations of [`LANES_ALIKE`]); a read, a handle, a
//! constant buffer or table load stays in its block there, with what it feeds (a read the
//! console never made, through a descriptor slot of another type or one never written, is
//! undefined in D3D12). The values moved are only used where the
//! program used them.
//!
//! Still not the console's order of things: a read every pass makes is made once, before the
//! first pass, so it sees memory as it was then. The program writes none (above), but another
//! group, or the CPU, may write it meanwhile; the console's later passes would read later.

use std::collections::HashSet;

use super::opt::Effect;
use super::{Module, Op, Term, V, for_each_operand, successors};

/// dx.op opcodes whose result differs between threads whatever their operands.
const VARYING: &[i64] = &[78, 79, 93, 95, 96, 110, 111, 121, 122, 123, 136, 165, 166, 167];

/// Wave operations whose result, for group-uniform operands, does not depend on which lanes
/// run them: `waveGetLaneCount` (112), `waveAnyTrue` (113), `waveAllTrue` (114),
/// `waveActiveAllEqual` (115), `waveReadLaneFirst` (118).
const LANES_ALIKE: &[i64] = &[112, 113, 114, 115, 118];

fn opcode(m: &Module, i: usize) -> Option<i64> {
    let Op::Call(_, args) = &m.insts[i].op else { return None };
    args.first().and_then(|&a| m.int_value(a))
}

fn is_const(m: &Module, v: V, x: i64) -> bool {
    matches!(v, V::Const(_)) && m.int_value(v) == Some(x)
}

fn inst(v: V) -> Option<usize> {
    if let V::Inst(i) = v { Some(i as usize) } else { None }
}

fn ops(m: &Module, i: usize) -> Vec<V> {
    let mut o = Vec::new();
    for_each_operand(&m.insts[i].op, |v| o.push(v));
    o
}

fn iops(m: &Module, i: usize) -> Vec<usize> {
    ops(m, i).into_iter().filter_map(inst).collect()
}

/// Whether `i` is a wave or quad operation whose result depends on which lanes run it, whatever
/// its operands (`Effect::Lanes` but [`LANES_ALIKE`]).
fn lanes_vary(m: &Module, effects: &[Effect], i: usize) -> bool {
    match m.insts[i].op {
        Op::Call(f, _) => effects[f as usize] == Effect::Lanes && !opcode(m, i).is_some_and(|o| LANES_ALIKE.contains(&o)),
        _ => false,
    }
}

/// Whether `i` writes memory: a store, an atomic, or a call with an effect but the mesh
/// outputs (`setMeshOutputCounts`, `emitIndices`, `storeVertexOutput`, `storePrimitiveOutput`).
fn writes(m: &Module, effects: &[Effect], i: usize) -> bool {
    match m.insts[i].op {
        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
        Op::Call(f, _) => {
            let name = m.funcs[f as usize].name.as_str();
            let name = name.strip_prefix("dx.op.").unwrap_or(name);
            effects[f as usize] == Effect::Writes
                && !["setMeshOutputCounts", "emitIndices", "storeVertexOutput", "storePrimitiveOutput"]
                    .iter()
                    .any(|o| name.starts_with(o))
        }
        _ => false,
    }
}

/// Whether `i` may be in the closure by its kind (`opt::Effect`): arithmetic, handles,
/// inputs, constant buffers and constant tables (`Pure`), buffer and texture reads (`Reads`,
/// but a load of memory other than a constant table), and the wave operations of
/// [`LANES_ALIKE`].
fn movable(m: &Module, effects: &[Effect], i: usize) -> bool {
    match m.class(effects, i as u32) {
        Effect::Pure => true,
        Effect::Reads => !matches!(m.insts[i].op, Op::Load(_)),
        Effect::Lanes => matches!(m.insts[i].op, Op::Call(..)) && !lanes_vary(m, effects, i),
        Effect::Writes => false,
    }
}

/// Whether `t` is `%dx.types.Handle`.
fn is_handle(m: &Module, t: super::Ty) -> bool {
    matches!(&m.types[t.0 as usize], super::TypeDef::Struct(Some(name), _) if name == "dx.types.Handle")
}

/// Whether `i` may move from a block not every pass runs: it touches no memory and no
/// descriptor (no load, no handle made or read through, no constant buffer, no resource size),
/// and cannot fault or be undefined where its operands are (no integer division). Arithmetic,
/// compares, selects, casts, extracts, the `dx.op` math, and the wave operations of
/// [`LANES_ALIKE`] (alike for group-uniform operands wherever they run).
fn speculatable(m: &Module, effects: &[Effect], i: usize) -> bool {
    match &m.insts[i].op {
        // (`SDiv` is also the float division, which is fine anywhere)
        Op::Bin(op, ..) => {
            !matches!(op, super::Bin::UDiv | super::Bin::SDiv | super::Bin::URem)
                || matches!(m.types[m.insts[i].ty.0 as usize], super::TypeDef::Half | super::TypeDef::Float | super::TypeDef::Double)
        }
        Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) => true,
        Op::Call(f, args) => {
            if m.is_always_valid_binding_handle(i as u32) || m.is_always_valid_read(i as u32) {
                return true;
            }
            let handles = is_handle(m, m.insts[i].ty) || args.iter().any(|&a| is_handle(m, m.type_of(a)));
            !handles
                && match effects[*f as usize] {
                    Effect::Pure => true,
                    Effect::Lanes => opcode(m, i).is_some_and(|o| LANES_ALIKE.contains(&o)),
                    Effect::Reads | Effect::Writes => false,
                }
        }
        _ => false,
    }
}

/// Reverse postorder from block 0 over `succ`.
fn rpo(nb: usize, succ: &[Vec<usize>]) -> Vec<usize> {
    let mut seen = vec![false; nb];
    let mut post = Vec::new();
    let mut stack = vec![(0usize, 0usize)];
    seen[0] = true;
    while let Some(top) = stack.last_mut() {
        let (b, k) = *top;
        top.1 += 1;
        match succ[b].get(k) {
            Some(&s) if !seen[s] => {
                seen[s] = true;
                stack.push((s, 0));
            }
            Some(_) => {}
            None => {
                post.push(b);
                stack.pop();
            }
        }
    }
    post.reverse();
    post
}

/// Immediate dominators (`usize::MAX` outside `order`), Cooper, Harvey and Kennedy over a
/// graph given by `order` (reverse postorder from its root) and `preds`.
fn idoms(n: usize, order: &[usize], preds: &dyn Fn(usize) -> Vec<usize>) -> Vec<usize> {
    let mut num = vec![usize::MAX; n];
    for (k, &b) in order.iter().enumerate() {
        num[b] = k;
    }
    let mut idom = vec![usize::MAX; n];
    idom[order[0]] = order[0];
    let mut changed = true;
    while changed {
        changed = false;
        for &b in order.iter().skip(1) {
            let mut new = usize::MAX;
            for p in preds(b) {
                if p >= n || idom[p] == usize::MAX {
                    continue;
                }
                if new == usize::MAX {
                    new = p;
                    continue;
                }
                let (mut x, mut y) = (p, new);
                while x != y {
                    while num[x] > num[y] {
                        x = idom[x];
                    }
                    while num[y] > num[x] {
                        y = idom[y];
                    }
                }
                new = x;
            }
            if new != usize::MAX && idom[b] != new {
                idom[b] = new;
                changed = true;
            }
        }
    }
    idom
}

/// Immediate postdominators over `succ` restricted to `order`'s blocks (`nb`: the exit, which
/// every block without successors goes to).
fn ipdoms(nb: usize, order: &[usize], succ: &[Vec<usize>], preds: &[Vec<usize>]) -> Vec<usize> {
    let exit = nb;
    let rsucc = |x: usize| -> Vec<usize> {
        if x == exit { order.iter().copied().filter(|&b| succ[b].is_empty()).collect() } else { preds[x].clone() }
    };
    // reverse postorder of the reversed graph from the exit
    let mut seen = vec![false; nb + 1];
    let mut post = Vec::new();
    let mut st = vec![(exit, rsucc(exit), 0usize)];
    seen[exit] = true;
    while let Some(top) = st.last_mut() {
        let k = top.2;
        top.2 += 1;
        match top.1.get(k).copied() {
            Some(s) if !seen[s] => {
                seen[s] = true;
                let ss = rsucc(s);
                st.push((s, ss, 0));
            }
            Some(_) => {}
            None => {
                post.push(top.0);
                st.pop();
            }
        }
    }
    post.reverse();
    let rp = |x: usize| -> Vec<usize> { if x == exit { Vec::new() } else if succ[x].is_empty() { vec![exit] } else { succ[x].clone() } };
    let mut ip = idoms(nb + 1, &post, &rp);
    for x in ip.iter_mut() {
        if *x == usize::MAX {
            *x = exit;
        }
    }
    ip
}

/// The program's CFG over reached blocks.
struct Graph {
    nb: usize,
    order: Vec<usize>,
    succ: Vec<Vec<usize>>,
    preds: Vec<Vec<usize>>,
}

fn graph(m: &Module, skip: &dyn Fn(usize, usize) -> bool) -> Graph {
    let nb = m.blocks.len();
    let mut succ: Vec<Vec<usize>> = (0..nb).map(|b| successors(m.blocks[b].term).iter().copied().filter(|&s| !skip(b, s)).collect()).collect();
    let order = rpo(nb, &succ);
    let mut reach = vec![false; nb];
    for &b in &order {
        reach[b] = true;
    }
    for (b, s) in succ.iter_mut().enumerate() {
        if !reach[b] {
            s.clear();
        }
    }
    let mut preds = vec![Vec::new(); nb];
    for &b in &order {
        for &s in &succ[b] {
            preds[s].push(b);
        }
    }
    Graph { nb, order, succ, preds }
}

/// Per instruction whether it varies between the threads of the group (a phi at the join of a
/// branch on a varying condition too, and a wave operation whose result depends on the lanes
/// that run it, [`lanes_vary`]).
fn uniformity(m: &Module, effects: &[Effect], g: &Graph, order: &[u32], block_of: &[usize]) -> Vec<bool> {
    let n = m.insts.len();
    let nb = g.nb;
    let ipdom = ipdoms(nb, &g.order, &g.succ, &g.preds);
    let exit = nb;
    let mut varying = vec![false; n];
    let mut join = vec![false; nb];
    let mut divergent = vec![false; nb];
    loop {
        let mut changed = false;
        for &i in order {
            let i = i as usize;
            if varying[i] {
                continue;
            }
            let var = |v: V| matches!(v, V::Inst(j) if varying[j as usize]);
            let v = match &m.insts[i].op {
                Op::Phi(inc) => inc.iter().any(|&(v, _)| var(v)) || (join[block_of[i]] && inc.iter().any(|&(v, _)| v != inc[0].0)),
                Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                Op::Call(_, args) => match opcode(m, i) {
                    Some(o) if VARYING.contains(&o) => true,
                    _ if lanes_vary(m, effects, i) => true,
                    Some(94) => false,
                    _ => args.iter().any(|&a| var(a)),
                },
                op => {
                    let mut any = false;
                    for_each_operand(op, |v| any |= var(v));
                    any
                }
            };
            if v {
                varying[i] = true;
                changed = true;
            }
        }
        for &b in &g.order {
            if divergent[b] {
                continue;
            }
            if let Some(Term::CondBr(c, ..)) = m.blocks[b].term
                && matches!(c, V::Inst(j) if varying[j as usize])
            {
                divergent[b] = true;
                changed = true;
                let p = ipdom[b];
                let reach = |from: usize| -> Vec<bool> {
                    let mut vis = vec![false; nb];
                    let mut stack = vec![from];
                    while let Some(x) = stack.pop() {
                        if x == exit || vis[x] {
                            continue;
                        }
                        vis[x] = true;
                        if x != p {
                            stack.extend(g.succ[x].iter().copied());
                        }
                    }
                    vis
                };
                let s = g.succ[b].clone();
                if s.len() == 2 && s[0] != s[1] {
                    let (r0, r1) = (reach(s[0]), reach(s[1]));
                    for x in 0..nb {
                        if r0[x] && r1[x] && (g.preds[x].len() >= 2 || x == p) {
                            join[x] = true;
                        }
                    }
                    for &x in &s {
                        if x == p || g.preds[x].len() >= 2 && (r0[x] && r1[x]) {
                            join[x] = true;
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    varying
}

fn blocks_of(m: &Module) -> Vec<usize> {
    let mut block_of = vec![usize::MAX; m.insts.len()];
    for (b, blk) in m.blocks.iter().enumerate() {
        for &i in blk.phis.iter().chain(&blk.body) {
            block_of[i as usize] = b;
        }
    }
    block_of
}

/// Moves the closure's instructions out of the pass loop of a grouped mesh program (entry block
/// `entry`, which falls into the loop's header) to the end of the entry block. Leaves the module
/// as it was where it does not find that form.
pub(crate) fn hoist(m: &mut Module, entry: usize) -> Result<(), &'static str> {
    if entry != 0 {
        return Err("entry is not block 0");
    }
    let Some(Term::Br(header)) = m.blocks[entry].term else { return Err("the entry block does not fall into a header") };
    if !m.blocks[header]
        .phis
        .iter()
        .any(|&p| matches!(&m.insts[p as usize].op, Op::Phi(inc) if inc.iter().any(|&(v, b)| b == entry && is_const(m, v, 0))))
    {
        return Err("no pass counter in the header");
    }

    let full = graph(m, &|_, _| false);
    let nb = full.nb;
    let block_of = blocks_of(m);
    let mut reached = vec![false; nb];
    for &b in &full.order {
        reached[b] = true;
    }
    let order: Vec<u32> = full.order.iter().flat_map(|&b| m.blocks[b].phis.iter().chain(&m.blocks[b].body).copied()).collect();
    let effects = m.effects();
    if order.iter().any(|&i| writes(m, &effects, i as usize)) {
        return Err("the program writes memory");
    }
    let varying = uniformity(m, &effects, &full, &order, &block_of);
    let gu = |i: usize| !varying[i];
    let n = m.insts.len();

    // ---- the closure
    let mut hoistable = vec![false; n];
    for &i in &order {
        let i = i as usize;
        hoistable[i] = gu(i) && !matches!(m.insts[i].op, Op::Phi(_)) && movable(m, &effects, i);
    }
    loop {
        let mut changed = false;
        for &i in &order {
            let i = i as usize;
            if hoistable[i] && iops(m, i).iter().any(|&j| !hoistable[j]) {
                hoistable[i] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // ---- the blocks every pass runs: those that dominate each block that starts the next pass
    let starts: Vec<usize> = full.preds[header].iter().copied().filter(|&p| p != entry).collect();
    let idom = idoms(nb, &full.order, &|b| full.preds[b].clone());
    let dominates = |a: usize, mut b: usize| loop {
        if a == b {
            return true;
        }
        let d = idom[b];
        if d == usize::MAX || d == b {
            return false;
        }
        b = d;
    };
    let every_pass: Vec<bool> =
        (0..nb).map(|b| reached[b] && !starts.is_empty() && starts.iter().all(|&s| dominates(b, s))).collect();

    // ---- what moves: the closure outside the entry block (from a block not every pass runs,
    // only what is [`speculatable`]), and what it reads stays there
    let mut sel: Vec<bool> = (0..n)
        .map(|i| {
            let b = block_of[i];
            hoistable[i]
                && b != usize::MAX
                && reached[b]
                && b != entry
                && (every_pass[b] || speculatable(m, &effects, i))
        })
        .collect();
    loop {
        let mut changed = false;
        for &i in &order {
            let i = i as usize;
            if sel[i] && iops(m, i).iter().any(|&j| !sel[j] && block_of[j] != entry) {
                sel[i] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // ---- move
    let list: Vec<u32> = order.iter().copied().filter(|&i| sel[i as usize]).collect();
    let set: HashSet<u32> = list.iter().copied().collect();
    for &b in &full.order {
        if b != entry {
            m.blocks[b].body.retain(|i| !set.contains(i));
        }
    }
    m.blocks[entry].body.extend(list);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Module, Term, V, pred};
    use super::hoist;

    /// A mesh program in passes as the lowering leaves it: the entry block (the host thread
    /// index h) falls into a header whose phi k counts 4 passes; the console thread h + 32 k
    /// runs `then` where it is below 3 (a thread-dependent guard), and every pass ends at the
    /// latch. `fill` puts the test's instructions into `then` and gives back the ones to check.
    fn pass_loop(fill: impl FnOnce(&mut Module, usize) -> Vec<V>) -> (Module, [usize; 3], Vec<V>) {
        let (m, [entry, _, then, latch], checked) = pass_loop_in(|m, _, then| fill(m, then));
        (m, [entry, then, latch], checked)
    }

    /// [`pass_loop`], with `fill` given the header too (a block every pass runs, after the
    /// guard's compare) besides `then`; the blocks are entry, header, then, latch.
    fn pass_loop_in(fill: impl FnOnce(&mut Module, usize, usize) -> Vec<V>) -> (Module, [usize; 4], Vec<V>) {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);
        let tid_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(tid_ty);
        let f_tid = m.function("dx.op.flattenedThreadIdInGroup.i32", tid_ty, Some(Attr::ReadNone), false);
        let (entry, header, then, latch, exit) = (m.new_block(), m.new_block(), m.new_block(), m.new_block(), m.new_block());
        let op_tid = m.i32(96);
        let host = m.call(entry, f_tid, vec![op_tid]);
        m.terminate(entry, Term::Br(header));
        let k = m.phi(header, i32t);
        let (k32, k3) = (m.i32(32), m.i32(3));
        let step = m.bin(header, Bin::Mul, k, k32);
        let tid = m.bin(header, Bin::Add, host, step);
        let guard = m.cmp(header, pred::IULT, tid, k3);
        m.terminate(header, Term::CondBr(guard, then, latch));
        let checked = fill(&mut m, header, then);
        m.terminate(then, Term::Br(latch));
        let (one, four, zero) = (m.i32(1), m.i32(4), m.i32(0));
        let k1 = m.bin(latch, Bin::Add, k, one);
        let more = m.cmp(latch, pred::IULT, k1, four);
        m.terminate(latch, Term::CondBr(more, header, exit));
        m.terminate(exit, Term::Ret);
        m.set_phi(k, vec![(zero, entry), (k1, latch)]);
        (m, [entry, header, then, latch], checked)
    }

    /// A raw buffer read at byte 16 through a handle of `t0` made in `block`, and `x + 1.0` of
    /// its first float: (handle, read, sum).
    fn read_in(m: &mut Module, block: usize) -> [V; 3] {
        let (i1, i8t, i32t, f32t) = (m.int(1), m.int(8), m.int(32), m.float());
        let i8p = m.ptr(i8t);
        let handle_t = m.named_struct("dx.types.Handle", vec![i8p]);
        let bind_t = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let ret_t = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let make_ty = m.func_ty(handle_t, vec![i32t, bind_t, i32t, i1]);
        m.ptr(make_ty);
        let make = m.function("dx.op.createHandleFromBinding", make_ty, Some(Attr::ReadNone), false);
        let load_ty = m.func_ty(ret_t, vec![i32t, handle_t, i32t, i32t, i8t, i32t]);
        m.ptr(load_ty);
        let load = m.function("dx.op.rawBufferLoad.f32", load_ty, Some(Attr::ReadOnly), false);
        let (z, z8) = (m.i32(0), m.i8(0));
        let bind = m.aggregate(bind_t, &[z, z, z, z8]);
        let (op217, f) = (m.i32(217), m.bool(false));
        let h = m.call(block, make, vec![op217, bind, z, f]);
        let (op139, at, u, mask, align) = (m.i32(139), m.i32(16), m.undef(i32t), m.i8(1), m.i32(4));
        let r = m.call(block, load, vec![op139, h, at, u, mask, align]);
        let x = m.extract(block, r, 0);
        let one = m.f32(1.0f32.to_bits());
        let sum = m.bin(block, Bin::Add, x, one);
        [h, r, sum]
    }

    #[test]
    fn a_guarded_read_stays_in_its_block() {
        // Under the thread-dependent guard (a block not every pass runs): the handle, the read
        // and what is made of it stay; the uniform arithmetic beside them moves.
        let (mut m, [entry, then, _], v) = pass_loop(|m, then| {
            let mut v = read_in(m, then).to_vec();
            let (a, b) = (m.i32(5), m.i32(7));
            v.push(m.bin(then, Bin::Add, a, b));
            v
        });
        hoist(&mut m, entry).expect("hoisted");
        for (what, &x) in ["the handle", "the read", "its sum"].iter().zip(&v) {
            assert!(in_block(&m, then, x), "{what} moved");
        }
        assert!(in_block(&m, entry, v[3]), "the uniform sum did not move");
    }

    #[test]
    fn a_read_every_pass_makes_moves() {
        // In the header, which every pass runs: the handle, the read and its sum move.
        let (mut m, [entry, header, ..], v) = pass_loop_in(|m, header, _| read_in(m, header).to_vec());
        hoist(&mut m, entry).expect("hoisted");
        for (what, &x) in ["the handle", "the read", "its sum"].iter().zip(&v) {
            assert!(in_block(&m, entry, x) && !in_block(&m, header, x), "{what} did not move");
        }
    }

    fn wave_op(m: &mut Module, block: usize, name: &str, opcode: u32, arg: V, arg_ty_bits: u32) -> V {
        let i32t = m.int(32);
        let at = m.int(arg_ty_bits);
        let ty = m.func_ty(i32t, vec![i32t, at]);
        m.ptr(ty);
        let f = m.function(name, ty, Some(Attr::NoUnwind), false);
        let op = m.i32(opcode);
        m.call(block, f, vec![op, arg])
    }

    fn in_block(m: &Module, block: usize, v: V) -> bool {
        let V::Inst(i) = v else { return false };
        m.blocks[block].body.contains(&i)
    }

    #[test]
    fn a_lane_dependent_wave_operation_stays_in_the_pass_loop() {
        // A ballot of `true` under the thread-dependent guard: its result is the mask of the
        // lanes that run it, which is not the same in every pass; it stays where it is. The
        // uniform arithmetic beside it moves.
        let (mut m, [entry, then, _], v) = pass_loop(|m, then| {
            let t = m.bool(true);
            let ballot = wave_op(m, then, "dx.op.waveActiveBallot", 116, t, 1);
            let (a, b) = (m.i32(5), m.i32(7));
            let sum = m.bin(then, Bin::Add, a, b);
            vec![ballot, sum]
        });
        hoist(&mut m, entry).expect("hoisted");
        assert!(in_block(&m, then, v[0]), "the ballot moved");
        assert!(in_block(&m, entry, v[1]), "the uniform sum did not move");
    }

    #[test]
    fn a_first_lane_read_of_a_uniform_value_moves() {
        let (mut m, [entry, _, _], v) = pass_loop(|m, then| {
            let (a, b) = (m.i32(5), m.i32(7));
            let sum = m.bin(then, Bin::Add, a, b);
            let first = wave_op(m, then, "dx.op.waveReadLaneFirst.i32", 118, sum, 32);
            vec![sum, first]
        });
        hoist(&mut m, entry).expect("hoisted");
        assert!(in_block(&m, entry, v[0]) && in_block(&m, entry, v[1]), "nothing moved");
    }

    #[test]
    fn a_program_that_writes_memory_keeps_its_pass_loop() {
        // A buffer store beside uniform arithmetic: nothing moves, the module is as it was.
        let (mut m, [entry, then, latch], v) = pass_loop(|m, then| {
            let void = m.void();
            let i32t = m.int(32);
            let ty = m.func_ty(void, vec![i32t, i32t, i32t]);
            m.ptr(ty);
            let f = m.function("dx.op.rawBufferStore.i32", ty, Some(Attr::NoUnwind), false);
            let (op, a, b) = (m.i32(140), m.i32(5), m.i32(7));
            let sum = m.bin(then, Bin::Add, a, b);
            m.call(then, f, vec![op, sum, sum]);
            vec![sum]
        });
        let before: Vec<Vec<u32>> = m.blocks.iter().map(|b| b.body.clone()).collect();
        assert!(hoist(&mut m, entry).is_err());
        assert!(in_block(&m, then, v[0]));
        let after: Vec<Vec<u32>> = m.blocks.iter().map(|b| b.body.clone()).collect();
        assert_eq!(before, after, "blocks {entry}..{latch} changed");
    }
}
