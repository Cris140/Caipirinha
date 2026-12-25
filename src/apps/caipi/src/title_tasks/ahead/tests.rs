//! Each stub on lists made here, whose objects end where memory ends, with
//! the switch off and on, beside the title's own instructions; and over the
//! original image what the stubs count on: the code around each site, the
//! registers and flags free there, no branch into what a call covers.

use std::collections::BTreeMap;
use std::sync::atomic::AtomicU8;
use std::sync::{Mutex, MutexGuard, OnceLock};

use iced_x86::{
    Code as Op, Decoder, DecoderOptions, FlowControl, Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind,
    Register,
};

use super::code::*;
use super::*;
use crate::title_tasks::retail::{self, Frame};
use crate::title_tasks::world::{IMAGE, JUNK, PAGE, World, commit};
use crate::title_opt::{map_image_for_test, verify_image_spans};

mod lists;

/// A list a site walks: the registers and the stack with the item `index` of
/// `count` at hand.
struct Lists {
    name: &'static str,
    count: usize,
    lay: fn(&World, usize) -> Frame,
}

/// What a run of code did, instruction by instruction.
#[derive(Default)]
struct Trace {
    loads: Vec<(usize, usize)>,
    hints: Vec<usize>,
    instructions: usize,
}

/// Follows a site's covered instructions.
fn follow_title(world: &World, site: &Site, frame: &Frame) -> Trace {
    follow(world, site.old, world.image + site.at, frame, 0)
}

/// Follows a stub, as the call to it finds it: with a word more on the stack.
fn follow_stub(world: &World, stub: &Stub, at: usize, frame: &Frame) -> Trace {
    follow(world, &stub.code, at, frame, stub.hints.start)
}

