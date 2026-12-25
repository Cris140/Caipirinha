//! Lane guards as branches (`CAIPI_GUARD_BRANCH`, off by default): a run of a block's
//! instructions under one lane guard becomes code only the lanes of the guard run, in place of
//! one `select` per register the run writes.
//!
//! The lowering writes a VGPR under a lane guard `g` (what the EXEC proof leaves per lane,
//! `structure.rs`) as `select g, new, old` (`lower.rs`, `write_placed`). A long stretch of
//! console code under one EXEC mask so becomes as many selects as it has writes, all on `g`,
//! and the arithmetic of every lane runs whether its lane is in the guard or not. Here, after
//! the clean-up passes, a stretch of a block whose instructions are all free of effects is
//! split around the selects on one condition `g`:
//!
//! ```text
//!   head:  ...before; what the stretch computes for later or for the lanes outside g
//!          br g, then, join
//!   then:  the rest of the stretch, each select on g replaced by its true operand
//!          br join
//!   join:  phi [true operand, then], [false operand, head] for each select read after
//!          what is read after and made of those phis (the register's i32 view of a float
//!          pick, `bitcast`); a copy where `then` reads it too (casts, `extractvalue` only)
//!          ...after
//! ```
//!
//! Exact, by construction, for every input:
//! - in `then` every lane holds `g`, where `select g, t, f` is `t` (a select moves bits and
//!   looks at nothing else), so each instruction moved there computes what it computed;
//! - what is read after the stretch, or by another block, a phi or a branch, is one of its
//!   selects on `g`, whose value is the phi (`t` where `g` holds, `f` where not, the
//!   select's own values); or it is made after the join of such phis and of what stays in
//!   `head`, from the same operands' values in every lane (`POST`, `DUP` below); or it stays in
//!   `head`, with everything it reads (`OUT` below);
//! - nothing runs that did not run, and nothing is computed differently: instructions are
//!   moved whole (their operands, types and the module's float flags are kept; nothing is
//!   reassociated or contracted), and the lanes outside `g` only stop computing values none of
//!   them reads;
//! - only instructions free of effects are moved (arithmetic, casts, compares, selects,
//!   element addresses, loads, and `dx.op` calls that are `Pure` or `Reads`), and only within a
//!   stretch that holds no store, atomic, barrier, output, discard or other call with an
//!   effect, so no read moves across a write;
//! - nothing that depends on which lanes run it moves under the branch: a stretch ends at
//!   every wave and quad operation (`Effect::Lanes`, and any `dx.op.wave*` / `dx.op.quad*`
//!   whatever its attribute), and at the operations with implicit derivatives (`sample`,
//!   `sampleBias`, `sampleCmp`, `sampleCmpBias`, `calculateLOD`, the four derivatives) and the
//!   pull-model interpolations, in every stage.
//!
//! A stretch becomes a branch when at least `min` of its selects on `g` go (the switch's
//! value); the selects of other conditions in it stay selects (in `then`, or in `head` where
//! read after). The blocks made are split again in later rounds (a guard inside a guard).

use super::opt::Effect;
use super::{Bin, FxHashMap, Module, Op, Term, V, for_each_operand, map_operands, successors};

/// `dx.op` opcodes that take derivatives of their operands over the quad, or interpolate
/// at a position of the pixel: `sample` (60), `sampleBias` (61), `sampleCmp` (64),
/// `calculateLOD` (81), the derivatives (83-86), `evalSnapped`, `evalSampleIndex`,
/// `evalCentroid` (87-89), `sampleCmpBias` (255).
const QUAD_FED: &[i64] = &[60, 61, 64, 81, 83, 84, 85, 86, 87, 88, 89, 255];

/// Rounds of splitting: each round splits every block it can as often as it can, the next
/// one the blocks the last one made (a run under a guard inside a run under another).
const ROUNDS: usize = 32;

/// The most stretches a block is split at in one round.
const SPLITS_PER_BLOCK: usize = 4096;

