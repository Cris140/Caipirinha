//! Clean-up of a finished module before it is written: the lowering emits
//! one instruction after another as the console code names them, and
//! nothing stands between it and the driver's compiler. Every pass here is
//! exact: the module computes the same values and has the same effects for
//! every input.
//!
//! - [`DEAD`]: instructions without an effect whose result nothing reads
//!   are left out (the lowering computes every dword of every register a
//!   console instruction writes; a guarded write reads the register's old
//!   value whether anything reads the new one or not).
//! - [`FOLD`]: integer arithmetic on constants is done here, and identities
//!   (`x + 0`, `x & -1`, a select between a value and itself, a cast there
//!   and back, a join of one value, an unsigned minimum or maximum of a
//!   value and itself, with 0 or with all ones) give their operand. Float
//!   arithmetic is left alone: `x + 0.0` and `x * 1.0` are not `x` for
//!   every `x`.
//! - [`REUSE`]: an instruction without an effect whose operands are those
//!   of an earlier one that every path to it has run gives that one's
//!   result (a descriptor handle made again in each block, an index clamped
//!   again, a register read as a float again).
//! - [`FACTS`]: in the blocks only one side of a branch leads to, the
//!   branch's condition is that side's constant, and so is what the
//!   condition was made of (both terms of an `and` that held, the opposite
//!   comparison). The lowering branches on a lane's condition and then
//!   guards each instruction behind the branch with the same condition.
//! - [`LOADS`]: within a block, a read of the same place as an earlier read
//!   gives that one's result while no store, atomic, barrier or other call
//!   with an effect stands between them (another thread's unsynchronised
//!   store may fall between any two reads or before both: the title's code
//!   cannot tell which).
//! - [`FIXED`]: a read of a buffer the program cannot change gives the
//!   result of the same read in a block above it (one every path to it has
//!   run), as a value without an effect does: in a program that stores to
//!   no buffer, every buffer read; in any program, the reads of the host's
//!   own tables (the lists of view slots, the views' shifts and strides).
//!   The handles and bounds made from a slot so read are then one value
//!   for [`REUSE`]. A read whose first place is inside a branch or a loop
//!   stays there. Not by the view's kind alone: a program can hold a
//!   writable view of memory its read-only views lie in (one of the whole
//!   graphics heap, where its constants are).
//! - [`COALESCE`]: within a block, one-dword raw reads
//!   (`rawBufferLoad.f32`, mask 1, alignment 4) of 2 to 4 dwords in a row
//!   of one view become one read of those dwords (mask 3, 7 or 15), while
//!   no store, atomic, barrier or other call with an effect stands between
//!   them. Only where the offsets are one sum of the same values and
//!   constants 4 apart that is proven not to wrap past 2^32 (nor past the
//!   2 GiB clamp `shader::Shader::op` puts on an offset), so each dword is
//!   read at the byte it was read at before; a raw read is bounded by the
//!   view one dword at a time (D3D11.3 `ld_raw`: a dword out of bounds
//!   reads 0, the others read their bytes), as the separate reads were.
//! - [`HOIST`] is not a pass of this module: after them, `bitcode::hoist`
//!   moves a mesh program's group-common work out of its pass loop.
//!
//! Which passes run is `emit::shader_opt()` (`CAIPI_SHADER_OPT`), part of
//! the translation and so of the shader cache's key.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};

mod bitcode_passes;

use super::{
    Attr, Bin, Cast, Const, Func, FxHashMap, FxHasher, Inst, MdDef, Module, Op, Term, Ty, TypeDef,
    V, for_each_operand, pred, successors,
};
use crate::emit::shader::{
    CONSTANTS_REACH, ROOT_CBV_SPACE, SHIFT_STRUCTURE, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_TABLES, USER_DATA_SPACE,
};
use crate::emit::shader::{MAX_DIRECT_SLOTS, SLOT_DIRECT_BASE};

/// Dead-code elimination.
pub const DEAD: u32 = 1;
/// Constants folded, identities removed.
pub const FOLD: u32 = 2;
/// One instruction for one value.
pub const REUSE: u32 = 4;
/// What a branch taken says about its condition.
pub const FACTS: u32 = 8;
/// One read for one place within a block, while nothing is stored.
pub const LOADS: u32 = 16;
/// One read for one place of a buffer the program cannot change, over the
/// blocks above it.
pub const FIXED: u32 = 64;
/// Not a pass over the module: the lowering of a first-lane read in a
/// wave64 program run as two host waves skips the exchange that asks which
/// half has a lane where every lane is in EXEC (`lower.rs`,
/// `v_readfirstlane_b32`).
pub const FIRST: u32 = 32;
/// Intra-block Wave32 dead / redundant `dx.op.barrier` elimination
/// (`CAIPI_W32_BARRIER_OPT`): drops covered adjacent barriers, read-after-read
/// TGSM-only `barrier(9)` between LDS loads, and dead trailing TGSM-only
/// `barrier(9)` before `Term::Ret`.
pub const BARRIERS: u32 = 128;
/// With [`BARRIERS`], its old form (`CAIPI_W32_BARRIER_SAFE=0`): a read crosses a barrier on the
/// handle's `annotateHandle` 0x1000 bit alone, and an output or buffer store after a trailing
/// group sync leaves it dead. Without it, the pass as it is now: only the
/// `fixed_read` proof, and such a store keeps the sync. Not in [`ALL`]: only `shader.rs` adds it.
pub const BARRIERS_OLD: u32 = 1 << 22;
/// Neighbouring one-dword raw reads of a view within a block as one read.
pub const COALESCE: u32 = 256;
/// After the passes over the module, in a mesh program run in passes of a
/// smaller host group (`lower.rs`, `mesh_group_of`): the work every thread of
/// the group does alike moves out of the pass loop (`bitcode::hoist`). Not in [`ALL`]:
/// `CAIPI_MESH_HOIST` turns it on (`shader.rs`), as `CAIPI_W32_BARRIER_OPT` does
/// [`BARRIERS`]. It may make reads the console makes later, or once where
/// the console made one in every pass.
pub const HOIST: u32 = 512;
/// Invariant uniform heap handles (`dx.op.createHandleFromHeap`), their
/// `dx.op.annotateHandle`, and the pure non-trapping instructions their index
/// is made from, hoisted out of natural loops and to common dominators
/// (opt-in via `CAIPI_HANDLE_HOIST=1`, not in [`ALL`]).
pub const HANDLE_HOIST: u32 = 1024;
/// Natural-loop DXIL loop-invariant code motion (opt-in via `CAIPI_LICM=1`, not in
/// [`ALL`]).
pub const LICM: u32 = 2048;
/// The passes over the module.
pub const MODULE: u32 = DEAD | FOLD | REUSE | FACTS | LOADS | FIXED | COALESCE;
/// Every pass.
pub const ALL: u32 = MODULE | FIRST;

/// What the instructions a module writes use, of the features a shader
/// declares by flag (the validator's "flags must match usage").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Usage {
    /// A wave or quad operation.
    pub wave_ops: bool,
    /// A 64-bit integer, as a result or an operand.
    pub int64: bool,
    /// A native 16-bit value (`half` or `i16`), as a result or an operand.
    pub native_low_precision: bool,
    /// A typed load of several components from a UAV.
    pub typed_uav_loads: bool,
    /// A handle from the view heap.
    pub heap_views: bool,
    /// A handle from the sampler heap.
    pub heap_samplers: bool,
    /// A 64-bit atomic.
    pub atomic64: bool,
}

const EMPTY_SLOT: u32 = u32::MAX;

/// Result of looking up (and inserting on miss) an instruction in [`InstSet`].
#[derive(Debug)]
enum Lookup {
    /// Identical earlier instruction already present in the set.
    Hit(V),
    /// Newly inserted with this hash (pass `(hash, inst_idx)` to [`InstSet::remove`]).
    Inserted(u64),
    /// Instruction kind is not value-numbered (Phi, Store, AtomicRmw, CmpXchg).
    Unkeyable,
}

/// Open-addressed hash set of instruction indices (`u32`) keyed by structural
/// value-numbering equality over `insts` and `types`, with backward-shift
/// deletion (zero tombstones, zero `Key`/`Vec<V>` heap allocations).
#[derive(Default)]
struct InstSet {
    slots: Vec<(u64, u32)>,
    len: usize,
}

#[inline]
fn inst_key_hash(insts: &[Inst], types: &[TypeDef], i: u32, commute_float: bool) -> Option<u64> {
    let inst = &insts[i as usize];
    let mut h = FxHasher::default();
    match &inst.op {
        Op::Bin(op, a, b) => {
            // Integer sums, products and bit operations whichever way round;
            // float ones only when fast-math permits ignoring NaN operand order.
            let commutes = match types[inst.ty.0 as usize] {
                TypeDef::Int(_) => matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor),
                TypeDef::Float | TypeDef::Half if commute_float => matches!(op, Bin::Add | Bin::Mul),
                _ => false,
            };
            let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
            h.add(0);
            h.add(u64::from(*op as u8));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Cast(op, v) => {
            h.add(1);
            h.add(u64::from(*op as u8));
            h.add(u64::from(inst.ty.0));
            v.hash(&mut h);
        }
        Op::Cmp(p, a, b) => {
            h.add(2);
            h.add(u64::from(*p));
            a.hash(&mut h);
            b.hash(&mut h);
        }
        Op::Select(c, t, f) => {
            h.add(3);
            c.hash(&mut h);
            t.hash(&mut h);
            f.hash(&mut h);
        }
        Op::Extract(a, n) => {
            h.add(4);
            a.hash(&mut h);
            h.add(u64::from(*n));
        }
        Op::Call(f, args) => {
            h.add(5);
            h.add(u64::from(*f));
            h.add(args.len() as u64);
            for a in args {
                a.hash(&mut h);
            }
        }
        Op::Gep(ty, p, idx) => {
            h.add(6);
            h.add(u64::from(ty.0));
            p.hash(&mut h);
            h.add(idx.len() as u64);
            for x in idx {
                x.hash(&mut h);
            }
        }
        Op::Load(p) => {
            h.add(7);
            p.hash(&mut h);
        }
        _ => return None,
    }
    Some(h.finish())
}

#[inline]
fn inst_key_eq(insts: &[Inst], types: &[TypeDef], a_idx: u32, b_idx: u32, commute_float: bool) -> bool {
    let ia = &insts[a_idx as usize];
    let ib = &insts[b_idx as usize];
    match (&ia.op, &ib.op) {
        (Op::Bin(op1, x1, y1), Op::Bin(op2, x2, y2)) => {
            if op1 != op2 {
                return false;
            }
            let c1 = match types[ia.ty.0 as usize] {
                TypeDef::Int(_) => matches!(op1, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor),
                TypeDef::Float | TypeDef::Half if commute_float => matches!(op1, Bin::Add | Bin::Mul),
                _ => false,
            };
            let c2 = match types[ib.ty.0 as usize] {
                TypeDef::Int(_) => matches!(op2, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor),
                TypeDef::Float | TypeDef::Half if commute_float => matches!(op2, Bin::Add | Bin::Mul),
                _ => false,
            };
            let (x1, y1) = if c1 && y1 < x1 { (*y1, *x1) } else { (*x1, *y1) };
            let (x2, y2) = if c2 && y2 < x2 { (*y2, *x2) } else { (*x2, *y2) };
            x1 == x2 && y1 == y2
        }
        (Op::Cast(op1, v1), Op::Cast(op2, v2)) => op1 == op2 && ia.ty == ib.ty && v1 == v2,
        (Op::Cmp(p1, x1, y1), Op::Cmp(p2, x2, y2)) => p1 == p2 && x1 == x2 && y1 == y2,
        (Op::Select(c1, t1, f1), Op::Select(c2, t2, f2)) => c1 == c2 && t1 == t2 && f1 == f2,
        (Op::Extract(x1, n1), Op::Extract(x2, n2)) => x1 == x2 && n1 == n2,
        (Op::Call(f1, args1), Op::Call(f2, args2)) => f1 == f2 && args1 == args2,
        (Op::Gep(ty1, p1, idx1), Op::Gep(ty2, p2, idx2)) => {
            ty1 == ty2 && p1 == p2 && idx1 == idx2
        }
        (Op::Load(p1), Op::Load(p2)) => p1 == p2,
        _ => false,
    }
}

impl InstSet {
    fn grow(&mut self) {
        let new_cap = (self.slots.len() * 2).max(16);
        let mask = new_cap - 1;
        let mut next = vec![(0u64, EMPTY_SLOT); new_cap];
        for &(h, cur) in &self.slots {
            if cur == EMPTY_SLOT {
                continue;
            }
            let mut idx = (h as usize) & mask;
            while next[idx].1 != EMPTY_SLOT {
                idx = (idx + 1) & mask;
            }
            next[idx] = (h, cur);
        }
        self.slots = next;
    }

    fn get_or_insert(&mut self, insts: &[Inst], types: &[TypeDef], i: u32, commute_float: bool) -> Lookup {
        let Some(hash) = inst_key_hash(insts, types, i, commute_float) else {
            return Lookup::Unkeyable;
        };
        if !self.slots.is_empty() {
            let mask = self.slots.len() - 1;
            let mut idx = (hash as usize) & mask;
            loop {
                let (h, cur) = self.slots[idx];
                if cur == EMPTY_SLOT {
                    if (self.len + 1) * 10 < self.slots.len() * 7 {
                        self.slots[idx] = (hash, i);
                        self.len += 1;
                        return Lookup::Inserted(hash);
                    }
                    break;
                }
                if h == hash && inst_key_eq(insts, types, cur, i, commute_float) {
                    return Lookup::Hit(V::Inst(cur));
                }
                idx = (idx + 1) & mask;
            }
        }
        self.grow();
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        while self.slots[idx].1 != EMPTY_SLOT {
            idx = (idx + 1) & mask;
        }
        self.slots[idx] = (hash, i);
        self.len += 1;
        Lookup::Inserted(hash)
    }

    fn remove(&mut self, hash: u64, i: u32) {
        if self.slots.is_empty() {
            return;
        }
        let mask = self.slots.len() - 1;
        let mut idx = (hash as usize) & mask;
        loop {
            let cur = self.slots[idx].1;
            debug_assert_ne!(cur, EMPTY_SLOT, "InstSet::remove of absent entry");
            if cur == EMPTY_SLOT {
                return;
            }
            if cur == i {
                break;
            }
            idx = (idx + 1) & mask;
        }
        let mut hole = idx;
        let mut next = (hole + 1) & mask;
        loop {
            let (h, cur) = self.slots[next];
            if cur == EMPTY_SLOT {
                break;
            }
            let ideal = (h as usize) & mask;
            let dist_hole = hole.wrapping_sub(ideal) & mask;
            let dist_next = next.wrapping_sub(ideal) & mask;
            if dist_hole < dist_next {
                self.slots[hole] = (h, cur);
                hole = next;
            }
            next = (next + 1) & mask;
        }
        self.slots[hole] = (0, EMPTY_SLOT);
        self.len -= 1;
    }

    #[inline]
    fn clear(&mut self) {
        if self.len > 0 {
            self.slots.fill((0, EMPTY_SLOT));
            self.len = 0;
        }
    }
}

/// Precomputed per-function flags for [`Module::merge`]'s [`FIXED`] pass so
/// instruction loops compare integer IDs instead of matching `dx.op.` strings.
struct FixedFuncs {
    buf_load: Vec<bool>,
    annotate: Option<u32>,
    binding: Option<u32>,
}

/// Precomputed per-function category for [`Module::usage`].
#[derive(Clone, Copy)]
enum UsageCall {
    Other,
    Wave,
    Heap,
    Atomic64,
    TypedLoad,
}

/// The blocks reached from the entry, each after the blocks that dominate
/// it, and each block's children in the dominator tree.
struct Tree {
    order: Vec<usize>,
    children: Vec<Vec<usize>>,
    /// Per block: the reached blocks that branch to it, once per edge.
    preds: Vec<Vec<usize>>,
    /// Per block: its immediate dominator (the entry's own; `usize::MAX`
    /// for a block not reached).
    idom: Vec<usize>,
}

/// Whether block `a` dominates block `b` (both reached; see [`Tree::idom`]).
fn dominates(idom: &[usize], a: usize, b: usize) -> bool {
    if a >= idom.len() || b >= idom.len() || idom[a] == usize::MAX || idom[b] == usize::MAX {
        return false;
    }
    let mut cur = b;
    loop {
        if cur == a {
            return true;
        }
        if cur == 0 {
            return false;
        }
        cur = idom[cur];
    }
}

/// [`HANDLE_HOIST`]: the shape of a handle and of the instructions its index is
/// made from, so that copies in different blocks compare equal. A value
/// [`Module::hoistable_index`] does not look through stays itself
/// ([`HandleSig::Inst`]).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum HandleSig {
    Global(u32),
    Func(u32),
    Int(u32, u64),
    Const(u32),
    Inst(u32),
    Bin(u8, Ty, Box<HandleSig>, Box<HandleSig>),
    Cast(u8, Ty, Box<HandleSig>),
    Extract(Box<HandleSig>, u32),
    Call(u32, Vec<HandleSig>),
}

impl HandleSig {
    fn nodes(&self) -> usize {
        match self {
            Self::Bin(_, _, a, b) => 1 + a.nodes() + b.nodes(),
            Self::Cast(_, _, a) | Self::Extract(a, _) => 1 + a.nodes(),
            Self::Call(_, args) => 1 + args.iter().map(Self::nodes).sum::<usize>(),
            _ => 1,
        }
    }
}

/// A natural loop: its header and the blocks that reach a back edge to it
/// without passing it.
struct NaturalLoop {
    header: usize,
    in_loop: Vec<bool>,
    size: usize,
}

/// [`LICM`]: the cheap instructions (neither calls nor loads) moved out of
/// one loop at most: each holds a register for the whole loop.
const LICM_CHEAP: usize = 32;

/// [`LICM`]: whether a call with an effect may end the lane's run, so that
/// what follows it is not run on every entry into its loop: a discard, and
/// any call but a barrier, an output or a store to a resource.
fn may_end_lane(f: &Func) -> bool {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    !(name == "barrier"
        || name.starts_with("storeOutput")
        || name.starts_with("storeVertexOutput")
        || name.starts_with("storePrimitiveOutput")
        || matches!(name, "emitIndices" | "setMeshOutputCounts" | "emitStream" | "cutStream")
        || name.starts_with("bufferStore")
        || name.starts_with("rawBufferStore")
        || name.starts_with("textureStore")
        || name.starts_with("atomicBinOp")
        || name.starts_with("atomicCompareExchange"))
}

/// The comparison that holds exactly when `p` does not (floats 0-15,
/// integers 32-41).
fn opposite(p: u8) -> u8 {
    match p {
        0..=15 => 15 - p,
        pred::EQ => pred::NE,
        pred::NE => pred::EQ,
        pred::IUGT => pred::IULE,
        pred::IULE => pred::IUGT,
        pred::IUGE => pred::IULT,
        pred::IULT => pred::IUGE,
        pred::SGT => pred::SLE,
        pred::SLE => pred::SGT,
        pred::SGE => pred::SLT,
        _ => pred::SGE,
    }
}

/// What holds in the block being walked: values that are a known bit there
/// (direct-indexed by instruction ID: `0 = unknown, 1 = false, 2 = true`), and
/// comparisons (by their operands) with a known outcome, backed by flat undo
/// stacks to avoid per-block heap allocations during the dominator-tree walk.
struct Facts {
    bits: Vec<u8>,
    bits_undo: Vec<u32>,
    compares: FxHashMap<(u8, V, V), bool>,
    compares_undo: Vec<(u8, V, V)>,
}

impl Facts {
    fn new(num_insts: usize) -> Self {
        Self {
            bits: vec![0; num_insts],
            bits_undo: Vec::new(),
            compares: FxHashMap::default(),
            compares_undo: Vec::new(),
        }
    }
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { !0 } else { (1 << bits) - 1 }
}

const KNOWN_DEPTH: u32 = 6;

fn known_bits_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        !matches!(
            std::env::var("CAIPI_W11C_DXIL_OPT")
                .ok()
                .as_deref()
                .map(str::trim),
            Some("0" | "off" | "OFF" | "false" | "FALSE" | "no" | "NO")
        )
    })
}

/// Bits of an integer value known to be zero and known to be one in every lane
/// (never both).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct KnownBits {
    zero: u64,
    one: u64,
}

impl KnownBits {
    const UNKNOWN: Self = Self { zero: 0, one: 0 };

    fn constant(k: u64, all: u64) -> Self {
        Self { zero: !k & all, one: k & all }
    }

    fn intersect(self, other: Self) -> Self {
        Self {
            zero: self.zero & other.zero,
            one: self.one & other.one,
        }
    }

    fn value(self, all: u64) -> Option<u64> {
        ((self.zero | self.one) & all == all).then_some(self.one & all)
    }

    fn leading_zeros(self, bits: u32) -> u32 {
        let mut n = 0;
        while n < bits && self.zero & (1 << (bits - 1 - n)) != 0 {
            n += 1;
        }
        n
    }

    fn trailing_zeros(self, bits: u32) -> u32 {
        (self.zero | !mask(bits)).trailing_ones().min(bits)
    }

    fn known_low(self, bits: u32) -> u32 {
        (self.zero | self.one | !mask(bits)).trailing_ones().min(bits)
    }

    fn add_carry(x: Self, y: Self, carry_zero: bool, carry_one: bool, all: u64) -> Self {
        let sum_zero = ((!x.zero & all) + (!y.zero & all) + u64::from(!carry_zero)) & all;
        let sum_one = (x.one + y.one + u64::from(carry_one)) & all;
        let carry_known_zero = !(sum_zero ^ x.zero ^ y.zero);
        let carry_known_one = sum_one ^ x.one ^ y.one;
        let known =
            (x.zero | x.one) & (y.zero | y.one) & (carry_known_zero | carry_known_one) & all;
        Self {
            zero: !sum_zero & known,
            one: sum_one & known,
        }
    }

    fn high_zeros(lead: u32, bits: u32) -> Self {
        Self {
            zero: !mask(bits - lead.min(bits)) & mask(bits),
            one: 0,
        }
    }

    fn mul(x: Self, y: Self, bits: u32) -> Self {
        let tz = (x.trailing_zeros(bits) + y.trailing_zeros(bits)).min(bits);
        let n = x.known_low(bits).min(y.known_low(bits));
        let low = x.one.wrapping_mul(y.one) & mask(n);
        Self {
            zero: mask(tz) | (!low & mask(n)),
            one: low,
        }
    }

    fn ashr(x: Self, s: u32, bits: u32) -> Self {
        let (all, sign) = (mask(bits), 1u64 << (bits - 1));
        let high = !(all >> s) & all;
        let fill = |k: u64| if k & sign != 0 { high } else { 0 };
        Self {
            zero: ((x.zero & all) >> s) | fill(x.zero),
            one: ((x.one & all) >> s) | fill(x.one),
        }
    }

    fn ubfe(x: Self, width: u32, offset: u32) -> Self {
        let taken = mask(width.min(32 - offset));
        Self {
            zero: ((x.zero >> offset) & taken) | (!taken & mask(32)),
            one: (x.one >> offset) & taken,
        }
    }

    fn decide_cmp(p: u8, x: Self, y: Self, bits: u32) -> Option<bool> {
        let all = mask(bits);
        let (x_min, x_max, y_min, y_max) = (x.one & all, !x.zero & all, y.one & all, !y.zero & all);
        let unsigned = |p: u8| match p {
            pred::IULT if x_max < y_min => Some(true),
            pred::IULT if x_min >= y_max => Some(false),
            pred::IULE if x_max <= y_min => Some(true),
            pred::IULE if x_min > y_max => Some(false),
            pred::IUGT if x_min > y_max => Some(true),
            pred::IUGT if x_max <= y_min => Some(false),
            pred::IUGE if x_min >= y_max => Some(true),
            pred::IUGE if x_max < y_min => Some(false),
            _ => None,
        };
        match p {
            pred::EQ | pred::NE => {
                let differ = (x.zero & y.one) | (x.one & y.zero) != 0;
                let both = x.value(all).zip(y.value(all));
                let equal = if differ { Some(false) } else { both.map(|(u, v)| u == v) };
                equal.map(|e| e == (p == pred::EQ))
            }
            pred::IULT | pred::IULE | pred::IUGT | pred::IUGE => unsigned(p),
            pred::SLT | pred::SLE | pred::SGT | pred::SGE => {
                let sign = 1u64 << (bits - 1);
                let negative = |k: Self| match (k.one & sign != 0, k.zero & sign != 0) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                };
                let (nx, ny) = (negative(x)?, negative(y)?);
                if nx != ny {
                    let less = nx;
                    return Some(match p {
                        pred::SLT | pred::SLE => less,
                        _ => !less,
                    });
                }
                unsigned(match p {
                    pred::SLT => pred::IULT,
                    pred::SLE => pred::IULE,
                    pred::SGT => pred::IUGT,
                    _ => pred::IUGE,
                })
            }
            _ => None,
        }
    }
}

/// `x` of `bits` bits as a signed number.
fn signed(bits: u32, x: u64) -> i64 {
    if bits < 64 && x >> (bits - 1) & 1 != 0 {
        (x | !mask(bits)) as i64
    } else {
        x as i64
    }
}

/// What `v` stands for after the replacements so far.
fn resolve(repl: &[Option<V>], mut v: V) -> V {
    while let V::Inst(i) = v {
        match repl[i as usize] {
            Some(r) => v = r,
            None => break,
        }
    }
    v
}

/// Replaces every value `op` reads by `f` of it.
fn map_operands(op: &mut Op, mut f: impl FnMut(V) -> V) {
    match op {
        Op::Bin(_, a, b) | Op::Cmp(_, a, b) | Op::Store(a, b) | Op::AtomicRmw(_, a, b) => {
            *a = f(*a);
            *b = f(*b);
        }
        Op::Cast(_, v) | Op::Extract(v, _) | Op::Load(v) => *v = f(*v),
        Op::Select(a, b, c) | Op::CmpXchg(a, b, c) => {
            *a = f(*a);
            *b = f(*b);
            *c = f(*c);
        }
        Op::Call(_, args) => args.iter_mut().for_each(|a| *a = f(*a)),
        Op::Phi(inc) => inc.iter_mut().for_each(|x| x.0 = f(x.0)),
        Op::Gep(_, p, idx) => {
            *p = f(*p);
            idx.iter_mut().for_each(|i| *i = f(*i));
        }
    }
}

/// What a call does besides returning its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Nothing, and the result depends on the arguments alone for the whole
    /// run of the shader (arithmetic, handles, inputs, constant buffers,
    /// resource sizes).
    Pure,
    /// Nothing, but the result depends on memory a store may change
    /// (buffer and texture reads).
    Reads,
    /// Nothing, but the result depends on which lanes run the instruction
    /// (wave and quad operations).
    Lanes,
    /// Stores, atomics, barriers, outputs, discards: always kept.
    Writes,
}

pub(super) fn effect(f: &Func) -> Effect {
    let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
    match f.attr {
        Some(Attr::ReadNone) => Effect::Pure,
        // A shader cannot write a constant buffer or resize a resource.
        Some(Attr::ReadOnly)
            if name.starts_with("cbufferLoadLegacy") || name.starts_with("getDimensions") =>
        {
            Effect::Pure
        }
        Some(Attr::ReadOnly) if name.starts_with("wave") => Effect::Lanes,
        Some(Attr::ReadOnly) => Effect::Reads,
        // Declared with the attribute of calls that have effects, and have
        // none: they read the other lanes' values.
        _ if name.starts_with("wave") || name.starts_with("quad") => Effect::Lanes,
        _ => Effect::Writes,
    }
}

/// Root address space of a pointer operand traced through `Op::Gep` chains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PtrRoot {
    /// Initialized constant table global (immutable).
    ConstGlobal,
    /// Thread-group shared memory global (`space == 3`, LDS/TGSM).
    SharedGlobal,
    /// Any other pointer (conservative).
    Unknown,
}

/// Intra-block `dx.op.barrier(mode)` state machine for [`BARRIERS`]:
/// 1. Adjacent covered barrier: `B1(m1) -> [Effect::Pure*] -> B2(m2)` with
///    `(m2 & m1) == m2` drops `B2`.
/// 2. Read-after-read TGSM-only middle barrier:
///    `B_anchor(m & 9 == 9) -> [>=1 LDS load] -> B_mid(9) -> [>=1 LDS load] -> B_end(m & 9 == 9) | Ret`
///    (with only pure ops, proven read-only SRV loads, or lane ops in between) drops `B_mid`.
/// 3. Dead trailing TGSM-only barrier before `Term::Ret`:
///    `B_tail(mode)` with `(mode & 1) != 0 && (mode & !(1 | 8)) == 0` (explicitly
///    excluding UAV/device fence bits `2 | 4` and fence-only `mode == 8`) followed
///    only by pure ops / const-table loads / proven read-only SRV reads and ending in
///    `Term::Ret` drops `B_tail`. A non-LDS sink store keeps it
///    (SyncThreadGroup orders that store against another wave's access, even in a
///    predecessor block); only an anchored tail (`TailBeforeRet`) may precede such stores.
///    [`BARRIERS_OLD`] (`old`): the sink stores do not keep it.
#[derive(Default)]
struct BarrierState {
    adj: Option<u64>,
    rar: RarState,
    dead_tail: Option<usize>,
    /// [`BARRIERS_OLD`]: the form before the sink-store and `fixed_read` fixes.
    old: bool,
}

#[derive(Default, Clone, Copy)]
enum RarState {
    #[default]
    None,
    AfterAnchor {
        anchor_mode: u64,
        saw_lds_load: bool,
    },
    AfterMid {
        anchor_mode: u64,
        mid_mode: u64,
        mid_pos: usize,
        saw_lds_load: bool,
    },
    TailBeforeRet {
        mid_pos: usize,
    },
}

impl BarrierState {
    fn reset(&mut self) {
        self.adj = None;
        self.rar = RarState::None;
        self.dead_tail = None;
    }

    fn is_group_tgsm_only(mode: u64) -> bool {
        (mode & 1) != 0 && (mode & !(1 | 8)) == 0
    }

    fn on_load(&mut self, root: PtrRoot) {
        self.adj = None;
        match root {
            PtrRoot::ConstGlobal => {}
            PtrRoot::SharedGlobal => {
                self.dead_tail = None;
                match &mut self.rar {
                    RarState::AfterAnchor { saw_lds_load, .. }
                    | RarState::AfterMid { saw_lds_load, .. } => *saw_lds_load = true,
                    RarState::TailBeforeRet { .. } | RarState::None => {}
                }
            }
            PtrRoot::Unknown => self.reset(),
        }
    }

    fn on_readonly_srv_read(&mut self) {
        self.adj = None;
        self.rar = match self.rar {
            RarState::AfterAnchor { anchor_mode, saw_lds_load } => {
                RarState::AfterAnchor { anchor_mode, saw_lds_load }
            }
            RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
                if mid_mode & (2 | 4) == 0 =>
            {
                RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
            }
            RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
            _ => RarState::None,
        };
    }

    fn on_lanes(&mut self) {
        self.adj = None;
        self.rar = match self.rar {
            RarState::AfterAnchor { anchor_mode, saw_lds_load } => {
                RarState::AfterAnchor { anchor_mode, saw_lds_load }
            }
            RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
                if Self::is_group_tgsm_only(mid_mode) =>
            {
                RarState::AfterMid { anchor_mode, mid_mode, mid_pos, saw_lds_load }
            }
            RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
            _ => RarState::None,
        };
    }

    fn on_non_lds_sink_store(&mut self) {
        self.adj = None;
        if !self.old {
            // SyncThreadGroup can order this store against a different wave's access even
            // in a predecessor block. Only an anchor can cover that: the anchor ordered all
            // earlier writes and only LDS or fixed reads came between it and the second sync.
            self.dead_tail = None;
            self.rar = match self.rar {
                RarState::AfterMid { mid_mode, mid_pos, .. } if Self::is_group_tgsm_only(mid_mode) => {
                    RarState::TailBeforeRet { mid_pos }
                }
                RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
                _ => RarState::None,
            };
            return;
        }
        self.rar = match self.rar {
            RarState::AfterMid { mid_mode, mid_pos, saw_lds_load: true, .. }
                if Self::is_group_tgsm_only(mid_mode) =>
            {
                RarState::TailBeforeRet { mid_pos }
            }
            RarState::TailBeforeRet { mid_pos } => RarState::TailBeforeRet { mid_pos },
            _ => RarState::None,
        };
    }
}

