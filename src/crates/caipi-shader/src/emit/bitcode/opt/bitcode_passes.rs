//! Exact DXIL integer, guarded-select and float-join passes:
//!
//! - [`Module::remove_guarded_selects`]: backward demand propagation across
//!   pure lane-local ALU drops per-lane register selects whose other side no
//!   demanded lane reads.
//! - [`Module::retype_float_joins`]: connected `i32` phis and selects carrying
//!   float bits (whose external uses bitcast back to `f32`) become `f32` directly,
//!   eliminating integer/float register copies across joins.
//! - [`Module::strip_redundant_u32_clamps`]: whole-function monotone unsigned
//!   upper-bound lattice (including loop-carried values) removes `UMin(x, K)`
//!   clamps proven inactive.
//!
//! `CAIPI_BITCODE_PASSES` (default on; `0`, `off`, `false` or `no` disables all three).

use std::sync::OnceLock;

use super::*;

const MAX_WAVE_LANES: u32 = 64;

pub(super) fn bitcode_passes_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !std::env::var("CAIPI_BITCODE_PASSES")
            .ok()
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GuardSet {
    items: [(V, bool); 4],
    len: u8,
}

impl GuardSet {
    fn empty() -> Self {
        Self { items: [(V::Const(0), false); 4], len: 0 }
    }
    fn single(v: V, holds: bool) -> Self {
        let mut s = Self::empty();
        s.items[0] = (v, holds);
        s.len = 1;
        s
    }
    fn slice(&self) -> &[(V, bool)] {
        &self.items[..self.len as usize]
    }
    fn push(&mut self, v: V, holds: bool) {
        for &(ev, eh) in self.slice() {
            if ev == v {
                if eh != holds {
                    self.len = 0;
                }
                return;
            }
        }
        if (self.len as usize) < self.items.len() {
            self.items[self.len as usize] = (v, holds);
            self.len += 1;
        }
    }
    fn with(mut self, v: V, holds: bool) -> Self {
        self.push(v, holds);
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Demand {
    Unused,
    When(GuardSet),
    Always,
}

impl Demand {
    fn record(self, demands: &mut [Self], operand: V) {
        let V::Inst(i) = operand else { return };
        let slot = &mut demands[i as usize];
        *slot = match (*slot, self) {
            (Demand::Unused, d) => d,
            (d, Demand::Unused) => d,
            (Demand::Always, _) | (_, Demand::Always) => Demand::Always,
            (Demand::When(a), Demand::When(b)) => {
                let mut shared = GuardSet::empty();
                for &g in a.slice() {
                    if b.slice().contains(&g) {
                        shared.push(g.0, g.1);
                    }
                }
                if shared.len > 0 { Demand::When(shared) } else { Demand::Always }
            }
        };
    }
}

fn bound_of(m: &Module, v: V, hi: &[u32]) -> u32 {
    if let Some((_, k)) = m.int_k(v) {
        return k.min(u64::from(u32::MAX)) as u32;
    }
    match v {
        V::Inst(i) => hi[i as usize],
        _ => u32::MAX,
    }
}

impl Module {
    fn op_of(&self, v: V) -> Option<&Op> {
        match v {
            V::Inst(i) => Some(&self.insts[i as usize].op),
            _ => None,
        }
    }

    fn undef_value(&self, v: V) -> bool {
        matches!(v, V::Const(c) if matches!(self.consts[c as usize].1, Const::Undef))
    }

    fn fold_bitcast_to_float(&mut self, v: V, float: Ty) -> Option<V> {
        if let Some(&Op::Cast(Cast::Bitcast, f)) = self.op_of(v)
            && self.type_of(f) == float
        {
            return Some(f);
        }
        if let V::Const(c) = v {
            match self.consts[c as usize].1 {
                Const::Int(bits) => return Some(self.f32(bits as u32)),
                Const::Undef => return Some(self.undef(float)),
                _ => {}
            }
        }
        None
    }

    fn apply_repl(&mut self, repl: &[Option<V>]) {
        for blk in &mut self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut self.insts[i as usize].op, |v| resolve(repl, v));
            }
            if let Some(Term::CondBr(c, _, _)) = &mut blk.term {
                *c = resolve(repl, *c);
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = resolve(repl, *v);
            }
        }
    }

    fn umin_limit(&self, op: &Op) -> Option<(V, u64)> {
        let Op::Call(f, args) = op else { return None };
        if self.funcs[*f as usize].name != "dx.op.binary.i32" || args.len() != 3 {
            return None;
        }
        if self.int_k(args[0]) != Some((32, 40)) {
            return None;
        }
        if let Some((32, k)) = self.int_k(args[2]) {
            return Some((args[1], k));
        }
        if let Some((32, k)) = self.int_k(args[1]) {
            return Some((args[2], k));
        }
        None
    }

    fn propagates_demand(&self, op: &Op) -> bool {
        match op {
            Op::Bin(..) | Op::Cmp(..) | Op::Cast(..) | Op::Extract(..) => true,
            Op::Call(f, _) => {
                let name = &self.funcs[*f as usize].name;
                name.starts_with("dx.op.unary.")
                    || name.starts_with("dx.op.binary.")
                    || name.starts_with("dx.op.tertiary.")
                    || name.starts_with("dx.op.legacyF")
                    || name.starts_with("dx.op.dot")
                    || name.starts_with("dx.op.isSpecialFloat.")
            }
            _ => false,
        }
    }

    fn guards_imply(&self, gs: &GuardSet, target: V, depth: u32) -> Option<bool> {
        for &(g, holds) in gs.slice() {
            if g == target {
                return Some(holds);
            }
        }
        if depth == 0 {
            return None;
        }
        let mut conj = [(V::Const(0), false); 16];
        let mut len = 0usize;
        for &(g, holds) in gs.slice() {
            self.collect_conjuncts(g, holds, &mut conj, &mut len, 3);
        }
        for &(g, holds) in &conj[..len] {
            if g == target {
                return Some(holds);
            }
        }
        if let Some(&Op::Bin(Bin::Xor, a, b)) = self.op_of(target)
            && self.int_bits(self.type_of(target)) == Some(1)
        {
            if self.int_k(b) == Some((1, 1)) {
                return self.guards_imply(gs, a, depth - 1).map(|v| !v);
            }
            if self.int_k(a) == Some((1, 1)) {
                return self.guards_imply(gs, b, depth - 1).map(|v| !v);
            }
        }
        if let Some(&Op::Bin(Bin::And, a, b)) = self.op_of(target)
            && self.int_bits(self.type_of(target)) == Some(1)
        {
            let av = self.guards_imply(gs, a, depth - 1);
            let bv = self.guards_imply(gs, b, depth - 1);
            return match (av, bv) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            };
        }
        if let Some(&Op::Bin(Bin::Or, a, b)) = self.op_of(target)
            && self.int_bits(self.type_of(target)) == Some(1)
        {
            let av = self.guards_imply(gs, a, depth - 1);
            let bv = self.guards_imply(gs, b, depth - 1);
            return match (av, bv) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            };
        }
        None
    }

    fn collect_conjuncts(&self, g: V, h: bool, out: &mut [(V, bool); 16], len: &mut usize, depth: u32) {
        if *len < out.len() && !out[..*len].contains(&(g, h)) {
            out[*len] = (g, h);
            *len += 1;
        }
        if depth == 0 {
            return;
        }
        match self.op_of(g) {
            Some(&Op::Bin(Bin::Xor, a, b)) if self.int_bits(self.type_of(g)) == Some(1) => {
                if self.int_k(b) == Some((1, 1)) {
                    self.collect_conjuncts(a, !h, out, len, depth - 1);
                } else if self.int_k(a) == Some((1, 1)) {
                    self.collect_conjuncts(b, !h, out, len, depth - 1);
                }
            }
            Some(&Op::Bin(Bin::And, a, b)) if h && self.int_bits(self.type_of(g)) == Some(1) => {
                self.collect_conjuncts(a, true, out, len, depth - 1);
                self.collect_conjuncts(b, true, out, len, depth - 1);
            }
            Some(&Op::Bin(Bin::Or, a, b)) if !h && self.int_bits(self.type_of(g)) == Some(1) => {
                self.collect_conjuncts(a, false, out, len, depth - 1);
                self.collect_conjuncts(b, false, out, len, depth - 1);
            }
            _ => {}
        }
    }

    fn exact_select(&self, c: V, t: V, f: V) -> Option<V> {
        if t == f {
            return Some(t);
        }
        if let Some((1, k)) = self.int_k(c) {
            return Some(if k != 0 { t } else { f });
        }
        None
    }

    /// Trace use conditions back from register selects across pure lane-local ALU
    /// and acyclic `Op::Phi` joins, dropping selects whose unselected side no
    /// demanded lane reads.
    pub(super) fn remove_guarded_selects(&mut self) -> bool {
        if self.blocks.is_empty() || !bitcode_passes_enabled() {
            return false;
        }
        let tree = self.dominator_tree();
        let effects = self.effects();
        let k_false = self.bool(false);
        let k_true = self.bool(true);
        let nb = self.blocks.len();
        let mut rpo_pos = vec![usize::MAX; nb];
        for (pos, &b) in tree.order.iter().enumerate() {
            rpo_pos[b] = pos;
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        let mut phi_always = vec![false; nb];
        for &b in &tree.order {
            for &p in &self.blocks[b].phis {
                def_block[p as usize] = b;
            }
            for &id in &self.blocks[b].body {
                def_block[id as usize] = b;
            }
            if tree.preds[b].iter().any(|&pred| rpo_pos[pred] == usize::MAX || rpo_pos[pred] >= rpo_pos[b]) {
                phi_always[b] = true;
            }
        }
        let mut demands = vec![Demand::Unused; self.insts.len()];
        let mut repl = vec![None; self.insts.len()];
        for &b in &tree.order {
            if let Some(Term::CondBr(c, ..)) = self.blocks[b].term {
                Demand::Always.record(&mut demands, c);
            }
            if phi_always[b] {
                for &p in &self.blocks[b].phis {
                    for_each_operand(&self.insts[p as usize].op, |v| {
                        Demand::Always.record(&mut demands, v);
                    });
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                Demand::Always.record(&mut demands, v);
            }
        }
        let mut changed = false;
        for &b in tree.order.iter().rev() {
            for &i in self.blocks[b].body.iter().rev() {
                let op = &self.insts[i as usize].op;
                let demand = demands[i as usize];
                if demand == Demand::Unused && !self.has_effect(&effects, i) {
                    continue;
                }
                match *op {
                    Op::Select(c, t, f) => {
                        let chosen = self.exact_select(c, t, f).or_else(|| {
                            let Demand::When(gs) = demand else { return None };
                            self.guards_imply(&gs, c, 5).map(|holds| if holds { t } else { f })
                        });
                        if let Some(chosen) = chosen {
                            demand.record(&mut demands, chosen);
                            repl[i as usize] = Some(chosen);
                            changed = true;
                        } else {
                            demand.record(&mut demands, c);
                            let dt = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, true)),
                                _ => Demand::When(GuardSet::single(c, true)),
                            };
                            let df = match demand {
                                Demand::When(gs) => Demand::When(gs.with(c, false)),
                                _ => Demand::When(GuardSet::single(c, false)),
                            };
                            dt.record(&mut demands, t);
                            df.record(&mut demands, f);
                        }
                    }
                    Op::Bin(Bin::And, a, b_op) if self.int_bits(self.insts[i as usize].ty) == Some(1) => {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { b_op } else { k_false };
                                demand.record(&mut demands, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { a } else { k_false };
                                demand.record(&mut demands, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        demand.record(&mut demands, a);
                        demand.record(&mut demands, b_op);
                    }
                    Op::Bin(Bin::Or, a, b_op) if self.int_bits(self.insts[i as usize].ty) == Some(1) => {
                        if let Demand::When(gs) = demand {
                            if let Some(av) = self.guards_imply(&gs, a, 4) {
                                let chosen = if av { k_true } else { b_op };
                                demand.record(&mut demands, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                            if let Some(bv) = self.guards_imply(&gs, b_op, 4) {
                                let chosen = if bv { k_true } else { a };
                                demand.record(&mut demands, chosen);
                                repl[i as usize] = Some(chosen);
                                changed = true;
                                continue;
                            }
                        }
                        demand.record(&mut demands, a);
                        demand.record(&mut demands, b_op);
                    }
                    _ => {
                        let operands = if self.propagates_demand(op) { demand } else { Demand::Always };
                        for_each_operand(op, |v| operands.record(&mut demands, v));
                    }
                }
            }
            if !phi_always[b] {
                for &p in &self.blocks[b].phis {
                    let d = demands[p as usize];
                    if d == Demand::Unused {
                        continue;
                    }
                    let phi_d = match d {
                        Demand::When(gs) => {
                            let mut kept = GuardSet::empty();
                            for &(g, h) in gs.slice() {
                                let dom_ok = match g {
                                    V::Inst(gi) => {
                                        let gb = def_block[gi as usize];
                                        gb != usize::MAX && gb != b && dominates(&tree.idom, gb, b)
                                    }
                                    _ => true,
                                };
                                if dom_ok {
                                    kept.push(g, h);
                                }
                            }
                            if kept.len > 0 { Demand::When(kept) } else { Demand::Always }
                        }
                        other => other,
                    };
                    for_each_operand(&self.insts[p as usize].op, |v| phi_d.record(&mut demands, v));
                }
            }
        }
        if changed {
            for blk in &mut self.blocks {
                blk.body.retain(|&i| repl[i as usize].is_none());
            }
            self.apply_repl(&repl);
        }
        changed
    }

    /// Connected `i32` phis and selects that only receive float bits and whose
    /// external uses only bitcast back to `f32` are retyped to `f32` directly.
    pub(super) fn retype_float_joins(&mut self) -> bool {
        if self.blocks.is_empty() || !bitcode_passes_enabled() {
            return false;
        }
        let (float, i32t) = (self.float(), self.int(32));
        let joins: Vec<u32> = self
            .blocks
            .iter()
            .flat_map(|b| b.phis.iter().chain(&b.body).copied())
            .filter(|&i| {
                let inst = &self.insts[i as usize];
                inst.ty == i32t && matches!(inst.op, Op::Phi(_) | Op::Select(..))
            })
            .collect();
        if joins.is_empty() {
            return false;
        }
        let mut index = vec![None; self.insts.len()];
        for (n, &i) in joins.iter().enumerate() {
            index[i as usize] = Some(n);
        }
        let join_index = |v: V| match v {
            V::Inst(i) => index[i as usize],
            _ => None,
        };
        let mut neighbors = vec![Vec::new(); joins.len()];
        let mut blocked = vec![false; joins.len()];
        for (n, &i) in joins.iter().enumerate() {
            let mut input = |v| {
                if let Some(m) = join_index(v) {
                    if n != m {
                        neighbors[n].push(m);
                        neighbors[m].push(n);
                    }
                } else if !matches!(v, V::Const(_))
                    && !matches!(self.op_of(v), Some(&Op::Cast(Cast::Bitcast, f)) if self.type_of(f) == float)
                {
                    blocked[n] = true;
                }
            };
            match &self.insts[i as usize].op {
                Op::Phi(incoming) => incoming.iter().for_each(|&(v, _)| input(v)),
                &Op::Select(_, a, b) => {
                    input(a);
                    input(b);
                }
                _ => unreachable!(),
            }
        }
        let mut casts = Vec::new();
        let mut block_use = |v| {
            if let Some(n) = join_index(v) {
                blocked[n] = true;
            }
        };
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                if let Op::Cast(Cast::Bitcast, v) = inst.op
                    && inst.ty == float
                    && let Some(n) = join_index(v)
                {
                    casts.push((i, n));
                } else if index[i as usize].is_none() {
                    for_each_operand(&inst.op, &mut block_use);
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, v) = *md {
                block_use(v);
            }
        }
        let mut seen = vec![false; joins.len()];
        let mut convert = vec![false; joins.len()];
        let mut repl = vec![None; self.insts.len()];
        for (cast, n) in casts {
            if !seen[n] {
                let mut component = vec![n];
                seen[n] = true;
                let mut cursor = 0;
                while let Some(&m) = component.get(cursor) {
                    cursor += 1;
                    for &next in &neighbors[m] {
                        if !seen[next] {
                            seen[next] = true;
                            component.push(next);
                        }
                    }
                }
                if component.iter().all(|&m| !blocked[m]) {
                    for m in component {
                        convert[m] = true;
                    }
                }
            }
            if convert[n] {
                repl[cast as usize] = Some(V::Inst(joins[n]));
            }
        }
        for (n, &i) in joins.iter().enumerate() {
            if !convert[n] {
                continue;
            }
            let mut op = self.insts[i as usize].op.clone();
            let mut conv_in = |v: V| -> V {
                if join_index(v).is_some() {
                    v
                } else if self.undef_value(v) {
                    self.undef(float)
                } else {
                    self.fold_bitcast_to_float(v, float).expect("proved float bits")
                }
            };
            match &mut op {
                Op::Phi(incoming) => {
                    for (v, _) in incoming.iter_mut() {
                        *v = conv_in(*v);
                    }
                }
                Op::Select(_, a, b) => {
                    *a = conv_in(*a);
                    *b = conv_in(*b);
                }
                _ => unreachable!(),
            }
            self.insts[i as usize] = Inst { ty: float, op };
        }
        if repl.iter().all(Option::is_none) {
            return false;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.apply_repl(&repl);
        true
    }

    /// Monotone whole-function unsigned 32-bit upper-bound lattice.
    fn u32_upper_bounds(&self) -> Vec<u32> {
        let mut hi = vec![u32::MAX; self.insts.len()];
        if self.blocks.is_empty() {
            return hi;
        }
        let tree = self.dominator_tree();
        for _ in 0..8 {
            let mut changed = false;
            for &b in &tree.order {
                for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    let inst = &self.insts[i as usize];
                    let Some(bits @ 1..=32) = self.int_bits(inst.ty) else {
                        continue;
                    };
                    let ty_max = if bits == 32 { u32::MAX } else { (1u32 << bits) - 1 };
                    let at = |v: V| bound_of(self, v, &hi);
                    let shift = |v: V| self.int_k(v).map(|(_, k)| k).filter(|&k| k < u64::from(bits));
                    let next = match &inst.op {
                        &Op::Bin(Bin::And, a, b) => at(a).min(at(b)),
                        &Op::Bin(Bin::Or | Bin::Xor, a, b) => {
                            let up = |x: u32| u32::MAX.checked_shr(x.leading_zeros()).unwrap_or(0);
                            up(at(a)) | up(at(b))
                        }
                        &Op::Bin(Bin::LShr, a, b) => shift(b).map_or(ty_max, |s| at(a) >> s),
                        &Op::Bin(Bin::Shl, a, b) => shift(b).map_or(ty_max, |s| {
                            let x = at(a);
                            if x <= ty_max >> s { x << s } else { ty_max }
                        }),
                        &Op::Bin(Bin::Add, a, b) => at(a).checked_add(at(b)).unwrap_or(ty_max),
                        &Op::Bin(Bin::Mul, a, b) => at(a).checked_mul(at(b)).unwrap_or(ty_max),
                        &Op::Bin(Bin::UDiv, a, b) => match self.int_k(b) {
                            Some((_, d)) if d > 0 && d <= u64::from(u32::MAX) => at(a) / d as u32,
                            _ => ty_max,
                        },
                        &Op::Bin(Bin::URem, a, b) => match self.int_k(b) {
                            Some((_, d)) if d > 0 && d <= u64::from(u32::MAX) => at(a).min(d as u32 - 1),
                            _ => ty_max,
                        },
                        &Op::Cast(Cast::ZExt, x) => {
                            let from = self
                                .int_bits(self.type_of(x))
                                .filter(|&w| w < 32)
                                .map_or(u32::MAX, |w| (1u32 << w) - 1);
                            at(x).min(from)
                        }
                        &Op::Cast(Cast::Trunc, x) => at(x),
                        &Op::Select(_, a, b) => at(a).max(at(b)),
                        Op::Phi(incoming) if !incoming.is_empty() => {
                            incoming.iter().map(|&(x, _)| at(x)).max().unwrap_or(ty_max)
                        }
                        Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => {
                            let code = args.first().and_then(|&a| self.int_k(a)).map(|(_, c)| c);
                            match (code, args.len()) {
                                (Some(111), 1) => MAX_WAVE_LANES - 1,
                                (Some(112), 1) => MAX_WAVE_LANES,
                                (Some(40), 3) => at(args[1]).min(at(args[2])),
                                (Some(39), 3) => at(args[1]).max(at(args[2])),
                                (Some(52), 4) => match self.int_k(args[1]).map(|(_, w)| w & 31) {
                                    Some(w) => (1u32 << w) - 1,
                                    None => ty_max,
                                },
                                (Some(130), 2) => 0xFFFF,
                                _ => ty_max,
                            }
                        }
                        _ => ty_max,
                    }
                    .min(ty_max);
                    if next < hi[i as usize] {
                        hi[i as usize] = next;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        hi
    }

    /// Removes `UMin(x, K)` clamps where the whole-function upper-bound lattice
    /// or known-bits analysis proves `x <= K`.
    pub(super) fn strip_redundant_u32_clamps(&mut self) -> bool {
        if self.blocks.is_empty() || !bitcode_passes_enabled() {
            return false;
        }
        let hi = self.u32_upper_bounds();
        let reached = self.reached();
        let mut repl = vec![None; self.insts.len()];
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                let inst = &self.insts[i as usize];
                if self.int_bits(inst.ty) != Some(32) {
                    continue;
                }
                if let Some((x, limit)) = self.umin_limit(&inst.op)
                    && self.int_bits(self.type_of(x)) == Some(32)
                    && (u64::from(bound_of(self, x, &hi)) <= limit || self.known_max(x, 32) <= limit)
                {
                    repl[i as usize] = Some(x);
                }
            }
        }
        if repl.iter().all(Option::is_none) {
            return false;
        }
        for blk in &mut self.blocks {
            blk.body.retain(|&i| repl[i as usize].is_none());
        }
        self.apply_repl(&repl);
        true
    }
}
