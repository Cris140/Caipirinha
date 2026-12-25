//! The code of the stubs, written instruction by instruction: loads, hints
//! and the tests that keep them inside what the title's loop reads.
//!
//! Only what the stubs of [`super::sites`] use is here. Nothing written is
//! relative to where it stands: an address in the title's image is an
//! immediate ([`Code::image`]), so a stub is made before its place is known.
//!
//! Adapted from GPL-3.0 code of another project.

pub(super) const RAX: u8 = 0;
pub(super) const RCX: u8 = 1;
pub(super) const RDX: u8 = 2;
pub(super) const RBX: u8 = 3;
const RSP: u8 = 4;
pub(super) const RBP: u8 = 5;
pub(super) const RSI: u8 = 6;
pub(super) const RDI: u8 = 7;
pub(super) const R8: u8 = 8;
pub(super) const R9: u8 = 9;
pub(super) const R10: u8 = 10;
pub(super) const R11: u8 = 11;
pub(super) const R12: u8 = 12;
pub(super) const R13: u8 = 13;
pub(super) const R14: u8 = 14;
pub(super) const R15: u8 = 15;

/// The condition of a branch out of a step, as the first byte of its `jcc`.
#[derive(Clone, Copy)]
pub(super) enum If {
    Below = 0x72,
    AtLeast = 0x73,
    Zero = 0x74,
    NotZero = 0x75,
    NotAbove = 0x76,
    NotLess = 0x7d,
}

/// An operand in memory.
#[derive(Clone, Copy)]
pub(super) struct Mem {
    base: u8,
    index: Option<(u8, u8)>,
    disp: i32,
}

/// `[base + disp]`.
pub(super) fn at(base: u8, disp: i32) -> Mem {
    assert_ne!(base, RSP, "the stack is `stack`");
    Mem { base, index: None, disp }
}

/// `[base + index * scale + disp]`.
pub(super) fn by(base: u8, index: u8, scale: u8, disp: i32) -> Mem {
    assert_ne!(base, RSP, "the stack is `stack`");
    Mem { base, index: Some((index, scale)), disp }
}

/// `[rsp + disp]` as the title has it: the call to the stub took eight bytes.
pub(super) fn stack(disp: i32) -> Mem {
    Mem { base: RSP, index: None, disp: disp + 8 }
}

/// The instructions of a stub. A stub is made of steps: [`Code::leave`] ends
/// one early, [`Code::step`] is where it ends, and [`Code::stop`] ends all.
pub(super) struct Code {
    pub(super) bytes: Vec<u8>,
    /// Whether anything was loaded: a hint alone cannot fault.
    pub(super) loads: bool,
    base: usize,
    left: Vec<usize>,
    stopped: Vec<usize>,
}

impl Code {
    /// Code for the title's image mapped at `base`.
    pub(super) fn new(base: usize) -> Code {
        Code { bytes: Vec::new(), loads: false, base, left: Vec::new(), stopped: Vec::new() }
    }

    /// Goes on with what follows while the byte at `flag` is not 0.
    pub(super) fn open_by(&mut self, spare: u8, flag: usize) {
        self.value(spare, flag);
        self.pair_mem_zero(spare);
        self.stop(If::Zero);
    }

    /// Goes on with what follows while the byte is not 0 whose address is the
    /// word at `gate`.
    pub(super) fn open_through(&mut self, spare: u8, gate: usize) {
        self.value(spare, gate);
        self.op(true, &[0x8b], spare, at(spare, 0));
        self.pair_mem_zero(spare);
        self.stop(If::Zero);
    }

    /// `cmp byte ptr [reg], 0`.
    fn pair_mem_zero(&mut self, reg: u8) {
        self.op(false, &[0x80], 7, at(reg, 0));
        self.bytes.push(0);
    }

    fn value(&mut self, to: u8, value: usize) {
        self.bytes.extend([0x48 | to >> 3, 0xb8 | to & 7]);
        self.bytes.extend((value as u64).to_le_bytes());
    }

    /// The code, with every branch out of it landing behind it.
    pub(super) fn finish(mut self) -> Vec<u8> {
        self.step();
        let stopped = std::mem::take(&mut self.stopped);
        self.land(stopped);
        self.bytes
    }