impl Module {
    /// Runs the clean-up passes named in `passes` ([`ALL`]: every one).
    pub(crate) fn optimise(&mut self, passes: u32) {
        let effects = (passes
            & (FOLD | REUSE | FACTS | LOADS | FIXED | DEAD | BARRIERS | COALESCE | HANDLE_HOIST | LICM)
            != 0)
            .then(|| self.effects());
        let mut dead_clean = false;
        if passes & (FOLD | REUSE | FACTS | LOADS | FIXED | BARRIERS | HANDLE_HOIST | LICM) != 0 {
            let effects = effects.as_deref().expect("effects computed");
            let merging = passes & (FOLD | REUSE | FACTS | LOADS | FIXED | BARRIERS) != 0;
            let mut licm_loops = passes & LICM != 0;
            let mut licm_cheap = FxHashMap::<usize, usize>::default();
            let rounds = if passes & (HANDLE_HOIST | LICM) != 0 { 8 } else { 4 };
            // Values merged in one round can make two joins the same in
            // the next (a loop's registers that only go round), and a
            // branch that goes one way leaves blocks with one way in.
            for _ in 0..rounds {
                // Handles first: the copies lifted to one block are one
                // value for this round's [`REUSE`].
                let mut changed = passes & HANDLE_HOIST != 0 && self.hoist_handles();
                if merging {
                    changed |= self.merge(passes, effects);
                }
                if passes & FOLD != 0 {
                    for _ in 0..2 {
                        if !self.remove_guarded_selects() {
                            break;
                        }
                        changed = true;
                    }
                    if self.strip_redundant_u32_clamps() {
                        changed = true;
                    }
                }
                let mut reached = None;
                if passes & FOLD != 0 {
                    let pruned = self.prune();
                    if pruned && passes & LICM != 0 {
                        licm_loops = true;
                    }
                    changed |= pruned;
                    if changed {
                        dead_clean = false;
                    }
                    if passes & DEAD != 0 && !dead_clean {
                        // Drop dead ALU and unread phis first so dead diamonds
                        // become empty trampolines for `simplify_cfg`.
                        reached = Some(self.drop_dead_insts(effects));
                        dead_clean = true;
                    }
                    let simplified = self.simplify_cfg(reached);
                    if simplified {
                        dead_clean = false;
                    }
                    changed |= simplified;
                } else if changed {
                    dead_clean = false;
                }
                // Moving an instruction leaves what is dead as it was.
                if licm_loops {
                    match self.licm(effects, &mut licm_cheap) {
                        Some(moved) => changed |= moved,
                        None => licm_loops = false,
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        // After the rounds: the reads' offsets are then as simple as the
        // other passes make them. The handles, offsets and reads the merged
        // reads leave are one value again for one more walk.
        if passes & COALESCE != 0 {
            let effects = effects.as_deref().expect("effects computed");
            if self.coalesce_raw_loads(effects) {
                dead_clean = false;
                if passes & (FOLD | REUSE | FACTS | LOADS | FIXED) != 0 {
                    self.merge(passes, effects);
                }
            }
        }
        if passes & DEAD != 0 {
            if passes & FOLD != 0 && self.retype_float_joins() {
                dead_clean = false;
            }
            if crate::emit::discard_once() && self.dedup_discards() {
                dead_clean = false;
            }
            if !dead_clean {
                let effects = effects.as_deref().expect("effects computed");
                self.drop_dead_insts(effects);
            }
            self.drop_unused_functions();
            self.drop_unused_tables();
        }
    }

    /// Per function: what a call of it does.
    pub(super) fn effects(&self) -> Vec<Effect> {
        self.funcs.iter().map(effect).collect()
    }

    /// The blocks reached from the entry.
    pub(super) fn reached(&self) -> Vec<bool> {
        let mut seen = vec![false; self.blocks.len()];
        if self.blocks.is_empty() {
            return seen;
        }
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for &s in successors(self.blocks[b].term).iter() {
                if !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        seen
    }

    fn dominator_tree(&self) -> Tree {
        let n = self.blocks.len();
        let succs = |b: usize| successors(self.blocks[b].term);
        // Reverse postorder, as `write` lays the blocks out.
        let mut seen = vec![false; n];
        let mut post = Vec::new();
        let mut stack = vec![(0usize, 0usize)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, k) = *top;
            top.1 += 1;
            match succs(b).get(k) {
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
        let order = post;
        let mut number = vec![usize::MAX; n];
        for (k, &b) in order.iter().enumerate() {
            number[b] = k;
        }
        let mut preds = vec![Vec::new(); n];
        for &b in &order {
            for &s in succs(b).iter() {
                preds[s].push(b);
            }
        }
        // Immediate dominators (Cooper, Harvey and Kennedy's iteration).
        let mut idom = vec![usize::MAX; n];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &order[1..] {
                let mut new = usize::MAX;
                for &p in &preds[b] {
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    if new == usize::MAX {
                        new = p;
                        continue;
                    }
                    let (mut x, mut y) = (p, new);
                    while x != y {
                        while number[x] > number[y] {
                            x = idom[x];
                        }
                        while number[y] > number[x] {
                            y = idom[y];
                        }
                    }
                    new = x;
                }
                if idom[b] != new {
                    idom[b] = new;
                    changed = true;
                }
            }
        }
        let mut children = vec![Vec::new(); n];
        for &b in &order[1..] {
            children[idom[b]].push(b);
        }
        Tree {
            order,
            children,
            preds,
            idom,
        }
    }

    /// Notes that `v` (an i1) is `holds` in the block being walked, and what
    /// follows from it for the values `v` was made of.
    fn learn(&self, v: V, holds: bool, facts: &mut Facts, depth: u32) {
        let V::Inst(i) = v else { return };
        if facts.bits[i as usize] != 0 {
            return;
        }
        facts.bits[i as usize] = if holds { 2 } else { 1 };
        facts.bits_undo.push(i);
        if depth == 0 {
            return;
        }
        match self.insts[i as usize].op {
            // Both terms of an `and` that holds hold; neither of an `or`
            // that does not.
            Op::Bin(Bin::And, a, b) if holds => {
                self.learn(a, true, facts, depth - 1);
                self.learn(b, true, facts, depth - 1);
            }
            Op::Bin(Bin::Or, a, b) if !holds => {
                self.learn(a, false, facts, depth - 1);
                self.learn(b, false, facts, depth - 1);
            }
            Op::Bin(Bin::Xor, a, b) => {
                let (x, k) = match (self.int_k(a), self.int_k(b)) {
                    (None, Some((1, k))) => (a, k),
                    (Some((1, k)), None) => (b, k),
                    _ => return,
                };
                self.learn(x, holds != (k != 0), facts, depth - 1);
            }
            // The opposite comparison of the same operands.
            Op::Cmp(p, a, b) => {
                let key = (opposite(p), a, b);
                if let std::collections::hash_map::Entry::Vacant(e) = facts.compares.entry(key) {
                    e.insert(!holds);
                    facts.compares_undo.push(key);
                }
            }
            _ => {}
        }
    }

    fn int_bits(&self, ty: Ty) -> Option<u32> {
        match self.types[ty.0 as usize] {
            TypeDef::Int(bits) => Some(bits),
            _ => None,
        }
    }

    /// An integer constant's width and value (the bits of that width).
    pub(crate) fn int_k(&self, v: V) -> Option<(u32, u64)> {
        let V::Const(i) = v else { return None };
        let (ty, Const::Int(x)) = &self.consts[i as usize] else {
            return None;
        };
        let bits = self.int_bits(*ty)?;
        Some((bits, *x as u64 & mask(bits)))
    }

    /// The value of a 32-bit float that is a constant, given as one or as a
    /// bitcast of a 32-bit integer constant.
    pub(crate) fn float_k(&self, v: V) -> Option<f32> {
        let (v, cast) = match v {
            V::Inst(i) => match self.insts.get(i as usize)?.op {
                Op::Cast(Cast::Bitcast, x) => (x, true),
                _ => return None,
            },
            _ => (v, false),
        };
        let V::Const(i) = v else { return None };
        match &self.consts.get(i as usize)?.1 {
            Const::Float(bits) if !cast => Some(f32::from_bits(*bits)),
            Const::Int(_) if cast => {
                let (bits, x) = self.int_k(v)?;
                (bits == 32).then_some(f32::from_bits(x as u32))
            }
            _ => None,
        }
    }

    /// An upper bound of the 32-bit integer `v` taken as unsigned (`u32::MAX` where nothing
    /// tighter is known): from its constants, masks, shifts by constants, sums and products
    /// that cannot wrap, selects, unsigned minima and maxima, and widenings of narrower
    /// integers; and, by what the host writes, from a dword of its table of
    /// view shifts and the offset in the heap view a table list's word names. [`Self::simplify`]
    /// drops an unsigned minimum with a constant at or above it (the buffer offsets
    /// [`super::super::shader::Shader::op`] bounds below 2 GiB) with
    /// [`crate::emit::exact_folds`]; [`COALESCE`] proves with it that the
    /// offsets of the reads it merges do not wrap.
    pub(crate) fn u32_max(&self, v: V, depth: u32) -> u64 {
        const ALL: u64 = u32::MAX as u64;
        if let Some((bits, k)) = self.int_k(v) {
            return if bits == 32 { k } else { ALL };
        }
        let V::Inst(i) = v else { return ALL };
        let Some(depth) = depth.checked_sub(1) else { return ALL };
        let inst = &self.insts[i as usize];
        if self.int_bits(inst.ty) != Some(32) {
            return ALL;
        }
        let of = |x: V| self.u32_max(x, depth);
        // A constant shift amount below the width (a larger one has no defined result).
        let amount = |x: V| self.int_k(x).and_then(|(_, k)| (k < 32).then_some(k));
        match &inst.op {
            Op::Bin(op, a, b) => {
                let (a, b) = (*a, *b);
                match op {
                    Bin::And => of(a).min(of(b)),
                    // No bit above the highest either operand can have.
                    Bin::Or | Bin::Xor => {
                        let m = of(a) | of(b);
                        if m == 0 { 0 } else { ALL >> (m.leading_zeros() - 32) }
                    }
                    Bin::Add => Some(of(a) + of(b)).filter(|&m| m <= ALL).unwrap_or(ALL),
                    Bin::Mul => of(a).checked_mul(of(b)).filter(|&m| m <= ALL).unwrap_or(ALL),
                    Bin::Shl => amount(b)
                        .map(|k| of(a) << k)
                        .filter(|&m| m <= ALL)
                        .unwrap_or(ALL),
                    Bin::LShr => amount(b).map_or(of(a), |k| of(a) >> k),
                    // With the sign bit clear the arithmetic shift is the logical one.
                    Bin::AShr if of(a) <= ALL >> 1 => amount(b).map_or(of(a), |k| of(a) >> k),
                    Bin::UDiv => match self.int_k(b) {
                        Some((_, k)) if k != 0 => of(a) / k,
                        _ => ALL,
                    },
                    Bin::URem => match self.int_k(b) {
                        Some((_, k)) if k != 0 => of(a).min(k - 1),
                        _ => ALL,
                    },
                    _ => ALL,
                }
            }
            // Where the list's word names bytes in the heap view, their offset there: the host
            // names none past `CONSTANTS_REACH` (`caipi-gpu`'s `HostHeap::heap_view` takes a
            // place only inside a view of at most that many bytes).
            Op::Select(c, t, f) if self.heap_offset_select(*c, *t) => CONSTANTS_REACH.max(of(*f)),
            Op::Select(_, t, f) => of(*t).max(of(*f)),
            Op::Cast(Cast::ZExt, x) => match self.int_bits(self.type_of(*x)) {
                Some(bits) if bits < 32 => (1u64 << bits) - 1,
                _ => ALL,
            },
            // A dword of the host's table of view shifts: 0, 4, 8 or 12, or the ray-tracing
            // structure mark (`shader.rs` `SLOT_SHIFTS`; `Lower::shifted` takes the same bound).
            // Not bounded by 12: the mark is larger.
            Op::Cast(Cast::Bitcast, _) if self.host_table_slot(v) == Some(SLOT_SHIFTS) => {
                u64::from(SHIFT_STRUCTURE)
            }
            Op::Call(f, args)
                if self.funcs[*f as usize].name == "dx.op.binary.i32" && args.len() == 3 =>
            {
                match self.int_k(args[0]) {
                    Some((_, 40)) => of(args[1]).min(of(args[2])), // UMin
                    Some((_, 39)) => of(args[1]).max(of(args[2])), // UMax
                    _ => ALL,
                }
            }
            _ => ALL,
        }
    }

    /// If `v` is a dword read from one of the host's own root views of tables
    /// ([`SLOT_TABLES`] or [`SLOT_SHIFTS`] in [`ROOT_CBV_SPACE`], an SRV), that view's slot:
    /// the integer of a component of a raw read through it that the read's mask takes.
    fn host_table_slot(&self, v: V) -> Option<u8> {
        let V::Inst(cast) = v else { return None };
        let Op::Cast(Cast::Bitcast, V::Inst(x)) = self.insts[cast as usize].op else {
            return None;
        };
        let Op::Extract(V::Inst(load), n) = self.insts[x as usize].op else {
            return None;
        };
        let Op::Call(f, args) = &self.insts[load as usize].op else {
            return None;
        };
        if !self.funcs[*f as usize].name.starts_with("dx.op.rawBufferLoad.") || args.len() != 6 {
            return None;
        }
        let (_, mask) = self.int_k(args[4])?;
        if n >= 4 || (mask >> n) & 1 == 0 {
            return None;
        }
        let call = |val: V, want: &str| -> Option<&[V]> {
            let V::Inst(a) = val else { return None };
            let Op::Call(cf, cargs) = &self.insts[a as usize].op else {
                return None;
            };
            (self.funcs[*cf as usize].name == want).then_some(&cargs[..])
        };
        // The handle's binding: (first, last, space, class), class 0 an SRV ([`Self::fixed_read`]).
        let annotated = call(*args.get(1)?, "dx.op.annotateHandle")?;
        let made = call(*annotated.get(1)?, "dx.op.createHandleFromBinding")?;
        let V::Const(bind) = *made.get(1)? else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return None;
        };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        if field(2)? != u64::from(ROOT_CBV_SPACE) || field(3)? != 0 {
            return None;
        }
        let slot = field(0)?;
        [SLOT_SHIFTS, SLOT_TABLES].into_iter().find(|&s| u64::from(s) == slot)
    }

    /// Whether `select(c, t, ..)` takes `t` exactly where `t` is the offset in the heap view
    /// that a table list's word names (`Lower::in_heap`): `c` is `(word >> 31) != 0` and `t`
    /// is `word << 4`, the word read from [`SLOT_TABLES`].
    fn heap_offset_select(&self, c: V, t: V) -> bool {
        let V::Inst(ci) = c else { return false };
        let Op::Cmp(pred::NE, lhs, rhs) = self.insts[ci as usize].op else {
            return false;
        };
        let flag = match (self.int_k(lhs), self.int_k(rhs)) {
            (None, Some((32, 0))) => lhs,
            (Some((32, 0)), None) => rhs,
            _ => return false,
        };
        let V::Inst(fi) = flag else { return false };
        let Op::Bin(Bin::LShr, word, top) = self.insts[fi as usize].op else {
            return false;
        };
        if self.int_k(top) != Some((32, 31)) || self.host_table_slot(word) != Some(SLOT_TABLES) {
            return false;
        }
        let V::Inst(ti) = t else { return false };
        matches!(
            self.insts[ti as usize].op,
            Op::Bin(Bin::Shl, w, four) if w == word && self.int_k(four) == Some((32, 4))
        )
    }

    /// The constant `x` of the integer type `ty`, kept sign-extended as
    /// [`Module::i32`] and [`Module::bool`] keep theirs.
    fn k(&mut self, ty: Ty, bits: u32, x: u64) -> V {
        self.int_const(ty, signed(bits, x & mask(bits)))
    }

    /// The value instruction `i` is known to have without it, if any: a
    /// constant or an earlier value. May instead give `i` simpler operands
    /// (`changed` says so).
    fn simplify(&mut self, i: u32, changed: &mut bool) -> Option<V> {
        let ty = self.insts[i as usize].ty;
        match self.insts[i as usize].op {
            Op::Bin(op, a, b) => {
                // Fast-math float constant folding and algebraic identities (`CAIPI_FAST_MATH`).
                if self.fast_math != 0 {
                    match self.types[ty.0 as usize] {
                        TypeDef::Float => {
                            let fk = |v: V| match v {
                                V::Const(c) => match self.consts[c as usize].1 {
                                    Const::Float(bits) => Some(f32::from_bits(bits)),
                                    _ => None,
                                },
                                _ => None,
                            };
                            let (ka, kb) = (fk(a), fk(b));
                            if let (Some(x), Some(y)) = (ka, kb)
                                && x.is_finite()
                                && y.is_finite()
                            {
                                let r = match op {
                                    Bin::Add => Some(x + y),
                                    Bin::Sub => Some(x - y),
                                    Bin::Mul => Some(x * y),
                                    Bin::SDiv if y != 0.0 => Some(x / y),
                                    _ => None,
                                };
                                if let Some(r) = r
                                    && r.is_finite()
                                {
                                    return Some(self.f32(r.to_bits()));
                                }
                            }
                            let no_nans = self.fast_math & 0x02 != 0;
                            match (op, ka, kb) {
                                (Bin::Add | Bin::Sub, _, Some(y)) if y == 0.0 => return Some(a),
                                (Bin::Add, Some(x), _) if x == 0.0 => return Some(b),
                                (Bin::Mul | Bin::SDiv, _, Some(y)) if y == 1.0 => return Some(a),
                                (Bin::Mul, Some(x), _) if x == 1.0 => return Some(b),
                                (Bin::Mul, _, Some(y)) if no_nans && y == 0.0 => return Some(self.f32(0)),
                                (Bin::Mul, Some(x), _) if no_nans && x == 0.0 => return Some(self.f32(0)),
                                (Bin::Sub, _, _) if no_nans && a == b => return Some(self.f32(0)),
                                (Bin::SDiv, _, Some(y))
                                    if self.fast_math & 0x10 != 0 && y.is_finite() && y != 0.0 =>
                                {
                                    let inv = 1.0f32 / y;
                                    if inv.is_normal() {
                                        let inv_v = self.f32(inv.to_bits());
                                        self.insts[i as usize].op = Op::Bin(Bin::Mul, a, inv_v);
                                        *changed = true;
                                        return None;
                                    }
                                }
                                _ => {}
                            }
                            return None;
                        }
                        TypeDef::Half => {
                            let hk = |v: V| match v {
                                V::Const(c) => match self.consts[c as usize].1 {
                                    Const::Half(bits) => Some(bits),
                                    _ => None,
                                },
                                _ => None,
                            };
                            let (ka, kb) = (hk(a), hk(b));
                            let is_zero = |b: u16| (b & 0x7FFF) == 0;
                            let no_nans = self.fast_math & 0x02 != 0;
                            match (op, ka, kb) {
                                (Bin::Add | Bin::Sub, _, Some(y)) if is_zero(y) => return Some(a),
                                (Bin::Add, Some(x), _) if is_zero(x) => return Some(b),
                                (Bin::Mul | Bin::SDiv, _, Some(0x3C00)) => return Some(a),
                                (Bin::Mul, Some(0x3C00), _) => return Some(b),
                                (Bin::Mul, _, Some(y)) if no_nans && is_zero(y) => return Some(self.f16(0)),
                                (Bin::Mul, Some(x), _) if no_nans && is_zero(x) => return Some(self.f16(0)),
                                (Bin::Sub, _, _) if no_nans && a == b => return Some(self.f16(0)),
                                _ => {}
                            }
                            return None;
                        }
                        _ => {}
                    }
                }
                // Floats: `x + 0.0`, `x * 1.0` and the like are not `x` for
                // every `x` (a negative zero, a signalling NaN).
                let bits = self.int_bits(ty)?;
                let (ka, kb) = (self.int_k(a).map(|k| k.1), self.int_k(b).map(|k| k.1));
                let all = mask(bits);
                if let (Some(x), Some(y)) = (ka, kb) {
                    // A shift by the width or more and a division by zero
                    // have no defined result: left as they are.
                    let amount = u32::try_from(y).ok().filter(|&y| y < bits);
                    let r = match op {
                        Bin::Add => x.wrapping_add(y),
                        Bin::Sub => x.wrapping_sub(y),
                        Bin::Mul => x.wrapping_mul(y),
                        Bin::And => x & y,
                        Bin::Or => x | y,
                        Bin::Xor => x ^ y,
                        Bin::Shl => x << amount?,
                        Bin::LShr => x >> amount?,
                        Bin::AShr => (signed(bits, x) >> amount?) as u64,
                        Bin::UDiv if y != 0 => x / y,
                        Bin::URem if y != 0 => x % y,
                        _ => return None,
                    };
                    return Some(self.k(ty, bits, r));
                }
                match (op, ka, kb) {
                    (
                        Bin::Add | Bin::Sub | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr,
                        _,
                        Some(0),
                    ) => Some(a),
                    (Bin::Add | Bin::Or | Bin::Xor, Some(0), _) => Some(b),
                    (Bin::Mul | Bin::UDiv, _, Some(1)) => Some(a),
                    (Bin::Mul, Some(1), _) => Some(b),
                    (Bin::Mul | Bin::And, _, Some(0)) => Some(b),
                    (Bin::Mul | Bin::And, Some(0), _) => Some(a),
                    (Bin::And, _, Some(m)) if m == all => Some(a),
                    (Bin::And, Some(m), _) if m == all => Some(b),
                    (Bin::Or, _, Some(m)) if m == all => Some(b),
                    (Bin::Or, Some(m), _) if m == all => Some(a),
                    (Bin::And | Bin::Or, _, _) if a == b => Some(a),
                    (Bin::LShr, _, Some(sh)) if sh > 0 && sh < u64::from(bits) => {
                        // Extracting the upper half of a packed pair `lo | (hi << 16)` where
                        // `lo` fits strictly in the lower `sh` bits gives `hi` directly when
                        // `hi` already fits in `bits - sh` bits.
                        let sh32 = sh as u32;
                        let fits_below = |v: V, width: u32| -> bool {
                            let limit = mask(width);
                            if let Some((_, k)) = self.int_k(v) {
                                return k <= limit;
                            }
                            let V::Inst(idx) = v else { return false };
                            match self.insts[idx as usize].op {
                                Op::Cast(Cast::ZExt, inner) => {
                                    self.int_bits(self.type_of(inner)).is_some_and(|w| w <= width)
                                }
                                Op::Bin(Bin::And, lhs, rhs) => {
                                    self.int_k(lhs).is_some_and(|(_, k)| k <= limit)
                                        || self.int_k(rhs).is_some_and(|(_, k)| k <= limit)
                                }
                                _ => false,
                            }
                        };
                        if let V::Inst(oi) = a
                            && let Op::Bin(Bin::Or, x, y) = self.insts[oi as usize].op
                        {
                            let check_pair = |lo: V, hi: V| -> Option<V> {
                                if !fits_below(lo, sh32) {
                                    return None;
                                }
                                let V::Inst(si) = hi else { return None };
                                let Op::Bin(Bin::Shl, val, s) = self.insts[si as usize].op else {
                                    return None;
                                };
                                (self.int_k(s).is_some_and(|(_, k)| k == sh)
                                    && fits_below(val, bits - sh32))
                                .then_some(val)
                            };
                            if let Some(v) = check_pair(x, y).or_else(|| check_pair(y, x)) {
                                return Some(v);
                            }
                        }
                        self.fold_known_bits_bin(i)
                    }
                    _ => self.fold_known_bits_bin(i),
                }
            }
            Op::Cmp(p, a, b) if p <= pred::TRUE => {
                // Two float constants compare one way (`v_mul_legacy` asks
                // whether its constant factor is zero).
                let (V::Const(x), V::Const(y)) = (a, b) else {
                    return None;
                };
                let (Const::Float(x), Const::Float(y)) =
                    (&self.consts[x as usize].1, &self.consts[y as usize].1)
                else {
                    return None;
                };
                let (x, y) = (f32::from_bits(*x), f32::from_bits(*y));
                let unordered = x.is_nan() || y.is_nan();
                // Bits 0-2 of a predicate: equal, greater, less; bit 3:
                // or unordered.
                let holds = if unordered {
                    p & 8 != 0
                } else {
                    (p & 1 != 0 && x == y) || (p & 2 != 0 && x > y) || (p & 4 != 0 && x < y)
                };
                Some(self.bool(holds))
            }
            Op::Cmp(p, a, b) => {
                if !(pred::EQ..=pred::SLE).contains(&p) {
                    return None;
                }
                let holds = |x: u64, y: u64, bits: u32| {
                    let (sx, sy) = (signed(bits, x), signed(bits, y));
                    match p {
                        pred::EQ => x == y,
                        pred::NE => x != y,
                        pred::IUGT => x > y,
                        pred::IUGE => x >= y,
                        pred::IULT => x < y,
                        pred::IULE => x <= y,
                        pred::SGT => sx > sy,
                        pred::SGE => sx >= sy,
                        pred::SLT => sx < sy,
                        _ => sx <= sy,
                    }
                };
                if let (Some((bits, x)), Some((_, y))) = (self.int_k(a), self.int_k(b)) {
                    return Some(self.bool(holds(x, y, bits)));
                }
                if a == b {
                    return Some(self.bool(holds(0, 0, 32)));
                }
                // A bit widened and tested again is the bit.
                if p == pred::NE
                    && self.int_k(b).is_some_and(|k| k.1 == 0)
                    && let V::Inst(z) = a
                    && let Op::Cast(Cast::ZExt, x) = self.insts[z as usize].op
                    && self.type_of(x) == ty
                {
                    return Some(x);
                }
                self.fold_known_bits_cmp(p, a, b)
            }
            Op::Select(c, mut t, mut f) => {
                if let Some((_, c)) = self.int_k(c) {
                    return Some(if c != 0 { t } else { f });
                }
                // Under the same condition an inner select is one of its
                // operands (two guarded writes of one register in a row).
                let mut inner = false;
                while let V::Inst(x) = t
                    && let Op::Select(c2, t2, _) = self.insts[x as usize].op
                    && c2 == c
                {
                    (t, inner) = (t2, true);
                }
                while let V::Inst(x) = f
                    && let Op::Select(c2, _, f2) = self.insts[x as usize].op
                    && c2 == c
                {
                    (f, inner) = (f2, true);
                }
                if t == f {
                    return Some(t);
                }
                if self.int_bits(ty) == Some(1)
                    && self.int_k(t).is_some_and(|k| k.1 == 1)
                    && self.int_k(f).is_some_and(|k| k.1 == 0)
                {
                    return Some(c);
                }
                if inner {
                    self.insts[i as usize].op = Op::Select(c, t, f);
                    *changed = true;
                }
                None
            }
            Op::Cast(op, x) => {
                let from = self.type_of(x);
                let through = match x {
                    V::Inst(y) => match self.insts[y as usize].op {
                        Op::Cast(op2, z) => Some((op2, z)),
                        _ => None,
                    },
                    _ => None,
                };
                match op {
                    Cast::Bitcast => {
                        if from == ty {
                            return Some(x);
                        }
                        // There and back: the bits are the same.
                        if let Some((Cast::Bitcast, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        let V::Const(c) = x else { return None };
                        let to_float = matches!(self.types[ty.0 as usize], TypeDef::Float);
                        let to_half = matches!(self.types[ty.0 as usize], TypeDef::Half);
                        match self.consts[c as usize].1 {
                            Const::Int(bits) if to_float && self.int_bits(from) == Some(32) => {
                                Some(self.f32(bits as u32))
                            }
                            Const::Int(bits) if to_half && self.int_bits(from) == Some(16) => {
                                Some(self.f16(bits as u16))
                            }
                            Const::Float(bits) if self.int_bits(ty) == Some(32) => {
                                Some(self.int_const(ty, i64::from(bits as i32)))
                            }
                            Const::Half(bits) if self.int_bits(ty) == Some(16) => {
                                Some(self.int_const(ty, i64::from(bits as i16)))
                            }
                            _ => None,
                        }
                    }
                    Cast::ZExt | Cast::SExt | Cast::Trunc => {
                        let to = self.int_bits(ty)?;
                        if let Some((bits, k)) = self.int_k(x) {
                            let k = if op == Cast::SExt {
                                signed(bits, k) as u64
                            } else {
                                k
                            };
                            return Some(self.k(ty, to, k));
                        }
                        // Widened and narrowed again.
                        if op == Cast::Trunc
                            && let Some((Cast::ZExt | Cast::SExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        // Truncating a packed pair `lo | (hi << k)` (with `k >= to`) or a value
                        // masked with all low `to` bits set preserves only `lo`.
                        if op == Cast::Trunc
                            && let V::Inst(y) = x
                        {
                            let to_mask = mask(to);
                            let inner = match self.insts[y as usize].op {
                                Op::Bin(Bin::And, v, m)
                                    if self.int_k(m).is_some_and(|(_, k)| k & to_mask == to_mask) =>
                                {
                                    Some(v)
                                }
                                Op::Bin(Bin::And, m, v)
                                    if self.int_k(m).is_some_and(|(_, k)| k & to_mask == to_mask) =>
                                {
                                    Some(v)
                                }
                                Op::Bin(Bin::Or, a, b) => {
                                    let high_only = |v: V| -> bool {
                                        let V::Inst(si) = v else { return false };
                                        let Op::Bin(Bin::Shl, _, s) = self.insts[si as usize].op else {
                                            return false;
                                        };
                                        self.int_k(s).is_some_and(|(_, k)| k >= u64::from(to))
                                    };
                                    if high_only(b) {
                                        Some(a)
                                    } else if high_only(a) {
                                        Some(b)
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            };
                            if let Some(inner) = inner {
                                if let V::Inst(z) = inner
                                    && let Op::Cast(Cast::ZExt | Cast::SExt, src) = self.insts[z as usize].op
                                    && self.type_of(src) == ty
                                {
                                    return Some(src);
                                }
                                self.insts[i as usize].op = Op::Cast(Cast::Trunc, inner);
                                *changed = true;
                                return None;
                            }
                        }
                        None
                    }
                    Cast::FpTrunc => {
                        // Exact round-trip: `half -> f32 -> half` is always the original `half`.
                        if let Some((Cast::FpExt, z)) = through
                            && self.type_of(z) == ty
                        {
                            return Some(z);
                        }
                        None
                    }
                    _ => None,
                }
            }
            // Unsigned maximum (39) and minimum (40).
            Op::Call(f, ref args)
                if args.len() == 3 && self.funcs[f as usize].name == "dx.op.binary.i32" =>
            {
                let (code, a, b) = (args[0], args[1], args[2]);
                let max = match self.int_k(code)?.1 {
                    39 => true,
                    40 => false,
                    _ => return None,
                };
                let k32 = |v: V| self.int_k(v).filter(|k| k.0 == 32).map(|k| k.1);
                let (ka, kb) = (k32(a), k32(b));
                // Of two constants, of a value and itself, and of a value and the constant
                // it cannot pass (0 or all ones).
                if let (Some(x), Some(y)) = (ka, kb) {
                    return Some(self.k(ty, 32, if max { x.max(y) } else { x.min(y) }));
                }
                if a == b {
                    return Some(a);
                }
                let (other, k) = match (ka, kb) {
                    (None, Some(k)) => (a, k),
                    (Some(k), None) => (b, k),
                    _ => return None,
                };
                match (max, k) {
                    (true, 0) | (false, 0xffff_ffff) => return Some(other),
                    (true, 0xffff_ffff) | (false, 0) => return Some(self.k(ty, 32, k)),
                    _ => {}
                }
                // An unsigned minimum with a constant no value of the other operand exceeds is
                // that operand.
                (!max
                    && crate::emit::exact_folds()
                    && (self.u32_max(other, 12) <= k || self.known_max(other, 32) <= k))
                    .then_some(other)
            }
            // Idempotent unary float ops + constant folding when `fast_math != 0`.
            Op::Call(f, ref args)
                if args.len() == 2
                    && matches!(
                        self.funcs[f as usize].name.as_str(),
                        "dx.op.unary.f32" | "dx.op.unary.f16"
                    ) =>
            {
                let (code, inner) = (self.int_k(args[0])?.1, args[1]);
                if self.fast_math != 0
                    && matches!(self.types[ty.0 as usize], TypeDef::Float)
                    && let V::Const(c) = inner
                    && let Const::Float(bits) = self.consts[c as usize].1
                {
                    let x = f32::from_bits(bits);
                    if x.is_finite() {
                        let r = match code {
                            6 => Some(x.abs()),
                            7 => Some(x.clamp(0.0, 1.0)),
                            21 => Some(x.exp2()),
                            22 => Some(x - x.floor()),
                            23 if x > 0.0 => Some(x.log2()),
                            24 if x >= 0.0 => Some(x.sqrt()),
                            25 if x > 0.0 => Some(1.0 / x.sqrt()),
                            27 => Some(x.floor()),
                            28 => Some(x.ceil()),
                            29 => Some(x.trunc()),
                            _ => None,
                        };
                        if let Some(r) = r
                            && r.is_finite()
                        {
                            return Some(self.f32(r.to_bits()));
                        }
                    }
                }
                if matches!(code, 6 | 7)
                    && let V::Inst(prev) = inner
                    && let Op::Call(pf, ref pargs) = self.insts[prev as usize].op
                    && pf == f
                    && pargs.len() == 2
                    && self.int_k(pargs[0]).is_some_and(|k| k.1 == code)
                {
                    return Some(inner);
                }
                None
            }
            // Fast-math `fmax`/`fmin` constant folding and `fmax(x, x) -> x`.
            Op::Call(f, ref args)
                if self.fast_math != 0
                    && args.len() == 3
                    && matches!(
                        self.funcs[f as usize].name.as_str(),
                        "dx.op.binary.f32" | "dx.op.binary.f16"
                    ) =>
            {
                let (code, a, b) = (self.int_k(args[0])?.1, args[1], args[2]);
                if !matches!(code, 35 | 36) {
                    return None;
                }
                if a == b && (self.fast_math & 0x02 != 0) {
                    return Some(a);
                }
                if matches!(self.types[ty.0 as usize], TypeDef::Float)
                    && let (V::Const(ca), V::Const(cb)) = (a, b)
                    && let (Const::Float(ba), Const::Float(bb)) =
                        (&self.consts[ca as usize].1, &self.consts[cb as usize].1)
                {
                    let (xa, xb) = (f32::from_bits(*ba), f32::from_bits(*bb));
                    if xa.is_finite() && xb.is_finite() {
                        let r = if code == 35 { xa.max(xb) } else { xa.min(xb) };
                        return Some(self.f32(r.to_bits()));
                    }
                }
                None
            }
            // Fast-math `FMad` (46) constant folding and identity simplifications.
            Op::Call(f, ref args)
                if self.fast_math != 0
                    && args.len() == 4
                    && self.funcs[f as usize].name == "dx.op.tertiary.f32" =>
            {
                if self.int_k(args[0])?.1 != 46 {
                    return None;
                }
                let (a, b, c) = (args[1], args[2], args[3]);
                let fk = |v: V| match v {
                    V::Const(idx) => match self.consts[idx as usize].1 {
                        Const::Float(bits) => Some(f32::from_bits(bits)),
                        _ => None,
                    },
                    _ => None,
                };
                let (ka, kb, kc) = (fk(a), fk(b), fk(c));
                if let (Some(xa), Some(xb), Some(xc)) = (ka, kb, kc)
                    && xa.is_finite()
                    && xb.is_finite()
                    && xc.is_finite()
                {
                    let r = xa.mul_add(xb, xc);
                    if r.is_finite() {
                        return Some(self.f32(r.to_bits()));
                    }
                }
                if (self.fast_math & 0x02 != 0) && (ka == Some(0.0) || kb == Some(0.0)) {
                    return Some(c);
                }
                if ka == Some(1.0) && kc == Some(0.0) {
                    return Some(b);
                }
                if kb == Some(1.0) && kc == Some(0.0) {
                    return Some(a);
                }
                if kc == Some(0.0) {
                    self.insts[i as usize].op = Op::Bin(Bin::Mul, a, b);
                    *changed = true;
                    return None;
                }
                if ka == Some(1.0) {
                    self.insts[i as usize].op = Op::Bin(Bin::Add, b, c);
                    *changed = true;
                    return None;
                }
                if kb == Some(1.0) {
                    self.insts[i as usize].op = Op::Bin(Bin::Add, a, c);
                    *changed = true;
                    return None;
                }
                None
            }
            _ => None,
        }
    }

    /// What kind of instruction `i` is for merging.
    pub(super) fn class(&self, effects: &[Effect], i: u32) -> Effect {
        match &self.insts[i as usize].op {
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => Effect::Pure,
            Op::Load(p) => {
                // A constant table reads the same whatever is stored.
                let base = match *p {
                    V::Inst(g) => match &self.insts[g as usize].op {
                        Op::Gep(_, base, _) => *base,
                        _ => *p,
                    },
                    _ => *p,
                };
                match base {
                    V::Global(g) if self.globals[g as usize].init.is_some() => Effect::Pure,
                    _ => Effect::Reads,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => Effect::Writes,
            Op::Phi(_) => Effect::Lanes,
            Op::Call(f, _) => effects[*f as usize],
        }
    }

    /// Whether instruction `i` is a pure operation whose value is the same
    /// wherever it runs, and which does not trap on a value a branch
    /// excluded: [`HANDLE_HOIST`] moves the instructions a handle's index is made
    /// from above the branches that make it, so they run on paths that
    /// never reached them.
    fn hoistable_index(&self, i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Bin(Bin::UDiv | Bin::SDiv | Bin::URem, _, _) => false,
            // A shift by the width or more has no defined result.
            Op::Bin(Bin::Shl | Bin::LShr | Bin::AShr, _, amount) => self
                .int_k(*amount)
                .zip(self.int_bits(self.insts[i as usize].ty))
                .is_some_and(|((_, k), bits)| k < u64::from(bits)),
            Op::Bin(..) | Op::Cast(..) | Op::Extract(..) => true,
            Op::Call(f, args) => {
                if self.is_always_valid_binding_handle(i) || self.is_always_valid_read(i) {
                    return true;
                }
                let full = self.funcs[*f as usize].name.as_str();
                let name = full.strip_prefix("dx.op.").unwrap_or(full);
                match name {
                    // A constant row on a non-root-constant CBV does not prove
                    // that the CBV is accessible above the branch or loop guard
                    // protecting the load.
                    name if name.starts_with("cbufferLoadLegacy") => false,
                    name if name.starts_with("createHandleForLib")
                        || name == "createHandleFromBinding" =>
                    {
                        true
                    }
                    // `IMax`, `IMin`, `UMax`, `UMin` (37-40): the clamps of
                    // a heap index.
                    "binary.i32" => args
                        .first()
                        .and_then(|&op| self.int_k(op))
                        .is_some_and(|(_, op)| matches!(op, 37..=40)),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// [`HANDLE_HOIST`]: the [`HandleSig`] of `v`, looking through at most
    /// `rem_depth` instructions [`Self::hoistable_index`] takes.
    fn handle_sig(
        &self,
        v: V,
        rem_depth: u8,
        memo: &mut [Option<HandleSig>],
        remaining: &mut usize,
    ) -> Option<HandleSig> {
        if let V::Inst(op) = v
            && rem_depth > 0
            && self.hoistable_index(op)
        {
            if let Some(cached) = &memo[op as usize] {
                *remaining = remaining.checked_sub(cached.nodes())?;
                return Some(cached.clone());
            }
            let sig = self.inst_handle_sig_bounded(op, rem_depth - 1, memo, remaining)?;
            memo[op as usize] = Some(sig.clone());
            return Some(sig);
        }
        *remaining = remaining.checked_sub(1)?;
        Some(match v {
            V::Global(g) => HandleSig::Global(g),
            V::Func(f) => HandleSig::Func(f),
            V::Const(c) => match self.int_k(v) {
                Some((bits, k)) => HandleSig::Int(bits, k),
                None => HandleSig::Const(c),
            },
            V::Inst(op) => HandleSig::Inst(op),
        })
    }

    /// [`HANDLE_HOIST`]: the [`HandleSig`] of instruction `i` itself.
    fn inst_handle_sig(
        &self,
        i: u32,
        rem_depth: u8,
        memo: &mut [Option<HandleSig>],
    ) -> Option<HandleSig> {
        // A shared index DAG can expand exponentially even at a fixed recursion
        // depth. Charge cached subtrees too, before cloning them.
        self.inst_handle_sig_bounded(i, rem_depth, memo, &mut 256)
    }

    fn inst_handle_sig_bounded(
        &self,
        i: u32,
        rem_depth: u8,
        memo: &mut [Option<HandleSig>],
        remaining: &mut usize,
    ) -> Option<HandleSig> {
        *remaining = remaining.checked_sub(1)?;
        let inst = &self.insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                let mut sa = self.handle_sig(*a, rem_depth, memo, remaining)?;
                let mut sb = self.handle_sig(*b, rem_depth, memo, remaining)?;
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && self.int_bits(inst.ty).is_some();
                if commutes && sb < sa {
                    std::mem::swap(&mut sa, &mut sb);
                }
                HandleSig::Bin(*op as u8, inst.ty, Box::new(sa), Box::new(sb))
            }
            Op::Cast(op, a) => {
                let sa = self.handle_sig(*a, rem_depth, memo, remaining)?;
                HandleSig::Cast(*op as u8, inst.ty, Box::new(sa))
            }
            Op::Extract(a, n) => {
                let sa = self.handle_sig(*a, rem_depth, memo, remaining)?;
                HandleSig::Extract(Box::new(sa), *n)
            }
            Op::Call(f, args) => {
                let mut sargs = Vec::with_capacity(args.len());
                for &a in args {
                    sargs.push(self.handle_sig(a, rem_depth, memo, remaining)?);
                }
                HandleSig::Call(*f, sargs)
            }
            _ => return None,
        })
    }

    /// [`HANDLE_HOIST`]: the greatest dominator-tree depth of the blocks that make
    /// the values `v` is made from, looking through at most `rem_depth`
    /// instructions [`Self::hoistable_index`] takes (`None`: one is made in
    /// a block not reached).
    fn min_handle_depth(
        &self,
        v: V,
        rem_depth: u8,
        def_block: &[usize],
        depth: &[usize],
        memo: &mut [Option<Option<usize>>],
    ) -> Option<usize> {
        let V::Inst(op) = v else {
            return Some(0);
        };
        let b = def_block[op as usize];
        if b == usize::MAX {
            return None;
        }
        if rem_depth == 0 || !self.hoistable_index(op) {
            return Some(depth[b]);
        }
        if let Some(cached) = memo[op as usize] {
            return cached;
        }
        let mut need = Some(0usize);
        for_each_operand(&self.insts[op as usize].op, |child| {
            let Some(cur) = need else { return };
            need = self
                .min_handle_depth(child, rem_depth - 1, def_block, depth, memo)
                .map(|d| cur.max(d));
        });
        memo[op as usize] = Some(need);
        need
    }

    /// [`HANDLE_HOIST`]: moves a `dx.op.createHandleFromHeap` of a uniform index,
    /// its `dx.op.annotateHandle` and the instructions its index is made
    /// from (those [`Self::hoistable_index`] takes) up the dominator tree:
    /// out of the natural loops whose blocks make none of the values it is
    /// made from, and, where several blocks make the same handle, to their
    /// nearest common dominator. Returns whether anything moved.
    fn hoist_handles(&mut self) -> bool {
        if self.blocks.len() <= 1 {
            return false;
        }
        let Some(heap) = self
            .funcs
            .iter()
            .position(|f| f.name == "dx.op.createHandleFromHeap")
        else {
            return false;
        };
        let heap = heap as u32;
        let annotate = self.funcs.iter().position(|f| f.name == "dx.op.annotateHandle");
        // A heap handle whose index is uniform (`nonUniformIndex` false).
        let uniform = |m: &Self, i: u32| {
            matches!(&m.insts[i as usize].op, Op::Call(f, args)
                if *f == heap && args.len() >= 4 && m.int_k(args[3]).is_some_and(|(_, k)| k == 0))
        };
        if !self
            .blocks
            .iter()
            .any(|b| b.body.iter().any(|&i| uniform(self, i)))
        {
            return false;
        }
        let tree = self.dominator_tree();
        let n = self.blocks.len();
        let mut depth = vec![0usize; n];
        let mut stack = vec![0usize];
        while let Some(b) = stack.pop() {
            for &c in &tree.children[b] {
                depth[c] = depth[b] + 1;
                stack.push(c);
            }
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
            }
        }
        // Natural loops: per header, the blocks of its back edges' loops.
        let mut loops: Vec<(usize, Vec<bool>)> = Vec::new();
        for &b in &tree.order {
            for &h in successors(self.blocks[b].term).iter() {
                if !dominates(&tree.idom, h, b) {
                    continue;
                }
                let at = match loops.iter().position(|l| l.0 == h) {
                    Some(at) => at,
                    None => {
                        let mut blocks = vec![false; n];
                        blocks[h] = true;
                        loops.push((h, blocks));
                        loops.len() - 1
                    }
                };
                let mut lstack = vec![b];
                while let Some(x) = lstack.pop() {
                    if !loops[at].1[x] {
                        loops[at].1[x] = true;
                        lstack.extend(tree.preds[x].iter().copied());
                    }
                }
            }
        }
        let common = |mut a: usize, mut b: usize| {
            while depth[a] > depth[b] {
                a = tree.idom[a];
            }
            while depth[b] > depth[a] {
                b = tree.idom[b];
            }
            while a != b {
                a = tree.idom[a];
                b = tree.idom[b];
            }
            a
        };

        let mut handles: Vec<(u32, usize, HandleSig)> = Vec::new();
        let mut groups: FxHashMap<HandleSig, usize> = FxHashMap::default();
        let mut sig_memo: Vec<Option<HandleSig>> = vec![None; self.insts.len()];
        for &b in &tree.order {
            for &i in &self.blocks[b].body {
                if uniform(self, i)
                    && let Some(sig) = self.inst_handle_sig(i, 16, &mut sig_memo)
                {
                    groups
                        .entry(sig.clone())
                        .and_modify(|dom| *dom = common(*dom, b))
                        .or_insert(b);
                    handles.push((i, b, sig));
                }
            }
        }
        if handles.is_empty() {
            return false;
        }

        let mut depth_memo: Vec<Option<Option<usize>>> = vec![None; self.insts.len()];
        let handle_min_depth = |h: u32, memo: &mut [Option<Option<usize>>]| -> Option<usize> {
            let mut need = Some(0usize);
            for_each_operand(&self.insts[h as usize].op, |child| {
                let Some(cur) = need else { return };
                need = self
                    .min_handle_depth(child, 16, &def_block, &depth, memo)
                    .map(|d| cur.max(d));
            });
            need
        };

        // Per instruction: the block it is to move to, the shallowest so far.
        let mut goals: Vec<Option<usize>> = vec![None; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let tighten = |goals: &mut [Option<usize>], inst: u32, cand: usize| -> bool {
            match goals[inst as usize] {
                Some(old) if depth[cand] >= depth[old] => false,
                _ => {
                    goals[inst as usize] = Some(cand);
                    true
                }
            }
        };

        for (h, b, sig) in handles {
            let Some(min_d) = handle_min_depth(h, &mut depth_memo) else {
                continue;
            };
            let mut goal: Option<usize> = None;
            // The same handle made in other blocks: their common dominator,
            // where every value it is made from is already made.
            if let Some(&lca) = groups.get(&sig)
                && min_d <= depth[lca]
                && depth[lca] < depth[b]
            {
                goal = Some(lca);
            }
            // Out of every loop whose blocks make none of its values.
            for (header, in_loop) in &loops {
                if !in_loop[b] || *header == 0 {
                    continue;
                }
                let exit_dom = tree.idom[*header];
                if exit_dom != usize::MAX
                    && min_d <= depth[exit_dom]
                    && depth[exit_dom] < depth[b]
                    && goal.is_none_or(|g| depth[exit_dom] < depth[g])
                {
                    goal = Some(exit_dom);
                }
            }
            if let Some(g) = goal
                && tighten(&mut goals, h, g)
            {
                work.push(h);
            }
        }
        if work.is_empty() {
            return false;
        }
        // A moved handle's annotation goes with it.
        if let Some(annotate) = annotate {
            for &b in &tree.order {
                for &i in &self.blocks[b].body {
                    if let Op::Call(f, args) = &self.insts[i as usize].op
                        && *f as usize == annotate
                        && let Some(&V::Inst(h)) = args.get(1)
                        && let Some(g) = goals[h as usize]
                    {
                        tighten(&mut goals, i, g);
                    }
                }
            }
        }
        // And the instructions its index is made from.
        while let Some(i) = work.pop() {
            let Some(g) = goals[i as usize] else { continue };
            for_each_operand(&self.insts[i as usize].op, |v| {
                let V::Inst(op) = v else { return };
                if def_block[op as usize] == usize::MAX || !self.hoistable_index(op) {
                    return;
                }
                if tighten(&mut goals, op, g) {
                    work.push(op);
                }
            });
        }
        // Dominators first, each block's body in order: an operand moves to
        // its block before the instruction that reads it. An instruction
        // goes no higher than the deepest block an operand of it is made in.
        let mut moved = false;
        for &b in &tree.order {
            if b == 0 {
                continue;
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            for i in body {
                let Some(mut target) = goals[i as usize] else {
                    kept.push(i);
                    continue;
                };
                let mut ok = true;
                for_each_operand(&self.insts[i as usize].op, |v| {
                    let V::Inst(op) = v else { return };
                    match def_block[op as usize] {
                        usize::MAX => ok = false,
                        ob if depth[ob] > depth[target] => target = ob,
                        _ => {}
                    }
                });
                if !ok
                    || target == b
                    || depth[target] >= depth[b]
                    || !dominates(&tree.idom, target, b)
                {
                    kept.push(i);
                    continue;
                }
                self.blocks[target].body.push(i);
                def_block[i as usize] = target;
                moved = true;
            }
            self.blocks[b].body = kept;
        }
        moved
    }

    /// [`LICM`]: whether `p` points into a constant table, through any chain
    /// of GEPs.
    fn in_constant_table(&self, mut p: V) -> bool {
        for _ in 0..=self.insts.len() {
            match p {
                V::Global(g) => return self.globals[g as usize].init.is_some(),
                V::Inst(i) => match &self.insts[i as usize].op {
                    Op::Gep(_, base, _) => p = *base,
                    _ => return false,
                },
                _ => return false,
            }
        }
        false
    }

    /// [`LICM`]: whether `p` points at a scalar of type `ty` in a constant
    /// table through GEPs of constant indices, each inside the array or
    /// structure it indexes: a read of it cannot fault wherever it runs.
    fn in_bounds_constant(&self, mut p: V, ty: Ty) -> bool {
        // The GEPs from the pointer back to the table: (source element
        // type, result type, indices).
        let mut hops: Vec<(Ty, Ty, &[V])> = Vec::new();
        let mut table = None;
        for _ in 0..=self.insts.len() {
            match p {
                V::Global(g) => {
                    table = Some(g);
                    break;
                }
                V::Inst(i) => {
                    let Op::Gep(source, base, idx) = &self.insts[i as usize].op else {
                        return false;
                    };
                    hops.push((*source, self.insts[i as usize].ty, idx));
                    p = *base;
                }
                _ => return false,
            }
        }
        let Some(g) = table else { return false };
        let global = &self.globals[g as usize];
        if global.init.is_none() {
            return false;
        }
        let mut cur = global.ty;
        // Where the pointer is within the array it points into, if it
        // points into one, and that array's length.
        let mut at: Option<(i128, u32)> = None;
        for (source, result, idx) in hops.into_iter().rev() {
            if source != cur || idx.is_empty() {
                return false;
            }
            let mut k = Vec::with_capacity(idx.len());
            for &ix in idx {
                match self.int_k(ix) {
                    Some((bits, x)) if bits != 0 => k.push(i128::from(signed(bits, x))),
                    _ => return false,
                }
            }
            // The first index steps over whole elements of the array the
            // pointer is in (none at the table itself).
            if k[0] != 0 {
                let Some((pos, len)) = &mut at else { return false };
                *pos += k[0];
                if *pos < 0 || *pos >= i128::from(*len) {
                    return false;
                }
            }
            for &s in &k[1..] {
                match &self.types[cur.0 as usize] {
                    TypeDef::Array(len, elem) if (0..i128::from(*len)).contains(&s) => {
                        at = Some((s, *len));
                        cur = *elem;
                    }
                    TypeDef::Struct(_, fields) if (0..fields.len() as i128).contains(&s) => {
                        at = None;
                        cur = fields[s as usize];
                    }
                    _ => return false,
                }
            }
            if !matches!(self.types[result.0 as usize], TypeDef::Ptr(to, space)
                if to == cur && space == global.space)
            {
                return false;
            }
        }
        cur == ty
            && matches!(
                self.types[cur.0 as usize],
                TypeDef::Int(_) | TypeDef::Half | TypeDef::Float | TypeDef::Double | TypeDef::Ptr(..)
            )
    }

    /// [`LICM`]: whether `h` is a handle of a view the program cannot write
    /// through (a shader resource or constant buffer view), and not one of
    /// the title's memory ([`SLOT_MEMORY`]).
    fn read_only_handle(&self, h: V) -> bool {
        let V::Inst(id) = h else { return false };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return false;
        };
        let field = |c: V, n: usize| match c {
            V::Const(c) => match &self.consts[c as usize].1 {
                Const::Aggregate(fields) => {
                    fields.get(n).and_then(|&x| self.int_k(V::Const(x))).map(|(_, x)| x)
                }
                _ => None,
            },
            _ => None,
        };
        match self.funcs[*f as usize].name.as_str() {
            // Resource properties: the kind in bits 0-7 (1-13: textures,
            // buffers, constant buffers), bits 12-14 a view written through.
            "dx.op.annotateHandle" => {
                let (Some(&inner), Some(&props)) = (args.get(1), args.get(2)) else {
                    return false;
                };
                if !field(props, 0).is_some_and(|k| k & 0x7000 == 0 && (1..=13).contains(&(k & 0xff)))
                {
                    return false;
                }
                match inner {
                    V::Inst(i) if matches!(&self.insts[i as usize].op, Op::Call(g, _)
                        if self.funcs[*g as usize].name == "dx.op.createHandleFromBinding") =>
                    {
                        self.read_only_handle(inner)
                    }
                    // Reject heap handles (`createHandleFromHeap`) and other dynamic
                    // sources conservatively: a heap SRV can alias a writable UAV.
                    _ => false,
                }
            }
            // The binding: (first, last, space, class), class 0 an SRV and 2
            // a CBV.
            "dx.op.createHandleFromBinding" => {
                let Some(&bind) = args.get(1) else { return false };
                let memory = u64::from(SLOT_MEMORY);
                matches!(field(bind, 3), Some(0 | 2))
                    && !(field(bind, 2) == Some(u64::from(ROOT_CBV_SPACE))
                        && field(bind, 0).is_some_and(|first| first <= memory)
                        && field(bind, 1).is_some_and(|last| memory <= last))
            }
            _ => false,
        }
    }

    /// [`LICM`]: whether instruction `i` of a loop may move out of it, its
    /// operands computed before the loop. `every`: every entry into the loop
    /// runs it; `writes`: the loop writes memory or ends a lane's run.
    fn can_hoist(&self, effects: &[Effect], ff: &FixedFuncs, i: u32, every: bool, writes: bool) -> bool {
        let inst = &self.insts[i as usize];
        match &inst.op {
            // Division faults (or is undefined) by 0, and a signed one of
            // the least value by -1, which a branch may have excluded.
            Op::Bin(Bin::UDiv | Bin::URem, _, d) => self.int_k(*d).is_some_and(|(_, k)| k != 0),
            Op::Bin(Bin::SDiv, _, d) => {
                self.int_k(*d).is_some_and(|(bits, k)| k != 0 && signed(bits, k) != -1)
            }
            Op::Bin(..)
            | Op::Cast(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Extract(..)
            | Op::Gep(..) => true,
            Op::Load(p) => {
                self.in_constant_table(*p) && (every || self.in_bounds_constant(*p, inst.ty))
            }
            Op::Call(f, args) => {
                let full = self.funcs[*f as usize].name.as_str();
                let name = full.strip_prefix("dx.op.").unwrap_or(full);
                match effects[*f as usize] {
                    Effect::Pure => {
                        every
                            || self.is_always_valid_binding_handle(i)
                            || matches!(
                                name.split('.').next().unwrap_or(name),
                                "unary"
                                    | "unaryBits"
                                    | "binary"
                                    | "tertiary"
                                    | "quaternary"
                                    | "isSpecialFloat"
                                    | "legacyF16ToF32"
                                    | "legacyF32ToF16"
                                    | "bitcastI16toF16"
                                    | "bitcastF16toI16"
                                    | "makeDouble"
                                    | "splitDouble"
                                    | "dot2AddHalf"
                                    | "dot2"
                                    | "dot3"
                                    | "dot4"
                            )
                    }
                    // Memory only the loop could change. Host tables (`t252`/`t253`/`t255`),
                    // `cbufferLoad*`, and (`CAIPI_FIXED_CONSTANTS`) `t128..t143` are immutable
                    // even inside loops that write UAVs. `b0, space0` root constants and
                    // `t252, space1` (`SLOT_TABLES` bounded descriptor table) are always
                    // valid and hardware-bounded even when executed speculatively (`!every`).
                    Effect::Reads => {
                        self.is_always_valid_read(i)
                            || (every
                                && (name.starts_with("cbufferLoad")
                                    || self.fixed_read(i, false, ff)
                                    || (!writes
                                        && (name.starts_with("rawBufferLoad")
                                            || name.starts_with("bufferLoad")
                                            || name.starts_with("textureLoad"))
                                        && args.get(1).is_some_and(|&h| self.read_only_handle(h)))))
                    }
                    Effect::Lanes | Effect::Writes => false,
                }
            }
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) | Op::Phi(_) => false,
        }
    }

    /// The natural loops, innermost (smallest) first; none headed by the
    /// entry, which no block can run before.
    fn natural_loops(&self, tree: &Tree) -> Vec<NaturalLoop> {
        let n = self.blocks.len();
        let mut latches = vec![Vec::new(); n];
        for &b in &tree.order {
            for &s in successors(self.blocks[b].term).iter() {
                if s != 0 && dominates(&tree.idom, s, b) {
                    latches[s].push(b);
                }
            }
        }
        let mut loops = Vec::new();
        for (header, latches) in latches.into_iter().enumerate() {
            if latches.is_empty() {
                continue;
            }
            let mut in_loop = vec![false; n];
            in_loop[header] = true;
            let mut work = Vec::new();
            for latch in latches {
                if !in_loop[latch] {
                    in_loop[latch] = true;
                    work.push(latch);
                }
            }
            while let Some(b) = work.pop() {
                for &p in &tree.preds[b] {
                    if !in_loop[p] {
                        in_loop[p] = true;
                        work.push(p);
                    }
                }
            }
            let size = in_loop.iter().filter(|&&x| x).count();
            loops.push(NaturalLoop { header, in_loop, size });
        }
        loops.sort_by_key(|l| (l.size, l.header));
        loops
    }

    /// [`LICM`]: a block of its own on the edge from `entry` (a conditional
    /// branch) into loop `cur`'s header, with the tree and the loops brought
    /// up to date.
    fn split_preheader(
        &mut self,
        entry: usize,
        header: usize,
        tree: &mut Tree,
        loops: &mut [NaturalLoop],
        cur: usize,
    ) -> usize {
        let ph = self.new_block();
        self.blocks[ph].term = Some(Term::Br(header));
        let Some(Term::CondBr(c, t, f)) = self.blocks[entry].term else {
            unreachable!("a preheader is split off a conditional branch only");
        };
        let t = if t == header { ph } else { t };
        let f = if f == header { ph } else { f };
        self.blocks[entry].term = Some(Term::CondBr(c, t, f));
        for n in 0..self.blocks[header].phis.len() {
            let p = self.blocks[header].phis[n];
            if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                for (_, from) in incoming {
                    if *from == entry {
                        *from = ph;
                    }
                }
            }
        }
        tree.idom.push(entry);
        tree.idom[header] = ph;
        tree.preds.push(vec![entry]);
        for p in &mut tree.preds[header] {
            if *p == entry {
                *p = ph;
            }
        }
        tree.children.push(vec![header]);
        for c in &mut tree.children[entry] {
            if *c == header {
                *c = ph;
            }
        }
        if let Some(pos) = tree.order.iter().position(|&b| b == header) {
            tree.order.insert(pos, ph);
        }
        // In the loops around both ends of the edge.
        for (k, l) in loops.iter_mut().enumerate() {
            let outer = k != cur && l.in_loop[entry] && l.in_loop[header];
            l.in_loop.push(outer);
            l.size += usize::from(outer);
        }
        ph
    }

    /// [`LICM`]: moves the instructions of each natural loop (innermost
    /// first) whose operands are computed before the loop to a block run
    /// once just before its header. `cheap`: per header, the cheap
    /// instructions moved so far ([`LICM_CHEAP`]). `None` when the module
    /// has no loop; else whether anything moved.
    fn licm(&mut self, effects: &[Effect], cheap: &mut FxHashMap<usize, usize>) -> Option<bool> {
        if self.blocks.is_empty() {
            return None;
        }
        let mut tree = self.dominator_tree();
        let mut loops = self.natural_loops(&tree);
        if loops.is_empty() {
            return None;
        }
        let mut def_block = vec![usize::MAX; self.insts.len()];
        for &b in &tree.order {
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                def_block[i as usize] = b;
            }
        }
        let ends_run = |m: &Self, i: u32| {
            matches!(m.insts[i as usize].op, Op::Call(f, _)
                if effects[f as usize] == Effect::Writes && may_end_lane(&m.funcs[f as usize]))
        };
        let ff = self.fixed_funcs();
        let mut moved = false;
        for cur in 0..loops.len() {
            let header = loops[cur].header;
            let mut outside = tree.preds[header].iter().copied().filter(|&p| !loops[cur].in_loop[p]);
            let (Some(entry), None) = (outside.next(), outside.next()) else {
                continue;
            };
            let mut preheader = match self.blocks[entry].term {
                Some(Term::Br(_)) => Some(entry),
                Some(Term::CondBr(_, t, f)) if (t == header) != (f == header) => None,
                _ => continue,
            };
            // The blocks every entry into the loop runs: the header and the
            // blocks of one way in it falls through to, up to a call that
            // may end the lane's run.
            let mut every = vec![false; self.blocks.len()];
            let mut b = header;
            while !every[b] {
                every[b] = true;
                if self.blocks[b].body.iter().any(|&i| ends_run(self, i)) {
                    break;
                }
                match self.blocks[b].term {
                    Some(Term::Br(next)) if loops[cur].in_loop[next] && tree.preds[next] == [b] => {
                        b = next;
                    }
                    _ => break,
                }
            }
            let blocks: Vec<usize> =
                tree.order.iter().copied().filter(|&b| loops[cur].in_loop[b]).collect();
            let writes = blocks.iter().any(|&b| {
                self.blocks[b].body.iter().any(|&i| match &self.insts[i as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
                    Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
                    _ => false,
                })
            });
            let cheap = cheap.entry(header).or_insert(0);
            loop {
                let mut round = false;
                for &b in &blocks {
                    let mut runs = every[b];
                    let body = std::mem::take(&mut self.blocks[b].body);
                    let mut kept = Vec::with_capacity(body.len());
                    for i in body {
                        if ends_run(self, i) {
                            runs = false;
                        }
                        let costly = matches!(self.insts[i as usize].op, Op::Call(..) | Op::Load(..));
                        // The operands' blocks come before the loop and
                        // above the block the instruction moves to.
                        let above = preheader.unwrap_or(entry);
                        let mut invariant = true;
                        for_each_operand(&self.insts[i as usize].op, |v| {
                            if let V::Inst(op) = v {
                                let d = def_block[op as usize];
                                if d == usize::MAX
                                    || loops[cur].in_loop[d]
                                    || !dominates(&tree.idom, d, above)
                                {
                                    invariant = false;
                                }
                            }
                        });
                        if !(invariant
                            && (costly || *cheap < LICM_CHEAP)
                            && self.can_hoist(effects, &ff, i, runs, writes))
                        {
                            kept.push(i);
                            continue;
                        }
                        if !costly {
                            *cheap += 1;
                        }
                        let ph = match preheader {
                            Some(ph) => ph,
                            None => {
                                let ph =
                                    self.split_preheader(entry, header, &mut tree, &mut loops, cur);
                                preheader = Some(ph);
                                ph
                            }
                        };
                        self.blocks[ph].body.push(i);
                        def_block[i as usize] = ph;
                        round = true;
                        moved = true;
                    }
                    self.blocks[b].body = kept;
                }
                if !round {
                    break;
                }
            }
        }
        Some(moved)
    }

    /// Whether the program holds a store to a buffer or an atomic (texture
    /// stores change no buffer).
    fn stores_to_buffers(&self) -> bool {
        let is_store: Vec<bool> = self
            .funcs
            .iter()
            .map(|f| {
                let name = f.name.strip_prefix("dx.op.").unwrap_or(&f.name);
                name.starts_with("bufferStore")
                    || name.starts_with("rawBufferStore")
                    || name.starts_with("atomic")
            })
            .collect();
        if !is_store.iter().any(|&s| s) {
            return false;
        }
        self.blocks.iter().flat_map(|blk| &blk.body).any(|&i| {
            matches!(self.insts[i as usize].op, Op::Call(f, _) if is_store[f as usize])
        })
    }

    fn fixed_funcs(&self) -> FixedFuncs {
        let mut buf_load = Vec::with_capacity(self.funcs.len());
        let mut annotate = None;
        let mut binding = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let name = f.name.as_str();
            let short = name.strip_prefix("dx.op.").unwrap_or(name);
            buf_load.push(short.starts_with("rawBufferLoad") || short.starts_with("bufferLoad"));
            if name == "dx.op.annotateHandle" {
                annotate = Some(idx as u32);
            } else if name == "dx.op.createHandleFromBinding" {
                binding = Some(idx as u32);
            }
        }
        FixedFuncs { buf_load, annotate, binding }
    }

    /// Bits of the `bits`-wide integer `v` known to be zero or one in every lane
    /// (exact LLVM `computeKnownBits` semantics).
    fn known_bits(&self, v: V, bits: u32, depth: u32) -> KnownBits {
        let all = mask(bits);
        if let Some((_, k)) = self.int_k(v) {
            return KnownBits::constant(k, all);
        }
        let V::Inst(id) = v else {
            return KnownBits::UNKNOWN;
        };
        let Some(next) = depth.checked_sub(1) else {
            return KnownBits::UNKNOWN;
        };
        let inst = &self.insts[id as usize];
        if self.int_bits(inst.ty) != Some(bits) {
            return KnownBits::UNKNOWN;
        }
        let of = |x: V| self.known_bits(x, bits, next);
        let shift = |s: V| self.int_k(s).map(|(_, s)| s).filter(|&s| s < u64::from(bits));
        let known = match &inst.op {
            &Op::Bin(Bin::And, a, b) => {
                let (x, y) = (of(a), of(b));
                KnownBits { zero: x.zero | y.zero, one: x.one & y.one }
            }
            &Op::Bin(Bin::Or, a, b) => {
                let (x, y) = (of(a), of(b));
                KnownBits { zero: x.zero & y.zero, one: x.one | y.one }
            }
            &Op::Bin(Bin::Xor, a, b) => {
                let (x, y) = (of(a), of(b));
                KnownBits {
                    zero: (x.zero & y.zero) | (x.one & y.one),
                    one: (x.zero & y.one) | (x.one & y.zero),
                }
            }
            &Op::Bin(Bin::Shl, a, s) => match shift(s) {
                Some(s) => {
                    let x = of(a);
                    KnownBits {
                        zero: (x.zero << s) | mask(s as u32),
                        one: x.one << s,
                    }
                }
                None => KnownBits::UNKNOWN,
            },
            &Op::Bin(Bin::LShr, a, s) => match shift(s) {
                Some(s) => {
                    let x = of(a);
                    KnownBits {
                        zero: (x.zero >> s) | (!(all >> s) & all),
                        one: x.one >> s,
                    }
                }
                None => KnownBits::UNKNOWN,
            },
            &Op::Bin(Bin::AShr, a, s) => match shift(s) {
                Some(s) => KnownBits::ashr(of(a), s as u32, bits),
                None => KnownBits::UNKNOWN,
            },
            &Op::Bin(Bin::Add, a, b) => KnownBits::add_carry(of(a), of(b), true, false, all),
            &Op::Bin(Bin::Sub, a, b) => {
                let y = of(b);
                let not_y = KnownBits { zero: y.one, one: y.zero };
                KnownBits::add_carry(of(a), not_y, false, true, all)
            }
            &Op::Bin(Bin::Mul, a, b) => KnownBits::mul(of(a), of(b), bits),
            &Op::Cast(Cast::ZExt, src) => match self.int_bits(self.type_of(src)) {
                Some(sb) if sb < bits => {
                    let x = self.known_bits(src, sb, next);
                    KnownBits {
                        zero: x.zero | (!mask(sb) & all),
                        one: x.one,
                    }
                }
                _ => KnownBits::UNKNOWN,
            },
            &Op::Cast(Cast::Trunc, src) => match self.int_bits(self.type_of(src)) {
                Some(sb) if sb > bits && sb <= 32 => self.known_bits(src, sb, next),
                _ => KnownBits::UNKNOWN,
            },
            &Op::Cast(Cast::SExt, src) => match self.int_bits(self.type_of(src)) {
                Some(sb) if sb > 1 && sb < bits => {
                    let x = self.known_bits(src, sb, next);
                    let (sign, ext) = (1u64 << (sb - 1), !mask(sb) & all);
                    let fill = |k: u64| if k & sign != 0 { ext } else { 0 };
                    KnownBits { zero: x.zero | fill(x.zero), one: x.one | fill(x.one) }
                }
                _ => KnownBits::UNKNOWN,
            },
            &Op::Select(_, t, f) => of(t).intersect(of(f)),
            Op::Phi(incoming) if !incoming.is_empty() && incoming.len() <= 4 => incoming
                .iter()
                .map(|&(x, _)| of(x))
                .reduce(KnownBits::intersect)
                .unwrap_or(KnownBits::UNKNOWN),
            Op::Call(f, args) if bits == 32 => {
                let name = self.funcs[*f as usize].name.as_str();
                let code = args.first().and_then(|&c| self.int_k(c)).map(|(_, k)| k);
                match (name, code, args.as_slice()) {
                    ("dx.op.tertiary.i32", Some(52), &[_, w, o, x]) => {
                        let field = |v: V| self.int_k(v).map(|(_, k)| (k & 31) as u32);
                        match (field(w), field(o)) {
                            (Some(w), Some(o)) if w > 0 => KnownBits::ubfe(of(x), w, o),
                            (Some(w), None) if w > 0 => KnownBits::high_zeros(32 - w, 32),
                            _ => KnownBits::UNKNOWN,
                        }
                    }
                    ("dx.op.tertiary.i32", Some(48 | 49), &[_, a, b, c]) => {
                        let product = KnownBits::mul(of(a), of(b), 32);
                        KnownBits::add_carry(product, of(c), true, false, all)
                    }
                    ("dx.op.binary.i32", Some(40), &[_, a, b]) => {
                        let lead = of(a).leading_zeros(32).max(of(b).leading_zeros(32));
                        KnownBits::high_zeros(lead, 32)
                    }
                    ("dx.op.binary.i32", Some(39), &[_, a, b]) => {
                        let lead = of(a).leading_zeros(32).min(of(b).leading_zeros(32));
                        KnownBits::high_zeros(lead, 32)
                    }
                    ("dx.op.unaryBits.i32", Some(31), _) => KnownBits::high_zeros(26, 32),
                    ("dx.op.waveGetLaneIndex", _, _) => KnownBits::high_zeros(25, 32),
                    ("dx.op.flattenedThreadIdInGroup.i32", _, _)
                    | ("dx.op.threadIdInGroup.i32", _, _) => KnownBits::high_zeros(22, 32),
                    _ => KnownBits::UNKNOWN,
                }
            }
            _ => KnownBits::UNKNOWN,
        };
        KnownBits {
            zero: known.zero & all,
            one: known.one & all & !known.zero,
        }
    }

    fn known_max(&self, v: V, bits: u32) -> u64 {
        if !known_bits_enabled() {
            return mask(bits);
        }
        !self.known_bits(v, bits, KNOWN_DEPTH).zero & mask(bits)
    }

    fn fold_known_bits_bin(&mut self, i: u32) -> Option<V> {
        if !known_bits_enabled() {
            return None;
        }
        let ty = self.insts[i as usize].ty;
        let bits = self.int_bits(ty).filter(|b| (2..=32).contains(b))?;
        let Op::Bin(op, a, b) = self.insts[i as usize].op else {
            return None;
        };
        if !matches!(
            op,
            Bin::And | Bin::Or | Bin::Xor | Bin::Shl | Bin::LShr | Bin::AShr | Bin::Add | Bin::Sub | Bin::Mul
        ) {
            return None;
        }
        let all = mask(bits);
        if let Some(k) = self.known_bits(V::Inst(i), bits, KNOWN_DEPTH).value(all) {
            return Some(self.k(ty, bits, k));
        }
        for (x, kv) in [(a, b), (b, a)] {
            let Some((_, k)) = self.int_k(kv) else { continue };
            let known = self.known_bits(x, bits, KNOWN_DEPTH - 1);
            match op {
                Bin::And if !k & all & !known.zero == 0 => return Some(x),
                Bin::Or if k & all & !known.one == 0 => return Some(x),
                _ => {}
            }
        }
        None
    }

    fn fold_known_bits_cmp(&mut self, p: u8, a: V, b: V) -> Option<V> {
        if !known_bits_enabled() {
            return None;
        }
        let bits = self.int_bits(self.type_of(a)).filter(|b| (2..=32).contains(b))?;
        let (x, y) = (
            self.known_bits(a, bits, KNOWN_DEPTH),
            self.known_bits(b, bits, KNOWN_DEPTH),
        );
        let holds = KnownBits::decide_cmp(p, x, y, bits)?;
        Some(self.bool(holds))
    }

    /// Identifies the `(first, last, space, class)` binding of a
    /// `dx.op.createHandleFromBinding` (optionally wrapped in
    /// `dx.op.annotateHandle`).
    fn binding_of_handle(&self, v: V) -> Option<(u64, u64, u64, u64)> {
        let mut cur = v;
        if let V::Inst(a) = cur
            && let Op::Call(f, args) = &self.insts[a as usize].op
            && self.funcs[*f as usize].name == "dx.op.annotateHandle"
        {
            cur = *args.get(1)?;
        }
        let V::Inst(m) = cur else { return None };
        let Op::Call(f, args) = &self.insts[m as usize].op else {
            return None;
        };
        if self.funcs[*f as usize].name != "dx.op.createHandleFromBinding" {
            return None;
        }
        let V::Const(bind) = *args.get(1)? else {
            return None;
        };
        let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
            return None;
        };
        let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
            Const::Int(x) => Some(x as u64 & 0xffff_ffff),
            _ => None,
        };
        Some((field(0)?, field(1)?, field(2)?, field(3)?))
    }

    /// Whether `i` is a `createHandleFromBinding` or `annotateHandle` for a
    /// binding that is always valid, read-only, and hardware-bounded for the
    /// entire shader invocation: root user-data constants (`b0, space0`) or
    /// the host's bounded view-table slot list (`t<SLOT_TABLES>, space1`).
    pub(super) fn is_always_valid_binding_handle(&self, i: u32) -> bool {
        let Some((first, last, space, class)) = self.binding_of_handle(V::Inst(i)) else {
            return false;
        };
        let is_user_data = first == 0
            && last == 0
            && space == u64::from(USER_DATA_SPACE)
            && class == 2;
        let is_slot_tables = first == u64::from(SLOT_TABLES)
            && last == u64::from(SLOT_TABLES)
            && space == u64::from(ROOT_CBV_SPACE)
            && class == 0;
        is_user_data || is_slot_tables
    }

    /// Whether `i` is a speculative-safe, immutable, hardware-bounded read of
    /// `b0, space0` (`cbufferLoadLegacy*`) or `t<SLOT_TABLES>, space1`
    /// (`rawBufferLoad*` / `bufferLoad*`).
    pub(super) fn is_always_valid_read(&self, i: u32) -> bool {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        let full = self.funcs[*f as usize].name.as_str();
        let name = full.strip_prefix("dx.op.").unwrap_or(full);
        let Some(&handle) = args.get(1) else {
            return false;
        };
        let Some((first, last, space, class)) = self.binding_of_handle(handle) else {
            return false;
        };
        if name.starts_with("cbufferLoadLegacy") {
            first == 0 && last == 0 && space == u64::from(USER_DATA_SPACE) && class == 2
        } else if name.starts_with("rawBufferLoad") || name.starts_with("bufferLoad") {
            first == u64::from(SLOT_TABLES)
                && last == u64::from(SLOT_TABLES)
                && space == u64::from(ROOT_CBV_SPACE)
                && class == 0
        } else {
            false
        }
    }

    /// [`FIXED`]: whether `i` reads a buffer the program cannot change:
    /// any buffer read where the program stores to none (`every`), else a
    /// read of one of the host's own tables, which no view of the title's
    /// lies in; and with [`Module::fixed_direct`] (`CAIPI_FIXED_CONSTANTS`) a
    /// read of a direct constant view (`t128..t143`), which the console reads
    /// through its scalar cache.
    fn fixed_read(&self, i: u32, every: bool, ff: &FixedFuncs) -> bool {
        let call = |v: V, expected_fn: Option<u32>| -> Option<&[V]> {
            let target = expected_fn?;
            let V::Inst(a) = v else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            (*f == target).then_some(&args[..])
        };
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return false;
        };
        if !ff.buf_load[*f as usize] {
            return false;
        }
        if every {
            return true;
        }
        // The handle's binding: (first, last, space, class), class 0 an SRV.
        let binding = || -> Option<bool> {
            let annotated = call(*args.get(1)?, ff.annotate)?;
            let made = call(*annotated.get(1)?, ff.binding)?;
            let V::Const(bind) = *made.get(1)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[bind as usize].1 else {
                return None;
            };
            let field = |n: usize| match self.consts[*fields.get(n)? as usize].1 {
                Const::Int(x) => Some(x as u64 & 0xffff_ffff),
                _ => None,
            };
            let tables = [SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES].map(u64::from);
            // With `fixed_direct` (`CAIPI_FIXED_CONSTANTS`): the direct constants' views too.
            let direct = u64::from(SLOT_DIRECT_BASE)..u64::from(SLOT_DIRECT_BASE + MAX_DIRECT_SLOTS);
            let slot = field(0)?;
            let fixed = tables.contains(&slot) || (self.fixed_direct && direct.contains(&slot));
            Some(fixed && field(2)? == u64::from(ROOT_CBV_SPACE) && field(3)? == 0)
        };
        binding().unwrap_or(false)
    }

    /// Traces a pointer operand through `Op::Gep` chains (bounded depth) to
    /// identify its underlying global address space.
    fn ptr_root(&self, mut ptr: V) -> PtrRoot {
        for _ in 0..16 {
            match ptr {
                V::Inst(g) => match &self.insts[g as usize].op {
                    Op::Gep(_, base, _) => ptr = *base,
                    _ => return PtrRoot::Unknown,
                },
                V::Global(g) => {
                    let global = &self.globals[g as usize];
                    if global.init.is_some() {
                        return PtrRoot::ConstGlobal;
                    }
                    if global.space == 3 {
                        return PtrRoot::SharedGlobal;
                    }
                    return PtrRoot::Unknown;
                }
                _ => return PtrRoot::Unknown,
            }
        }
        PtrRoot::Unknown
    }

    /// Constant `mode` argument of a `dx.op.barrier(80, mode)` call.
    fn barrier_mode(&self, f: u32, args: &[V]) -> Option<u64> {
        if self.funcs[f as usize].name != "dx.op.barrier" {
            return None;
        }
        if args.first().and_then(|&op| self.int_k(op)).map(|k| k.1) != Some(80) {
            return None;
        }
        args.get(1).and_then(|&m| self.int_k(m)).map(|k| k.1)
    }

    /// Whether a `dx.op.*` read call is proven to target a read-only SRV (never a UAV).
    fn is_readonly_srv_read(
        &self,
        i: u32,
        f: u32,
        args: &[V],
        every_buf_ro: bool,
        ff: &FixedFuncs,
    ) -> bool {
        if self.fixed_read(i, every_buf_ro, ff) {
            return true;
        }
        let name = self.funcs[f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        let is_srv_op = name.starts_with("sample")
            || name.starts_with("textureGather")
            || name.starts_with("textureLoad")
            || name.starts_with("bufferLoad")
            || name.starts_with("rawBufferLoad");
        if !is_srv_op {
            return false;
        }
        // Check handle annotation: bit 0x1000 marks a UAV; absent means SRV.
        let Some(&V::Inst(ann)) = args.get(1) else {
            return false;
        };
        let Op::Call(af, aargs) = &self.insts[ann as usize].op else {
            return false;
        };
        if self.funcs[*af as usize].name != "dx.op.annotateHandle" {
            return false;
        }
        let Some(&V::Const(props)) = aargs.get(2) else {
            return false;
        };
        let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
            return false;
        };
        match fields.first().map(|&idx| &self.consts[idx as usize].1) {
            Some(Const::Int(kind)) => (*kind & 0x1000) == 0,
            _ => false,
        }
    }

    /// `CAIPI_DISCARD_ONCE` (its exact part): in each block, a
    /// `dx.op.discard` of a condition an earlier one of the block already took, or
    /// of constant false, is dropped (a lane discarded stays discarded). Returns
    /// whether anything changed.
    fn dedup_discards(&mut self) -> bool {
        let mut any = false;
        for b in 0..self.blocks.len() {
            let mut seen: Vec<V> = Vec::new();
            let mut drop: Vec<u32> = Vec::new();
            for &i in &self.blocks[b].body {
                let Op::Call(f, args) = &self.insts[i as usize].op else { continue };
                if self.funcs[*f as usize].name != "dx.op.discard" || args.len() != 2 {
                    continue;
                }
                let cond = args[1];
                if self.int_k(cond) == Some((1, 0)) || seen.contains(&cond) {
                    drop.push(i);
                } else {
                    seen.push(cond);
                }
            }
            if !drop.is_empty() {
                self.blocks[b].body.retain(|i| !drop.contains(i));
                any = true;
            }
        }
        any
    }

    /// Whether `i` is an and, or or xor of 1-bit integers (a lane boolean).
    fn bool_logic(&self, i: u32) -> bool {
        matches!(self.insts[i as usize].op, Op::Bin(Bin::And | Bin::Or | Bin::Xor, _, _))
            && self.int_bits(self.insts[i as usize].ty) == Some(1)
    }

    /// Whether a `dx.op.*` call is a non-atomic, non-LDS sink store (stage outputs or
    /// buffer/texture stores) that does not read LDS and is unaffected by a TGSM-only barrier.
    fn is_non_lds_sink_store(&self, f: u32) -> bool {
        let name = self.funcs[f as usize].name.as_str();
        let name = name.strip_prefix("dx.op.").unwrap_or(name);
        name.starts_with("storeOutput")
            || name.starts_with("storeVertexOutput")
            || name.starts_with("storePrimitiveOutput")
            || name == "emitIndices"
            || name.starts_with("bufferStore")
            || name.starts_with("rawBufferStore")
            || name.starts_with("textureStore")
    }

    /// [`FOLD`], [`REUSE`], [`FACTS`], [`LOADS`], [`FIXED`] and [`BARRIERS`]: one walk over the
    /// dominator tree. Returns whether anything changed.
    fn merge(&mut self, passes: u32, effects: &[Effect]) -> bool {
        if self.blocks.is_empty() {
            return false;
        }
        let tree = self.dominator_tree();
        let fixed_ctx =
            (passes & (FIXED | BARRIERS) != 0).then(|| (!self.stores_to_buffers(), self.fixed_funcs()));
        let mut repl: Vec<Option<V>> = vec![None; self.insts.len()];
        let mut changed = false;
        // Joins of one value: until none is left (one gone can leave
        // another with one value).
        if passes & FOLD != 0 {
            let mut again = true;
            while again {
                again = false;
                for &b in &tree.order {
                    for &p in &self.blocks[b].phis {
                        if repl[p as usize].is_some() {
                            continue;
                        }
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            continue;
                        };
                        let mut one = None;
                        let mut same = true;
                        for &(v, _) in incoming {
                            let v = resolve(&repl, v);
                            if v == V::Inst(p) {
                                continue;
                            }
                            match one {
                                None => one = Some(v),
                                Some(o) if o == v => {}
                                Some(_) => same = false,
                            }
                        }
                        if let (true, Some(v)) = (same, one) {
                            repl[p as usize] = Some(v);
                            again = true;
                            changed = true;
                        }
                    }
                }
            }
        }
        // The values every path to the block being walked has computed
        // (those of the blocks above it in the tree, and its own so far).
        let mut known = InstSet::default();
        let mut known_undo: Vec<(u64, u32)> = Vec::new();
        // The reads of the block being walked since its last store.
        let mut read = InstSet::default();
        let mut facts = Facts::new(self.insts.len());
        let mut joins: FxHashMap<Vec<(usize, V)>, V> = FxHashMap::default();
        let (yes, no) = (self.bool(true), self.bool(false));
        enum Step {
            Enter(usize),
            Leave(usize, usize, usize),
        }
        let mut steps = vec![Step::Enter(0)];
        while let Some(step) = steps.pop() {
            let b = match step {
                Step::Enter(b) => b,
                Step::Leave(known_mark, bits_mark, cmp_mark) => {
                    for (hash, idx) in known_undo.drain(known_mark..) {
                        known.remove(hash, idx);
                    }
                    for idx in facts.bits_undo.drain(bits_mark..) {
                        facts.bits[idx as usize] = 0;
                    }
                    for k in facts.compares_undo.drain(cmp_mark..) {
                        facts.compares.remove(&k);
                    }
                    continue;
                }
            };
            let known_mark = known_undo.len();
            let bits_mark = facts.bits_undo.len();
            let cmp_mark = facts.compares_undo.len();
            // Reached from one block alone, by one side of its branch: the
            // condition is that side's, here and in every block below.
            if passes & FACTS != 0
                && let [p] = tree.preds[b][..]
                && let Some(Term::CondBr(c, t, f)) = self.blocks[p].term
                && t != f
            {
                self.learn(resolve(&repl, c), b == t, &mut facts, 8);
            }
            let has_bits = !facts.bits_undo.is_empty();
            let known_bit = |facts_bits: &[u8], v: V| match v {
                V::Inst(idx) => match facts_bits[idx as usize] {
                    2 => yes,
                    1 => no,
                    _ => v,
                },
                _ => v,
            };
            read.clear();
            // Two joins of the same values from the same blocks are one.
            if passes & REUSE != 0 && self.blocks[b].phis.len() > 1 {
                joins.clear();
                for &p in &self.blocks[b].phis {
                    if repl[p as usize].is_some() {
                        continue;
                    }
                    let ty = self.insts[p as usize].ty;
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        continue;
                    };
                    let mut key: Vec<(usize, V)> = Vec::with_capacity(incoming.len() + 1);
                    for &(v, from) in incoming {
                        key.push((from, resolve(&repl, v)));
                    }
                    key.sort_unstable();
                    // The type too: an undefined value of one type is not
                    // that of another.
                    key.push((ty.0 as usize, V::Global(u32::MAX)));
                    match joins.get(&key) {
                        Some(&first) => {
                            repl[p as usize] = Some(first);
                            changed = true;
                        }
                        None => {
                            joins.insert(key, V::Inst(p));
                        }
                    }
                }
            }
            let body = std::mem::take(&mut self.blocks[b].body);
            let mut kept = Vec::with_capacity(body.len());
            let mut barriers = BarrierState { old: passes & BARRIERS_OLD != 0, ..BarrierState::default() };
            let mut dropped_kept = false;
            for i in body {
                map_operands(&mut self.insts[i as usize].op, |v| {
                    let v = resolve(&repl, v);
                    if !has_bits {
                        return v;
                    }
                    let bit = known_bit(&facts.bits, v);
                    changed |= bit != v;
                    bit
                });
                if !facts.compares.is_empty()
                    && let Op::Cmp(p, x, y) = self.insts[i as usize].op
                    && let Some(&holds) = facts.compares.get(&(p, x, y))
                {
                    repl[i as usize] = Some(if holds { yes } else { no });
                    changed = true;
                    continue;
                }
                if passes & FOLD != 0
                    && let Some(v) = self.simplify(i, &mut changed)
                {
                    repl[i as usize] = Some(v);
                    changed = true;
                    continue;
                }
                let class = self.class(effects, i);
                let unchanging = match class {
                    Effect::Pure => passes & REUSE != 0,
                    Effect::Reads => passes & FIXED != 0
                        && fixed_ctx
                            .as_ref()
                            .is_some_and(|(every, ff)| self.fixed_read(i, *every, ff)),
                    _ => false,
                };
                // `CAIPI_CSE_LOCAL=bools`: a lane boolean's and/or/xor is
                // shared only within its block (the block's own earlier one), never with
                // a block it dominates: a mask kept live across blocks holds a register
                // the whole way.
                if unchanging && crate::emit::cse_local_bools() && self.bool_logic(i) {
                    if let Lookup::Hit(first) =
                        read.get_or_insert(&self.insts, &self.types, i, self.fast_math & 0x02 != 0)
                    {
                        repl[i as usize] = Some(first);
                        changed = true;
                        continue;
                    }
                } else if unchanging {
                    match known.get_or_insert(&self.insts, &self.types, i, self.fast_math & 0x02 != 0) {
                        Lookup::Hit(first) => {
                            repl[i as usize] = Some(first);
                            changed = true;
                            continue;
                        }
                        Lookup::Inserted(hash) => known_undo.push((hash, i)),
                        Lookup::Unkeyable => {}
                    }
                }
                // Reads of memory, and wave operations (the same lanes run
                // the whole block): the block's own earlier one.
                if passes & LOADS != 0
                    && matches!(class, Effect::Reads | Effect::Lanes)
                    && let Lookup::Hit(first) = read.get_or_insert(&self.insts, &self.types, i, self.fast_math & 0x02 != 0)
                {
                    repl[i as usize] = Some(first);
                    changed = true;
                    continue;
                }
                if passes & BARRIERS != 0 {
                    match &self.insts[i as usize].op {
                        Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => {
                            barriers.reset();
                        }
                        Op::Load(ptr) => {
                            let root = self.ptr_root(*ptr);
                            barriers.on_load(root);
                        }
                        Op::Call(f, args) => {
                            let f = *f;
                            if self.funcs[f as usize].name == "dx.op.barrier" {
                                if let Some(mode) = self.barrier_mode(f, args) {
                                    // 1. Adjacent covered barrier: drop B2 if prev covers all its bits.
                                    if let Some(prev) = barriers.adj
                                        && (mode & prev) == mode
                                    {
                                        changed = true;
                                        continue;
                                    }
                                    // 2. RAR TGSM-only middle barrier bounded on the right by a covering group+TGSM barrier.
                                    if let RarState::AfterMid {
                                        anchor_mode,
                                        mid_mode,
                                        mid_pos,
                                        saw_lds_load: true,
                                    } = barriers.rar
                                        && (mode & 9) == 9
                                        && BarrierState::is_group_tgsm_only(mid_mode)
                                        && (mid_mode & anchor_mode) == mid_mode
                                        && (mid_mode & mode) == mid_mode
                                    {
                                        kept[mid_pos] = u32::MAX;
                                        dropped_kept = true;
                                        changed = true;
                                    }
                                    let pos = kept.len();
                                    barriers.adj = Some(mode);
                                    barriers.dead_tail =
                                        BarrierState::is_group_tgsm_only(mode).then_some(pos);
                                    barriers.rar = if (mode & 9) == 9 {
                                        match barriers.rar {
                                            RarState::AfterAnchor {
                                                anchor_mode,
                                                saw_lds_load: true,
                                            } if BarrierState::is_group_tgsm_only(mode)
                                                && (mode & anchor_mode) == mode =>
                                            {
                                                RarState::AfterMid {
                                                    anchor_mode,
                                                    mid_mode: mode,
                                                    mid_pos: pos,
                                                    saw_lds_load: false,
                                                }
                                            }
                                            _ => RarState::AfterAnchor {
                                                anchor_mode: mode,
                                                saw_lds_load: false,
                                            },
                                        }
                                    } else {
                                        RarState::None
                                    };
                                } else {
                                    barriers.reset();
                                }
                            } else {
                                match class {
                                    Effect::Pure => {}
                                    Effect::Reads => {
                                        // Only the `fixed_read` proof, about the memory, not
                                        // the view (an SRV can overlap a writable heap view).
                                        // The 0x1000 bit alone only in the old form
                                        // ([`BARRIERS_OLD`]).
                                        if fixed_ctx.as_ref().is_some_and(|(every, ff)| {
                                            if barriers.old {
                                                self.is_readonly_srv_read(i, f, args, *every, ff)
                                            } else {
                                                self.fixed_read(i, *every, ff)
                                            }
                                        }) {
                                            barriers.on_readonly_srv_read();
                                        } else {
                                            barriers.reset();
                                        }
                                    }
                                    Effect::Lanes => barriers.on_lanes(),
                                    Effect::Writes => {
                                        if self.is_non_lds_sink_store(f) {
                                            barriers.on_non_lds_sink_store();
                                        } else {
                                            barriers.reset();
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if class == Effect::Writes {
                    read.clear();
                }
                kept.push(i);
            }
            if passes & BARRIERS != 0 && matches!(self.blocks[b].term, Some(Term::Ret)) {
                if let RarState::AfterMid {
                    mid_mode,
                    mid_pos,
                    saw_lds_load: true,
                    ..
                } = barriers.rar
                    && BarrierState::is_group_tgsm_only(mid_mode)
                {
                    kept[mid_pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                } else if let RarState::TailBeforeRet { mid_pos } = barriers.rar {
                    kept[mid_pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                }
                if let Some(pos) = barriers.dead_tail
                    && kept[pos] != u32::MAX
                {
                    kept[pos] = u32::MAX;
                    dropped_kept = true;
                    changed = true;
                }
            }
            if dropped_kept {
                kept.retain(|&x| x != u32::MAX);
            }
            self.blocks[b].body = kept;
            if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                let c = resolve(&repl, c);
                let c = if has_bits { known_bit(&facts.bits, c) } else { c };
                self.blocks[b].term = Some(Term::CondBr(c, t, f));
            }
            steps.push(Step::Leave(known_mark, bits_mark, cmp_mark));
            for &c in tree.children[b].iter().rev() {
                steps.push(Step::Enter(c));
            }
        }
        if !changed {
            return false;
        }
        // Everything that read a replaced value reads its replacement
        // (joins read values from blocks walked after them).
        for blk in &mut self.blocks {
            blk.phis.retain(|&p| repl[p as usize].is_none());
            if let Some(Term::CondBr(c, t, f)) = blk.term {
                blk.term = Some(Term::CondBr(resolve(&repl, c), t, f));
            }
        }
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for blk in blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
            }
        }
        true
    }

    /// [`FOLD`]: a branch on a constant goes one way. The side not taken
    /// loses the branching block's values at its joins, and so do the joins
    /// of blocks that nothing reaches any more. Returns whether a branch
    /// changed.
    fn prune(&mut self) -> bool {
        let mut changed = false;
        for b in 0..self.blocks.len() {
            let Some(Term::CondBr(c, t, f)) = self.blocks[b].term else {
                continue;
            };
            // Both sides one block: two edges into it, left as they are.
            if t == f {
                continue;
            }
            let Some((_, k)) = self.int_k(c) else {
                continue;
            };
            let (taken, not) = if k != 0 { (t, f) } else { (f, t) };
            self.blocks[b].term = Some(Term::Br(taken));
            changed = true;
            for n in 0..self.blocks[not].phis.len() {
                let p = self.blocks[not].phis[n];
                if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                    incoming.retain(|&(_, from)| from != b);
                }
            }
        }
        if !changed {
            return false;
        }
        let reached = self.reached();
        let (blocks, insts) = (&self.blocks, &mut self.insts);
        for (_, blk) in blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &p in &blk.phis {
                if let Op::Phi(incoming) = &mut insts[p as usize].op {
                    incoming.retain(|&(_, from)| reached[from]);
                }
            }
        }
        true
    }

    /// Simplifies the CFG in place by folding identical-target conditional
    /// branches (`CondBr(_, t, t)` -> `Br(t)`), threading empty phi-free
    /// trampolines into phi-free targets, and coalescing single-predecessor
    /// unconditional chains (`a: Br(b)` into `a`).
    fn simplify_cfg(&mut self, reached: Option<Vec<bool>>) -> bool {
        let n = self.blocks.len();
        if n <= 1 {
            return false;
        }
        let mut reached = reached.unwrap_or_else(|| self.reached());
        let mut pred_count = vec![0usize; n];
        for b in 0..n {
            if !reached[b] {
                continue;
            }
            for &s in successors(self.blocks[b].term).iter() {
                pred_count[s] += 1;
            }
        }
        let resolve_opt = |repl: &[Option<V>], v: V| -> V {
            if repl.is_empty() { v } else { resolve(repl, v) }
        };
        let mut repl: Vec<Option<V>> = Vec::new();
        let mut phi_marks = vec![0u32; self.insts.len()];
        let mut phi_gen = 0u32;
        let mut any_changed = false;
        let mut any_phi_replaced = false;

        loop {
            let mut round = false;

            // 1. Fold `CondBr(_, t, t)` -> `Br(t)` when every phi in `t`
            // agrees on a single incoming value for `b`.
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                let Some(Term::CondBr(_, t, f)) = self.blocks[b].term else {
                    continue;
                };
                if t != f {
                    continue;
                }
                let mut can_fold = true;
                for &p in &self.blocks[t].phis {
                    let Op::Phi(incoming) = &self.insts[p as usize].op else {
                        can_fold = false;
                        break;
                    };
                    let mut vals = incoming
                        .iter()
                        .filter(|&&(_, from)| from == b)
                        .map(|&(v, _)| resolve_opt(&repl, v));
                    if let Some(first) = vals.next()
                        && !vals.all(|v| v == first)
                    {
                        can_fold = false;
                        break;
                    }
                }
                if !can_fold {
                    continue;
                }
                for &p in &self.blocks[t].phis {
                    if let Op::Phi(incoming) = &mut self.insts[p as usize].op {
                        let mut kept_one = false;
                        incoming.retain(|&(_, from)| {
                            if from == b {
                                if kept_one {
                                    return false;
                                }
                                kept_one = true;
                            }
                            true
                        });
                    }
                }
                self.blocks[b].term = Some(Term::Br(t));
                pred_count[t] -= 1;
                round = true;
                any_changed = true;
            }

            // 2. Coalesce single-predecessor unconditional fallthrough `a -> b`.
            for a in 0..n {
                if !reached[a] {
                    continue;
                }
                while let Some(Term::Br(b)) = self.blocks[a].term {
                    if b == 0 || b == a || pred_count[b] != 1 {
                        break;
                    }
                    let mut phi_vals: Vec<(u32, V)> = Vec::new();
                    let mut ok = true;
                    if !self.blocks[b].phis.is_empty() {
                        phi_gen += 1;
                        for &pid in &self.blocks[b].phis {
                            phi_marks[pid as usize] = phi_gen;
                        }
                    }
                    for &p in &self.blocks[b].phis {
                        let Op::Phi(incoming) = &self.insts[p as usize].op else {
                            ok = false;
                            break;
                        };
                        let mut from_a = incoming
                            .iter()
                            .filter(|&&(_, from)| from == a)
                            .map(|&(v, _)| resolve_opt(&repl, v));
                        let Some(first) = from_a.next() else {
                            ok = false;
                            break;
                        };
                        if !from_a.all(|v| v == first) {
                            ok = false;
                            break;
                        }
                        if let V::Inst(id) = first {
                            if phi_marks[id as usize] == phi_gen {
                                ok = false;
                                break;
                            }
                            #[cfg(debug_assertions)]
                            debug_assert!(
                                !self.blocks[b].body.contains(&id),
                                "coalesced block {b} phi references instruction {id} in its own body"
                            );
                        }
                        phi_vals.push((p, first));
                    }
                    if !ok {
                        break;
                    }
                    if !phi_vals.is_empty() && repl.is_empty() {
                        repl.resize(self.insts.len(), None);
                    }
                    for (p, v) in phi_vals {
                        repl[p as usize] = Some(v);
                        any_phi_replaced = true;
                    }
                    let b_body = std::mem::take(&mut self.blocks[b].body);
                    let b_term = self.blocks[b].term.take();
                    self.blocks[b].phis.clear();
                    self.blocks[a].body.extend(b_body);
                    self.blocks[a].term = b_term;
                    reached[b] = false;
                    pred_count[b] = 0;

                    let succs = successors(b_term);
                    for (idx, &s) in succs.iter().enumerate() {
                        if succs[..idx].contains(&s) {
                            continue;
                        }
                        for &q in &self.blocks[s].phis {
                            if let Op::Phi(incoming) = &mut self.insts[q as usize].op {
                                for (_, from) in incoming.iter_mut() {
                                    if *from == b {
                                        *from = a;
                                    }
                                }
                            }
                        }
                    }
                    round = true;
                    any_changed = true;
                }
            }

            // 3. Thread jumps through empty phi-free trampolines (`e: Br(t)` with
            //    phi-free `t != 0`): `CondBr` threading preserves critical-edge
            //    splitters (dedicated exits and preheaders), while `Br` threading
            //    may point multiple predecessors at a phi-free target (repaired by
            //    `single_latches()` before `write()`):
            //    - Fold dead diamonds (`CondBr(_, a, b)` where both arms reach the
            //      same phi-free target `t`) -> `Br(t)`.
            //    - Thread `Br(dst)` -> `Br(t)`.
            //    - Thread a `CondBr` arm only when it holds the unique entry chain
            //      to a single-predecessor `t`.
            let mut thread_next = vec![None; n];
            for e in 1..n {
                if reached[e]
                    && self.blocks[e].phis.is_empty()
                    && self.blocks[e].body.is_empty()
                    && let Some(Term::Br(t)) = self.blocks[e].term
                    && t != 0
                    && t != e
                    && self.blocks[t].phis.is_empty()
                {
                    thread_next[e] = Some(t);
                }
            }
            let mut state = vec![0u8; n];
            state[0] = 2;
            let mut dest: Vec<usize> = (0..n).collect();
            let mut stack: Vec<usize> = Vec::new();
            for start in 1..n {
                if state[start] != 0 || thread_next[start].is_none() {
                    state[start] = 2;
                    continue;
                }
                stack.clear();
                let mut cur = start;
                let final_dest = loop {
                    if state[cur] == 2 {
                        break dest[cur];
                    }
                    if state[cur] == 1 {
                        let cyc_start =
                            stack.iter().position(|&b| b == cur).expect("cycle node on stack");
                        let rep = stack[cyc_start..]
                            .iter()
                            .copied()
                            .min_by_key(|&b| (pred_count[b] <= 1, b))
                            .expect("non-empty cycle");
                        if let Some(old_next) = thread_next[rep].take() {
                            self.blocks[rep].term = Some(Term::Br(rep));
                            pred_count[old_next] -= 1;
                            pred_count[rep] += 1;
                            round = true;
                            any_changed = true;
                        }
                        break rep;
                    }
                    if let Some(nxt) = thread_next[cur] {
                        state[cur] = 1;
                        stack.push(cur);
                        cur = nxt;
                    } else {
                        state[cur] = 2;
                        dest[cur] = cur;
                        break cur;
                    }
                };
                for b in stack.drain(..) {
                    state[b] = 2;
                    dest[b] = final_dest;
                }
            }

            let can_single_thread = |arm: usize, target: usize, pred_count: &[usize]| -> bool {
                if arm == target || !reached[target] || pred_count[target] != 1 {
                    return false;
                }
                let mut cur = arm;
                let mut steps = 0usize;
                while cur != target {
                    if pred_count[cur] != 1 || steps >= n {
                        return false;
                    }
                    let Some(nxt) = thread_next[cur] else {
                        return false;
                    };
                    cur = nxt;
                    steps += 1;
                }
                true
            };

            // Phase 3A: rewrite non-trampoline predecessors first so trampolines keep
            // stable terminators until Phase 3B reaps dead ones.
            for p in 0..n {
                if !reached[p] || thread_next[p].is_some() {
                    continue;
                }
                match self.blocks[p].term {
                    Some(Term::Br(dst)) => {
                        let ta = dest[dst];
                        if ta != dst {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[dst] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        }
                    }
                    Some(Term::CondBr(c, a, b)) => {
                        let (ta, tb) = (dest[a], dest[b]);
                        if ta == tb && self.blocks[ta].phis.is_empty() {
                            self.blocks[p].term = Some(Term::Br(ta));
                            pred_count[a] -= 1;
                            pred_count[b] -= 1;
                            pred_count[ta] += 1;
                            round = true;
                            any_changed = true;
                        } else if ta != tb {
                            let mut na = a;
                            let mut nb = b;
                            let mut term_changed = false;
                            if a != ta && can_single_thread(a, ta, &pred_count) {
                                na = ta;
                                pred_count[a] -= 1;
                                pred_count[ta] += 1;
                                term_changed = true;
                            }
                            if b != tb && can_single_thread(b, tb, &pred_count) {
                                nb = tb;
                                pred_count[b] -= 1;
                                pred_count[tb] += 1;
                                term_changed = true;
                            }
                            if term_changed {
                                self.blocks[p].term = Some(Term::CondBr(c, na, nb));
                                round = true;
                                any_changed = true;
                            }
                        }
                    }
                    _ => {}
                }
            }

            let reap_dead_trampolines = |blocks: &mut [super::Block],
                                         reached: &mut [bool],
                                         pred_count: &mut [usize],
                                         thread_next: &[Option<usize>],
                                         round: &mut bool,
                                         any_changed: &mut bool| {
                let mut dead_q = Vec::new();
                for e in 1..n {
                    if reached[e] && pred_count[e] == 0 && thread_next[e].is_some() {
                        dead_q.push(e);
                    }
                }
                let mut qi = 0;
                while qi < dead_q.len() {
                    let e = dead_q[qi];
                    qi += 1;
                    if !reached[e] {
                        continue;
                    }
                    if let Some(Term::Br(nxt)) = blocks[e].term {
                        reached[e] = false;
                        blocks[e].term = None;
                        pred_count[nxt] -= 1;
                        if reached[nxt] && pred_count[nxt] == 0 && thread_next[nxt].is_some() {
                            dead_q.push(nxt);
                        }
                        *round = true;
                        *any_changed = true;
                    }
                }
            };

            // Phase 3B: reap dead trampolines using live terminators.
            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            // Phase 3C: shorten any surviving trampoline chains (critical-edge splitters).
            for e in 1..n {
                if !reached[e] || thread_next[e].is_none() {
                    continue;
                }
                if let Some(Term::Br(dst)) = self.blocks[e].term {
                    let ta = dest[dst];
                    if ta != dst {
                        self.blocks[e].term = Some(Term::Br(ta));
                        pred_count[dst] -= 1;
                        pred_count[ta] += 1;
                        round = true;
                        any_changed = true;
                    }
                }
            }

            // Phase 3D: reap interior trampolines orphaned by Phase 3C.
            reap_dead_trampolines(
                &mut self.blocks,
                &mut reached,
                &mut pred_count,
                &thread_next,
                &mut round,
                &mut any_changed,
            );

            if !round {
                break;
            }
        }

        if any_phi_replaced {
            for b in 0..n {
                if !reached[b] {
                    continue;
                }
                if let Some(Term::CondBr(c, t, f)) = self.blocks[b].term {
                    self.blocks[b].term = Some(Term::CondBr(resolve(&repl, c), t, f));
                }
            }
            let (blocks, insts) = (&self.blocks, &mut self.insts);
            for (b, blk) in blocks.iter().enumerate() {
                if !reached[b] {
                    continue;
                }
                for &i in blk.phis.iter().chain(&blk.body) {
                    map_operands(&mut insts[i as usize].op, |v| resolve(&repl, v));
                }
            }
        }

        any_changed
    }

    /// Whether instruction `i` must stay whatever reads it.
    fn has_effect(&self, effects: &[Effect], i: u32) -> bool {
        match &self.insts[i as usize].op {
            Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => true,
            Op::Call(f, _) => effects[*f as usize] == Effect::Writes,
            _ => false,
        }
    }

    /// Keeps the instructions with an effect, the branch conditions, and what
    /// they read, transitively; empties unreachable blocks and returns
    /// reachability (leaving function/table cleanup to [`Self::optimise`]).
    pub(super) fn drop_dead_insts(&mut self, effects: &[Effect]) -> Vec<bool> {
        let reached = self.reached();
        let mut live = vec![false; self.insts.len()];
        let mut work: Vec<u32> = Vec::new();
        let mark = |live: &mut [bool], work: &mut Vec<u32>, v: V| {
            if let V::Inst(i) = v
                && !live[i as usize]
            {
                live[i as usize] = true;
                work.push(i);
            }
        };
        for (b, blk) in self.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            for &i in &blk.body {
                if self.has_effect(effects, i) {
                    mark(&mut live, &mut work, V::Inst(i));
                }
            }
            if let Some(Term::CondBr(c, ..)) = blk.term {
                mark(&mut live, &mut work, c);
            }
        }
        while let Some(i) = work.pop() {
            for_each_operand(&self.insts[i as usize].op, |v| {
                mark(&mut live, &mut work, v)
            });
        }
        for (b, blk) in self.blocks.iter_mut().enumerate() {
            if reached[b] {
                blk.body.retain(|&i| live[i as usize]);
                blk.phis.retain(|&i| live[i as usize]);
            } else {
                blk.body.clear();
                blk.phis.clear();
            }
        }
        reached
    }

    /// See [`Usage`]: over the blocks reached from the entry.
    pub(crate) fn usage(&self) -> Usage {
        let mut u = Usage::default();
        let reached = self.reached();
        let wide = |ty: Ty| self.types[ty.0 as usize] == TypeDef::Int(64);
        let low16 = |ty: Ty| matches!(self.types[ty.0 as usize], TypeDef::Half | TypeDef::Int(16));
        let mut call_kind = Vec::with_capacity(self.funcs.len());
        let mut annotate_id = None;
        for (idx, f) in self.funcs.iter().enumerate() {
            let full = f.name.as_str();
            if full == "dx.op.annotateHandle" {
                annotate_id = Some(idx as u32);
            }
            let name = full.strip_prefix("dx.op.").unwrap_or(full);
            let kind = if name.starts_with("wave") || name.starts_with("quad") {
                UsageCall::Wave
            } else if name == "createHandleFromHeap" {
                UsageCall::Heap
            } else if name.starts_with("atomic") && name.ends_with(".i64") {
                UsageCall::Atomic64
            } else if name.starts_with("textureLoad") || name.starts_with("bufferLoad") {
                UsageCall::TypedLoad
            } else {
                UsageCall::Other
            };
            call_kind.push(kind);
        }
        // The first field of a handle's annotation: its kind, with the UAV
        // bit; the second: the component type and count.
        let annotation = |h: V| -> Option<(i64, i64)> {
            let target = annotate_id?;
            let V::Inst(a) = h else { return None };
            let Op::Call(f, args) = &self.insts[a as usize].op else {
                return None;
            };
            if *f != target {
                return None;
            }
            let V::Const(props) = *args.get(2)? else {
                return None;
            };
            let Const::Aggregate(fields) = &self.consts[props as usize].1 else {
                return None;
            };
            match (
                &self.consts[fields[0] as usize].1,
                &self.consts[fields[1] as usize].1,
            ) {
                (Const::Int(kind), Const::Int(components)) => Some((*kind, *components)),
                _ => None,
            }
        };
        for (_, blk) in self.blocks.iter().enumerate().filter(|(b, _)| reached[*b]) {
            for &i in blk.phis.iter().chain(&blk.body) {
                let inst = &self.insts[i as usize];
                u.int64 |= wide(inst.ty);
                u.native_low_precision |= low16(inst.ty);
                for_each_operand(&inst.op, |v| {
                    let vt = self.type_of(v);
                    u.int64 |= wide(vt);
                    u.native_low_precision |= low16(vt);
                });
                let Op::Call(f, args) = &inst.op else {
                    continue;
                };
                match call_kind[*f as usize] {
                    UsageCall::Wave => u.wave_ops = true,
                    UsageCall::Heap => match args.get(2).and_then(|&s| self.int_k(s)) {
                        Some((_, 0)) => u.heap_views = true,
                        _ => u.heap_samplers = true,
                    },
                    UsageCall::Atomic64 => u.atomic64 = true,
                    UsageCall::TypedLoad => {
                        u.typed_uav_loads |= args.get(1).and_then(|&h| annotation(h)).is_none_or(
                            |(kind, components)| kind & 0x1000 != 0 && components >> 8 & 0xff > 1,
                        );
                    }
                    UsageCall::Other => {}
                }
            }
        }
        u
    }

    /// A constant table no remaining load reads leaves the module (the
    /// validator refuses an internal declaration nothing uses). Shared
    /// memory stays declared whether it is read or not.
    fn drop_unused_tables(&mut self) {
        let mut used: Vec<bool> = self.globals.iter().map(|g| g.init.is_none()).collect();
        if used.iter().all(|&u| u) {
            return;
        }
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                for_each_operand(&self.insts[i as usize].op, |v| {
                    if let V::Global(g) = v {
                        used[g as usize] = true;
                    }
                });
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Global(g)) = md {
                used[*g as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.globals.retain(|_| {
            old += 1;
            used[old - 1]
        });
        let renumber = |v: V| match v {
            V::Global(g) if used[g as usize] => V::Global(new[g as usize]),
            v => v,
        };
        for inst in &mut self.insts {
            map_operands(&mut inst.op, renumber);
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, v) = md {
                *v = renumber(*v);
            }
        }
    }

    /// Declarations no remaining call names leave the module (the validator
    /// refuses an external function nothing uses); the others keep their
    /// order, so `main` stays function 0.
    fn drop_unused_functions(&mut self) {
        let mut used: Vec<bool> = self.funcs.iter().map(|f| f.body).collect();
        for blk in &self.blocks {
            for &i in blk.phis.iter().chain(&blk.body) {
                if let Op::Call(f, _) = self.insts[i as usize].op {
                    used[f as usize] = true;
                }
            }
        }
        for md in &self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                used[*f as usize] = true;
            }
        }
        if used.iter().all(|&u| u) {
            return;
        }
        let mut new = vec![u32::MAX; used.len()];
        for (next, (old, _)) in used.iter().enumerate().filter(|u| *u.1).enumerate() {
            new[old] = next as u32;
        }
        let mut old = 0;
        self.funcs.retain(|_| {
            old += 1;
            used[old - 1]
        });
        self.func_ids = self
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.clone(), i as u32))
            .collect();
        // Instructions that left their block keep a stale number: nothing
        // reads them again.
        for inst in &mut self.insts {
            if let Op::Call(f, _) = &mut inst.op
                && used[*f as usize]
            {
                *f = new[*f as usize];
            }
        }
        for md in &mut self.mds {
            if let MdDef::Value(_, V::Func(f)) = md {
                *f = new[*f as usize];
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn barrier_modes(&self) -> Vec<u64> {
        let mut modes = Vec::new();
        for blk in &self.blocks {
            for &i in &blk.body {
                if let Op::Call(f, args) = &self.insts[i as usize].op
                    && let Some(mode) = self.barrier_mode(*f, args)
                {
                    modes.push(mode);
                }
            }
        }
        modes
    }

    #[cfg(test)]
    pub(crate) fn block_barrier_modes(&self, block: usize) -> Vec<u64> {
        let mut modes = Vec::new();
        for &i in &self.blocks[block].body {
            if let Op::Call(f, args) = &self.insts[i as usize].op
                && let Some(mode) = self.barrier_mode(*f, args)
            {
                modes.push(mode);
            }
        }
        modes
    }

    /// [`COALESCE`]: what the one-dword raw read `i` reads, if it is one the pass may merge.
    fn raw_read(&self, i: u32, pos: usize) -> Option<(RawKey, RawRead)> {
        let Op::Call(f, args) = &self.insts[i as usize].op else {
            return None;
        };
        if args.len() != 6
            || self.funcs[*f as usize].name != "dx.op.rawBufferLoad.f32"
            || self.int_k(args[0]) != Some((32, 139))
            || self.int_k(args[4]) != Some((8, 1))
            || self.int_k(args[5]) != Some((32, 4))
        {
            return None;
        }
        // A raw view's: no element index.
        let V::Const(u) = args[3] else { return None };
        if !matches!(self.consts[u as usize].1, Const::Undef) {
            return None;
        }
        let (handle, addr) = (args[1], args[2]);
        let mut at = addr;
        // The clamp below 2 GiB (`shader::Shader::op`).
        let mut clamped = false;
        if let V::Inst(m) = at
            && let Op::Call(mf, margs) = &self.insts[m as usize].op
            && margs.len() == 3
            && self.funcs[*mf as usize].name == "dx.op.binary.i32"
            && self.int_k(margs[0]) == Some((32, 40))
        {
            let clamp = Some((32, u64::from(RAW_OFFSET_CLAMP)));
            if self.int_k(margs[2]) == clamp {
                (at, clamped) = (margs[1], true);
            } else if self.int_k(margs[1]) == clamp {
                (at, clamped) = (margs[2], true);
            }
        }
        // The bytes the host's raw view begins early by (`Lower::shifted`): `t + shift`
        // where the sum does not wrap, else `t`. The plain sum is a sum like any other.
        let mut shift = None;
        if let Some((t, sh)) = self.shifted_sum(at) {
            (at, shift) = (t, Some(sh));
        }
        let (terms, offset) = self.sum_terms(at)?;
        Some((RawKey { handle, shift, terms }, RawRead { inst: i, pos, addr, clamped, offset }))
    }

    /// `(t, shift)` if `v` is `Lower::shifted`'s `t + shift` or `t` where the sum wraps:
    /// `UMax(t, t + shift)` (with the exact folds) or `select(t + shift < shift, t, t + shift)`.
    /// Either is `t + shift` where the sum does not wrap.
    fn shifted_sum(&self, v: V) -> Option<(V, V)> {
        let V::Inst(i) = v else { return None };
        // If `sum` is `t + x` or `x + t`, `x`.
        let added = |sum: V, t: V| -> Option<V> {
            let V::Inst(s) = sum else { return None };
            match self.insts[s as usize].op {
                Op::Bin(Bin::Add, a, b) if a == t => Some(b),
                Op::Bin(Bin::Add, a, b) if b == t => Some(a),
                _ => None,
            }
        };
        match &self.insts[i as usize].op {
            &Op::Select(V::Inst(c), t, f) => {
                let sh = added(f, t)?;
                let Op::Cmp(p, x, y) = self.insts[c as usize].op else {
                    return None;
                };
                ((p == pred::IULT && x == f && y == sh) || (p == pred::IUGT && x == sh && y == f))
                    .then_some((t, sh))
            }
            Op::Call(f, args)
                if args.len() == 3
                    && self.funcs[*f as usize].name == "dx.op.binary.i32"
                    && self.int_k(args[0]) == Some((32, 39)) =>
            {
                let (a, b) = (args[1], args[2]);
                added(b, a).map(|sh| (a, sh)).or_else(|| added(a, b).map(|sh| (b, sh)))
            }
            _ => None,
        }
    }

    /// `v` as a sum of 32-bit integers: the terms that are not themselves sums, in order, and
    /// the sum of the constant ones (whole, not wrapped). Only the first few sums are
    /// opened; one past them is a term.
    fn sum_terms(&self, v: V) -> Option<(Vec<V>, u64)> {
        let (mut terms, mut constant, mut opened) = (Vec::new(), 0u64, 0);
        let mut work = vec![v];
        while let Some(x) = work.pop() {
            if let Some((bits, k)) = self.int_k(x) {
                if bits != 32 {
                    return None;
                }
                constant += k;
                continue;
            }
            if opened < 8
                && let V::Inst(s) = x
                && let Op::Bin(Bin::Add, a, b) = self.insts[s as usize].op
                && self.int_bits(self.insts[s as usize].ty) == Some(32)
            {
                opened += 1;
                work.push(b);
                work.push(a);
                continue;
            }
            terms.push(x);
        }
        terms.sort_unstable();
        Some((terms, constant))
    }

    /// [`COALESCE`]: in each block, the one-dword raw reads of one view at
    /// offsets that are one sum of the same terms ([`Self::raw_read`]) and constants 4 apart
    /// become one read of up to 4 dwords, with no instruction with an effect
    /// ([`Effect::Writes`]) between them. Only where the largest offset of the run is proven
    /// below 2^32 (the clamp's constant where any read is clamped) from the terms' bounds
    /// ([`Self::u32_max`]): then no sum wraps and no clamp binds, and each dword is read at
    /// the byte it was. The read at the lowest offset takes the others' place: their results
    /// are its components. Where it comes after the first of them, it moves up to that one's
    /// place, with the instructions without an effect its operands are made by in the block
    /// (none with an effect: the run is left as it is). Returns whether anything changed.
    fn coalesce_raw_loads(&mut self, effects: &[Effect]) -> bool {
        // The reads whose result is only taken apart, by component 0 (the status is not read),
        // in a block's body: those results can be other components of another read.
        let mut other_use = vec![false; self.insts.len()];
        let mut users: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for blk in &self.blocks {
            for &p in &blk.phis {
                for_each_operand(&self.insts[p as usize].op, |v| {
                    if let V::Inst(s) = v {
                        other_use[s as usize] = true;
                    }
                });
            }
            for &j in &blk.body {
                match &self.insts[j as usize].op {
                    &Op::Extract(V::Inst(src), 0) => users.entry(src).or_default().push(j),
                    op => for_each_operand(op, |v| {
                        if let V::Inst(s) = v {
                            other_use[s as usize] = true;
                        }
                    }),
                }
            }
            if let Some(Term::CondBr(V::Inst(s), _, _)) = blk.term {
                other_use[s as usize] = true;
            }
        }
        let mut any = false;
        for b in 0..self.blocks.len() {
            let body = self.blocks[b].body.clone();
            // The block's reads, each with its place, in runs between instructions with an
            // effect.
            let mut segments: Vec<Vec<(RawKey, RawRead)>> = vec![Vec::new()];
            for (pos, &i) in body.iter().enumerate() {
                let is_barrier = self.class(effects, i) == Effect::Writes
                    && !matches!(&self.insts[i as usize].op, Op::Call(f, _) if {
                        let name = self.funcs[*f as usize].name.as_str();
                        let name = name.strip_prefix("dx.op.").unwrap_or(name);
                        name.starts_with("storeOutput")
                            || name.starts_with("storeVertexOutput")
                            || name.starts_with("storePrimitiveOutput")
                    });
                if is_barrier {
                    segments.push(Vec::new());
                } else if !other_use[i as usize]
                    && users.contains_key(&i)
                    && let Some(read) = self.raw_read(i, pos)
                {
                    segments.last_mut().expect("a segment").push(read);
                }
            }
            if segments.iter().all(|s| s.len() < 2) {
                continue;
            }
            let place: FxHashMap<u32, usize> = body.iter().enumerate().map(|(pos, &i)| (i, pos)).collect();
            let mut deleted: HashSet<u32> = HashSet::new();
            // Instructions moved up: the place they go before.
            let mut moved: FxHashMap<u32, usize> = FxHashMap::default();
            let mut changed = false;
            for segment in segments {
                // The reads of one view at offsets of the same terms, in the order first seen.
                let mut index: FxHashMap<RawKey, usize> = FxHashMap::default();
                let mut groups: Vec<(RawKey, Vec<RawRead>)> = Vec::new();
                for (key, read) in segment {
                    match index.get(&key) {
                        Some(&g) => groups[g].1.push(read),
                        None => {
                            index.insert(key.clone(), groups.len());
                            groups.push((key, vec![read]));
                        }
                    }
                }
                for (key, mut reads) in groups {
                    if reads.len() < 2 {
                        continue;
                    }
                    reads.sort_by_key(|r| (r.offset, r.pos));
                    // The most the terms add up to (each at most `u32::MAX`, a few of them).
                    let terms_max: u64 = key.terms.iter().map(|&t| self.u32_max(t, 12)).sum::<u64>()
                        + key.shift.map_or(0, |s| self.u32_max(s, 12));
                    // Each offset once (with its clamp): the first read of it, and any others
                    // of it, which give that one's result.
                    let mut entries: Vec<(RawRead, Vec<u32>)> = Vec::new();
                    for r in reads {
                        match entries.last_mut() {
                            Some(last) if last.0.offset == r.offset && last.0.clamped == r.clamped => {
                                last.1.push(r.inst)
                            }
                            _ => entries.push((r, Vec::new())),
                        }
                    }
                    let mut k = 0;
                    while k < entries.len() {
                        let start = entries[k].0.offset;
                        let mut clamped = entries[k].0.clamped;
                        let mut end = k + 1;
                        while end < entries.len() && end - k < 4 {
                            let want = start + 4 * (end - k) as u64;
                            if entries[end].0.offset != want {
                                break;
                            }
                            let c = clamped || entries[end].0.clamped;
                            let limit = if c { RAW_OFFSET_CLAMP } else { u32::MAX };
                            // `CAIPI_COALESCE_ANY`: also where the terms' bound is not
                            // proven (a base read from a constant view).
                            if terms_max + want > u64::from(limit) && !crate::emit::coalesce_any() {
                                break;
                            }
                            clamped = c;
                            end += 1;
                        }
                        if end - k < 2 {
                            k += 1;
                            continue;
                        }
                        let run = &entries[k..end];
                        let lead = run[0].0.clone();
                        let first = run
                            .iter()
                            .flat_map(|e| std::iter::once(e.0.inst).chain(e.1.iter().copied()))
                            .map(|i| place[&i])
                            .min()
                            .expect("a run");
                        // What the lead's operands are made of in the block from the run's
                        // first place on, to move up with it.
                        let mut deps = Vec::new();
                        if lead.pos > first {
                            let mut seen: HashSet<u32> = HashSet::new();
                            let mut work = vec![key.handle, lead.addr];
                            let mut movable = true;
                            while let Some(v) = work.pop() {
                                let V::Inst(d) = v else { continue };
                                match place.get(&d) {
                                    Some(&at) if at >= first => {}
                                    _ => continue,
                                }
                                if !seen.insert(d) {
                                    continue;
                                }
                                if self.class(effects, d) != Effect::Pure {
                                    movable = false;
                                    break;
                                }
                                deps.push(d);
                                for_each_operand(&self.insts[d as usize].op, |x| work.push(x));
                            }
                            if !movable {
                                k += 1;
                                continue;
                            }
                            deps.push(lead.inst);
                        }
                        let mask = self.i8([1, 3, 7, 15][run.len() - 1]);
                        if let Op::Call(_, args) = &mut self.insts[lead.inst as usize].op {
                            args[4] = mask;
                        }
                        for d in deps {
                            let to = moved.entry(d).or_insert(first);
                            *to = (*to).min(first);
                        }
                        for (n, (read, same)) in run.iter().enumerate() {
                            let gone = (n > 0).then_some(read.inst);
                            for i in gone.into_iter().chain(same.iter().copied()) {
                                for &u in users.get(&i).into_iter().flatten() {
                                    self.insts[u as usize].op = Op::Extract(V::Inst(lead.inst), n as u32);
                                }
                                deleted.insert(i);
                            }
                        }
                        changed = true;
                        k = end;
                    }
                }
            }
            if !changed {
                continue;
            }
            any = true;
            // The body again: each moved instruction before the place it goes before, the
            // ones going before one place in their first order; the merged reads left out.
            let mut before: FxHashMap<usize, Vec<(usize, u32)>> = FxHashMap::default();
            for (&i, &to) in &moved {
                before.entry(to).or_default().push((place[&i], i));
            }
            for list in before.values_mut() {
                list.sort_unstable();
            }
            let mut new_body = Vec::with_capacity(body.len());
            for (pos, &i) in body.iter().enumerate() {
                if let Some(list) = before.get(&pos) {
                    new_body.extend(list.iter().map(|&(_, m)| m));
                }
                if !deleted.contains(&i) && !moved.contains_key(&i) {
                    new_body.push(i);
                }
            }
            self.blocks[b].body = new_body;
        }
        any
    }
}

/// The constant [`super::super::shader::Shader::op`] clamps a raw buffer offset to (below
/// 2 GiB) where it cannot bound it.
const RAW_OFFSET_CLAMP: u32 = 0x7fff_ffc0;

/// [`COALESCE`]: what a one-dword raw read's offset is a sum of, but for a constant: reads
/// with one key whose constants are 4 apart read neighbouring dwords.
#[derive(Clone, PartialEq, Eq, Hash)]
struct RawKey {
    /// The view.
    handle: V,
    /// The view's shift, where the offset is `Lower::shifted`'s guarded sum.
    shift: Option<V>,
    /// The terms that are not constants, in order.
    terms: Vec<V>,
}

/// [`COALESCE`]: a one-dword raw read.
#[derive(Clone)]
struct RawRead {
    inst: u32,
    /// Its place in its block's body.
    pos: usize,
    /// Its offset operand.
    addr: V,
    /// Whether that is clamped to [`RAW_OFFSET_CLAMP`].
    clamped: bool,
    /// The constant part of the offset's sum.
    offset: u64,
}

#[cfg(test)]
mod barrier_opt_tests {
    use super::*;
    use crate::emit::shader::Shader;

    fn emit_barrier(s: &mut Shader, b: usize, mode: u32) {
        let m = s.m.i32(mode);
        let void = s.t.void;
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[m]);
    }

    #[test]
    fn adj_covered_barrier_dropped_and_stronger_kept() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let a = s.m.i32(3);
        let c = s.m.i32(5);
        emit_barrier(&mut s, b, 11); // group + UAV + TGSM
        let _sum = s.m.bin(b, Bin::Add, a, c);
        emit_barrier(&mut s, b, 9); // covered by 11 across pure ALU -> drop
        emit_barrier(&mut s, b, 15); // adds device bit 4 (not covered by 11) -> keep
        s.m.terminate(b, Term::Ret);
        s.m.optimise(BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![11, 15]);
    }

    #[test]
    fn rar_lds_middle_barrier_dropped_and_intervening_store_kept() {
        // Positive: B(9) -> LDS load -> B(9) -> LDS load -> B(9) -> store -> Ret
        // Middle B(9) is RAR and dropped; trailing B(9) is followed by LDS store so kept.
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let b = s.entry;
        let lds = s.lds();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let p0 = s.m.element(b, lds, zero);
        let p1 = s.m.element(b, lds, one);
        s.m.store(b, p0, one);
        emit_barrier(&mut s, b, 9);
        let x = s.m.load(b, p0);
        emit_barrier(&mut s, b, 9); // RAR middle -> drop
        let y = s.m.load(b, p1);
        let sum = s.m.bin(b, Bin::Add, x, y);
        emit_barrier(&mut s, b, 9); // WAR before store -> keep
        s.m.store(b, p0, sum);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![9, 9]);

        // Negative: B(9) -> LDS load -> LDS store -> B(9) -> LDS load -> Ret
        // Store between reads makes second B(9) a live RAW sync -> both must stay.
        let mut neg = Shader::new(false);
        neg.lds_dwords = 4;
        let b = neg.entry;
        let lds = neg.lds();
        let zero = neg.m.i32(0);
        let one = neg.m.i32(1);
        let p0 = neg.m.element(b, lds, zero);
        let p1 = neg.m.element(b, lds, one);
        emit_barrier(&mut neg, b, 9);
        let x = neg.m.load(b, p0);
        neg.m.store(b, p1, x);
        emit_barrier(&mut neg, b, 9); // live RAW -> must keep
        let _y = neg.m.load(b, p1);
        neg.m.terminate(b, Term::Ret);
        neg.m.optimise(BARRIERS);
        assert_eq!(neg.m.barrier_modes(), vec![9, 9]);
    }

    #[test]
    fn dead_trailing_tgsm_barrier_dropped_while_uav_and_fence_only_kept() {
        // Positive: trailing B(9) before Ret with no subsequent LDS read/write is dropped.
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let b = s.entry;
        let lds = s.lds();
        let zero = s.m.i32(0);
        let p0 = s.m.element(b, lds, zero);
        s.m.store(b, p0, zero);
        emit_barrier(&mut s, b, 9); // live before load
        let v = s.m.load(b, p0);
        emit_barrier(&mut s, b, 9); // dead tail before Ret -> drop
        let uav = s.root_uav_handle(0);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, v, undef, undef, undef, mask, align]);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(BARRIERS);
        assert_eq!(s.m.barrier_modes(), vec![9]);

        // Negative 1: trailing B(11) has UAV fence bit 2 -> must stay.
        let mut uav_b = Shader::new(false);
        let b = uav_b.entry;
        emit_barrier(&mut uav_b, b, 11);
        uav_b.m.terminate(b, Term::Ret);
        uav_b.m.optimise(BARRIERS);
        assert_eq!(uav_b.m.barrier_modes(), vec![11]);

        // Negative 2: trailing B(8) is fence-only (no group sync bit 0) -> must stay.
        let mut fence_only = Shader::new(false);
        let b = fence_only.entry;
        emit_barrier(&mut fence_only, b, 8);
        fence_only.m.terminate(b, Term::Ret);
        fence_only.m.optimise(BARRIERS);
        assert_eq!(fence_only.m.barrier_modes(), vec![8]);
    }