/// Follows `code`, as it stands at `at`, from its first byte to its return or
/// its jump away, on `frame`. Every load must be of an object, of the image or
/// of the stack, but for those before `open`: the stub's look at its switch.
fn follow(world: &World, code: &[u8], at: usize, frame: &Frame, open: usize) -> Trace {
    let mut stack: Vec<u64> = frame.stack.to_vec();
    if open != 0 {
        stack.insert(0, 0);
    }
    let stack_at = stack.as_ptr() as usize;
    let stack_end = stack_at + stack.len() * 8;
    let mut regs = frame.regs;
    regs[4] = stack_at as u64;
    let (mut zero, mut below, mut less) = (false, false, false);
    let mut trace = Trace::default();
    let mut pos = 0;
    let number = |r: Register| r.full_register().number();
    let masked = |value: u64, size: usize| if size == 8 { value } else { value & ((1u64 << (size * 8)) - 1) };
    while pos < code.len() {
        let mut decoder = Decoder::with_ip(64, &code[pos..], (at + pos) as u64, DecoderOptions::NONE);
        let i = decoder.decode();
        assert!(!i.is_invalid(), "at {pos}");
        let opening = pos < open;
        pos += i.len();
        trace.instructions += 1;
        let memory = (0..i.op_count()).find(|&n| i.op_kind(n) == OpKind::Memory);
        let register = |r: Register, _, _| Some(if r.is_gpr() { regs[number(r)] } else { 0 });
        let address = memory.map_or(0, |n| i.virtual_address(n, 0, register).unwrap() as usize);
        let mut read = |regs: &[u64; 16], operand: u32| match i.op_kind(operand) {
            OpKind::Register => {
                let r = i.op_register(operand);
                assert!(!matches!(r, Register::AH | Register::BH | Register::CH | Register::DH));
                masked(regs[number(r)], r.size())
            }
            OpKind::Memory => {
                let len = i.memory_size().size();
                let on_stack = stack_at <= address && address < stack_end;
                let there = opening || on_stack || world.of_image(address) || world.holds(address, len);
                assert!(there, "a load outside, before {pos}: {address:#x}");
                if !on_stack && !opening {
                    trace.loads.push((address, len));
                }
                let mut bytes = [0; 8];
                // SAFETY: mapped: an object, the stack above, or put in the image by the test.
                unsafe { std::ptr::copy_nonoverlapping(address as *const u8, bytes.as_mut_ptr(), len) };
                u64::from_le_bytes(bytes)
            }
            _ => i.immediate(operand),
        };
        let write = |regs: &mut [u64; 16], value: u64| {
            let r = i.op_register(0);
            let old = regs[number(r)];
            regs[number(r)] = match r.size() {
                8 => value,
                4 => value as u32 as u64,
                2 => old & !0xffff | value & 0xffff,
                _ => old & !0xff | value & 0xff,
            };
        };
        let size = if i.op_kind(0) == OpKind::Register { i.op_register(0).size() } else { i.memory_size().size() };
        let jumps = match i.mnemonic() {
            Mnemonic::Ja => !below && !zero,
            Mnemonic::Jb => below,
            Mnemonic::Jae => !below,
            Mnemonic::Jbe => below || zero,
            Mnemonic::Je => zero,
            Mnemonic::Jne => !zero,
            Mnemonic::Jge => !less,
            Mnemonic::Ret | Mnemonic::Jmp | Mnemonic::Call => return trace,
            Mnemonic::Prefetcht0 | Mnemonic::Prefetchw => {
                trace.hints.push(address);
                false
            }
            Mnemonic::Mov if i.op_kind(0) == OpKind::Memory => {
                let on_stack = stack_at <= address && address < stack_end;
                assert!(on_stack || world.holds(address, 8), "a store outside, before {pos}");
                false
            }
            Mnemonic::Mov | Mnemonic::Movzx => {
                let value = read(&regs, 1);
                write(&mut regs, value);
                false
            }
            Mnemonic::Movsxd => {
                let value = read(&regs, 1) as u32 as i32 as i64 as u64;
                write(&mut regs, value);
                false
            }
            Mnemonic::Lea => {
                write(&mut regs, address as u64);
                false
            }
            Mnemonic::Cmp | Mnemonic::Test | Mnemonic::And | Mnemonic::Xor | Mnemonic::Add | Mnemonic::Imul => {
                let (a, b) = (read(&regs, 0), masked(read(&regs, 1), size));
                let signed = |value: u64| (value << (64 - size * 8)) as i64;
                match i.mnemonic() {
                    Mnemonic::Cmp => (zero, below, less) = (a == b, a < b, signed(a) < signed(b)),
                    Mnemonic::Test => (zero, below) = (a & b == 0, false),
                    Mnemonic::And => {
                        zero = a & b == 0;
                        write(&mut regs, a & b);
                    }
                    Mnemonic::Xor => write(&mut regs, a ^ b),
                    Mnemonic::Add => write(&mut regs, a.wrapping_add(b)),
                    _ => write(&mut regs, a.wrapping_mul(b)),
                }
                false
            }
            Mnemonic::Not => {
                let value = !read(&regs, 0);
                write(&mut regs, value);
                false
            }
            Mnemonic::Shl | Mnemonic::Shr => {
                let (value, by) = (read(&regs, 0), read(&regs, 1));
                write(&mut regs, if i.mnemonic() == Mnemonic::Shl { value << by } else { value >> by });
                false
            }
            Mnemonic::Shrx => {
                let (value, by) = (read(&regs, 1), read(&regs, 2));
                write(&mut regs, value >> (by & 63));
                false
            }
            Mnemonic::Tzcnt => {
                let value = read(&regs, 1) as u32;
                write(&mut regs, u64::from(value.trailing_zeros()));
                false
            }
            other => panic!("{other:?} at {pos}: not one a stub or a site has"),
        };
        if jumps {
            pos = i.near_branch64() as usize - at;
        }
    }
    trace
}

/// Every stub placed for one world, as [`install`] places them.
struct Placed {
    world: World,
    flag: &'static AtomicU8,
    /// The stub of each site, where it is, and the bytes that call it.
    stubs: Vec<(Stub, usize, Vec<u8>)>,
}