/// Where an instruction of a stretch goes: under the branch.
const IN: u8 = 0;
/// Before the branch (what the lanes outside the guard or the code after read, and what that
/// reads).
const OUT: u8 = 1;
/// After the join, read by the code after only, made of what the join holds (the selects' phis,
/// what stays before the branch, or other instructions moved there).
const POST: u8 = 2;
/// Both under the branch and, as a copy, after the join: a cast or an element taken out
/// (`extractvalue`) that both read.
const DUP: u8 = 3;

/// How deep a value's makings are followed to move it after the join.
const SINK_DEPTH: usize = 64;

/// Uses rewritten at the end of a round: each value by its new one, but in the block given.
type Repl = FxHashMap<V, (V, Option<usize>)>;

/// A stretch chosen for a branch: positions `s..=l` of its block's body, the condition, and
/// where each of its instructions goes.
struct Plan {
    gain: usize,
    s: usize,
    l: usize,
    g: V,
    place: Vec<u8>,
    /// Of the selects on `g` under the branch, those read after it (by the code after, a phi,
    /// a branch, another block, or what moves after the join).
    escapes: Vec<bool>,
    /// The casts and `extractvalue`s made again before the branch, of the values the lanes
    /// outside `g` hold, for a phi's false side (a register's other view of a guarded pick).
    copy_out: Vec<bool>,
}