    #[test]
    fn mixed_barrier_modes_across_loop_backedge_preserve_fences() {
        // Multi-block loop with a back-edge (entry -> header -> latch -> header, header -> exit)
        // exercising mixed barrier mode bits:
        //   1 = group sync, 2 = UAV group fence, 4 = device/global fence, 8 = TGSM fence.
        // Under full ALL | BARRIERS:
        // - header's leading B(11) must not be absorbed by entry's B(15) across the loop header.
        // - header's middle B(11) between LDS loads has UAV bit 2, so it must not be dropped as RAR.
        // - header's intra-block TGSM-only B(9) bounded by B(11)..B(13) is the only barrier dropped there.
        // - latch's device fence-only B(4), B(11), and TailBeforeRet B(9) before the back-edge
        //   must all stay (back-edge != Term::Ret).
        // - exit's UAV B(11) and device B(13) before Term::Ret must stay while trailing B(9) drops.
        let mut s = Shader::new(false);
        s.lds_dwords = 4;
        let entry = s.entry;
        let header = s.m.new_block();
        let latch = s.m.new_block();
        let exit = s.m.new_block();

        let lds = s.lds();
        let zero = s.m.i32(0);
        let one = s.m.i32(1);
        let four = s.m.i32(4);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let void = s.t.void;
        let i32t = s.t.i32;

        let p0 = s.m.element(entry, lds, zero);
        let p1 = s.m.element(entry, lds, one);
        let uav = s.root_uav_handle(0);
        let limit = s.op(entry, "threadIdInGroup.i32", Attr::ReadNone, i32t, 95, &[zero]);
        s.m.store(entry, p0, zero);
        emit_barrier(&mut s, entry, 15);
        s.m.terminate(entry, Term::Br(header));

        let iter = s.m.phi(header, i32t);
        emit_barrier(&mut s, header, 11);
        let x = s.m.load(header, p0);
        emit_barrier(&mut s, header, 11);
        let y = s.m.load(header, p1);
        emit_barrier(&mut s, header, 9);
        let z = s.m.load(header, p0);
        emit_barrier(&mut s, header, 13);
        let cond = s.m.cmp(header, pred::IULT, iter, limit);
        s.m.terminate(header, Term::CondBr(cond, latch, exit));

        let xy = s.m.bin(latch, Bin::Add, x, y);
        let sum = s.m.bin(latch, Bin::Add, xy, z);
        s.op(latch, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, sum, undef, undef, undef, mask, align]);
        emit_barrier(&mut s, latch, 4);
        s.m.store(latch, p0, sum);
        emit_barrier(&mut s, latch, 11);
        let a = s.m.load(latch, p0);
        emit_barrier(&mut s, latch, 9);
        let b_val = s.m.load(latch, p1);
        let out2 = s.m.bin(latch, Bin::Add, a, b_val);
        s.op(latch, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, four, undef, out2, undef, undef, undef, mask, align]);
        let next = s.m.bin(latch, Bin::Add, iter, one);
        s.m.terminate(latch, Term::Br(header));
        s.m.set_phi(iter, vec![(zero, entry), (next, latch)]);

        let out = s.m.bin(exit, Bin::Add, x, y);
        s.op(exit, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, out, undef, undef, undef, mask, align]);
        emit_barrier(&mut s, exit, 11);
        emit_barrier(&mut s, exit, 13);
        emit_barrier(&mut s, exit, 9);
        s.m.terminate(exit, Term::Ret);

        s.m.optimise(ALL | BARRIERS);
        assert_eq!(s.m.block_barrier_modes(entry), vec![15]);
        assert_eq!(s.m.block_barrier_modes(header), vec![11, 11, 13]);
        assert_eq!(s.m.block_barrier_modes(latch), vec![4, 11, 9]);
        assert_eq!(s.m.block_barrier_modes(exit), vec![11, 13]);

        // Direct back-edge dead-tail negative check: trailing B(9) before a back-edge CondBr
        // must stay (it synchronizes LDS writes for the next loop iteration), and post-loop
        // device fence B(13) before Term::Ret must stay.
        let mut tail_loop = Shader::new(false);
        tail_loop.lds_dwords = 4;
        let t_entry = tail_loop.entry;
        let t_loop = tail_loop.m.new_block();
        let t_exit = tail_loop.m.new_block();
        let t_lds = tail_loop.lds();
        let t_zero = tail_loop.m.i32(0);
        let t_one = tail_loop.m.i32(1);
        let t_undef = tail_loop.m.undef(tail_loop.t.i32);
        let t_mask = tail_loop.m.i8(1);
        let t_align = tail_loop.m.i32(4);
        let t_void = tail_loop.t.void;
        let t_i32 = tail_loop.t.i32;
        let t_p0 = tail_loop.m.element(t_entry, t_lds, t_zero);
        let t_uav = tail_loop.root_uav_handle(0);
        let t_limit = tail_loop.op(t_entry, "threadIdInGroup.i32", Attr::ReadNone, t_i32, 95, &[t_zero]);
        tail_loop.m.store(t_entry, t_p0, t_zero);
        tail_loop.m.terminate(t_entry, Term::Br(t_loop));

        let t_iter = tail_loop.m.phi(t_loop, t_i32);
        let t_v = tail_loop.m.load(t_loop, t_p0);
        let t_next = tail_loop.m.bin(t_loop, Bin::Add, t_iter, t_one);
        let t_sum = tail_loop.m.bin(t_loop, Bin::Add, t_v, t_next);
        tail_loop.m.store(t_loop, t_p0, t_sum);
        emit_barrier(&mut tail_loop, t_loop, 9);
        let t_cond = tail_loop.m.cmp(t_loop, pred::IULT, t_next, t_limit);
        tail_loop.m.terminate(t_loop, Term::CondBr(t_cond, t_loop, t_exit));
        tail_loop.m.set_phi(t_iter, vec![(t_zero, t_entry), (t_next, t_loop)]);

        let t_final = tail_loop.m.load(t_exit, t_p0);
        tail_loop.op(t_exit, "rawBufferStore.i32", Attr::NoUnwind, t_void, 140, &[t_uav, t_zero, t_undef, t_final, t_undef, t_undef, t_undef, t_mask, t_align]);
        emit_barrier(&mut tail_loop, t_exit, 13);
        tail_loop.m.terminate(t_exit, Term::Ret);

        tail_loop.m.optimise(ALL | BARRIERS);
        assert_eq!(tail_loop.m.block_barrier_modes(t_loop), vec![9]);
        assert_eq!(tail_loop.m.block_barrier_modes(t_exit), vec![13]);
    }

    // Each test below also checks what the old form ([`BARRIERS_OLD`],
    // `CAIPI_W32_BARRIER_SAFE=0`) did.

    fn store_word(s: &mut Shader, b: usize, uav: V, value: V) {
        let zero = s.m.i32(0);
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[uav, zero, undef, value, undef, undef, undef, mask, align],
        );
    }

    fn load_word(s: &mut Shader, b: usize, h: V, offset: V) -> V {
        let undef = s.m.undef(s.t.i32);
        let mask = s.m.i8(1);
        let align = s.m.i32(4);
        let res_ret = s.t.res_ret;
        let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_ret, 139, &[h, offset, undef, mask, align]);
        s.m.extract(b, r, 0)
    }

    #[test]
    fn group_sync_orders_uav_stores_even_across_blocks() {
        for old in [false, true] {
            for mode in [1, 9] {
                for split in [false, true] {
                    let mut s = Shader::new(false);
                    let entry = s.entry;
                    let uav = s.root_uav_handle(0);
                    let zero = s.m.i32(0);
                    let word = load_word(&mut s, entry, uav, zero);
                    let b = if split {
                        let next = s.m.new_block();
                        s.m.terminate(entry, Term::Br(next));
                        next
                    } else {
                        entry
                    };
                    // A different wave may still be reading when this wave overwrites the word.
                    emit_barrier(&mut s, b, mode);
                    let one = s.m.i32(1);
                    let updated = s.m.bin(b, Bin::Add, word, one);
                    store_word(&mut s, b, uav, updated);
                    s.m.terminate(b, Term::Ret);
                    s.m.optimise(BARRIERS | if old { BARRIERS_OLD } else { 0 });
                    let expected: Vec<u64> = if old { vec![] } else { vec![u64::from(mode)] };
                    assert_eq!(s.m.barrier_modes(), expected, "old={old} mode={mode} split={split}");
                }
            }
        }
    }

    #[test]
    fn group_sync_orders_uav_publication() {
        for old in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let uav = s.root_uav_handle(0);
            let zero = s.m.i32(0);
            let one = s.m.i32(1);
            store_word(&mut s, b, uav, zero);
            emit_barrier(&mut s, b, 2);
            emit_barrier(&mut s, b, 9);
            store_word(&mut s, b, uav, one);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(BARRIERS | if old { BARRIERS_OLD } else { 0 });
            let expected = if old { vec![2] } else { vec![2, 9] };
            assert_eq!(s.m.barrier_modes(), expected, "old={old}");
        }
    }

    #[test]
    fn group_sync_orders_mesh_outputs() {
        for old in [false, true] {
            let mut s = Shader::new(false);
            let b = s.entry;
            let zero = s.m.i32(0);
            let col = s.m.i8(0);
            s.op(b, "emitIndices", Attr::NoUnwind, s.t.void, 169, &[zero; 4]);
            emit_barrier(&mut s, b, 9);
            s.op(b, "storeVertexOutput.i32", Attr::NoUnwind, s.t.void, 171, &[zero, zero, col, zero, zero]);
            s.m.terminate(b, Term::Ret);
            s.m.optimise(BARRIERS | if old { BARRIERS_OLD } else { 0 });
            let expected: Vec<u64> = if old { vec![] } else { vec![9] };
            assert_eq!(s.m.barrier_modes(), expected, "old={old}");
        }
    }

    #[test]
    fn only_fixed_reads_can_cross_group_sync_after_publication() {
        for old in [false, true] {
            for fixed in [true, false] {
                let mut s = Shader::new(false);
                let b = s.entry;
                let zero = s.m.i32(0);
                let srv = if fixed {
                    s.root_srv_handle(SLOT_TABLES)
                } else {
                    s.heap_handle(b, zero, false, false, (11, 0))
                };
                let uav = s.root_uav_handle(0);
                store_word(&mut s, b, uav, zero);
                emit_barrier(&mut s, b, 2);
                emit_barrier(&mut s, b, 9);
                load_word(&mut s, b, srv, zero);
                s.m.terminate(b, Term::Ret);
                s.m.optimise(BARRIERS | if old { BARRIERS_OLD } else { 0 });
                // The old form trusted the heap SRV's annotation (no 0x1000 bit).
                let expected = if fixed || old { vec![2] } else { vec![2, 9] };
                assert_eq!(s.m.barrier_modes(), expected, "old={old} fixed={fixed}");
            }
        }
    }

    #[test]
    fn aliasing_srv_read_breaks_anchored_lds_tail() {
        for old in [false, true] {
            for fixed in [true, false] {
                let mut s = Shader::new(false);
                s.lds_dwords = 2;
                let b = s.entry;
                let zero = s.m.i32(0);
                let one = s.m.i32(1);
                let lds = s.lds();
                let p = s.m.element(b, lds, zero);
                let q = s.m.element(b, lds, one);
                let srv = if fixed {
                    s.root_srv_handle(SLOT_TABLES)
                } else {
                    s.heap_handle(b, zero, false, false, (11, 0))
                };
                let uav = s.root_uav_handle(0);
                emit_barrier(&mut s, b, 9);
                let x = s.m.load(b, p);
                let word = load_word(&mut s, b, srv, zero);
                emit_barrier(&mut s, b, 9);
                let y = s.m.load(b, q);
                let sum = s.m.bin(b, Bin::Add, x, y);
                let value = s.m.bin(b, Bin::Add, sum, word);
                store_word(&mut s, b, uav, value);
                s.m.terminate(b, Term::Ret);
                s.m.optimise(BARRIERS | if old { BARRIERS_OLD } else { 0 });
                let expected = if fixed || old { vec![9] } else { vec![9, 9] };
                assert_eq!(s.m.barrier_modes(), expected, "old={old} fixed={fixed}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    enum RefKey {
        Bin(u8, V, V),
        Cast(u8, Ty, V),
        Cmp(u8, V, V),
        Select(V, V, V),
        Extract(V, u32),
        Call(u32, Vec<V>),
        Gep(Ty, V, Vec<V>),
        Load(V),
    }

    fn ref_key(insts: &[Inst], types: &[TypeDef], i: u32) -> Option<RefKey> {
        let inst = &insts[i as usize];
        Some(match &inst.op {
            Op::Bin(op, a, b) => {
                let commutes = matches!(op, Bin::Add | Bin::Mul | Bin::And | Bin::Or | Bin::Xor)
                    && matches!(types[inst.ty.0 as usize], TypeDef::Int(_));
                let (a, b) = if commutes && b < a { (*b, *a) } else { (*a, *b) };
                RefKey::Bin(*op as u8, a, b)
            }
            Op::Cast(op, v) => RefKey::Cast(*op as u8, inst.ty, *v),
            Op::Cmp(p, a, b) => RefKey::Cmp(*p, *a, *b),
            Op::Select(c, t, f) => RefKey::Select(*c, *t, *f),
            Op::Extract(a, n) => RefKey::Extract(*a, *n),
            Op::Call(f, args) => RefKey::Call(*f, args.clone()),
            Op::Gep(ty, p, idx) => RefKey::Gep(*ty, *p, idx.clone()),
            Op::Load(p) => RefKey::Load(*p),
            _ => return None,
        })
    }

    #[test]
    fn inst_set_backward_shift_matches_hashmap_across_stress_ops() {
        let types = vec![TypeDef::Int(32), TypeDef::Float, TypeDef::Int(1)];
        let (i32t, f32t, i1t) = (Ty(0), Ty(1), Ty(2));

        // Build a diverse pool of instructions covering all 8 keyable Op variants
        // (including commutative int vs non-commutative float Bin, duplicate Calls/Geps)
        // plus unkeyable Phi/Store.
        let mut insts = Vec::new();
        let vals = [V::Const(0), V::Const(1), V::Const(2), V::Const(3), V::Const(4), V::Const(5)];
        for round in 0..3 {
            for &a in &vals {
                for &b in &vals {
                    // Commutative int Add (reversed on round 1 -> must collide!)
                    let (x, y) = if round == 1 { (b, a) } else { (a, b) };
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Add, x, y) });
                    // Non-commutative float Add (reversed -> must NOT collide when a != b!)
                    insts.push(Inst { ty: f32t, op: Op::Bin(Bin::Add, x, y) });
                    // Non-commutative int Sub
                    insts.push(Inst { ty: i32t, op: Op::Bin(Bin::Sub, x, y) });
                }
            }
            for k in 0..16u32 {
                insts.push(Inst { ty: f32t, op: Op::Cast(Cast::Bitcast, vals[(k % 6) as usize]) });
                insts.push(Inst { ty: i1t, op: Op::Cmp(pred::EQ, vals[(k % 6) as usize], vals[((k + 1) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Select(vals[0], vals[(k % 6) as usize], vals[((k + 2) % 6) as usize]) });
                insts.push(Inst { ty: i32t, op: Op::Extract(vals[(k % 6) as usize], k % 4) });
                insts.push(Inst { ty: i32t, op: Op::Call(k % 3, vec![vals[0], vals[(k % 6) as usize], vals[((k + 3) % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Gep(i32t, V::Global(0), vec![vals[0], vals[(k % 6) as usize]]) });
                insts.push(Inst { ty: i32t, op: Op::Load(vals[(k % 6) as usize]) });
            }
            insts.push(Inst { ty: i32t, op: Op::Phi(vec![(vals[0], 0)]) });
            insts.push(Inst { ty: i32t, op: Op::Store(vals[0], vals[1]) });
        }

        let mut set = InstSet::default();
        let mut ref_map: HashMap<RefKey, V> = HashMap::new();
        let mut active: Vec<(u64, u32, RefKey)> = Vec::new();
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        for step in 0..2_000 {
            let action = next() % 10;
            if action == 0 && !active.is_empty() && step % 37 == 0 {
                set.clear();
                ref_map.clear();
                active.clear();
                assert_eq!(set.len, 0);
            } else if action < 4 && !active.is_empty() {
                // Remove from arbitrary position to exercise backward-shift across wrap boundaries.
                let pos = (next() as usize) % active.len();
                let (hash, idx, key) = active.swap_remove(pos);
                set.remove(hash, idx);
                let removed = ref_map.remove(&key);
                assert_eq!(removed, Some(V::Inst(idx)));
                assert_eq!(set.len, ref_map.len());
            } else {
                let idx = (next() as usize % insts.len()) as u32;
                let rk = ref_key(&insts, &types, idx);
                match (set.get_or_insert(&insts, &types, idx, false), rk) {
                    (Lookup::Unkeyable, None) => {}
                    (Lookup::Hit(got), Some(key)) => {
                        assert_eq!(ref_map.get(&key).copied(), Some(got));
                    }
                    (Lookup::Inserted(hash), Some(key)) => {
                        assert!(ref_map.insert(key.clone(), V::Inst(idx)).is_none());
                        active.push((hash, idx, key));
                    }
                    other => panic!("InstSet/HashMap divergence at step {step}: {other:?}"),
                }
                assert_eq!(set.len, ref_map.len());
            }
        }
        // Drain everything in reverse (LIFO dominator-tree pattern).
        while let Some((hash, idx, key)) = active.pop() {
            set.remove(hash, idx);
            assert_eq!(ref_map.remove(&key), Some(V::Inst(idx)));
        }
        assert_eq!(set.len, 0);
        assert!(ref_map.is_empty());
    }

    fn build_random_module(seed: u64) -> Module {
        let mut rng = seed ^ 0x517c_c1b7_2722_0a95;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut m = Module::default();
        let void = m.void();
        let i1t = m.int(1);
        let i8t = m.int(8);
        let i32t = m.int(32);
        let f32t = m.float();
        let bind_ty = m.named_struct("dx.types.ResBind", vec![i32t, i32t, i32t, i8t]);
        let props_ty = m.named_struct("dx.types.ResourceProperties", vec![i32t, i32t]);
        let ptr_i8 = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let res_ret = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);

        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);

        let f_bind_ty = m.func_ty(handle_ty, vec![i32t, bind_ty, i32t, i1t]);
        m.ptr(f_bind_ty);
        let f_bind = m.function("dx.op.createHandleFromBinding", f_bind_ty, Some(Attr::ReadNone), false);

        let f_ann_ty = m.func_ty(handle_ty, vec![i32t, handle_ty, props_ty]);
        m.ptr(f_ann_ty);
        let f_ann = m.function("dx.op.annotateHandle", f_ann_ty, Some(Attr::ReadNone), false);

        let f_load_ty = m.func_ty(res_ret, vec![i32t, handle_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);

        let f_store_ty = m.func_ty(void, vec![i32t, handle_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);

        let f_bin_ty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(f_bin_ty);
        let f_bin = m.function("dx.op.binary.i32", f_bin_ty, Some(Attr::ReadNone), false);

        let f_wave_ty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(f_wave_ty);
        let f_wave = m.function("dx.op.waveReadLaneFirst.i32", f_wave_ty, Some(Attr::ReadOnly), false);

        // Unused function + unused constant table to exercise DEAD cleanup.
        let f_dead_ty = m.func_ty(i32t, vec![i32t]);
        m.ptr(f_dead_ty);
        let _f_dead = m.function("dx.op.unusedHelper", f_dead_ty, Some(Attr::ReadNone), false);
        let arr_ty = m.array(4, i32t);
        let c0 = m.i32(0);
        let c1 = m.i32(1);
        let c2 = m.i32(2);
        let c3 = m.i32(3);
        let tbl_init = m.aggregate(arr_ty, &[c0, c1, c2, c3]);
        let live_tbl = m.constant_global("live_tbl", tbl_init);
        let _dead_tbl = m.constant_global("dead_tbl", tbl_init);
        let lds = m.global("lds", arr_ty, 3);

        let b_entry = m.new_block();
        let b_then = m.new_block();
        let b_else = m.new_block();
        let b_join = m.new_block();
        let b_loop = m.new_block();
        let b_exit = m.new_block();

        let slot = m.i32(u32::from(SLOT_TABLES));
        let space = m.i32(ROOT_CBV_SPACE);
        let srv_cls = m.i8(0);
        let uav_cls = m.i8(1);
        let bind_srv = m.aggregate(bind_ty, &[slot, slot, space, srv_cls]);
        let bind_uav = m.aggregate(bind_ty, &[c1, c1, space, uav_cls]);
        let c11 = m.i32(11);
        let c16 = m.i32(16);
        let op_bind = m.i32(217);
        let op_ann = m.i32(216);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let op_bin = m.i32(40);
        let op_wave = m.i32(118);
        let b_false = m.bool(false);
        let props = m.aggregate(props_ty, &[c11, c0]);
        let h_raw = m.call(b_entry, f_bind, vec![op_bind, bind_srv, slot, b_false]);
        let h_srv = m.call(b_entry, f_ann, vec![op_ann, h_raw, props]);
        let h_uav_raw = m.call(b_entry, f_bind, vec![op_bind, bind_uav, c1, b_false]);
        let h_uav = m.call(b_entry, f_ann, vec![op_ann, h_uav_raw, props]);

        let undef = m.undef(i32t);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let mut pool: Vec<V> = vec![c0, c1, c2, c3];

        // Entry: fixed loads, ALU, branch facts (And / Cmp).
        for k in 0..8 {
            let off = m.i32(((next() % 4) as u32) * 4);
            let r = m.call(b_entry, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
            let v = m.extract(b_entry, r, (k % 4) as u32);
            pool.push(v);
        }
        let cmp_a = m.cmp(b_entry, pred::IULT, pool[4], pool[5]);
        let cmp_b = m.cmp(b_entry, pred::NE, pool[6], c0);
        let cond = m.bin(b_entry, Bin::And, cmp_a, cmp_b);
        m.terminate(b_entry, Term::CondBr(cond, b_then, b_else));

        // Both branches emit redundant ALU, opposite compares, selects, casts, GEPs, loads, waves.
        let mut branch_out = [c0; 2];
        for (bi, &blk) in [b_then, b_else].iter().enumerate() {
            let mut local = pool.clone();
            for _ in 0..24 {
                let a = local[next() as usize % local.len()];
                let b = local[next() as usize % local.len()];
                let v = match next() % 8 {
                    0 => m.bin(blk, Bin::Add, a, b),
                    1 => m.bin(blk, Bin::Xor, a, b),
                    2 => m.bin(blk, Bin::And, a, b),
                    3 => {
                        let f = m.cast(blk, Cast::Bitcast, a, f32t);
                        m.cast(blk, Cast::Bitcast, f, i32t)
                    }
                    4 => {
                        let c = m.cmp(blk, pred::IUGE, pool[4], pool[5]);
                        m.select(blk, c, a, b)
                    }
                    5 => {
                        let off = m.i32(((next() % 4) as u32) * 4);
                        let r = m.call(blk, f_load, vec![op_load, h_srv, off, undef, mask15, four]);
                        m.extract(blk, r, 0)
                    }
                    6 => m.call(blk, f_bin, vec![op_bin, a, b]),
                    _ => {
                        let p = m.element(blk, live_tbl, c1);
                        m.load(blk, p)
                    }
                };
                local.push(v);
            }
            let last_v = *local.last().unwrap();
            let w1 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let w2 = m.call(blk, f_wave, vec![op_wave, last_v]);
            let sum = m.bin(blk, Bin::Add, w1, w2);
            if bi == 0 && seed.is_multiple_of(2) {
                let p = m.element(blk, lds, c0);
                m.store(blk, p, sum);
            }
            branch_out[bi] = sum;
            m.terminate(blk, Term::Br(b_join));
        }

        // Duplicate phis in join block -> REUSE deduplicates them.
        let p1 = m.phi(b_join, i32t);
        let p2 = m.phi(b_join, i32t);
        m.set_phi(p1, vec![(branch_out[0], b_then), (branch_out[1], b_else)]);
        m.set_phi(p2, vec![(branch_out[1], b_else), (branch_out[0], b_then)]);
        let joined = m.bin(b_join, Bin::Add, p1, p2);
        // Constant branch on some seeds to exercise prune().
        if seed.is_multiple_of(3) {
            let always = m.bool(true);
            m.terminate(b_join, Term::CondBr(always, b_loop, b_exit));
        } else {
            m.terminate(b_join, Term::Br(b_loop));
        }

        // Loop with induction phi + invariant table read.
        let l_phi = m.phi(b_loop, i32t);
        let inv_r = m.call(b_loop, f_load, vec![op_load, h_srv, c0, undef, mask15, four]);
        let inv_v = m.extract(b_loop, inv_r, 0);
        let l_next = m.bin(b_loop, Bin::Add, l_phi, inv_v);
        let l_cmp = m.cmp(b_loop, pred::IULT, l_next, c16);
        m.set_phi(l_phi, vec![(joined, b_join), (l_next, b_loop)]);
        m.terminate(b_loop, Term::CondBr(l_cmp, b_loop, b_exit));

        let exit_phi = m.phi(b_exit, i32t);
        if seed.is_multiple_of(3) {
            m.set_phi(exit_phi, vec![(joined, b_join), (l_next, b_loop)]);
        } else {
            m.set_phi(exit_phi, vec![(l_next, b_loop)]);
        }
        m.call(
            b_exit,
            f_store,
            vec![op_store, h_uav, c0, undef, exit_phi, exit_phi, exit_phi, exit_phi, mask15, four],
        );
        m.terminate(b_exit, Term::Ret);
        m
    }

    #[test]
    fn optimise_usage_and_write_are_deterministic_across_random_modules() {
        for seed in 0..50u64 {
            let mut m1 = build_random_module(seed);
            let mut m2 = build_random_module(seed);
            m1.optimise(ALL);
            m2.optimise(ALL);
            assert_eq!(m1.usage(), m2.usage());
            m1.single_latches();
            m2.single_latches();
            let b1 = m1.write();
            let b2 = m2.write();
            assert_eq!(b1, b2, "non-deterministic output on seed {seed}");
            assert!(b1.starts_with(b"BC\xC0\xDE"));
            // Unused helper function & unused constant table must be dropped.
            assert!(!m1.funcs.iter().any(|f| f.name == "dx.op.unusedHelper"));
            assert!(!m1.globals.iter().any(|g| g.name == "dead_tbl"));
        }
    }

    #[test]
    fn native_f16_pack_unpack_and_usage() {
        let mut m = Module::default();
        let i8t = m.int(8);
        let i16t = m.int(16);
        let i32t = m.int(32);
        let f16t = m.half();
        let void = m.void();
        let ptr_i8 = m.ptr(i8t);
        let h_ty = m.named_struct("dx.types.Handle", vec![ptr_i8]);
        let r_ty = m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let _main = m.function("main", main_ty, None, true);
        let f_load_ty = m.func_ty(r_ty, vec![i32t, h_ty, i32t, i32t, i8t, i32t]);
        m.ptr(f_load_ty);
        let f_load = m.function("dx.op.rawBufferLoad.i32", f_load_ty, Some(Attr::ReadOnly), false);
        let f_store_ty = m.func_ty(void, vec![i32t, h_ty, i32t, i32t, i32t, i32t, i32t, i32t, i8t, i32t]);
        m.ptr(f_store_ty);
        let f_store = m.function("dx.op.rawBufferStore.i32", f_store_ty, Some(Attr::NoUnwind), false);
        let b = m.new_block();
        let undef_h = m.undef(h_ty);
        let undef32 = m.undef(i32t);
        let c0 = m.i32(0);
        let c16 = m.i32(16);
        let mask15 = m.i8(15);
        let four = m.i32(4);
        let op_load = m.i32(139);
        let op_store = m.i32(140);
        let h_one = m.f16(0x3C00);
        let h_two = m.f16(0x4000);
        let k_i16 = m.int_const(i16t, 0x3C00);
        let loaded = m.call(b, f_load, vec![op_load, undef_h, c0, undef32, mask15, four]);
        let raw0 = m.extract(b, loaded, 0);
        let raw1 = m.extract(b, loaded, 1);

        // Pack two 16-bit half values into a 32-bit dword and unpack both halves back.
        let lo16 = m.cast(b, Cast::Trunc, raw0, i16t);
        let hi16 = m.cast(b, Cast::Trunc, raw1, i16t);
        let lo_h = m.cast(b, Cast::Bitcast, lo16, f16t);
        let hi_h = m.cast(b, Cast::Bitcast, hi16, f16t);
        let lo_h_add = m.bin(b, Bin::Add, lo_h, h_one); // + 1.0h
        let hi_h_add = m.bin(b, Bin::Add, hi_h, h_two); // + 2.0h
        let lo_bits = m.cast(b, Cast::Bitcast, lo_h_add, i16t);
        let hi_bits = m.cast(b, Cast::Bitcast, hi_h_add, i16t);
        let lo_z = m.cast(b, Cast::ZExt, lo_bits, i32t);
        let hi_z = m.cast(b, Cast::ZExt, hi_bits, i32t);
        let hi_sh = m.bin(b, Bin::Shl, hi_z, c16);
        let packed = m.bin(b, Bin::Or, lo_z, hi_sh);

        // Unpacking the low and high halves should collapse directly to lo_bits / hi_bits.
        let unpacked_lo = m.cast(b, Cast::Trunc, packed, i16t);
        let unpacked_hi_32 = m.bin(b, Bin::LShr, packed, c16);
        let unpacked_hi = m.cast(b, Cast::Trunc, unpacked_hi_32, i16t);

        let out_lo = m.cast(b, Cast::ZExt, unpacked_lo, i32t);
        let out_hi = m.cast(b, Cast::ZExt, unpacked_hi, i32t);
        // Also fold constant bitcast i16 <-> half.
        let k_half = m.cast(b, Cast::Bitcast, k_i16, f16t);
        let k_back = m.cast(b, Cast::Bitcast, k_half, i16t);
        let k_out = m.cast(b, Cast::ZExt, k_back, i32t);
        m.call(b, f_store, vec![op_store, undef_h, c0, undef32, out_lo, out_hi, k_out, c0, mask15, four]);
        m.terminate(b, Term::Ret);

        m.optimise(ALL);
        let u = m.usage();
        assert!(u.native_low_precision);

        // The intermediate Shl/Or/LShr pack-unpack round-trip must be completely eliminated.
        let ops: Vec<&Op> = m.blocks[b].body.iter().map(|&idx| &m.insts[idx as usize].op).collect();
        assert!(!ops.iter().any(|op| matches!(op, Op::Bin(Bin::Shl | Bin::Or | Bin::LShr, _, _))), "pack/unpack not eliminated: {ops:?}");
        // Constant i16 -> half -> i16 must fold to constant 0x3C00.
        let store_args = ops.iter().find_map(|op| match op {
            Op::Call(f, args) if f_store == V::Func(*f) => Some(args),
            _ => None,
        }).expect("store present");
        assert_eq!(m.int_k(store_args[6]), Some((32, 0x3C00)));
    }

    #[test]
    #[ignore = "release microbenchmark"]
    fn benchmark_bitcode_opt_and_write() {
        use std::hint::black_box;
        use std::time::Instant;

        // 1) Print combined digest of 50 seeded modules (for cross-branch bit-exact checks).
        let mut digest = blake3::Hasher::new();
        for seed in 0..50u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let u = m.usage();
            m.single_latches();
            let bytes = m.write();
            digest.update(&[
                u8::from(u.wave_ops),
                u8::from(u.int64),
                u8::from(u.typed_uav_loads),
                u8::from(u.heap_views),
                u8::from(u.heap_samplers),
                u8::from(u.atomic64),
            ]);
            digest.update(&(bytes.len() as u64).to_le_bytes());
            digest.update(&bytes);
        }
        println!("50-module blake3={}", digest.finalize().to_hex());

        // 2) Benchmark building + optimising + writing 2,000 complex modules.
        let t0 = Instant::now();
        let mut total_bytes = 0usize;
        for seed in 0..2_000u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let _ = black_box(m.usage());
            m.single_latches();
            total_bytes += black_box(m.write()).len();
        }
        let elapsed_mod = t0.elapsed();

        // 3) Benchmark large single-shader lowering + opt + write (200 shaders × 400 loop steps).
        let mut big_digest = blake3::Hasher::new();
        let t1 = Instant::now();
        let mut big_bytes = 0usize;
        for k in 0..200u32 {
            let mut s = crate::emit::shader::Shader::new(false);
            s.threads = Some([64, 1, 1]);
            let b = s.entry;
            let h_srv = s.root_srv_handle(0);
            let h_uav = s.root_uav_handle(1);
            let undef = s.m.undef(s.t.i32);
            let mask = s.m.i8(15);
            let four = s.m.i32(4);
            let mut acc = s.m.i32(k);
            for step in 0..400u32 {
                let off = s.m.i32((step % 32) * 4);
                let r = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[h_srv, off, undef, mask, four]);
                let v0 = s.m.extract(b, r, 0);
                let v1 = s.m.extract(b, r, 1);
                let m0 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let m1 = s.op(b, "binary.i32", Attr::ReadNone, s.t.i32, 40, &[v0, v1]);
                let sum = s.m.bin(b, Bin::Add, m0, m1);
                acc = s.m.bin(b, Bin::Xor, acc, sum);
            }
            let out_off = s.m.i32(0);
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, s.t.void, 140, &[h_uav, out_off, undef, acc, acc, acc, acc, mask, four]);
            s.m.terminate(b, Term::Ret);
            let dxil = black_box(s.finish());
            if k < 4 {
                big_digest.update(&dxil);
            }
            big_bytes += dxil.len();
        }
        let elapsed_big = t1.elapsed();
        println!("large-shader blake3={}", big_digest.finalize().to_hex());

        println!(
            "2000 complex modules (build+opt+usage+write): {:.2}ms ({total_bytes} bytes)",
            elapsed_mod.as_secs_f64() * 1e3
        );
        println!(
            "200 large shaders (Shader::op+opt+write+md5): {:.2}ms ({big_bytes} bytes)",
            elapsed_big.as_secs_f64() * 1e3
        );
    }

    struct Kit {
        m: Module,
        b: usize,
        reads: V,
        writes: V,
    }

    fn kit() -> Kit {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        Kit {
            m,
            b,
            reads,
            writes,
        }
    }

    fn stores(m: &Module, b: usize) -> Vec<Vec<V>> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(g, args) if m.funcs[*g as usize].name.contains("Store") => {
                    Some(args.clone())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn simplify_cfg_coalesces_chains_dead_diamonds_and_unlocks_cross_block_loads() {
        // 1. Chain `entry -> b1 -> b2` with chained single-pred phis and duplicate
        //    shared loads after an LDS store: coalescing into `entry` unlocks
        //    within-block `LOADS` reuse across the former block boundary.
        let mut k = kit();
        let i32t = k.m.int(32);
        let arr = k.m.array(4, i32t);
        let lds = k.m.global("lds", arr, 3);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let (b1, b2) = (k.m.new_block(), k.m.new_block());

        let ptr0 = k.m.element(k.b, lds, k0);
        let ld0 = k.m.load(k.b, ptr0);
        k.m.store(k.b, ptr0, ld0);
        k.m.terminate(k.b, Term::Br(b1));

        let p1 = k.m.phi(b1, i32t);
        k.m.set_phi(p1, vec![(ld0, k.b)]);
        let ld1 = k.m.load(b1, ptr0);
        k.m.terminate(b1, Term::Br(b2));

        let p2 = k.m.phi(b2, i32t);
        k.m.set_phi(p2, vec![(p1, b1)]);
        let ld2 = k.m.load(b2, ptr0);
        let sum = k.m.bin(b2, Bin::Add, p2, ld1);
        let sum2 = k.m.bin(b2, Bin::Add, sum, ld2);
        k.m.call(b2, k.writes, vec![sum2, k1]);
        k.m.terminate(b2, Term::Ret);

        k.m.optimise(FOLD | REUSE | LOADS | DEAD);
        let reached = k.m.reached();
        assert_eq!(reached.iter().filter(|&&r| r).count(), 1);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        let load_count = k.m.blocks[k.b]
            .body
            .iter()
            .filter(|&&id| matches!(k.m.insts[id as usize].op, Op::Load(_)))
            .count();
        assert_eq!(load_count, 2, "cross-block duplicate LDS load after store must reuse");
        k.m.write();

        // 2. Empty dead diamond collapses completely into a single straight-line block.
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let fty = m.func_ty(i32t, vec![i32t, i32t]);
        m.ptr(fty);
        let reads = m.function("dx.op.bufferLoad.i32", fty, Some(Attr::ReadOnly), false);
        let writes = m.function("dx.op.bufferStore.i32", fty, Some(Attr::NoUnwind), false);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let b = m.new_block();
        let (one, two) = (m.i32(1), m.i32(2));
        let x = m.call(b, reads, vec![one, one]);
        let y = m.call(b, reads, vec![two, two]);
        let c = m.cmp(b, pred::IULT, x, y);
        let (then, other, join) = (m.new_block(), m.new_block(), m.new_block());
        m.terminate(b, Term::CondBr(c, then, other));
        let _dead_then = m.bin(then, Bin::Add, x, y);
        let _dead_other = m.bin(other, Bin::Xor, x, y);
        m.terminate(then, Term::Br(join));
        m.terminate(other, Term::Br(join));
        let p = m.phi(join, i32t);
        m.set_phi(p, vec![(x, then), (x, other)]);
        m.call(join, writes, vec![p, y]);
        m.terminate(join, Term::Ret);
        m.optimise(ALL);
        assert_eq!(m.reached().iter().filter(|&&r| r).count(), 1);
        assert!(matches!(m.blocks[b].term, Some(Term::Ret)));
        assert_eq!(stores(&m, b), [[x, y]]);
        m.write();

        // 3. Negative controls: live loop header and degenerate dead phi cycle.
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let (head, pre, dead_cyc, exit) =
            (k.m.new_block(), k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::Br(head));
        let iv = k.m.phi(head, i32t);
        let next = k.m.bin(head, Bin::Add, iv, k1);
        let more = k.m.cmp(head, pred::IULT, next, k4);
        k.m.terminate(head, Term::CondBr(more, head, pre));
        k.m.set_phi(iv, vec![(k0, k.b), (next, head)]);
        k.m.call(pre, k.writes, vec![next, k0]);
        k.m.terminate(pre, Term::Br(dead_cyc));
        let ca = k.m.phi(dead_cyc, i32t);
        let cb = k.m.phi(dead_cyc, i32t);
        k.m.set_phi(ca, vec![(cb, pre)]);
        k.m.set_phi(cb, vec![(ca, pre)]);
        k.m.call(dead_cyc, k.writes, vec![next, k1]);
        k.m.terminate(dead_cyc, Term::Br(exit));
        k.m.terminate(exit, Term::Ret);
        // Without DEAD first, dead phi cycle prevents merging `dead_cyc` into `pre`.
        k.m.optimise(FOLD);
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Br(t)) if t == dead_cyc));
        assert!(!k.m.blocks[dead_cyc].phis.is_empty());
        k.m.write();
        // With FULL passes, `drop_dead_insts` clears the dead cycle and coalesces cleanly.
        k.m.optimise(ALL);
        assert!(matches!(k.m.blocks[pre].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, pre), [[next, k0], [next, k1]]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_resolves_descending_block_phi_chain() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (one, two) = (k.m.i32(1), k.m.i32(2));
        let x_val = k.m.call(k.b, k.reads, vec![one, one]);
        let y_val = k.m.call(k.b, k.reads, vec![two, two]);
        let cond = k.m.cmp(k.b, pred::IULT, x_val, y_val);
        // Blocks in non-topological index order: chain `x(3) -> a(1) -> b(2)`.
        let a = k.m.new_block(); // 1
        let b = k.m.new_block(); // 2
        let x = k.m.new_block(); // 3
        let alt = k.m.new_block(); // 4
        k.m.terminate(k.b, Term::CondBr(cond, x, alt));
        k.m.call(alt, k.writes, vec![y_val, one]);
        k.m.terminate(alt, Term::Ret);

        // Allocate `p_b` before `p_a` so `p_b < p_a` in `insts`.
        let p_b = k.m.phi(b, i32t);
        let p_a = k.m.phi(a, i32t);
        k.m.set_phi(p_a, vec![(x_val, x)]);
        k.m.set_phi(p_b, vec![(p_a, a)]);

        k.m.terminate(x, Term::Br(a));
        k.m.terminate(a, Term::Br(b));
        k.m.call(b, k.writes, vec![p_b, two]);
        k.m.terminate(b, Term::Ret);

        k.m.optimise(FOLD | DEAD);
        let reached = k.m.reached();
        assert!(!reached[a] && !reached[b], "a and b must coalesce into x");
        assert!(reached[x]);
        assert!(matches!(k.m.blocks[x].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, x), [[x_val, two]]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_prune_then_coalesce_resolves_phi_via_repl() {
        // Exercises `prune()` -> `simplify_cfg` coalesce `repl` rewriting in one round.
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
        let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
        let true_k = k.m.bool(true);
        // Descending block indices: exit(3) -> alt(2) -> join `j`(1), dead `o`(4).
        let j = k.m.new_block(); // 1
        let alt = k.m.new_block(); // 2
        let exit = k.m.new_block(); // 3
        let o = k.m.new_block(); // 4
        k.m.terminate(k.b, Term::CondBr(true_k, j, o));
        k.m.terminate(o, Term::Br(j));

        let phi = k.m.phi(j, i32t);
        k.m.set_phi(phi, vec![(v1, k.b), (v2, o)]);
        let cond_in = k.m.call(k.b, k.reads, vec![k2, k2]);
        let c = k.m.cmp(j, pred::IULT, phi, cond_in);
        k.m.terminate(j, Term::CondBr(c, exit, alt));

        k.m.call(alt, k.writes, vec![phi, k2]);
        k.m.terminate(alt, Term::Br(exit));
        let succ_phi = k.m.phi(exit, i32t);
        k.m.set_phi(succ_phi, vec![(phi, j), (k0, alt)]);
        k.m.call(exit, k.writes, vec![succ_phi, k1]);
        k.m.terminate(exit, Term::Ret);

        // Run `prune` + `simplify_cfg` directly (no `merge` beforehand) so `repl` fires.
        assert!(k.m.prune());
        assert!(k.m.simplify_cfg(None));
        let reached = k.m.reached();
        assert!(!reached[j] && !reached[o], "j must coalesce into entry after prune");
        let Some(Term::CondBr(term_c, _, _)) = k.m.blocks[k.b].term else {
            panic!("expected CondBr in entry");
        };
        let &Op::Cmp(_, ca, _) = &k.m.insts[match term_c {
            V::Inst(id) => id as usize,
            _ => panic!("expected cmp inst as condition"),
        }]
        .op
        else {
            panic!("expected cmp op");
        };
        assert_eq!(ca, v1, "cmp operand must resolve through repl to v1");
        assert_eq!(stores(&k.m, alt), [[v1, k2]], "store operand must resolve to v1");
        let Op::Phi(inc) = &k.m.insts[match succ_phi {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi inst"),
        }]
        .op
        else {
            panic!("expected phi");
        };
        assert_eq!(inc, &[(v1, k.b), (k0, alt)], "successor phi must rewrite operand and block");
        k.m.write();
    }

    #[test]
    fn simplify_cfg_condbr_same_target_agreeing_phis_folds() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k2) = (k.m.i32(0), k.m.i32(1), k.m.i32(2));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let b = k.m.new_block();
        let z = k.m.new_block();
        let t = k.m.new_block();
        let br_c = k.m.cmp(b, pred::IULT, y, k2);
        k.m.terminate(k.b, Term::CondBr(cond, b, z));
        k.m.terminate(b, Term::CondBr(br_c, t, t));
        k.m.terminate(z, Term::Br(t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(x, b), (x, b), (y, z)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        assert!(k.m.simplify_cfg(None));
        assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(x, b), (y, z)]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_condbr_same_target_disagreeing_phis_kept() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let b = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b));
        k.m.terminate(b, Term::CondBr(cond, t, t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(x, b), (y, b)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, c)) if a == t && c == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc.len(), 2);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_condbr_self_loop_same_target() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::IULT, x, k1);
        let b = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b));
        k.m.call(b, k.writes, vec![x, k0]);
        k.m.terminate(b, Term::CondBr(cond, b, b));

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[k.b] && reached[b], "loop entry k.b and self-loop b remain distinct");
        assert!(matches!(k.m.blocks[b].term, Some(Term::Br(dst)) if dst == b));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_thread_into_existing_pred_target_phi_free() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let y = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, x, y);
        let e = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e, t));
        k.m.terminate(e, Term::Br(t));
        k.m.call(t, k.writes, vec![x, k1]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(!reached[e] && !reached[t]);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, k.b), [[x, k1]]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_no_thread_into_phi_target() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let v1 = k.m.call(k.b, k.reads, vec![k0, k0]);
        let v2 = k.m.call(k.b, k.reads, vec![k1, k1]);
        let cond = k.m.cmp(k.b, pred::IULT, v1, v2);
        let e = k.m.new_block();
        let t = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e, t));
        k.m.terminate(e, Term::Br(t));
        let p = k.m.phi(t, i32t);
        k.m.set_phi(p, vec![(v1, e), (v2, k.b)]);
        k.m.call(t, k.writes, vec![p, k0]);
        k.m.terminate(t, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[e] && reached[t], "empty edge block e must stay for t's phi");
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::CondBr(_, a, b)) if a == e && b == t));
        let Op::Phi(inc) = &k.m.insts[match p {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(v1, e), (v2, k.b)]);
        k.m.write();
    }

    #[test]
    fn simplify_cfg_trampoline_cycle_terminates() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cond = k.m.cmp(k.b, pred::IULT, x, k1);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cond, e1, exit));
        k.m.terminate(e1, Term::Br(e2));
        k.m.terminate(e2, Term::Br(e1));
        k.m.call(exit, k.writes, vec![x, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        let live_empty: Vec<usize> = [e1, e2].into_iter().filter(|&b| reached[b]).collect();
        assert_eq!(live_empty.len(), 1, "cycle collapses to a single self-loop block");
        let rep = live_empty[0];
        assert!(matches!(k.m.blocks[rep].term, Some(Term::Br(dst)) if dst == rep));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_trampoline_chain_descending_indices() {
        let mut k = kit();
        let (k0, k1, k2, k3, k4, k5) = (
            k.m.i32(0),
            k.m.i32(1),
            k.m.i32(2),
            k.m.i32(3),
            k.m.i32(4),
            k.m.i32(5),
        );
        let x = k.m.call(k.b, k.reads, vec![k0, k0]);
        let c0 = k.m.cmp(k.b, pred::IULT, x, k1);
        let c1 = k.m.cmp(k.b, pred::IULT, x, k2);
        let c2 = k.m.cmp(k.b, pred::IULT, x, k3);
        let c3 = k.m.cmp(k.b, pred::IULT, x, k4);
        let c4 = k.m.cmp(k.b, pred::IULT, x, k5);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let e3 = k.m.new_block();
        let t = k.m.new_block();
        let p0 = k.m.new_block();
        let p1 = k.m.new_block();
        let p2 = k.m.new_block();
        let p3 = k.m.new_block();
        let p4 = k.m.new_block();
        // Every node in `e3 -> e2 -> e1 -> t` has `pred_count >= 2` (e3: 3, e2: 2, e1: 2, t: 2),
        // blocking Step 2 coalescing so Step 3 threads `p4`, folds `p0`/`p2`, and reaps `e3 -> e2 -> e1`.
        k.m.terminate(k.b, Term::CondBr(c0, p0, p1));
        k.m.call(p0, k.writes, vec![x, k0]);
        k.m.terminate(p0, Term::CondBr(c1, e3, e2));
        k.m.call(p1, k.writes, vec![x, k1]);
        k.m.terminate(p1, Term::CondBr(c2, p2, p3));
        k.m.call(p2, k.writes, vec![x, k2]);
        k.m.terminate(p2, Term::CondBr(c3, e3, e1));
        k.m.call(p3, k.writes, vec![x, k3]);
        k.m.terminate(p3, Term::CondBr(c4, p4, t));
        k.m.call(p4, k.writes, vec![x, k4]);
        k.m.terminate(p4, Term::Br(e3));
        k.m.terminate(e3, Term::Br(e2));
        k.m.terminate(e2, Term::Br(e1));
        k.m.terminate(e1, Term::Br(t));
        k.m.call(t, k.writes, vec![x, k0]);
        k.m.terminate(t, Term::Ret);

        assert!(k.m.simplify_cfg(None));
        let reached = k.m.reached();
        assert!(!reached[e3] && !reached[e2] && !reached[e1] && reached[t]);
        assert!(matches!(k.m.blocks[p0].term, Some(Term::Br(dst)) if dst == t));
        assert!(matches!(k.m.blocks[p2].term, Some(Term::Br(dst)) if dst == t));
        assert!(matches!(k.m.blocks[p4].term, Some(Term::Br(dst)) if dst == t));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_coalesces_latch_into_header_self_loop() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let h = k.m.new_block();
        let l = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h));
        let iv = k.m.phi(h, i32t);
        k.m.terminate(h, Term::Br(l));
        let next = k.m.bin(l, Bin::Add, iv, k1);
        let c = k.m.cmp(l, pred::IULT, next, k4);
        k.m.terminate(l, Term::CondBr(c, h, exit));
        k.m.set_phi(iv, vec![(k0, k.b), (next, l)]);
        k.m.call(exit, k.writes, vec![next, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[h] && !reached[l], "latch l must coalesce into h");
        let Op::Phi(inc) = &k.m.insts[match iv {
            V::Inst(id) => id as usize,
            _ => panic!("expected phi"),
        }]
        .op
        else {
            panic!("expected phi op");
        };
        assert_eq!(inc, &[(k0, k.b), (next, h)]);
        k.m.single_latches();
        k.m.write();
    }

    #[test]
    fn simplify_cfg_ignores_unreachable_preds_fold_only_and_dead() {
        for passes in [FOLD, ALL] {
            let mut k = kit();
            let i32t = k.m.int(32);
            let (k0, k1) = (k.m.i32(0), k.m.i32(1));
            let x = k.m.call(k.b, k.reads, vec![k0, k0]);
            let c = k.m.cmp(k.b, pred::IULT, x, k1);
            let b = k.m.new_block();
            let u1 = k.m.new_block();
            let u2 = k.m.new_block();
            k.m.terminate(k.b, Term::Br(b));
            let p = k.m.phi(b, i32t);
            k.m.set_phi(p, vec![(x, k.b)]);
            k.m.call(b, k.writes, vec![p, k0]);
            k.m.terminate(b, Term::Ret);
            // Unreachable cycle referencing `p` and branching into `b`.
            let bt = k.m.bool(true);
            let uc = k.m.bin(u1, Bin::Xor, c, bt);
            let _ = k.m.bin(u1, Bin::Add, p, k1);
            k.m.terminate(u1, Term::CondBr(uc, u2, b));
            k.m.terminate(u2, Term::Br(u1));

            k.m.optimise(passes);
            k.m.write();
        }
    }

    #[test]
    fn simplify_cfg_preserves_dedicated_loop_exit() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let init_v = k.m.call(k.b, k.reads, vec![k0, k0]);
        let init_c = k.m.cmp(k.b, pred::IULT, init_v, k4);
        let h = k.m.new_block();
        let exit_edge = k.m.new_block();
        let other_arm = k.m.new_block();
        let multi_exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(init_c, h, other_arm));
        let iv = k.m.phi(h, i32t);
        let next = k.m.bin(h, Bin::Add, iv, k1);
        let cont = k.m.cmp(h, pred::IULT, next, k4);
        k.m.terminate(h, Term::CondBr(cont, h, exit_edge));
        k.m.set_phi(iv, vec![(k0, k.b), (next, h)]);
        k.m.terminate(exit_edge, Term::Br(multi_exit));
        k.m.call(other_arm, k.writes, vec![init_v, k1]);
        k.m.terminate(other_arm, Term::Br(multi_exit));
        k.m.call(multi_exit, k.writes, vec![init_v, k0]);
        k.m.terminate(multi_exit, Term::Ret);

        k.m.optimise(ALL);
        let reached = k.m.reached();
        assert!(reached[exit_edge], "dedicated loop exit edge must be preserved");
        assert!(matches!(k.m.blocks[h].term, Some(Term::CondBr(_, back, ex)) if back == h && ex == exit_edge));
        k.m.write();
    }

    #[test]
    fn simplify_cfg_no_shared_latch_created() {
        let mut k = kit();
        let i32t = k.m.int(32);
        let (k0, k1, k4) = (k.m.i32(0), k.m.i32(1), k.m.i32(4));
        let h_out = k.m.new_block();
        let h_in = k.m.new_block();
        let l_out = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::Br(h_out));

        let iv_out = k.m.phi(h_out, i32t);
        let next_out = k.m.bin(h_out, Bin::Add, iv_out, k1);
        let cond_out = k.m.cmp(h_out, pred::IULT, next_out, k4);
        k.m.terminate(h_out, Term::CondBr(cond_out, h_in, exit));
        k.m.set_phi(iv_out, vec![(k0, k.b), (next_out, l_out)]);

        let iv_in = k.m.phi(h_in, i32t);
        let next_in = k.m.bin(h_in, Bin::Add, iv_in, k1);
        let cond_in = k.m.cmp(h_in, pred::IULT, next_in, k4);
        k.m.call(h_in, k.writes, vec![iv_in, iv_out]);
        k.m.terminate(h_in, Term::CondBr(cond_in, h_in, l_out));
        k.m.set_phi(iv_in, vec![(k0, h_out), (next_in, h_in)]);

        k.m.terminate(l_out, Term::Br(h_out));
        k.m.call(exit, k.writes, vec![next_out, k0]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        k.m.single_latches();
        let reached = k.m.reached();
        // Ensure no single block branches back to both h_out and h_in.
        for (b, blk) in k.m.blocks.iter().enumerate() {
            if !reached[b] {
                continue;
            }
            if let Some(Term::CondBr(_, t, f)) = blk.term {
                assert!(
                    !((t == h_in && f == h_out) || (t == h_out && f == h_in)),
                    "block {b} must not share a latch for both loops"
                );
            }
        }
        k.m.write();
    }

    #[test]
    fn optimise_final_dce_runs_after_last_cfg_change() {
        let mut k = kit();
        let (k0, k1) = (k.m.i32(0), k.m.i32(1));
        let dead_arg = k.m.call(k.b, k.reads, vec![k0, k0]);
        let cmp = k.m.cmp(k.b, pred::IULT, dead_arg, k1);
        let e1 = k.m.new_block();
        let e2 = k.m.new_block();
        let exit = k.m.new_block();
        k.m.terminate(k.b, Term::CondBr(cmp, e1, e2));
        k.m.terminate(e1, Term::Br(exit));
        k.m.terminate(e2, Term::Br(exit));
        k.m.call(exit, k.writes, vec![k0, k1]);
        k.m.terminate(exit, Term::Ret);

        k.m.optimise(ALL);
        assert!(matches!(k.m.blocks[k.b].term, Some(Term::Ret)));
        assert_eq!(stores(&k.m, k.b), [[k0, k1]]);
        assert!(
            !k.m.funcs.iter().any(|f| f.name == "dx.op.bufferLoad.i32"),
            "now-unused ReadOnly declaration must be dropped after final DCE"
        );
        k.m.write();
    }

    #[test]
    fn optimise_single_pass_flags_do_not_panic() {
        for flag in [DEAD, FOLD, FIRST, 0] {
            let mut m = build_random_module(7);
            m.optimise(flag);
            m.write();
        }
    }

    #[test]
    fn optimise_is_idempotent_with_cfg_simplification() {
        for seed in 0..30u64 {
            let mut m = build_random_module(seed);
            m.optimise(ALL);
            let b1 = m.write();
            m.optimise(ALL);
            let b2 = m.write();
            assert_eq!(b1, b2, "optimise(ALL) not idempotent on seed {seed}");
        }
    }

    #[test]
    fn loads_lanes_reuse_after_coalesce_but_not_across_join() {
        let build_wave_kit = || {
            let mut k = kit();
            let i1 = k.m.int(1);
            let i32t = k.m.int(32);
            let wty = k.m.func_ty(i1, vec![i32t, i1]);
            k.m.ptr(wty);
            let wave = k.m.function("waveAnyTrue.i1", wty, Some(Attr::ReadOnly), false);
            (k, wave)
        };
        let wave_calls = |m: &Module| -> usize {
            let reached = m.reached();
            m.blocks
                .iter()
                .enumerate()
                .filter(|&(b, _)| reached[b])
                .flat_map(|(_, blk)| blk.body.iter())
                .filter(|&&i| matches!(&m.insts[i as usize].op, Op::Call(f, _) if m.funcs[*f as usize].name == "waveAnyTrue.i1"))
                .count()
        };

        // 1. Coalesced `b -> b1` allows identical wave ops to merge within the combined block.
        let (mut k, wave) = build_wave_kit();
        let (k0, k1, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(101));
        let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
        let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
        let w1 = k.m.call(k.b, wave, vec![op101, bcond]);
        let b1 = k.m.new_block();
        k.m.terminate(k.b, Term::Br(b1));
        let w2 = k.m.call(b1, wave, vec![op101, bcond]);
        let s1 = k.m.select(b1, w1, k1, k0);
        let s2 = k.m.select(b1, w2, k1, k0);
        let sum = k.m.bin(b1, Bin::Add, s1, s2);
        k.m.call(b1, k.writes, vec![sum, k0]);
        k.m.terminate(b1, Term::Ret);
        k.m.optimise(ALL);
        assert_eq!(wave_calls(&k.m), 1, "wave ops must reuse once b -> b1 coalesces");
        k.m.write();

        // 2. Across a non-empty diamond join, `join` cannot reuse `b`'s wave op.
        let (mut k, wave) = build_wave_kit();
        let (k0, k1, k2, op101) = (k.m.i32(0), k.m.i32(1), k.m.i32(2), k.m.i32(101));
        let cond_src = k.m.call(k.b, k.reads, vec![k0, k0]);
        let bcond = k.m.cmp(k.b, pred::IULT, cond_src, k1);
        let w_pre = k.m.call(k.b, wave, vec![op101, bcond]);
        let (bt, bf, join) = (k.m.new_block(), k.m.new_block(), k.m.new_block());
        k.m.terminate(k.b, Term::CondBr(bcond, bt, bf));
        k.m.call(bt, k.writes, vec![k1, k0]);
        k.m.terminate(bt, Term::Br(join));
        k.m.call(bf, k.writes, vec![k2, k0]);
        k.m.terminate(bf, Term::Br(join));
        let w_join = k.m.call(join, wave, vec![op101, bcond]);
        let s_pre = k.m.select(join, w_pre, k1, k0);
        let s_join = k.m.select(join, w_join, k1, k0);
        let sum = k.m.bin(join, Bin::Add, s_pre, s_join);
        k.m.call(join, k.writes, vec![sum, k1]);
        k.m.terminate(join, Term::Ret);
        k.m.optimise(ALL);
        assert_eq!(wave_calls(&k.m), 2, "wave op in join must not reuse pre-branch wave op");
        k.m.write();
    }

    /// A module with `main`'s entry block, `dx.op.binary.i32` declared, and `n` opaque
    /// 32-bit values (phis, whose bound is unknown).
    fn bounds_module(n: usize) -> (Module, usize, V, Vec<V>) {
        let mut m = Module::default();
        let i32t = m.int(32);
        let void = m.void();
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        m.function("main", main_ty, None, true);
        let fty = m.func_ty(i32t, vec![i32t, i32t, i32t]);
        m.ptr(fty);
        let binary = m.function("dx.op.binary.i32", fty, Some(Attr::ReadNone), false);
        let b = m.new_block();
        let inputs = (0..n).map(|_| m.phi(b, i32t)).collect();
        (m, b, binary, inputs)
    }

    #[test]
    fn u32_max_bounds_every_value_of_random_expressions() {
        let mut rng = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        for _ in 0..300 {
            let (mut m, b, binary, inputs) = bounds_module(3);
            // Each node: its value in the module, and how to evaluate it from the inputs.
            #[derive(Clone)]
            enum E {
                In(usize),
                K(u32),
                Bin(Bin, usize, usize),
                Min(usize, usize),
                Max(usize, usize),
                Sel(usize, usize),
                Zext8(usize),
            }
            let mut nodes: Vec<(V, E)> = inputs.iter().enumerate().map(|(n, &v)| (v, E::In(n))).collect();
            let i8t = m.int(8);
            let i32t = m.int(32);
            for _ in 0..12 {
                let pick = |r: u64, n: usize| (r % n as u64) as usize;
                let (x, y) = (pick(next(), nodes.len()), pick(next(), nodes.len()));
                let small = [0u32, 1, 2, 3, 4, 5, 7, 16, 31, 255, 0xffff, 0x7fff_ffc0, u32::MAX][pick(next(), 13)];
                let e = match next() % 13 {
                    0 => E::K(small),
                    1 => E::Bin(Bin::And, x, y),
                    2 => E::Bin(Bin::Or, x, y),
                    3 => E::Bin(Bin::Xor, x, y),
                    4 => E::Bin(Bin::Add, x, y),
                    5 => E::Bin(Bin::Mul, x, y),
                    6 => E::Bin(Bin::Shl, x, y),
                    7 => E::Bin(Bin::LShr, x, y),
                    8 => E::Bin(Bin::AShr, x, y),
                    9 => E::Bin(Bin::URem, x, y),
                    10 => E::Min(x, y),
                    11 => E::Sel(x, y),
                    _ => if next() % 2 == 0 { E::Max(x, y) } else { E::Zext8(x) },
                };
                let v = match &e {
                    E::K(k) => m.i32(*k),
                    E::Bin(op, a, c) => m.bin(b, *op, nodes[*a].0, nodes[*c].0),
                    E::Min(a, c) | E::Max(a, c) => {
                        let code = m.i32(if matches!(e, E::Min(..)) { 40 } else { 39 });
                        m.call(b, binary, vec![code, nodes[*a].0, nodes[*c].0])
                    }
                    E::Sel(t, f) => {
                        let c = m.bool(true);
                        m.select(b, c, nodes[*t].0, nodes[*f].0)
                    }
                    E::Zext8(a) => {
                        let t = m.cast(b, Cast::Trunc, nodes[*a].0, i8t);
                        m.cast(b, Cast::ZExt, t, i32t)
                    }
                    E::In(_) => unreachable!(),
                };
                nodes.push((v, e));
            }
            // Evaluated as the host would; `None` where the result is not defined (a shift
            // by 32 or more, a remainder by zero), which no bound has to cover.
            fn eval(nodes: &[(V, E)], n: usize, ins: &[u32]) -> Option<u32> {
                Some(match &nodes[n].1 {
                    E::In(k) => ins[*k],
                    E::K(k) => *k,
                    E::Bin(op, a, c) => {
                        let (x, y) = (eval(nodes, *a, ins)?, eval(nodes, *c, ins)?);
                        match op {
                            Bin::And => x & y,
                            Bin::Or => x | y,
                            Bin::Xor => x ^ y,
                            Bin::Add => x.wrapping_add(y),
                            Bin::Mul => x.wrapping_mul(y),
                            Bin::Shl => x.checked_shl(y)?,
                            Bin::LShr => x.checked_shr(y)?,
                            Bin::AShr => (x as i32).checked_shr(y)? as u32,
                            Bin::URem => x.checked_rem(y)?,
                            _ => unreachable!(),
                        }
                    }
                    E::Min(a, c) => eval(nodes, *a, ins)?.min(eval(nodes, *c, ins)?),
                    E::Max(a, c) => eval(nodes, *a, ins)?.max(eval(nodes, *c, ins)?),
                    E::Sel(t, _) => eval(nodes, *t, ins)?,
                    E::Zext8(a) => eval(nodes, *a, ins)? & 0xff,
                })
            }
            for n in 0..nodes.len() {
                let bound = m.u32_max(nodes[n].0, 12);
                for _ in 0..40 {
                    let ins = [next() as u32, (next() % 64) as u32, [0, 1, u32::MAX, 0x8000_0000][(next() % 4) as usize]];
                    if let Some(x) = eval(&nodes, n, &ins) {
                        assert!(u64::from(x) <= bound, "value {x:#x} over bound {bound:#x}");
                    }
                }
            }
        }
    }

    #[test]
    fn umin_with_a_constant_over_the_bound_is_dropped() {
        // The drop is CAIPI_EXACT_FOLDS's: with it off the clamp stays.
        if !crate::emit::exact_folds() {
            return;
        }
        let (mut m, b, binary, inputs) = bounds_module(1);
        let x = inputs[0];
        let umin = m.i32(40);
        let last = m.i32(0x7fff_ffc0);
        // `((x + 800) >> 5) << 2`: at most 0x1fff_fffc (the sum may wrap; the shift bounds it).
        let k800 = m.i32(800);
        let (k5, k2) = (m.i32(5), m.i32(2));
        let sum = m.bin(b, Bin::Add, x, k800);
        let shifted = m.bin(b, Bin::LShr, sum, k5);
        let offset = m.bin(b, Bin::Shl, shifted, k2);
        let bounded = m.call(b, binary, vec![umin, offset, last]);
        // The opaque value itself, and `x << 4`, can exceed it: those stay.
        let raw = m.call(b, binary, vec![umin, x, last]);
        let k4 = m.i32(4);
        let wide = m.bin(b, Bin::Shl, x, k4);
        let wide = m.call(b, binary, vec![umin, wide, last]);
        // Constant first: the same.
        let masked = m.bin(b, Bin::And, x, last);
        let flipped = m.call(b, binary, vec![umin, last, masked]);
        let mut changed = false;
        let simplified = |m: &mut Module, v: V, changed: &mut bool| {
            let V::Inst(i) = v else { unreachable!() };
            m.simplify(i, changed)
        };
        assert_eq!(simplified(&mut m, bounded, &mut changed), Some(offset));
        assert_eq!(simplified(&mut m, raw, &mut changed), None);
        assert_eq!(simplified(&mut m, wide, &mut changed), None);
        assert_eq!(simplified(&mut m, flipped, &mut changed), Some(masked));
        // An unsigned maximum is left alone.
        let umax = m.i32(39);
        let max = m.call(b, binary, vec![umax, offset, last]);
        assert_eq!(simplified(&mut m, max, &mut changed), None);
    }

    /// A module for [`COALESCE`]: `main`'s block, a handle, and the calls the
    /// reads, clamps, uses and stores are.
    struct RawHarness {
        m: Module,
        b: usize,
        i32t: Ty,
        handle: V,
        raw_load_fn: V,
        bin_i32_fn: V,
        sink_fn: V,
        write_fn: V,
        undef_i32: V,
    }

    fn mk_raw_harness() -> RawHarness {
        let mut m = Module::default();
        let void = m.void();
        let i32t = m.int(32);
        let i8t = m.int(8);
        let f32t = m.float();
        let i8p = m.ptr(i8t);
        let handle_ty = m.named_struct("dx.types.Handle", vec![i8p]);
        let res_ret_ty = m.named_struct("dx.types.ResRet.f32", vec![f32t, f32t, f32t, f32t, i32t]);
        let function = |m: &mut Module, name: &str, ret: Ty, params: Vec<Ty>, attr: Option<Attr>, body: bool| {
            let ty = m.func_ty(ret, params);
            m.ptr(ty);
            m.function(name, ty, attr, body)
        };
        function(&mut m, "main", void, vec![], None, true);
        let b = m.new_block();
        m.blocks[b].term = Some(Term::Ret);
        let mk_h_fn = function(&mut m, "mk_handle", handle_ty, vec![], Some(Attr::ReadNone), false);
        let handle = m.call(b, mk_h_fn, vec![]);
        let raw_load_fn = function(
            &mut m,
            "dx.op.rawBufferLoad.f32",
            res_ret_ty,
            vec![i32t, handle_ty, i32t, i32t, i8t, i32t],
            Some(Attr::ReadOnly),
            false,
        );
        let bin_i32_fn = function(&mut m, "dx.op.binary.i32", i32t, vec![i32t, i32t, i32t], Some(Attr::ReadNone), false);
        let sink_fn = function(&mut m, "sink", void, vec![f32t], None, false);
        let write_fn = function(&mut m, "barrier_or_store", void, vec![], None, false);
        let undef_i32 = m.undef(i32t);
        RawHarness { m, b, i32t, handle, raw_load_fn, bin_i32_fn, sink_fn, write_fn, undef_i32 }
    }

    impl RawHarness {
        fn raw_load(&mut self, addr: V) -> (V, V) {
            let op = self.m.i32(139);
            let mask = self.m.i8(1);
            let align = self.m.i32(4);
            let call = self.m.call(self.b, self.raw_load_fn, vec![op, self.handle, addr, self.undef_i32, mask, align]);
            let val = self.m.extract(self.b, call, 0);
            (call, val)
        }

        fn binary(&mut self, code: u32, a: V, b: V) -> V {
            let op = self.m.i32(code);
            self.m.call(self.b, self.bin_i32_fn, vec![op, a, b])
        }

        fn umin(&mut self, a: V, b: V) -> V {
            self.binary(40, a, b)
        }

        fn sink(&mut self, v: V) {
            self.m.call(self.b, self.sink_fn, vec![v]);
        }

        fn unknown_i32(&mut self, name: &str) -> V {
            let ft = self.m.func_ty(self.i32t, vec![]);
            self.m.ptr(ft);
            let f = self.m.function(name, ft, Some(Attr::ReadOnly), false);
            self.m.call(self.b, f, vec![])
        }

        /// The mask of each raw read left in the block, in order.
        fn count_raw_loads(&self) -> Vec<u8> {
            self.m.blocks[self.b]
                .body
                .iter()
                .filter_map(|&i| {
                    let Op::Call(f, ref args) = self.m.insts[i as usize].op else {
                        return None;
                    };
                    (self.m.funcs[f as usize].name == "dx.op.rawBufferLoad.f32")
                        .then(|| self.m.int_k(args[4]).unwrap().1 as u8)
                })
                .collect()
        }

        /// The `dx.op.binary.i32` calls left in the block.
        fn binaries(&self) -> usize {
            self.m.blocks[self.b]
                .body
                .iter()
                .filter(|&&i| {
                    matches!(&self.m.insts[i as usize].op,
                        Op::Call(f, _) if self.m.funcs[*f as usize].name == "dx.op.binary.i32")
                })
                .count()
        }
    }

    #[test]
    fn coalesce_merges_out_of_order_bounded_loads_into_load4() {
        let mut h = mk_raw_harness();
        let raw_base = h.unknown_i32("base");
        let mask = h.m.i32(0xFFFF);
        let base = h.m.bin(h.b, Bin::And, raw_base, mask);
        let clamp = h.m.i32(0x7FFF_FFC0);
        let mut vals = Vec::new();
        for off in [8u32, 0, 12, 4] {
            let k = h.m.i32(off);
            let addr = h.m.bin(h.b, Bin::Add, base, k);
            let clamped = h.umin(addr, clamp);
            let (_, v) = h.raw_load(clamped);
            vals.push(v);
        }
        for v in vals {
            h.sink(v);
        }
        assert_eq!(h.count_raw_loads(), vec![1, 1, 1, 1]);
        h.m.optimise(DEAD | FOLD | REUSE | COALESCE);
        assert_eq!(h.count_raw_loads(), vec![15]);
        // Each use takes the component of its own offset: 8, 0, 12, 4.
        let comps: Vec<u32> = h.m.blocks[h.b]
            .body
            .iter()
            .filter_map(|&i| match h.m.insts[i as usize].op {
                Op::Call(f, ref args) if h.m.funcs[f as usize].name == "sink" => Some(args[0]),
                _ => None,
            })
            .map(|v| match v {
                V::Inst(e) => match h.m.insts[e as usize].op {
                    Op::Extract(_, n) => n,
                    _ => panic!("not a component"),
                },
                _ => panic!("not a component"),
            })
            .collect();
        assert_eq!(comps, [2, 0, 3, 1]);
        h.m.write();
    }

    #[test]
    fn coalesce_skips_unbounded_dynamic_base_that_can_wrap() {
        let mut h = mk_raw_harness();
        let base = h.unknown_i32("base");
        let k0 = h.m.i32(0);
        let k4 = h.m.i32(4);
        let a0 = h.m.bin(h.b, Bin::Add, base, k0);
        let a4 = h.m.bin(h.b, Bin::Add, base, k4);
        let (_, v0) = h.raw_load(a0);
        let (_, v4) = h.raw_load(a4);
        h.sink(v0);
        h.sink(v4);
        h.m.optimise(DEAD | FOLD | REUSE | COALESCE);
        assert_eq!(h.count_raw_loads(), vec![1, 1]);
    }

    #[test]
    fn coalesce_skips_shifted_run_when_later_offset_can_overflow() {
        let mut h = mk_raw_harness();
        let shift = h.m.i32(0xFFFF_FFFE);
        let emit_shifted = |h: &mut RawHarness, off: u32| -> V {
            let off_v = h.m.i32(off);
            let sum = h.m.bin(h.b, Bin::Add, off_v, shift);
            let ovf = h.m.cmp(h.b, pred::IULT, sum, shift);
            h.m.select(h.b, ovf, off_v, sum)
        };
        let a0 = emit_shifted(&mut h, 0);
        let a4 = emit_shifted(&mut h, 4);
        let (_, v0) = h.raw_load(a0);
        let (_, v4) = h.raw_load(a4);
        h.sink(v0);
        h.sink(v4);
        h.m.optimise(DEAD | COALESCE);
        assert_eq!(h.count_raw_loads(), vec![1, 1]);
    }

    #[test]
    fn coalesce_merges_bounded_shifted_run() {
        let mut h = mk_raw_harness();
        let raw_base = h.unknown_i32("base");
        let raw_shift = h.unknown_i32("shift");
        let m16 = h.m.i32(0xFFFF);
        let base = h.m.bin(h.b, Bin::And, raw_base, m16);
        let shift = h.m.bin(h.b, Bin::And, raw_shift, m16);
        let emit_shifted = |h: &mut RawHarness, off: u32| -> V {
            let k = h.m.i32(off);
            let off_v = h.m.bin(h.b, Bin::Add, base, k);
            let sum = h.m.bin(h.b, Bin::Add, off_v, shift);
            let ovf = h.m.cmp(h.b, pred::IULT, sum, shift);
            h.m.select(h.b, ovf, off_v, sum)
        };
        let a0 = emit_shifted(&mut h, 0);
        let a4 = emit_shifted(&mut h, 4);
        let (_, v0) = h.raw_load(a0);
        let (_, v4) = h.raw_load(a4);
        h.sink(v0);
        h.sink(v4);
        h.m.optimise(DEAD | FOLD | REUSE | COALESCE);
        assert_eq!(h.count_raw_loads(), vec![3]);
        h.m.write();
    }

    #[test]
    fn coalesce_does_not_cross_write_barrier() {
        let mut h = mk_raw_harness();
        let raw_base = h.unknown_i32("base");
        let mask = h.m.i32(0xFFFF);
        let base = h.m.bin(h.b, Bin::And, raw_base, mask);
        let k0 = h.m.i32(0);
        let k4 = h.m.i32(4);
        let a0 = h.m.bin(h.b, Bin::Add, base, k0);
        let (_, v0) = h.raw_load(a0);
        h.m.call(h.b, h.write_fn, vec![]);
        let a4 = h.m.bin(h.b, Bin::Add, base, k4);
        let (_, v4) = h.raw_load(a4);
        h.sink(v0);
        h.sink(v4);
        h.m.optimise(DEAD | FOLD | COALESCE);
        assert_eq!(h.count_raw_loads(), vec![1, 1]);
    }

    #[test]
    fn umin_folds_when_upper_bound_proves_clamp_redundant() {
        // The bound fold is CAIPI_EXACT_FOLDS's here.
        if !crate::emit::exact_folds() {
            return;
        }
        let mut h = mk_raw_harness();
        let x = h.unknown_i32("x");
        let mask = h.m.i32(0xFFFF);
        let masked = h.m.bin(h.b, Bin::And, x, mask);
        let sh = h.m.i32(4);
        let shifted = h.m.bin(h.b, Bin::Shl, masked, sh);
        let clamp = h.m.i32(0x7FFF_FFC0);
        let clamped = h.umin(shifted, clamp);
        let (_, v) = h.raw_load(clamped);
        h.sink(v);
        h.m.optimise(DEAD | FOLD);
        assert_eq!(h.binaries(), 0);
    }

    #[test]
    fn umin_preserved_when_value_can_exceed_bound() {
        let mut h = mk_raw_harness();
        let x = h.unknown_i32("x");
        let clamp = h.m.i32(0x7FFF_FFC0);
        let clamped = h.umin(x, clamp);
        let (_, v) = h.raw_load(clamped);
        h.sink(v);
        h.m.optimise(DEAD | FOLD);
        assert_eq!(h.binaries(), 1);
    }
}