/// The one that all tests share, one at a time.
fn placed() -> (MutexGuard<'static, ()>, &'static Placed) {
    static ONE: Mutex<()> = Mutex::new(());
    static ALL: OnceLock<Placed> = OnceLock::new();
    static FLAG: AtomicU8 = AtomicU8::new(0);
    let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let all = ALL.get_or_init(|| {
        let world = World::new();
        let base = world.image;
        let mut guards = Vec::new();
        let stubs = SITES
            .iter()
            .map(|site| {
                let gate: &'static AtomicUsize = Box::leak(Box::new(AtomicUsize::new(FLAG.as_ptr() as usize)));
                let stub = site.stub(base, FLAG.as_ptr() as usize, gate.as_ptr() as usize);
                let to = caipi_loader::place_stub(base + site.at, &stub.code).unwrap();
                let (from, end) = (to + stub.hints.start, to + stub.hints.end);
                guards.push(net::Guard { from, to: end, gate, name: site.name });
                let new = caipi_loader::transfer(0xe8, base + site.at, site.old.len(), to).unwrap();
                if let End::Call(function) = site.end {
                    // mov r11d, 0x77; ret: what is called was called.
                    world.write_code(base + function, &[0x41, 0xbb, 0x77, 0, 0, 0, 0xc3]);
                }
                (stub, to, new)
            })
            .collect();
        net::guard(guards).unwrap();
        Placed { world, flag: &FLAG, stubs }
    });
    all.flag.store(0, Ordering::Relaxed);
    (one, all)
}

/// The status flags as LAHF and SETO AL leave them in AX.
fn flags_in_ax(flags: u32) -> u64 {
    use iced_x86::RflagsBits as Bits;
    let places = [(Bits::OF, 0), (Bits::CF, 8), (Bits::PF, 10), (Bits::AF, 12), (Bits::ZF, 14), (Bits::SF, 15)];
    places.into_iter().filter(|(bit, _)| flags & bit != 0).map(|(_, place)| 1 << place).sum()
}

/// Runs `code` at `at` on a copy of `frame`; gives the registers and the stack
/// behind it, whose last word is the flags.
fn run(world: &World, at: usize, code: &[u8], frame: &Frame) -> Frame {
    static STACK: [AtomicUsize; 64] = [const { AtomicUsize::new(0) }; 64];
    static RAX_WAS: AtomicUsize = AtomicUsize::new(0);
    let rax_was = (RAX_WAS.as_ptr() as u64).to_le_bytes();
    let word = |n: usize| (STACK[n].as_ptr() as u64).to_le_bytes();
    let mut all = code.to_vec();
    // mov [rax's], rax; lahf; seto al; mov [the last word], rax
    all.extend([&[0x48, 0xa3][..], &rax_was, &[0x9f, 0x0f, 0x90, 0xc0, 0x48, 0xa3], &word(63)].concat());
    for n in 0..63 {
        // mov rax, [rsp + n * 8]; mov [word n], rax
        all.extend([0x48, 0x8b, 0x84, 0x24]);
        all.extend((n as u32 * 8).to_le_bytes());
        all.extend([0x48, 0xa3]);
        all.extend(word(n));
    }
    // mov rax, [rax's]
    all.extend([&[0x48, 0xa1][..], &rax_was].concat());
    world.write_code(at, &all);
    commit(at + all.len(), 14);
    retail::stop(at + all.len());
    let mut frame = *frame;
    // SAFETY: the instructions of a site or a call to its stub, on memory laid
    // out for them; RSP is as it was behind them.
    unsafe { retail::run(at, &mut frame) };
    frame.stack = std::array::from_fn(|n| STACK[n].load(Ordering::Relaxed) as u64);
    frame.stack[63] &= flags_in_ax(!0);
    frame
}

fn wrong_so_far(name: &str) -> u32 {
    net::caught_so_far().into_iter().filter(|&(at, _)| at == name).map(|(_, n)| n).sum()
}

/// `frame` without what is not the title's behind the site: the registers the
/// stub may write, if no covered instruction does, and the flags none writes.
/// The title writes all of them before it reads them
/// ([`what_a_stub_writes_is_dead_where_it_stands`]).
fn kept(site: &Site, mut frame: Frame) -> Frame {
    let covered = decoded(site.old);
    // Of a call the test's own function returns, which writes R11.
    let anew = |i: &Instruction| i.op0_kind() == OpKind::Register && i.op0_register().size() >= 4;
    for &reg in site.free {
        let writes = |i: &Instruction| anew(i) && i.op0_register().full_register().number() == usize::from(reg);
        let compares = |i: &Instruction| matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test);
        if !covered.iter().any(|i| writes(i) && !compares(i)) {
            frame.regs[usize::from(reg)] = 0;
        }
    }
    let written = covered.iter().fold(0, |all, i| all | i.rflags_written() | i.rflags_cleared() | i.rflags_set());
    frame.stack[63] &= flags_in_ax(written);
    frame
}