impl Module {
    /// Whether `i` may be in a stretch: no effect, and nothing that depends on which lanes run
    /// it ([`QUAD_FED`], wave and quad operations).
    fn branch_movable(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(..) | Op::Cast(..) | Op::Cmp(..) | Op::Select(..) | Op::Extract(..) | Op::Gep(..) => true,
            Op::Load(_) => true,
            Op::Call(f, args) => {
                let name = self.funcs[*f as usize].name.as_str();
                let name = name.strip_prefix("dx.op.").unwrap_or(name);
                matches!(effects[*f as usize], Effect::Pure | Effect::Reads)
                    && !name.starts_with("wave")
                    && !name.starts_with("quad")
                    && !args.first().and_then(|&a| self.int_value(a)).is_some_and(|o| QUAD_FED.contains(&o))
            }
            Op::Phi(_) | Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => false,
        }
    }

    /// The selects on lane guards as branches where at least `min` of them on one condition
    /// lie in one stretch (the module header above); returns how many branches were made.
    /// `min == 0` leaves the module as it is.
    pub(crate) fn guard_branches(&mut self, min: usize) -> usize {
        if min == 0 || self.blocks.is_empty() {
            return 0;
        }
        let effects = self.effects();
        let mut made = 0;
        for _ in 0..ROUNDS {
            let reached = self.reached();
            let n = self.insts.len();
            let mut block_of = vec![usize::MAX; n];
            for (b, blk) in self.blocks.iter().enumerate() {
                for &i in &blk.body {
                    block_of[i as usize] = b;
                }
            }
            // Read where a block's own later instructions are not: by a phi, a branch, or an
            // instruction of another block.
            let mut far = vec![false; n];
            for (b, blk) in self.blocks.iter().enumerate() {
                for &p in &blk.phis {
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        if let V::Inst(j) = v {
                            far[j as usize] = true;
                        }
                    });
                }
                for &i in &blk.body {
                    for_each_operand(&self.insts[i as usize].op, |v| {
                        if let V::Inst(j) = v
                            && block_of[j as usize] != b
                        {
                            far[j as usize] = true;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(j), ..)) = blk.term {
                    far[j as usize] = true;
                }
            }
            let mut repl: Repl = FxHashMap::default();
            let mut changed = false;
            let blocks = self.blocks.len();
            for b in 0..blocks {
                if !reached[b] {
                    continue;
                }
                // The tail a split leaves keeps the instructions after the stretch, whose
                // reads by others are as they were: split it again in this round.
                let mut at = b;
                for _ in 0..SPLITS_PER_BLOCK {
                    let Some(plan) = self.plan_split(at, min, &effects, &far) else { break };
                    at = self.split(at, &plan, &mut repl);
                    made += 1;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
            // The selects read after their stretch are their phis now, and the values copied
            // after a join their copies, wherever they are read (but under their own branch).
            if !repl.is_empty() {
                // Through chains: a copy after one join copied again after the next one's.
                let resolve = |mut v: V, at: usize| {
                    for _ in 0..SPLITS_PER_BLOCK {
                        match repl.get(&v) {
                            Some(&(x, except)) if except != Some(at) => v = x,
                            _ => break,
                        }
                    }
                    v
                };
                for (k, blk) in self.blocks.iter().enumerate() {
                    // (a phi reads its value at the end of the block it comes from)
                    for &p in &blk.phis {
                        if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                            for (v, from) in inc.iter_mut() {
                                *v = resolve(*v, *from);
                            }
                        }
                    }
                    for &i in &blk.body {
                        map_operands(&mut self.insts[i as usize].op, |v| *v = resolve(*v, k));
                    }
                }
                for (k, blk) in self.blocks.iter_mut().enumerate() {
                    if let Some(Term::CondBr(c, t, f)) = blk.term {
                        blk.term = Some(Term::CondBr(resolve(c, k), t, f));
                    }
                }
            }
        }
        if made > 0 {
            // The false operands only the lanes outside a guard read, and the selects gone.
            self.drop_dead_insts(&effects);
        }
        made
    }

    /// The best stretch of block `b` to branch around, if one has at least `min` selects on
    /// its condition to drop.
    fn plan_split(&self, b: usize, min: usize, effects: &[Effect], far: &[bool]) -> Option<Plan> {
        let body = &self.blocks[b].body;
        let mut best: Option<Plan> = None;
        let mut k = 0;
        while k < body.len() {
            if !self.branch_movable(effects, body[k]) {
                k += 1;
                continue;
            }
            let ws = k;
            while k < body.len() && self.branch_movable(effects, body[k]) {
                k += 1;
            }
            let we = k;
            // Selects by condition, in order of first appearance (deterministic).
            let mut conds: Vec<(V, usize, usize)> = Vec::new();
            let mut index: FxHashMap<V, usize> = FxHashMap::default();
            for p in ws..we {
                if let Op::Select(c, ..) = self.insts[body[p] as usize].op
                    && !matches!(c, V::Const(_))
                {
                    let e = *index.entry(c).or_insert_with(|| {
                        conds.push((c, 0, p));
                        conds.len() - 1
                    });
                    conds[e].1 += 1;
                    conds[e].2 = p;
                }
            }
            for &(g, count, last) in &conds {
                if count < min || best.as_ref().is_some_and(|x| x.gain >= count) {
                    continue;
                }
                // The branch is taken after its condition is made.
                let s = match g {
                    V::Inst(j) => body[ws..we].iter().position(|&i| i == j).map_or(ws, |p| ws + p + 1),
                    _ => ws,
                };
                if s > last {
                    continue;
                }
                let (gain, place, escapes, copy_out) = self.plan_stretch(body, s, last, g, far);
                if gain >= min && best.as_ref().is_none_or(|x| gain > x.gain) {
                    best = Some(Plan { gain, s, l: last, g, place, escapes, copy_out });
                }
            }
            // The first stretch that is worth it: the join holds the rest of the block, which
            // the same round splits next.
            if best.is_some() {
                break;
            }
        }
        best
    }

    /// Where each instruction of `body[s..=l]` goes for a branch on `g`, how many selects on `g`
    /// that drops, and which of those under the branch are read after it.
    ///
    /// - `IN` (under the branch): what nothing after the stretch reads, and the selects on `g`
    ///   (their phis are read after).
    /// - `POST`/`DUP`: what is read after the stretch and is no select on `g`, where it is made
    ///   only of what the join holds ([`Self::sink`]).
    /// - `OUT` (before the branch): the rest of what is read after the stretch; what an `OUT`
    ///   instruction reads; the false operand of a select on `g` read after the stretch
    ///   (through the selects on `g` under the branch it names).
    fn plan_stretch(
        &self,
        body: &[u32],
        s: usize,
        l: usize,
        g: V,
        far: &[bool],
    ) -> (usize, Vec<u8>, Vec<bool>, Vec<bool>) {
        let len = l + 1 - s;
        let mut at: FxHashMap<u32, usize> = FxHashMap::default();
        for (o, &i) in body[s..=l].iter().enumerate() {
            at.insert(i, o);
        }
        let on_g = |o: usize| matches!(self.insts[body[s + o] as usize].op, Op::Select(c, ..) if c == g);
        let mut after = vec![false; len];
        for &i in &body[l + 1..] {
            for_each_operand(&self.insts[i as usize].op, |v| {
                if let V::Inst(j) = v
                    && let Some(&o) = at.get(&j)
                {
                    after[o] = true;
                }
            });
        }
        // (an instruction made in this round, a copy after a join, counts as read after)
        let read_later = |o: usize| far.get(body[s + o] as usize).copied().unwrap_or(true) || after[o];
        let mut ops: Vec<Vec<usize>> = vec![Vec::new(); len];
        let mut users: Vec<Vec<usize>> = vec![Vec::new(); len];
        for o in 0..len {
            for_each_operand(&self.insts[body[s + o] as usize].op, |v| {
                if let V::Inst(j) = v
                    && let Some(&p) = at.get(&j)
                {
                    ops[o].push(p);
                    users[p].push(o);
                }
            });
        }
        let cheap = |o: usize| matches!(self.insts[body[s + o] as usize].op, Op::Cast(..) | Op::Extract(..));
        let mut place = vec![IN; len];
        let mut copy_out = vec![false; len];
        let force_out = |place: &mut Vec<u8>, o: usize| {
            let mut work = vec![o];
            while let Some(o) = work.pop() {
                if place[o] == OUT {
                    continue;
                }
                place[o] = OUT;
                work.extend(ops[o].iter().copied().filter(|&p| place[p] != OUT));
            }
        };
        let escapes =
            |place: &[u8], o: usize| read_later(o) || users[o].iter().any(|&u| place[u] == POST || place[u] == DUP);
        loop {
            let mut changed = false;
            for o in 0..len {
                if place[o] != IN || on_g(o) || !read_later(o) {
                    continue;
                }
                if !Self::sink(o, &mut place, &ops, &users, &on_g, &cheap, 0) {
                    force_out(&mut place, o);
                }
                changed = true;
            }
            for o in 0..len {
                if !(place[o] == IN && on_g(o) && escapes(&place, o)) {
                    continue;
                }
                // What the lanes outside `g` hold, for the phi: through the selects on `g`
                // under the branch to their false operands, and through casts and
                // `extractvalue`s (made again before the branch, of those lanes' values:
                // `copy_out`) to what they read; what is neither stays before the branch.
                let mut work = vec![o];
                let mut steps = 0;
                while let Some(f) = work.pop() {
                    steps += 1;
                    let next = match self.insts[body[s + f] as usize].op {
                        Op::Select(_, _, fv) if on_g(f) && place[f] == IN => fv,
                        Op::Cast(_, v) | Op::Extract(v, _) if copy_out[f] && place[f] != OUT => v,
                        _ => continue,
                    };
                    let Some(&p) = (if let V::Inst(j) = next { at.get(&j) } else { None }) else { continue };
                    if place[p] == OUT {
                        continue;
                    }
                    if place[p] == IN && on_g(p) {
                        work.push(p);
                        continue;
                    }
                    if cheap(p) && steps < 4 * SINK_DEPTH {
                        if !copy_out[p] {
                            copy_out[p] = true;
                            changed = true;
                        }
                        work.push(p);
                        continue;
                    }
                    force_out(&mut place, p);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let gain = (0..len).filter(|&o| place[o] == IN && on_g(o)).count();
        let escapes = (0..len).map(|o| place[o] == IN && on_g(o) && escapes(&place, o)).collect();
        for o in 0..len {
            copy_out[o] &= place[o] != OUT;
        }
        (gain, place, escapes, copy_out)
    }

    /// Moves `o` after the join, with what it is made of that nothing under the branch needs
    /// (`POST`), or copies it there where something under the branch reads it too and it is a
    /// cast or an `extractvalue` (`DUP`; what a copy reads is then needed under the branch and
    /// after: copies too, or before the branch). A select on `g` under the branch is read after
    /// it as its phi. Whether that holds; where not, the caller puts `o` before the branch,
    /// with all it reads.
    #[allow(clippy::too_many_arguments)]
    fn sink(
        o: usize,
        place: &mut Vec<u8>,
        ops: &[Vec<usize>],
        users: &[Vec<usize>],
        on_g: &dyn Fn(usize) -> bool,
        cheap: &dyn Fn(usize) -> bool,
        depth: usize,
    ) -> bool {
        if place[o] != IN || on_g(o) {
            return true;
        }
        if depth > SINK_DEPTH {
            return false;
        }
        let under = users[o].iter().any(|&u| place[u] == IN || place[u] == DUP);
        if under && !cheap(o) {
            return false;
        }
        place[o] = if under { DUP } else { POST };
        ops[o].iter().all(|&p| Self::sink(p, place, ops, users, on_g, cheap, depth + 1))
    }

    /// Splits block `b` at `plan` (the module header above); returns the join, which holds
    /// what moved after the stretch, what followed it and `b`'s old terminator.
    fn split(&mut self, b: usize, plan: &Plan, repl: &mut Repl) -> usize {
        let body = std::mem::take(&mut self.blocks[b].body);
        let (s, l, g) = (plan.s, plan.l, plan.g);
        let then = self.new_block();
        let join = self.new_block();
        let mut head: Vec<u32> = body[..s].to_vec();
        let mut under: Vec<u32> = Vec::new();
        let mut post: Vec<u32> = Vec::new();
        // Values under the branch (of a select on `g`, of a condition and `g`), and where `g`
        // does not hold (of a select on `g`, of a cast made again before the branch).
        let mut inv: FxHashMap<u32, V> = FxHashMap::default();
        let mut outv: FxHashMap<u32, V> = FxHashMap::default();
        let mut phis: Vec<(u32, V, V)> = Vec::new();
        let mut copies: FxHashMap<u32, V> = FxHashMap::default();
        for (o, &i) in body[s..=l].iter().enumerate() {
            if plan.place[o] == OUT {
                head.push(i);
                continue;
            }
            if plan.copy_out[o] {
                let mut copy = self.insts[i as usize].clone();
                map_operands(&mut copy.op, |v| {
                    if let V::Inst(j) = *v
                        && let Some(&x) = outv.get(&j)
                    {
                        *v = x;
                    }
                });
                let c = self.insts.len() as u32;
                self.insts.push(copy);
                head.push(c);
                outv.insert(i, V::Inst(c));
            }
            match plan.place[o] {
                POST => {
                    post.push(i);
                    continue;
                }
                DUP => {
                    // The copy reads what the original read: the selects' phis, the copies.
                    let copy = self.insts[i as usize].clone();
                    let c = self.insts.len() as u32;
                    self.insts.push(copy);
                    post.push(c);
                    copies.insert(i, V::Inst(c));
                    repl.insert(V::Inst(i), (V::Inst(c), Some(then)));
                }
                _ => {}
            }
            match self.insts[i as usize].op {
                Op::Select(c, t, f) if c == g => {
                    let tv = match t {
                        V::Inst(j) => inv.get(&j).copied().unwrap_or(t),
                        _ => t,
                    };
                    let fv = match f {
                        V::Inst(j) => outv.get(&j).copied().unwrap_or(f),
                        _ => f,
                    };
                    inv.insert(i, tv);
                    outv.insert(i, fv);
                    if plan.escapes[o] {
                        phis.push((i, tv, fv));
                    }
                }
                _ => {
                    map_operands(&mut self.insts[i as usize].op, |v| {
                        if let V::Inst(j) = *v
                            && let Some(&x) = inv.get(&j)
                        {
                            *v = x;
                        }
                    });
                    // A lane condition and the guard (a compare under the guard): the
                    // condition alone where the guard holds.
                    if let Op::Bin(Bin::And, x, y) = self.insts[i as usize].op
                        && Some(self.insts[i as usize].ty) == self.ty_i1
                        && (x == g || y == g)
                        && plan.place[o] == IN
                    {
                        inv.insert(i, if x == g { y } else { x });
                        continue;
                    }
                    under.push(i);
                }
            }
        }
        let term = self.blocks[b].term;
        self.blocks[b].body = head;
        self.blocks[b].term = Some(Term::CondBr(g, then, join));
        self.blocks[then].body = under;
        self.blocks[then].term = Some(Term::Br(join));
        post.extend_from_slice(&body[l + 1..]);
        // The join's own readers of a copied value read the copy now, so that the next split
        // of the join, in this round, sees who reads it (the other blocks at the round's end).
        if !copies.is_empty() {
            for &i in &post {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    if let V::Inst(j) = *v
                        && let Some(&c) = copies.get(&j)
                    {
                        *v = c;
                    }
                });
            }
        }
        self.blocks[join].body = post;
        self.blocks[join].term = term;
        for (i, tv, fv) in phis {
            let ty = self.insts[i as usize].ty;
            let phi = self.phi(join, ty);
            self.set_phi(phi, vec![(tv, then), (fv, b)]);
            repl.insert(V::Inst(i), (phi, None));
        }
        // The blocks after now come from the join.
        let mut succ: Vec<usize> = successors(term).to_vec();
        succ.dedup();
        for to in succ {
            for p in self.blocks[to].phis.clone() {
                if let Op::Phi(inc) = &mut self.insts[p as usize].op {
                    for x in inc.iter_mut().filter(|x| x.1 == b) {
                        x.1 = join;
                    }
                }
            }
        }
        join
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Module, Op, Term, V, pred};
    use std::collections::HashMap;

    /// Runs `main` on integer inputs: `dx.op.bufferLoad.i32(k, _)` reads `input[k]`,
    /// `dx.op.bufferStore.i32(a, b)` records `(a, b)`.
    fn run(m: &Module, input: &[u32]) -> Vec<(u32, u32)> {
        let mut vals: HashMap<u32, u32> = HashMap::new();
        let mut out = Vec::new();
        let (mut b, mut from) = (0usize, usize::MAX);
        loop {
            let blk = &m.blocks[b];
            let get = |vals: &HashMap<u32, u32>, v: V| match v {
                V::Inst(i) => vals[&i],
                V::Const(_) => m.int_value(v).unwrap() as u32,
                _ => unreachable!(),
            };
            let phis: Vec<(u32, u32)> = blk
                .phis
                .iter()
                .map(|&p| {
                    let Op::Phi(inc) = &m.insts[p as usize].op else { unreachable!() };
                    let (v, _) = inc.iter().find(|x| x.1 == from).expect("an edge for the phi");
                    (p, get(&vals, *v))
                })
                .collect();
            vals.extend(phis);
            for &i in &blk.body {
                let x = match &m.insts[i as usize].op {
                    Op::Bin(Bin::Add, a, c) => get(&vals, *a).wrapping_add(get(&vals, *c)),
                    Op::Bin(Bin::Mul, a, c) => get(&vals, *a).wrapping_mul(get(&vals, *c)),
                    Op::Bin(Bin::Xor, a, c) => get(&vals, *a) ^ get(&vals, *c),
                    Op::Cmp(p, a, c) if *p == pred::NE => u32::from(get(&vals, *a) != get(&vals, *c)),
                    Op::Select(c, t, f) => {
                        if get(&vals, *c) != 0 { get(&vals, *t) } else { get(&vals, *f) }
                    }
                    Op::Call(f, args) if m.funcs[*f as usize].name.contains("Load") => input[get(&vals, args[0]) as usize],
                    Op::Call(_, args) => {
                        out.push((get(&vals, args[0]), get(&vals, args[1])));
                        0
                    }
                    op => panic!("{op:?}"),
                };
                vals.insert(i, x);
            }
            match blk.term {
                Some(Term::Ret) => return out,
                Some(Term::Br(t)) => (from, b) = (b, t),
                Some(Term::CondBr(c, t, f)) => (from, b) = (b, if get(&vals, c) != 0 { t } else { f }),
                None => panic!("no terminator"),
            }
        }
    }

    fn selects(m: &Module) -> usize {
        m.blocks
            .iter()
            .flat_map(|b| &b.body)
            .filter(|&&i| matches!(m.insts[i as usize].op, Op::Select(..)))
            .count()
    }

    /// A block of guarded writes: register chains under one guard, unguarded work read after
    /// them, a store between two stretches, and a loop around it all, so the join's phis and the
    /// header's back edge are made.
    fn program() -> Module {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let load = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let store = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let (entry, body, exit) = (m.new_block(), m.new_block(), m.new_block());
        let k: Vec<V> = (0..8).map(|x| m.i32(x)).collect();
        let x = m.call(entry, load, vec![k[0], k[0]]);
        let gsrc = m.call(entry, load, vec![k[1], k[0]]);
        let old = m.call(entry, load, vec![k[2], k[0]]);
        let limit = m.call(entry, load, vec![k[3], k[0]]);
        m.terminate(entry, Term::Br(body));
        // body: a loop with a counter and two registers that go round.
        let n = m.phi(body, i32t);
        let r1 = m.phi(body, i32t);
        let r2 = m.phi(body, i32t);
        let bit = m.bin(body, Bin::Xor, n, gsrc);
        let g = m.cmp(body, pred::NE, bit, k[0]);
        let unguarded = m.bin(body, Bin::Add, x, n);
        let (mut a, mut b) = (r1, r2);
        for round in 0..6 {
            let t = m.bin(body, Bin::Mul, a, k[3]);
            let t = m.bin(body, Bin::Add, t, unguarded);
            a = m.select(body, g, t, a);
            let u = m.bin(body, Bin::Add, b, k[round % 8]);
            b = m.select(body, g, u, b);
        }
        m.call(body, store, vec![a, b]);
        // A second stretch: its old values are the first one's selects.
        for round in 0..5 {
            let t = m.bin(body, Bin::Add, a, b);
            a = m.select(body, g, t, a);
            let u = m.bin(body, Bin::Mul, b, k[(round + 2) % 8]);
            b = m.select(body, g, u, b);
        }
        let next = m.bin(body, Bin::Add, n, k[1]);
        let more = m.cmp(body, pred::NE, next, limit);
        m.terminate(body, Term::CondBr(more, body, exit));
        m.set_phi(n, vec![(k[0], entry), (next, body)]);
        m.set_phi(r1, vec![(old, entry), (a, body)]);
        m.set_phi(r2, vec![(x, entry), (b, body)]);
        m.call(exit, store, vec![a, b]);
        m.call(exit, store, vec![unguarded, n]);
        m.terminate(exit, Term::Ret);
        m
    }

    #[test]
    fn the_switch_reads_its_run_length() {
        use crate::emit::{GUARD_BRANCH_DEFAULT, parse_guard_branch as p};
        assert_eq!(p(None), 0);
        for off in ["0", "off", "false", "no", "", "x"] {
            assert_eq!(p(Some(off)), 0, "{off:?}");
        }
        for on in ["1", "on", "true", "yes", " 1 "] {
            assert_eq!(p(Some(on)), GUARD_BRANCH_DEFAULT, "{on:?}");
        }
        assert_eq!(p(Some("2")), 2);
        assert_eq!(p(Some("16")), 16);
    }

    #[test]
    fn guarded_runs_become_branches_with_the_same_results() {
        let before = program();
        let mut after = program();
        assert_eq!(after.guard_branches(0), 0, "off: nothing changes");
        let made = after.guard_branches(8);
        assert_eq!(made, 2, "a branch per stretch");
        assert_eq!(selects(&before), 22);
        assert_eq!(selects(&after), 0);
        for gsrc in [0u32, 1, 2, 3, 0xffff_fffe] {
            for x in [0u32, 7, 0x8000_0001] {
                for limit in [1u32, 2, 5] {
                    let input = [x, gsrc, 11, limit];
                    assert_eq!(run(&before, &input), run(&after, &input), "{input:?}");
                }
            }
        }
        // A higher threshold than any stretch holds: no branch.
        let mut high = program();
        assert_eq!(high.guard_branches(13), 0);
        assert_eq!(selects(&high), 22);
    }
}