/// [`COALESCE`] and the bounds of the host's tables on modules made as the
/// lowering makes them ([`crate::emit::shader::Shader`]).
#[cfg(test)]
mod coalesce_tests {
    use super::*;
    use crate::emit::shader::{CONSTANTS_REACH, SLOT_SHIFTS, SLOT_STRIDES_COUNT, SLOT_TABLES, Shader};

    /// The dword at byte `at` of raw view `h` as an integer, as the lowering reads one.
    fn read(s: &mut Shader, b: usize, h: V, at: V) -> V {
        let (iu, mask, align) = (s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
        let r = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, at, iu, mask, align]);
        let f = s.m.extract(b, r, 0);
        let i32t = s.t.i32;
        s.m.cast(b, Cast::Bitcast, f, i32t)
    }

    /// Dword `index` of the host's table at root SRV `slot` (`Lower::shift_at`'s read).
    fn table_dword(s: &mut Shader, b: usize, slot: u8, index: V) -> V {
        let last = s.m.i32(SLOT_STRIDES_COUNT - 1);
        let i32t = s.t.i32;
        let index = s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
        let two = s.m.i32(2);
        let byte = s.m.bin(b, Bin::Shl, index, two);
        let h = s.root_srv_handle(slot);
        read(s, b, h, byte)
    }

    /// A value the module cannot bound: a dword of the title's root view 0, masked by `mask`.
    fn data(s: &mut Shader, b: usize, mask: u32) -> V {
        let h = s.root_srv_handle(0);
        let at = s.m.i32(0);
        let x = read(s, b, h, at);
        let mask = s.m.i32(mask);
        s.m.bin(b, Bin::And, x, mask)
    }

    /// The masks of the raw reads through `h` in block `b`, in order.
    fn masks(m: &Module, b: usize, h: V) -> Vec<u64> {
        m.blocks[b]
            .body
            .iter()
            .filter_map(|&i| match &m.insts[i as usize].op {
                Op::Call(f, args) if m.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32" && args[1] == h => {
                    Some(m.int_k(args[4]).unwrap().1)
                }
                _ => None,
            })
            .collect()
    }

    /// `CAIPI_FIXED_CONSTANTS` (`Module::fixed_direct`): in a program that stores to a buffer,
    /// a direct constant's read (`t128`) in a block below one that made the same read is that
    /// read's value only with the flag; a read of the title's root view 0 never is.
    #[test]
    fn direct_constant_reads_are_fixed_only_with_the_flag() {
        use crate::emit::shader::SLOT_DIRECT_BASE;
        let reads = |fixed: bool, slot: u8| {
            let mut s = Shader::new(false);
            let (b, next) = (s.entry, s.m.new_block());
            let h = s.root_srv_handle(slot);
            let at = s.m.i32(16);
            let first = read(&mut s, b, h, at);
            let uav = s.root_uav_handle(0);
            let (zero, iu, mask, align) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
            let void = s.t.void;
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, iu, first, iu, iu, iu, mask, align]);
            s.m.terminate(b, Term::Br(next));
            let again = read(&mut s, next, h, at);
            s.op(next, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, at, iu, again, iu, iu, iu, mask, align]);
            s.m.terminate(next, Term::Ret);
            s.m.fixed_direct = fixed;
            s.m.optimise(MODULE);
            masks(&s.m, b, h).len() + masks(&s.m, next, h).len()
        };
        assert_eq!(reads(false, SLOT_DIRECT_BASE), 2);
        assert_eq!(reads(true, SLOT_DIRECT_BASE), 1);
        assert_eq!(reads(true, SLOT_DIRECT_BASE + 15), 1);
        assert_eq!(reads(true, 0), 2, "a title root view is no direct constant");
    }

    #[test]
    fn unsigned_min_and_max_of_constants_a_value_twice_and_their_ends_fold() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let x = data(&mut s, b, u32::MAX);
        let i32t = s.t.i32;
        let fold = |s: &mut Shader, code: u32, p: V, q: V| {
            let v = s.op(b, "binary.i32", Attr::ReadNone, i32t, code, &[p, q]);
            let V::Inst(i) = v else { unreachable!() };
            let mut changed = false;
            s.m.simplify(i, &mut changed)
        };
        let [k0, k5, k9, all] = [0, 5, 9, u32::MAX].map(|k| s.m.i32(k));
        assert_eq!(fold(&mut s, 39, k5, k9), Some(k9));
        assert_eq!(fold(&mut s, 40, k9, k5), Some(k5));
        assert_eq!(fold(&mut s, 39, x, x), Some(x));
        assert_eq!(fold(&mut s, 40, x, x), Some(x));
        assert_eq!(fold(&mut s, 39, x, k0), Some(x));
        assert_eq!(fold(&mut s, 39, k0, x), Some(x));
        assert_eq!(fold(&mut s, 39, x, all), Some(all));
        assert_eq!(fold(&mut s, 40, x, k0), Some(k0));
        assert_eq!(fold(&mut s, 40, all, x), Some(x));
        // A constant the value may pass on either side: kept.
        assert_eq!(fold(&mut s, 39, x, k5), None);
        assert_eq!(fold(&mut s, 40, x, k5), None);
    }

    #[test]
    fn a_view_shift_is_bounded_by_the_structure_mark_and_a_heap_offset_by_the_reach() {
        let mut s = Shader::new(false);
        let b = s.entry;
        let index = data(&mut s, b, u32::MAX);
        // A dword of the shifts' table: 0, 4, 8, 12 or the structure mark (0x80), not 12.
        let shift = table_dword(&mut s, b, SLOT_SHIFTS, index);
        assert_eq!(s.m.u32_max(shift, 12), 0x80);
        // The same read through the title's root view: unknown.
        let h0 = s.root_srv_handle(0);
        let two = s.m.i32(2);
        let at = s.m.bin(b, Bin::Shl, index, two);
        let other = read(&mut s, b, h0, at);
        assert_eq!(s.m.u32_max(other, 12), u64::from(u32::MAX));
        // `Lower::in_heap` of a list's word, and the select `Lower::listed_shift` makes.
        let word = table_dword(&mut s, b, SLOT_TABLES, index);
        let (zero, top, four) = (s.m.i32(0), s.m.i32(31), s.m.i32(4));
        let flag = s.m.bin(b, Bin::LShr, word, top);
        let in_heap = s.m.cmp(b, pred::NE, flag, zero);
        let offset = s.m.bin(b, Bin::Shl, word, four);
        let bytes = s.m.select(b, in_heap, offset, shift);
        assert_eq!(s.m.u32_max(bytes, 12), CONSTANTS_REACH);
        let at = s.m.select(b, in_heap, offset, zero);
        assert_eq!(s.m.u32_max(at, 12), CONSTANTS_REACH);
        // Not the word's own test, or the offset on the other side: unknown.
        let swapped = s.m.select(b, in_heap, shift, offset);
        assert_eq!(s.m.u32_max(swapped, 12), u64::from(u32::MAX));
        let flag_other = s.m.bin(b, Bin::LShr, other, top);
        let other_test = s.m.cmp(b, pred::NE, flag_other, zero);
        let wrong = s.m.select(b, other_test, offset, zero);
        assert_eq!(s.m.u32_max(wrong, 12), u64::from(u32::MAX));
        // A constant read at the offset: its clamp below 2 GiB cannot bind (exact folds).
        if crate::emit::exact_folds() {
            let k = s.m.i32(0xffc0);
            let row = s.m.bin(b, Bin::Add, at, k);
            let last = s.m.i32(RAW_OFFSET_CLAMP);
            let i32t = s.t.i32;
            let clamp = s.op(b, "binary.i32", Attr::ReadNone, i32t, 40, &[row, last]);
            let V::Inst(i) = clamp else { unreachable!() };
            let mut changed = false;
            assert_eq!(s.m.simplify(i, &mut changed), Some(row));
        }
    }
    /// How the reads' offsets take the view's shift (`Lower::shifted`): the plain sum (with
    /// the exact folds, where the offset leaves room for the shift), `UMax(t, t + shift)` (with
    /// them, where it may not), or the compare and select (without them).
    #[derive(Clone, Copy, Debug)]
    enum Form {
        Plain,
        Max,
        Select,
    }

    /// `t + shift` as `Lower::shifted` writes it in `form`.
    fn shifted(s: &mut Shader, b: usize, form: Form, t: V, shift: V) -> V {
        let biased = s.m.bin(b, Bin::Add, t, shift);
        match form {
            Form::Plain => biased,
            Form::Max => {
                let i32t = s.t.i32;
                s.op(b, "binary.i32", Attr::ReadNone, i32t, 39, &[t, biased])
            }
            Form::Select => {
                let wrapped = s.m.cmp(b, pred::IULT, biased, shift);
                s.m.select(b, wrapped, t, biased)
            }
        }
    }

    /// Stores four values to root UAV 2.
    fn store4(s: &mut Shader, b: usize, vals: [V; 4]) {
        let uav = s.root_uav_handle(2);
        let i32t = s.t.i32;
        let (zero, iu, mask, align) = (s.m.i32(0), s.m.undef(i32t), s.m.i8(15), s.m.i32(4));
        let void = s.t.void;
        let [a, c, d, e] = vals;
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, iu, a, c, d, e, mask, align]);
    }

    /// A compute program reading the dwords `base + 4k` (k in the order given) through root
    /// view 1, each offset shifted by the dword the shifts' table holds at `base`, `base` a
    /// value up to `base_mask`; and storing what it read. Returns it and view 1's handle.
    fn shifted_reads(form: Form, base_mask: u32, order: [u32; 4]) -> (Shader, V) {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let base = data(&mut s, b, base_mask);
        let shift = table_dword(&mut s, b, SLOT_SHIFTS, base);
        let h = s.root_srv_handle(1);
        let vals = order.map(|k| {
            let k = s.m.i32(4 * k);
            let t = s.m.bin(b, Bin::Add, base, k);
            let at = shifted(&mut s, b, form, t, shift);
            read(&mut s, b, h, at)
        });
        store4(&mut s, b, vals);
        s.m.terminate(b, Term::Ret);
        (s, h)
    }

    #[test]
    fn coalesce_merges_reads_through_a_view_shift_in_each_form() {
        for form in [Form::Plain, Form::Max, Form::Select] {
            for order in [[0, 1, 2, 3], [2, 0, 3, 1]] {
                let (mut s, h) = shifted_reads(form, 0xffff, order);
                assert_eq!(masks(&s.m, s.entry, h), [1, 1, 1, 1]);
                s.m.optimise(MODULE);
                assert_eq!(masks(&s.m, s.entry, h), [15], "{form:?} {order:?}");
                s.m.write();
                // Without the pass: as before.
                let (mut s, h) = shifted_reads(form, 0xffff, order);
                s.m.optimise(MODULE & !COALESCE);
                assert_eq!(masks(&s.m, s.entry, h), [1, 1, 1, 1]);
            }
        }
    }

    #[test]
    fn coalesce_bounds_a_view_shift_by_the_structure_mark() {
        for form in [Form::Plain, Form::Max, Form::Select] {
            // `0x7fff_ff3f + 12 + 0x80` passes the clamp (`0x7fff_ffc0`): a dword past the
            // first could be read at the clamp's constant, so none merge. With a
            // bound of 12 for the shift they would.
            let (mut s, h) = shifted_reads(form, 0x7fff_ff3f, [0, 1, 2, 3]);
            s.m.optimise(MODULE);
            assert_eq!(masks(&s.m, s.entry, h), [1, 1, 1, 1], "{form:?}");
            // `0x7fff_ff00 + 12 + 0x80` does not.
            let (mut s, h) = shifted_reads(form, 0x7fff_ff00, [0, 1, 2, 3]);
            s.m.optimise(MODULE);
            assert_eq!(masks(&s.m, s.entry, h), [15], "{form:?}");
        }
    }

    #[test]
    fn coalesced_programs_pass_the_validator() {
        let Ok(mut v) = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref())
        else {
            return;
        };
        for form in [Form::Plain, Form::Max, Form::Select] {
            let (s, _) = shifted_reads(form, 0xffff, [2, 0, 3, 1]);
            let mut dxil = s.finish();
            v.validate(&mut dxil).unwrap_or_else(|e| panic!("{form:?}: {e}"));
        }
    }

    /// A program whose one-dword reads may not merge: a gap, two views, an offset that can
    /// wrap, a store between, offsets the shift mark can take past the clamp.
    fn unmergeable() -> Shader {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let base = data(&mut s, b, 0xffff);
        let wide = data(&mut s, b, u32::MAX);
        let near = data(&mut s, b, 0x7fff_ff3f);
        let shift = table_dword(&mut s, b, SLOT_SHIFTS, base);
        let at = |s: &mut Shader, x: V, k: u32| {
            let k = s.m.i32(k);
            s.m.bin(b, Bin::Add, x, k)
        };
        let mut vals = Vec::new();
        // A gap: 0 and 8.
        let h = s.root_srv_handle(1);
        for k in [0, 8] {
            let a = at(&mut s, base, k);
            vals.push(read(&mut s, b, h, a));
        }
        // Two views.
        for (slot, k) in [(3, 0), (4, 4)] {
            let h = s.root_srv_handle(slot);
            let a = at(&mut s, base, k);
            vals.push(read(&mut s, b, h, a));
        }
        // An offset that can wrap.
        let h = s.root_srv_handle(5);
        for k in [0, 4] {
            let a = at(&mut s, wide, k);
            vals.push(read(&mut s, b, h, a));
        }
        // A store between.
        let h = s.root_srv_handle(6);
        let a = at(&mut s, base, 0);
        let first = read(&mut s, b, h, a);
        store4(&mut s, b, [first; 4]);
        let a = at(&mut s, base, 4);
        vals.push(read(&mut s, b, h, a));
        // The shift mark past the clamp.
        let h = s.root_srv_handle(7);
        for k in [0, 4] {
            let t = at(&mut s, near, k);
            let a = shifted(&mut s, b, Form::Plain, t, shift);
            vals.push(read(&mut s, b, h, a));
        }
        while vals.len() % 4 != 0 {
            vals.push(base);
        }
        for four in vals.chunks(4) {
            store4(&mut s, b, [four[0], four[1], four[2], four[3]]);
        }
        s.m.terminate(b, Term::Ret);
        s
    }

    #[test]
    fn coalesce_changes_nothing_where_no_reads_merge() {
        let mut without = unmergeable();
        without.m.optimise(MODULE & !COALESCE);
        let mut with = unmergeable();
        with.m.optimise(MODULE);
        assert_eq!(without.m.write(), with.m.write());
        let all_ones = with.m.blocks[with.entry].body.iter().all(|&i| match &with.m.insts[i as usize].op {
            Op::Call(f, args) if with.m.funcs[*f as usize].name == "dx.op.rawBufferLoad.f32" => {
                with.m.int_k(args[4]) == Some((8, 1))
            }
            _ => true,
        });
        assert!(all_ones);
    }

    #[test]
    fn fast_math_and_f16_more_pass_the_validator() {
        let Ok(mut v) = crate::emit::validator::Validator::load(crate::emit::validator::Validator::default_path().as_deref())
        else {
            eprintln!("dxil.dll not found — skipping validator check");
            return;
        };
        for fm in [0x1Cu64, 0x1Eu64, 0x1Fu64] {
            let prev_fm = crate::emit::TEST_FAST_MATH.replace(Some(fm));
            let mut s = Shader::new(false);
            s.threads = Some([64, 1, 1]);
            s.flags |= crate::emit::shader::flags::NATIVE_LOW_PRECISION;
            let b = s.entry;
            let f32t = s.t.f32;
            let f16t = s.m.half();
            let i16t = s.m.int(16);
            let h = s.root_srv_handle(0);
            let k0 = s.m.i32(0);
            let a = read(&mut s, b, h, k0);
            let x = s.m.cast(b, Cast::Bitcast, a, f32t);
            let k15 = s.m.f32(1.5f32.to_bits());
            let k05 = s.m.f32(0.5f32.to_bits());
            let k30 = s.m.f32(3.0f32.to_bits());
            let y = s.m.bin(b, Bin::Add, x, k15);
            let z = s.m.bin(b, Bin::Mul, y, k05);
            let q = s.m.bin(b, Bin::SDiv, z, k30);
            let r = s.m.bin(b, Bin::Sub, q, x);
            // Exercise native f16 unary (21..=29), binary (35, 36), fdiv, and ui/sitofp -> half.
            let mut hf = s.m.cast(b, Cast::FpTrunc, r, f16t);
            let one_h = s.m.f16(0x3C00);
            hf = s.m.bin(b, Bin::SDiv, one_h, hf);
            for op in [21u32, 22, 23, 24, 25, 26, 27, 28, 29] {
                hf = s.op(b, "unary.f16", Attr::ReadNone, f16t, op, &[hf]);
            }
            let hb = s.m.cast(b, Cast::UiToFp, a, f16t);
            let hc = s.m.cast(b, Cast::SiToFp, a, f16t);
            let mx = s.op(b, "binary.f16", Attr::ReadNone, f16t, 35, &[hf, hb]);
            let mn = s.op(b, "binary.f16", Attr::ReadNone, f16t, 36, &[mx, hc]);
            let bits16 = s.m.cast(b, Cast::Bitcast, mn, i16t);
            let out = s.m.cast(b, Cast::ZExt, bits16, s.t.i32);
            store4(&mut s, b, [out, out, out, out]);
            s.m.terminate(b, Term::Ret);
            let mut dxil = s.finish();
            crate::emit::TEST_FAST_MATH.set(prev_fm);
            v.validate(&mut dxil).unwrap_or_else(|e| panic!("fast_math={fm:#x}: {e}"));
        }
    }

    #[test]
    fn fast_math_folds_float_identities_and_fp_roundtrips() {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.m.fast_math = 0x1F;
        let b = s.entry;
        let f32t = s.t.f32;
        let f16t = s.m.half();
        let h = s.root_srv_handle(0);
        let k0 = s.m.i32(0);
        let raw = read(&mut s, b, h, k0);
        let x = s.m.cast(b, Cast::Bitcast, raw, f32t);
        let f0 = s.m.f32(0.0f32.to_bits());
        let f1 = s.m.f32(1.0f32.to_bits());
        let f2 = s.m.f32(2.0f32.to_bits());
        let add0 = s.m.bin(b, Bin::Add, x, f0);
        let mul1 = s.m.bin(b, Bin::Mul, add0, f1);
        let div2 = s.m.bin(b, Bin::SDiv, mul1, f2);
        let hx = s.m.cast(b, Cast::FpTrunc, div2, f16t);
        let hx32 = s.m.cast(b, Cast::FpExt, hx, f32t);
        let hx_back = s.m.cast(b, Cast::FpTrunc, hx32, f16t);
        let out_f = s.m.cast(b, Cast::FpExt, hx_back, f32t);
        let out_i = s.m.cast(b, Cast::Bitcast, out_f, s.t.i32);
        store4(&mut s, b, [out_i; 4]);
        s.m.terminate(b, Term::Ret);
        s.m.optimise(MODULE);
        // No fdiv should remain (turned into fmul * 0.5) and no redundant fptrunc(fpext) round-trip.
        let has_fdiv = s.m.blocks[b].body.iter().any(|&i| {
            matches!(s.m.insts[i as usize].op, Op::Bin(Bin::SDiv, ..))
        });
        assert!(!has_fdiv, "expected x / 2.0 to fold into x * 0.5");
        let truncs = s.m.blocks[b].body.iter().filter(|&&i| {
            matches!(s.m.insts[i as usize].op, Op::Cast(Cast::FpTrunc, ..))
        }).count();
        assert_eq!(truncs, 1, "expected redundant fptrunc(fpext(h)) to fold away");
    }
}