fn lists_of(site: &Site) -> &'static Lists {
    lists::ALL.iter().find(|lists| lists.name == site.name).unwrap_or_else(|| panic!("no lists for {}", site.name))
}

/// With the switch off and on every register but the free ones, the flags and
/// the stack are what the title's instructions leave, at each place of each
/// list; no load goes wrong, though what the loop would skip holds junk and
/// nothing is mapped behind any object; and only objects are hinted.
#[test]
fn a_stub_leaves_what_the_title_leaves() {
    let (_one, all) = placed();
    let world = &all.world;
    let mut runs = 0;
    for (site, (stub, to, new)) in SITES.iter().zip(&all.stubs) {
        let lists = lists_of(site);
        let at = world.image + site.at;
        let before = wrong_so_far(site.name);
        let mut hinted = 0;
        for index in 0..lists.count {
            world.clear();
            let frame = (lists.lay)(world, index);
            follow_title(world, site, &frame);
            let expected = run(world, at, site.old, &frame);
            for on in [0, 1] {
                all.flag.store(on, Ordering::Relaxed);
                let got = run(world, at, new, &frame);
                assert_eq!(kept(site, got), kept(site, expected), "{} at {index}, switch {on}", site.name);
                let trace = follow_stub(world, stub, *to, &frame);
                assert!(on == 1 || trace.hints.is_empty(), "{}: a hint with the switch off", site.name);
                for hint in &trace.hints {
                    assert!(world.near(*hint), "{} at {index}: {hint:#x} is nothing's", site.name);
                }
                hinted += trace.hints.len();
                runs += 1;
            }
        }
        assert_eq!(wrong_so_far(site.name), before, "{}: a load went wrong", site.name);
        assert!(hinted > 0, "{}: nothing was hinted", site.name);
    }
    println!("{} sites, {runs} runs", SITES.len());
}

/// Whatever a stub loads on its way made a bad pointer, the title's registers
/// are still what its own instructions leave.
#[test]
fn a_load_that_goes_wrong_is_skipped() {
    let (_one, all) = placed();
    let world = &all.world;
    all.flag.store(1, Ordering::Relaxed);
    // The last page of the image's place, which no test puts anything in.
    let nowhere = world.image + IMAGE - PAGE;
    let (mut runs, mut sites) = (0, 0);
    for (site, (stub, to, new)) in SITES.iter().zip(&all.stubs) {
        let lists = lists_of(site);
        let at = world.image + site.at;
        let before = wrong_so_far(site.name);
        for index in 0..lists.count {
            world.clear();
            let frame = (lists.lay)(world, index);
            let own = follow_title(world, site, &frame).loads;
            let ours = follow_stub(world, stub, *to, &frame).loads;
            let expected = run(world, at, site.old, &frame);
            let titles = |&(at, len): &(usize, usize)| own.iter().any(|&(a, l)| a < at + len && at < a + l);
            for &(load, len) in ours.iter().filter(|load| load.1 == 8 && !titles(load)) {
                // SAFETY: a load the stub made of memory laid out here.
                let was = unsafe { (load as *const u64).read_unaligned() };
                for bad in [nowhere as u64, JUNK, 8] {
                    unsafe { (load as *mut u64).write_unaligned(bad) };
                    let got = run(world, at, new, &frame);
                    assert_eq!(kept(site, got), kept(site, expected), "{} at {index}: {load:#x}, {len}", site.name);
                    runs += 1;
                }
                unsafe { (load as *mut u64).write_unaligned(was) };
            }
        }
        sites += usize::from(wrong_so_far(site.name) > before);
    }
    println!("{runs} runs with a bad pointer, faults in {sites} sites");
    assert!(sites >= 25, "{sites}");
}