    fn op(&mut self, wide: bool, opcode: &[u8], reg: u8, mem: Mem) {
        let Mem { base, index, disp } = mem;
        let rex = 0x40 | u8::from(wide) << 3 | (reg >> 3) << 2 | index.map_or(0, |(i, _)| i >> 3) << 1 | base >> 3;
        if rex != 0x40 {
            self.bytes.push(rex);
        }
        self.bytes.extend_from_slice(opcode);
        let reg = (reg & 7) << 3;
        let short = i8::try_from(disp);
        let mode = if short.is_ok() { 0x40 } else { 0x80 };
        match index {
            Some((index, scale)) => {
                assert!(index != RSP && scale.is_power_of_two() && scale <= 8);
                self.bytes.push(mode | reg | 4);
                self.bytes.push((scale.trailing_zeros() as u8) << 6 | (index & 7) << 3 | base & 7);
            }
            None if base & 7 == 4 => self.bytes.extend([mode | reg | 4, 0x24]),
            None => self.bytes.push(mode | reg | base & 7),
        }
        match short {
            Ok(short) => self.bytes.push(short as u8),
            Err(_) => self.bytes.extend(disp.to_le_bytes()),
        }
    }

    fn read(&mut self, wide: bool, opcode: &[u8], reg: u8, mem: Mem) {
        self.loads = true;
        self.op(wide, opcode, reg, mem);
    }

    fn pair(&mut self, wide: bool, opcode: &[u8], reg: u8, other: u8) {
        let rex = 0x40 | u8::from(wide) << 3 | (reg >> 3) << 2 | other >> 3;
        if rex != 0x40 {
            self.bytes.push(rex);
        }
        self.bytes.extend_from_slice(opcode);
        self.bytes.push(0xc0 | (reg & 7) << 3 | other & 7);
    }

    /// Asks for the line of `mem`, to read it.
    pub(super) fn touch(&mut self, mem: Mem) {
        self.op(false, &[0x0f, 0x18], 1, mem);
    }

    /// Asks for the line of `mem`, to write it.
    pub(super) fn touch_to_write(&mut self, mem: Mem) {
        self.op(false, &[0x0f, 0x0d], 1, mem);
    }

    pub(super) fn load(&mut self, to: u8, from: Mem) {
        self.read(true, &[0x8b], to, from);
    }

    pub(super) fn load_u32(&mut self, to: u8, from: Mem) {
        self.read(false, &[0x8b], to, from);
    }

    pub(super) fn load_u16(&mut self, to: u8, from: Mem) {
        self.read(false, &[0x0f, 0xb7], to, from);
    }

    pub(super) fn load_u8(&mut self, to: u8, from: Mem) {
        self.read(false, &[0x0f, 0xb6], to, from);
    }

    /// Writes `from` to `to`.
    pub(super) fn store(&mut self, to: Mem, from: u8) {
        self.op(true, &[0x89], from, to);
    }

    /// The address `rva` of the title's image.
    pub(super) fn image(&mut self, to: u8, rva: usize) {
        self.value(to, self.base + rva);
    }

    /// The 64 bits at `rva` in the title's image, which are always mapped.
    pub(super) fn global(&mut self, to: u8, rva: usize) {
        self.image(to, rva);
        self.load(to, at(to, 0));
    }

    pub(super) fn address(&mut self, to: u8, of: Mem) {
        self.op(true, &[0x8d], to, of);
    }

    pub(super) fn address_u32(&mut self, to: u8, of: Mem) {
        self.op(false, &[0x8d], to, of);
    }

    pub(super) fn copy_u32(&mut self, to: u8, from: u8) {
        self.pair(false, &[0x8b], to, from);
    }

    pub(super) fn add(&mut self, to: u8, more: Mem) {
        self.read(true, &[0x03], to, more);
    }

    pub(super) fn add_u8(&mut self, to: u8, more: i8) {
        self.pair(true, &[0x83], 0, to);
        self.bytes.push(more as u8);
    }

    pub(super) fn multiply(&mut self, to: u8, by: Mem) {
        self.read(false, &[0x0f, 0xaf], to, by);
    }

    pub(super) fn multiply_by(&mut self, to: u8, by: u8) {
        self.pair(false, &[0x0f, 0xaf], to, by);
    }

    pub(super) fn shift_left(&mut self, reg: u8, bits: u8) {
        self.pair(true, &[0xc1], 4, reg);
        self.bytes.push(bits);
    }

    pub(super) fn shift_right(&mut self, reg: u8, bits: u8) {
        self.pair(true, &[0xc1], 5, reg);
        self.bytes.push(bits);
    }

    /// `to = from >> by`, of 64 bits.
    pub(super) fn shift_right_by(&mut self, to: u8, from: u8, by: u8) {
        // shrx: the VEX prefix holds the high bits of the registers upside down.
        let high = !(to >> 3) << 7 | 0x40 | (!(from >> 3) & 1) << 5 | 0x02;
        self.bytes.extend([0xc4, high, 0x80 | (!by & 0xf) << 3 | 0x03, 0xf7, 0xc0 | (to & 7) << 3 | from & 7]);
    }