/// A place where loads go wrong again and again no longer tries.
#[test]
fn a_place_that_goes_wrong_too_often_is_shut() {
    let _one = placed().0;
    let world = World::new();
    static FLAG: AtomicU8 = AtomicU8::new(1);
    static GATE: AtomicUsize = AtomicUsize::new(0);
    GATE.store(FLAG.as_ptr() as usize, Ordering::Relaxed);
    let site = SITES.iter().find(|site| site.name == "linked 1").unwrap();
    let stub = site.stub(world.image, 0, GATE.as_ptr() as usize);
    let at = world.image + site.at;
    let to = caipi_loader::place_stub(at, &stub.code).unwrap();
    let guard = net::Guard { from: to + stub.hints.start, to: to + stub.hints.end, gate: &GATE, name: "shut" };
    net::guard(vec![guard]).unwrap();
    let new = caipi_loader::transfer(0xe8, at, site.old.len(), to).unwrap();
    // The covered loads are of the start of a page, the stub's of the one
    // before, where nothing is.
    let mut frame = Frame::new();
    frame.regs[15] = (world.placed(0x10, true) - 8) as u64;
    for _ in 0..net::MOST + 100 {
        run(&world, at, &new, &frame);
    }
    assert_eq!(wrong_so_far("shut"), net::MOST + 1);
}

/// The instructions of `code`, with their places in it.
fn decoded(code: &[u8]) -> Vec<Instruction> {
    let mut decoder = Decoder::new(64, code, DecoderOptions::NONE);
    std::iter::from_fn(|| decoder.can_decode().then(|| decoder.decode())).collect()
}

/// What a stub adds to an iteration of its loop, for the hand-in: the
/// instructions it runs with the switch off, and with it on the least and the
/// most over the lists, the call included and the title's own not.
#[test]
fn what_each_stub_adds() {
    let (_one, all) = placed();
    let world = &all.world;
    println!("{:14} {:>9} {:>4} {:>9} {:>6} {:>6} {:>6}", "site", "rva", "off", "on", "loads", "hints", "bytes");
    for (site, (stub, to, _)) in SITES.iter().zip(&all.stubs) {
        let lists = lists_of(site);
        let own = decoded(site.old).len();
        let mut on = Vec::new();
        let (mut off, mut loads, mut hints) = (0, 0, 0);
        for index in 0..lists.count {
            world.clear();
            let frame = (lists.lay)(world, index);
            for flag in [0, 1] {
                all.flag.store(flag, Ordering::Relaxed);
                let trace = follow_stub(world, stub, *to, &frame);
                let added = trace.instructions + 1 - own;
                if flag == 0 {
                    off = added;
                    continue;
                }
                on.push(added);
                loads = loads.max(trace.loads.len());
                hints = hints.max(trace.hints.len());
            }
        }
        let on = format!("{}-{}", on.iter().min().unwrap(), on.iter().max().unwrap());
        println!("{:14} {:#9x} {off:4} {on:>9} {loads:6} {hints:6} {:6}", site.name, site.at, stub.code.len());
    }
}

/// The covered instructions a stub does as they are name neither RSP nor RIP,
/// which are others inside it, and every site has room for a call.
#[test]
fn covered_instructions_can_be_moved() {
    for (n, site) in SITES.iter().enumerate() {
        assert!((5..=19).contains(&site.old.len()));
        assert!(site.within.0 <= site.at && site.at + site.old.len() <= site.within.1, "{}", site.name);
        assert!(!SITES[..n].iter().any(|other| other.name == site.name), "{} twice", site.name);
        let instructions = decoded(site.old);
        assert_eq!(instructions.iter().map(Instruction::len).sum::<usize>(), site.old.len());
        let moves = |i: &Instruction| {
            i.is_ip_rel_memory_operand() || i.flow_control() != FlowControl::Next || {
                let mut info = InstructionInfoFactory::new();
                info.info(i).used_registers().iter().any(|r| r.register().full_register() == Register::RSP)
            }
        };
        match site.end {
            End::Old => assert!(!instructions.iter().any(moves), "{}", site.name),
            End::As(_) => assert!(instructions.iter().any(moves), "{}: could be as it is", site.name),
            End::Call(function) => {
                let call = Decoder::with_ip(64, site.old, site.at as u64, DecoderOptions::NONE).decode();
                assert_eq!((call.code(), call.near_branch64()), (Op::Call_rel32_64, function as u64));
            }
        }
    }
}