    /// The number of zeros below the lowest one of `reg`'s 32 bits.
    pub(super) fn lowest_bit(&mut self, reg: u8) {
        self.bytes.push(0xf3);
        self.pair(false, &[0x0f, 0xbc], reg, reg);
    }

    pub(super) fn not_u32(&mut self, reg: u8) {
        self.pair(false, &[0xf7], 2, reg);
    }

    pub(super) fn keep_bits(&mut self, reg: u8, bits: u32) {
        self.pair(false, &[0x81], 4, reg);
        self.bytes.extend(bits.to_le_bytes());
    }

    /// Clears the four lowest bits, where the title keeps marks; zero if
    /// nothing else was there.
    pub(super) fn aligned(&mut self, reg: u8) {
        self.pair(true, &[0x83], 4, reg);
        self.bytes.push(0xf0);
    }

    pub(super) fn compare(&mut self, reg: u8, with: u8) {
        self.pair(true, &[0x3b], reg, with);
    }

    pub(super) fn compare_u32(&mut self, reg: u8, with: u8) {
        self.pair(false, &[0x3b], reg, with);
    }

    pub(super) fn compare_mem(&mut self, reg: u8, with: Mem) {
        self.read(true, &[0x3b], reg, with);
    }

    /// `cmp [mem], reg`: the title's own order where its flags are kept.
    pub(super) fn compare_mem_with(&mut self, mem: Mem, reg: u8) {
        self.read(true, &[0x39], reg, mem);
    }

    pub(super) fn compare_mem_u32(&mut self, reg: u8, with: Mem) {
        self.read(false, &[0x3b], reg, with);
    }

    /// The 32 bits of `reg` with a value.
    pub(super) fn compare_to(&mut self, reg: u8, value: u32) {
        match i8::try_from(value) {
            Ok(value) => {
                self.pair(false, &[0x83], 7, reg);
                self.bytes.push(value as u8);
            }
            Err(_) => {
                self.pair(false, &[0x81], 7, reg);
                self.bytes.extend(value.to_le_bytes());
            }
        }
    }

    pub(super) fn test(&mut self, reg: u8, with: u8) {
        self.pair(true, &[0x85], with, reg);
    }

    pub(super) fn test_mem(&mut self, reg: u8, with: Mem) {
        self.read(true, &[0x85], reg, with);
    }

    pub(super) fn test_mem_u32(&mut self, reg: u8, with: Mem) {
        self.read(false, &[0x85], reg, with);
    }

    /// The bits `bits` of a byte in memory.
    pub(super) fn test_bits(&mut self, mem: Mem, bits: u8) {
        self.read(false, &[0xf6], 0, mem);
        self.bytes.push(bits);
    }

    /// A branch of two bytes, its distance to be written by [`Code::land`].
    fn branch(&mut self, when: If) -> usize {
        self.bytes.extend([when as u8, 0]);
        self.bytes.len()
    }

    /// Makes the branches that end at `from`, in the order they were written,
    /// come here. One too far for two bytes becomes one of six.
    fn land(&mut self, from: Vec<usize>) {
        for next in from.into_iter().rev() {
            let far = self.bytes.len() - next;
            if let Ok(far) = i8::try_from(far) {
                self.bytes[next - 1] = far as u8;
                continue;
            }
            let when = self.bytes[next - 2] + 0x10;
            let mut long = vec![0x0f, when];
            long.extend((far as u32).to_le_bytes());
            // Only branches before it are still to land, and none that has
            // landed goes over it ([`Code::stop`]).
            self.bytes.splice(next - 2..next, long);
        }
    }

    /// Ends the step here if so.
    pub(super) fn leave(&mut self, when: If) {
        let next = self.branch(when);
        self.left.push(next);
    }

    /// Ends the stub's hints here if so. Between steps only.
    pub(super) fn stop(&mut self, when: If) {
        assert!(self.left.is_empty(), "a stop inside a step");
        let next = self.branch(when);
        self.stopped.push(next);
    }

    /// Where a step ends.
    pub(super) fn step(&mut self) {
        let left = std::mem::take(&mut self.left);
        self.land(left);
    }

    /// Ends the step if the pointer in `reg` is null.
    pub(super) fn needs(&mut self, reg: u8) {
        self.test(reg, reg);
        self.leave(If::Zero);
    }

    /// [`Code::needs`], and the pointer at `disp` of what `reg` points to.
    pub(super) fn follow(&mut self, reg: u8, disp: i32) {
        self.needs(reg);
        self.load(reg, at(reg, disp));
    }
}