/// Which registers (by number) and status flags (CF PF AF ZF SF OF as in
/// RFLAGS) the title's code from `from` on may read before it writes them.
/// Follows every direct branch. A call reads its four argument registers and
/// loses the volatile ones and the flags; the probe of the stack reads RAX and
/// changes the flags alone; a return hands on RAX and what a
/// function must keep. Behind a jump through a register all is read.
fn alive(image: &[u8], from: usize) -> (u16, u32) {
    const STATUS: u32 = iced_x86::RflagsBits::CF
        | iced_x86::RflagsBits::PF
        | iced_x86::RflagsBits::AF
        | iced_x86::RflagsBits::ZF
        | iced_x86::RflagsBits::SF
        | iced_x86::RflagsBits::OF;
    const PROBE: u64 = 0x0564_7140;
    const ARGUMENTS: u16 = 1 << 1 | 1 << 2 | 1 << 8 | 1 << 9;
    const VOLATILE: u16 = ARGUMENTS | 1 | 1 << 10 | 1 << 11;
    let mut info = InstructionInfoFactory::new();
    // What each instruction reads, writes and goes on to.
    let mut code: BTreeMap<usize, (u16, u16, u32, u32, Vec<usize>)> = BTreeMap::new();
    let mut open = vec![from];
    while let Some(at) = open.pop() {
        if code.contains_key(&at) {
            continue;
        }
        let i = Decoder::with_ip(64, &image[at..at + 15], at as u64, DecoderOptions::NONE).decode();
        assert!(!i.is_invalid(), "{at:#x}");
        let (mut reads, mut writes) = (0u16, 0u16);
        for used in info.info(&i).used_registers() {
            let register = used.register();
            if !register.is_gpr() {
                continue;
            }
            let bit = 1 << register.full_register().number();
            match used.access() {
                OpAccess::Write if register.size() >= 4 => writes |= bit,
                // The rest of the register stays.
                OpAccess::Write | OpAccess::CondWrite | OpAccess::NoMemAccess | OpAccess::None => {}
                _ => reads |= bit,
            }
        }
        let (mut flags_read, mut flags_written) = (i.rflags_read() & STATUS, i.rflags_modified() & STATUS);
        let next = at + i.len();
        let after = match i.flow_control() {
            FlowControl::Next => vec![next],
            FlowControl::ConditionalBranch => vec![next, i.near_branch64() as usize],
            FlowControl::UnconditionalBranch => vec![i.near_branch64() as usize],
            FlowControl::Call if i.near_branch64() == PROBE => {
                reads |= 1;
                flags_written = STATUS;
                vec![next]
            }
            FlowControl::Call | FlowControl::IndirectCall => {
                reads |= ARGUMENTS;
                writes |= VOLATILE;
                flags_written = STATUS;
                vec![next]
            }
            FlowControl::Return => {
                reads |= !VOLATILE | 1;
                vec![]
            }
            FlowControl::Interrupt | FlowControl::Exception => vec![],
            FlowControl::IndirectBranch => {
                (reads, flags_read) = (!0, STATUS);
                vec![]
            }
            other => panic!("{other:?} at {at:#x}"),
        };
        open.extend(&after);
        code.insert(at, (reads, writes, flags_read, flags_written, after));
        assert!(code.len() < 200_000, "the walk got out of the function");
    }
    // Back from the reads to what is alive before each, until nothing changes.
    let mut before: BTreeMap<usize, (u16, u32)> = BTreeMap::new();
    loop {
        let mut changed = false;
        for (&at, (reads, writes, flags_read, flags_written, after)) in code.iter().rev() {
            let behind = after.iter().fold((0, 0), |all, next| {
                let next = before.get(next).copied().unwrap_or_default();
                (all.0 | next.0, all.1 | next.1)
            });
            let now = (reads | behind.0 & !writes, flags_read | behind.1 & !flags_written);
            changed |= before.insert(at, now) != Some(now);
        }
        if !changed {
            return before[&from];
        }
    }
}

/// The registers `code` writes, by bit.
fn written(code: &[u8]) -> u16 {
    let mut info = InstructionInfoFactory::new();
    let mut all = 0;
    for i in decoded(code) {
        for used in info.info(&i).used_registers() {
            assert!(used.register().is_gpr() || used.register().is_segment_register(), "{:?}", used.register());
            if !matches!(used.access(), OpAccess::Read | OpAccess::CondRead | OpAccess::NoMemAccess) {
                all |= 1 << used.register().full_register().number();
            }
        }
    }
    all
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn what_a_stub_writes_is_dead_where_it_stands() {
    let path = std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").expect("original image path");
    let (_, image) = map_image_for_test(&std::fs::read(path).expect("read original image"));
    let mut wrong = Vec::new();
    for site in &SITES {
        let stub = site.stub(0, 0, 0);
        let writes = written(&stub.code[..stub.hints.end]);
        let free = site.free.iter().fold(0u16, |all, reg| all | 1 << reg);
        let (registers, flags) = alive(&image, site.at);
        if writes != free || registers & free != 0 || flags != 0 || free & 1 << 4 != 0 {
            wrong.push(format!("{}: writes {writes:#x}, free {free:#x}, alive {registers:#x} {flags:#x}", site.name));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    // The walk does find what is alive: the register the loop of `materials`
    // goes by, and the flags before its first branch.
    assert_ne!(alive(&image, 0x04e6_6e60).0 & 1 << RBX, 0);
    let branch = decoded(&image[0x04e6_6e10..0x04e6_6e8e])
        .iter()
        .scan(0x04e6_6e10, |at, i| Some((std::mem::replace(at, *at + i.len()), i.flow_control())))
        .find(|(_, flow)| *flow == FlowControl::ConditionalBranch);
    assert_ne!(alive(&image, branch.unwrap().0).1, 0);
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn no_branch_enters_what_a_call_covers() {
    let path = std::env::var_os("CAIPI_PREFETCH_TEST_IMAGE").expect("original image path");
    let (info, mut image) = map_image_for_test(&std::fs::read(path).expect("read original image"));
    let base = image.as_ptr() as usize;
    let mut spans: Vec<_> =
        SITES.iter().map(|site| (site.at as u64, (site.at + site.old.len()) as u64, None)).collect();
    spans.sort_unstable();
    assert!(spans.windows(2).all(|pair| pair[0].1 <= pair[1].0), "two sites on one another");
    verify_image_spans(base, &info, &mut spans).expect("no branch into a covered instruction");
    // Another byte anywhere in the function refuses the stub.
    for site in &SITES {
        // SAFETY: the mapped image.
        assert_eq!(unsafe { site.check(base) }, Ok(()), "{}", site.name);
        for at in [site.within.0, site.at, site.at + site.old.len() - 1, site.within.1 - 1] {
            image[at] ^= 0x01;
            // SAFETY: as above.
            assert!(unsafe { site.check(image.as_ptr() as usize) }.is_err(), "{} at {at:#x}", site.name);
            image[at] ^= 0x01;
        }
    }
}

#[test]
#[ignore = "requires the original image via CAIPI_PREFETCH_TEST_IMAGE"]
fn the_original_image_takes_every_stub() {
    static FLAG: AtomicU8 = AtomicU8::new(0);
    let image = retail::map();
    // SAFETY: a copy of the image of this test's own, that nothing runs.
    unsafe {
        // Those that go in before: none may change what a stub was written for.
        let flag = FLAG.as_ptr() as usize;
        for place in [
            crate::title_tasks::deps::install,
            crate::title_tasks::objects::install,
            crate::title_tasks::small::install_spheres,
            crate::title_tasks::small::install_buckets,
            crate::title_tasks::sort::install,
        ] {
            assert_eq!(place(image, flag), Ok(()));
        }
        let ready = SITES.iter().filter(|site| site.check(image).is_ok()).count();
        assert_eq!(ready, SITES.len());
        install(image, FLAG.as_ptr() as usize).unwrap();
        for site in &SITES {
            let new = std::slice::from_raw_parts((image + site.at) as *const u8, site.old.len());
            assert_eq!(new[0], 0xe8, "{}", site.name);
            assert!(new[5..].iter().all(|&byte| byte == 0x90), "{}", site.name);
            assert!(site.check(image).is_err(), "{} would be placed twice", site.name);
        }
        assert!(install(image, FLAG.as_ptr() as usize).is_err());
    }
}

/// What a stub costs its loop when nothing has to be waited for: the title's
/// covered instructions, then the call with the switch off and on, at each
/// place of the list, and what a load that goes wrong costs.
#[test]
#[ignore = "times"]
fn times() {
    const COPIES: usize = 32;
    let (_one, all) = placed();
    let world = &all.world;
    let mut sums = [0.0; 3];
    for (site, (_, to, _)) in SITES.iter().zip(&all.stubs) {
        let lists = lists_of(site);
        let mut least = [0.0; 3];
        for index in 0..lists.count {
            world.clear();
            let frame = (lists.lay)(world, index);
            // Behind each copy the registers the covered instructions wrote
            // are again as they were: mov r64, imm64.
            let again: Vec<u8> = (0..16u8)
                .filter(|&reg| reg != 4 && written(site.old) & 1 << reg != 0)
                .flat_map(|reg| {
                    let value = frame.regs[usize::from(reg)].to_le_bytes();
                    [0x48 | reg >> 3, 0xb8 | reg & 7].into_iter().chain(value)
                })
                .collect();
            let at = world.image + site.at;
            let of = |copy: &dyn Fn(usize) -> Vec<u8>| {
                let mut code = Vec::new();
                for _ in 0..COPIES {
                    let one = copy(at + code.len());
                    code.extend(one);
                    code.extend(&again);
                }
                world.write_code(at, &code);
                commit(at + code.len(), 14);
                retail::stop(at + code.len());
                retail::time(|| {
                    let mut frame = frame;
                    // SAFETY: as in `run`.
                    unsafe { retail::run(at, &mut frame) };
                }) / COPIES as f64
            };
            let title = of(&|here| moved(site.old, at, here));
            let call = |here| caipi_loader::transfer(0xe8, here, site.old.len(), *to).unwrap().to_vec();
            let [off, on] = [0, 1].map(|flag| {
                all.flag.store(flag, Ordering::Relaxed);
                of(&call)
            });
            for (sum, time) in least.iter_mut().zip([title, off, on]) {
                *sum += time / lists.count as f64;
            }
        }
        let [title, off, on] = least;
        println!("{:12} title {title:.1} ns, ours {off:.1} ns off, {on:.1} ns on", site.name);
        sums.iter_mut().zip(least).for_each(|(sum, time)| *sum += time / SITES.len() as f64);
    }
    println!("all          title {:.1} ns, ours {:.1} ns off, {:.1} ns on", sums[0], sums[1], sums[2]);

    static GATE: AtomicUsize = AtomicUsize::new(0);
    GATE.store(all.flag.as_ptr() as usize, Ordering::Relaxed);
    let site = SITES.iter().find(|site| site.name == "linked 1").unwrap();
    let stub = site.stub(world.image, 0, GATE.as_ptr() as usize);
    let at = world.image + site.at;
    let to = caipi_loader::place_stub(at, &stub.code).unwrap();
    net::guard(vec![net::Guard { from: to + stub.hints.start, to: to + stub.hints.end, gate: &GATE, name: "timed" }])
        .unwrap();
    world.write_code(at, &caipi_loader::transfer(0xe8, at, site.old.len(), to).unwrap());
    retail::stop(at + site.old.len());
    let mut frame = Frame::new();
    frame.regs[15] = (world.placed(0x10, true) - 8) as u64;
    all.flag.store(1, Ordering::Relaxed);
    let fault = retail::time(|| {
        let mut frame = frame;
        // SAFETY: as in `run`.
        unsafe { retail::run(at, &mut frame) };
    });
    assert!(wrong_so_far("timed") > 0);
    println!("a load that goes wrong: title 0 ns, ours {fault:.0} ns");
}

/// `code` of `from` for `to`: its operands relative to RIP name what they did.
fn moved(code: &[u8], from: usize, to: usize) -> Vec<u8> {
    let mut code = code.to_vec();
    let mut end = 0;
    for i in decoded(&code.clone()) {
        end += i.len();
        if i.is_ip_rel_memory_operand() || i.flow_control() == FlowControl::Call {
            // The last four bytes: none of these has an immediate behind them.
            let there = i32::from_le_bytes(code[end - 4..end].try_into().unwrap());
            code[end - 4..end].copy_from_slice(&(there - (to - from) as i32).to_le_bytes());
        }
    }
    code
}
