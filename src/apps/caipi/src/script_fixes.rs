//! Script bug fixes & high-FPS script timing ported from EngineHook v3.1 (GPL-3.0-or-later)
//! for the retail Xbox Series build (`b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).
//!
//! - Patches broken mission/minigame/encounter script bytecode in memory when each script is linked
//!   (7 default-ON fixes: `fix_stunt_jumps`, `fix_lost_lines`, `fix_mission_mixups`,
//!   `fix_minigame_controls`, `fix_full_picks`, `fix_stuck_moments`, `fix_script_time`).
//! - `script-time`: scales frame-counted button prompts, waits, and mission reactions to match
//!   30 FPS real-world timing when running at 60+ FPS.
//!
//! Opt-out switches (both ON by default):
//! - `CAIPI_SCRIPT_FIXES=0`: disable all in-memory script patches and script-time.
//! - `CAIPI_SCRIPT_TIME=0`: disable only high-FPS script timing (keep bug fixes).

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

const RETAIL_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const FIX_ROWS_TOML: &str = include_str!("data/script-fix-rows.toml");
const TIME_ROWS_TOML: &str = include_str!("data/script-time-rows.toml");

/// Default-ON script fixes (proven bugs in retail scripts; uncertain/subjective fixes stay off).
const DEFAULT_ON_FIXES: &[&str] = &[
    "fix_stunt_jumps",
    "fix_lost_lines",
    "fix_mission_mixups",
    "fix_minigame_controls",
    "fix_full_picks",
    "fix_stuck_moments",
    "fix_script_time",
];

fn opt_out(key: &str) -> bool {
    std::env::var(key).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

// ============================================================================
// Frame-time clock for `script-time` (30 FPS console step scaling)
// ============================================================================

const CONSOLE_STEP: f64 = 1.0 / 30.0;
const SAME: f64 = 0.01;
const FRAMES: usize = 8192;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    Count,
    Mark,
    Step,
    Share,
    Power,
}

impl Rule {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "count" => Some(Self::Count),
            "mark" => Some(Self::Mark),
            "step" => Some(Self::Step),
            "share" => Some(Self::Share),
            "power" => Some(Self::Power),
            _ => None,
        }
    }

    fn admits(self, constant: f32) -> bool {
        match self {
            Self::Count | Self::Mark => (1.0..=500.0).contains(&constant) && constant.fract() == 0.0,
            Self::Step => constant.is_finite() && constant != 0.0,
            Self::Share => constant > 0.0 && constant < 1.0,
            Self::Power => constant.is_finite() && constant > 0.0,
        }
    }

    fn plain(self, constant: f32) -> u32 {
        match self {
            Self::Count | Self::Mark => constant as u32,
            Self::Step | Self::Share | Self::Power => constant.to_bits(),
        }
    }

    fn bits(self, constant: f32, before: u32, clock: &Clock) -> u32 {
        let k = f64::from(constant);
        let count = || {
            let frames = clock.frames(k * CONSOLE_STEP);
            if (f64::from(frames) - k).abs() <= k * SAME { constant as u32 } else { frames }
        };
        let frames = clock.step / CONSOLE_STEP;
        let value = match self {
            Self::Count => return count(),
            Self::Mark => {
                let now = count();
                return if now.abs_diff(before) > before / 8 { now } else { before };
            }
            _ if (frames - 1.0).abs() <= SAME => k,
            Self::Step => k * frames,
            Self::Share => 1.0 - (1.0 - k).powf(frames),
            Self::Power => k.powf(frames),
        };
        (value as f32).to_bits()
    }
}

struct Clock {
    ends: Vec<f64>,
    head: usize,
    step: f64,
}

impl Clock {
    fn new() -> Self {
        let ends = (0..FRAMES).map(|i| (i as f64 - (FRAMES - 1) as f64) * CONSOLE_STEP).collect();
        Self { ends, head: FRAMES - 1, step: CONSOLE_STEP }
    }

    fn add(&mut self, step: f32) {
        if !(step > 0.0 && step < 1.0) {
            return;
        }
        self.step = f64::from(step);
        let end = self.ends[self.head] + self.step;
        self.head = (self.head + 1) % FRAMES;
        self.ends[self.head] = end;
    }

    fn time(&self, count: usize) -> f64 {
        self.ends[self.head] - self.ends[(self.head + FRAMES - count) % FRAMES]
    }

    fn frames(&self, seconds: f64) -> u32 {
        let enough = seconds - self.step / 2.0;
        let (mut low, mut high) = (1, FRAMES - 1);
        while low < high {
            let middle = (low + high) / 2;
            if self.time(middle) >= enough { high = middle } else { low = middle + 1 }
        }
        low as u32
    }
}

// ============================================================================
// Zero-dependency TOML table parser for `script-fix-rows.toml` & `script-time-rows.toml`
// ============================================================================

#[derive(Clone, Copy, Debug)]
struct Slot {
    number: u8,
    rule: Rule,
    constant: f32,
}

#[derive(Debug)]
struct Edit {
    at: usize,
    from: Vec<u8>,
    to: Vec<u8>,
    slot: Option<u8>,
}

impl Edit {
    fn range(&self) -> Range<usize> {
        self.at..self.at + self.to.len()
    }
}

#[derive(Debug)]
struct Row {
    fix: String,
    script: u32,
    code_len: usize,
    function: Range<usize>,
    digest: blake3::Hash,
    edits: Vec<Edit>,
    told: AtomicBool,
}

const LOADS: [(usize, [u8; 2]); 2] = [(3, [0xE8, 0x5E]), (6, [0xEF, 0x4D])];

fn hex_bytes(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.is_empty() || b.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}

fn parse_int(s: &str) -> Option<u64> {
    let s = s.trim();
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(h, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn unquote(s: &str) -> Option<&str> {
    s.trim().strip_prefix('"')?.strip_suffix('"')
}

fn parse_edit_obj(inner: &str) -> Option<Edit> {
    let mut at = None;
    let mut from = None;
    let mut to = None;
    let mut slot = None;
    for part in inner.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (k, v) = part.split_once('=')?;
        match k.trim() {
            "at" => at = Some(parse_int(v)? as usize),
            "from" => from = Some(hex_bytes(unquote(v)?)?),
            "to" => to = Some(hex_bytes(unquote(v)?)?),
            "slot" => slot = Some(u8::try_from(parse_int(v)?).ok()?),
            _ => return None,
        }
    }
    Some(Edit { at: at?, from: from?, to: to?, slot })
}

fn parse_tables(text: &str) -> Result<(Vec<Row>, Vec<Slot>), &'static str> {
    enum Section {
        None,
        Slot { number: Option<u8>, rule: Option<Rule>, constant: Option<f32> },
        Row {
            fix: Option<String>,
            script: Option<u32>,
            code_len: Option<usize>,
            function: Option<usize>,
            function_len: Option<usize>,
            blake3: Option<String>,
            edits: Vec<Edit>,
            in_edits: bool,
        },
    }

    let mut slots = Vec::new();
    let mut rows = Vec::new();
    let mut cur = Section::None;

    let flush = |sec: Section, slots: &mut Vec<Slot>, rows: &mut Vec<Row>| -> Result<(), &'static str> {
        match sec {
            Section::None => Ok(()),
            Section::Slot { number, rule, constant } => {
                let s = Slot {
                    number: number.ok_or("slot missing number")?,
                    rule: rule.ok_or("slot missing rule")?,
                    constant: constant.ok_or("slot missing constant")?,
                };
                if !s.rule.admits(s.constant) {
                    return Err("slot constant out of range");
                }
                slots.push(s);
                Ok(())
            }
            Section::Row { fix, script, code_len, function, function_len, blake3, edits, .. } => {
                let fix = fix.ok_or("row missing fix")?;
                let script = script.ok_or("row missing script")?;
                let code_len = code_len.ok_or("row missing code_len")?;
                let f_start = function.ok_or("row missing function")?;
                let f_len = function_len.ok_or("row missing function_len")?;
                let f_end = f_start.checked_add(f_len).ok_or("row function overflow")?;
                if f_end > code_len || edits.is_empty() {
                    return Err("row bounds invalid");
                }
                let digest = blake3::Hash::from_hex(blake3.ok_or("row missing blake3")?).map_err(|_| "row bad blake3")?;
                for e in &edits {
                    let end = e.at.checked_add(e.to.len()).ok_or("edit overflow")?;
                    if e.at < f_start || end > f_end || e.to.is_empty() || e.from.len() != e.to.len() || e.from == e.to {
                        return Err("edit invalid");
                    }
                    let is_load = LOADS.iter().any(|(len, code)| e.to.len() == *len && e.to.starts_with(code));
                    if e.slot.is_some() != is_load {
                        return Err("edit slot mismatch");
                    }
                }
                rows.push(Row {
                    fix,
                    script,
                    code_len,
                    function: f_start..f_end,
                    digest,
                    edits,
                    told: AtomicBool::new(false),
                });
                Ok(())
            }
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[slot]]" {
            flush(cur, &mut slots, &mut rows)?;
            cur = Section::Slot { number: None, rule: None, constant: None };
            continue;
        }
        if line == "[[row]]" {
            flush(cur, &mut slots, &mut rows)?;
            cur = Section::Row {
                fix: None,
                script: None,
                code_len: None,
                function: None,
                function_len: None,
                blake3: None,
                edits: Vec::new(),
                in_edits: false,
            };
            continue;
        }
        match &mut cur {
            Section::Slot { number, rule, constant } => {
                let (k, v) = line.split_once('=').ok_or("slot expected key=val")?;
                match k.trim() {
                    "number" => *number = Some(u8::try_from(parse_int(v).ok_or("bad slot number")?).map_err(|_| "slot > 255")?),
                    "rule" => *rule = Some(Rule::parse(unquote(v).ok_or("bad rule str")?).ok_or("unknown rule")?),
                    "constant" => *constant = Some(v.trim().parse::<f32>().map_err(|_| "bad constant")?),
                    _ => return Err("unknown slot key"),
                }
            }
            Section::Row { fix, script, code_len, function, function_len, blake3, edits, in_edits } => {
                if *in_edits {
                    if line == "]" {
                        *in_edits = false;
                        continue;
                    }
                    let obj = line.trim_end_matches(',').trim();
                    let inner = obj.strip_prefix('{').and_then(|s| s.strip_suffix('}')).ok_or("bad edit line")?;
                    edits.push(parse_edit_obj(inner).ok_or("bad edit fields")?);
                    continue;
                }
                let (k, v) = line.split_once('=').ok_or("row expected key=val")?;
                let v = v.trim();
                match k.trim() {
                    "fix" => *fix = Some(unquote(v).ok_or("bad fix")?.to_owned()),
                    "script" => *script = Some(u32::try_from(parse_int(v).ok_or("bad script")?).map_err(|_| "script u32")?),
                    "code_len" => *code_len = Some(parse_int(v).ok_or("bad code_len")? as usize),
                    "function" => *function = Some(parse_int(v).ok_or("bad function")? as usize),
                    "function_len" => *function_len = Some(parse_int(v).ok_or("bad function_len")? as usize),
                    "blake3" => *blake3 = Some(unquote(v).ok_or("bad blake3")?.to_owned()),
                    "edits" => {
                        if v == "[" {
                            *in_edits = true;
                        } else if let Some(inner_arr) = v.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                            let obj = inner_arr.trim();
                            let inner = obj.strip_prefix('{').and_then(|s| s.strip_suffix('}')).ok_or("bad inline edit")?;
                            edits.push(parse_edit_obj(inner).ok_or("bad inline edit fields")?);
                        } else {
                            return Err("bad edits value");
                        }
                    }
                    _ => return Err("unknown row key"),
                }
            }
            Section::None => return Err("unexpected line before section"),
        }
    }
    flush(cur, &mut slots, &mut rows)?;

    slots.sort_by_key(|s| s.number);
    if !slots.windows(2).all(|w| w[0].number < w[1].number) {
        return Err("duplicate slot numbers");
    }
    rows.sort_by_key(|r| r.script);

    // Ensure no two edits in the same script overlap.
    let mut spans: Vec<_> = rows.iter().flat_map(|r| r.edits.iter().map(|e| (r.script, e.range()))).collect();
    spans.sort_by_key(|(s, r)| (*s, r.start));
    if spans.windows(2).any(|w| w[0].0 == w[1].0 && w[0].1.end > w[1].1.start) {
        return Err("overlapping script edits");
    }

    Ok((rows, slots))
}

// ============================================================================
// Runtime hooks (`script-fixes` + `script-time`)
// ============================================================================

const PROGRAM_NAME_OFF: usize = 0x10;
const PROGRAM_CODE_OFF: usize = 0xE8;
const PROGRAM_CODE_LEN_OFF: usize = 0xF8;

static SLOTS: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];
static USED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static NEXT_OF_3: AtomicUsize = AtomicUsize::new(0);
static NEXT_OF_6: AtomicUsize = AtomicUsize::new(0);

#[unsafe(naked)]
extern "system" fn load_of_3() {
    core::arch::naked_asm!(
        "movzx eax, byte ptr [rsp + 0x30]",
        "lea rcx, [rip + {slots}]",
        "mov eax, dword ptr [rcx + rax*4]",
        "mov rcx, qword ptr [r13]",
        "mov qword ptr [rcx], rax",
        "add qword ptr [r13], 8",
        "jmp qword ptr [rip + {next}]",
        slots = sym SLOTS,
        next = sym NEXT_OF_3,
    )
}

#[unsafe(naked)]
extern "system" fn load_of_6() {
    core::arch::naked_asm!(
        "movzx eax, byte ptr [rsp + 0x30]",
        "lea rcx, [rip + {slots}]",
        "mov eax, dword ptr [rcx + rax*4]",
        "mov rcx, qword ptr [r13]",
        "mov dword ptr [rcx], eax",
        "jmp qword ptr [rip + {next}]",
        slots = sym SLOTS,
        next = sym NEXT_OF_6,
    )
}

type ConstructFn = extern "system" fn(*mut u8, usize) -> *mut u8;
type UpdateFn = extern "system" fn(u64) -> u64;

struct InstalledFixes {
    construct: ConstructFn,
    rows: Vec<Row>,
}

struct RunningTime {
    update: UpdateFn,
    step_addr: usize,
    slots: Vec<Slot>,
    clock: Mutex<Clock>,
}

static INSTALLED_FIXES: OnceLock<InstalledFixes> = OnceLock::new();
static RUNNING_TIME: OnceLock<RunningTime> = OnceLock::new();

extern "system" fn construct_hook(program: *mut u8, context: usize) -> *mut u8 {
    let installed = INSTALLED_FIXES.get().expect("script_fixes installed");
    let made = (installed.construct)(program, context);
    if !program.is_null() {
        // SAFETY: newly constructed script program before being handed out.
        unsafe { apply_script_rows(program, &installed.rows) };
    }
    made
}

unsafe fn apply_script_rows(program: *mut u8, all: &[Row]) {
    // SAFETY: verified retail script program struct layout.
    let script = unsafe { program.add(PROGRAM_NAME_OFF).cast::<u32>().read() };
    let start = all.partition_point(|r| r.script < script);
    let end = all.partition_point(|r| r.script <= script);
    if start == end {
        return;
    }
    // SAFETY: script bytecode buffer lives for the program's lifetime.
    let code = unsafe {
        let ptr = program.add(PROGRAM_CODE_OFF).cast::<*mut u8>().read();
        let len = program.add(PROGRAM_CODE_LEN_OFF).cast::<u32>().read() as usize;
        if ptr.is_null() || len == 0 {
            return;
        }
        std::slice::from_raw_parts_mut(ptr, len)
    };
    for row in &all[start..end] {
        let matched = code.len() == row.code_len
            && blake3::hash(&code[row.function.clone()]) == row.digest
            && row.edits.iter().all(|e| &code[e.range()] == e.from.as_slice());
        if matched {
            for e in &row.edits {
                code[e.range()].copy_from_slice(&e.to);
                if let Some(slot) = e.slot {
                    USED[usize::from(slot / 64)].fetch_or(1 << (slot % 64), Ordering::Relaxed);
                }
            }
            if !row.told.swap(true, Ordering::Relaxed) {
                tracing::debug!(fix = %row.fix, script = format_args!("{script:#010x}"), "script-fixes: applied");
            }
        } else if !row.told.swap(true, Ordering::Relaxed) {
            tracing::warn!(fix = %row.fix, script = format_args!("{script:#010x}"), "script-fixes: skipped (digest/len mismatch)");
        }
    }
}

extern "system" fn script_update_hook(flag: u64) -> u64 {
    let running = RUNNING_TIME.get().expect("script_time installed");
    // SAFETY: verified retail frame-step global f32.
    let step = unsafe { (running.step_addr as *const f32).read_volatile() };
    let mut clock = running.clock.lock().unwrap_or_else(PoisonError::into_inner);
    clock.add(step);
    for slot in &running.slots {
        if (USED[usize::from(slot.number / 64)].load(Ordering::Relaxed) >> (slot.number % 64)) & 1 == 1 {
            let place = &SLOTS[usize::from(slot.number)];
            place.store(slot.rule.bits(slot.constant, place.load(Ordering::Relaxed), &clock), Ordering::Relaxed);
        }
    }
    drop(clock);
    (running.update)(flag)
}

unsafe fn matches_at(base: usize, rva: usize, expected: &[u8]) -> bool {
    // SAFETY: mapped title image.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) == expected }
}

/// Installs script bug fixes and high-FPS script timing on the verified retail build.
///
/// # Safety
/// `base` is the mapped title image and no title thread has started yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_BLAKE3) || opt_out("CAIPI_SCRIPT_FIXES") {
        return;
    }
    let want_time = !opt_out("CAIPI_SCRIPT_TIME");
    let combined = format!("{FIX_ROWS_TOML}\n{TIME_ROWS_TOML}");
    let (all_rows, slots) = match parse_tables(&combined) {
        Ok(parsed) => parsed,
        Err(e) => {
            tracing::warn!("script-fixes: failed to parse embedded tables: {e}");
            return;
        }
    };

    let mut time_ok = false;
    if want_time {
        // SAFETY: verified retail image before title start.
        time_ok = unsafe { install_script_time(base, slots) };
    }

    let rows: Vec<Row> = all_rows
        .into_iter()
        .filter(|r| {
            DEFAULT_ON_FIXES.contains(&r.fix.as_str())
                && (time_ok || r.fix != "fix_script_time")
        })
        .collect();
    if rows.is_empty() {
        return;
    }

    const CONSTRUCT_CALL_RVA: usize = 0x299_4acf;
    const CONSTRUCT_CALL_BYTES: [u8; 5] = [0xe8, 0xec, 0x46, 0x47, 0x01];
    const CONSTRUCT_TARGET_RVA: usize = 0x3e0_91c0;

    // SAFETY: verified retail call site before title start.
    unsafe {
        if !matches_at(base, CONSTRUCT_CALL_RVA, &CONSTRUCT_CALL_BYTES) {
            tracing::warn!("script-fixes: constructor call bytes mismatch, skipped");
            return;
        }
        let construct: ConstructFn = std::mem::transmute(base + CONSTRUCT_TARGET_RVA);
        let row_count = rows.len();
        if INSTALLED_FIXES.set(InstalledFixes { construct, rows }).is_err() {
            return;
        }
        match caipi_loader::call_site(base + CONSTRUCT_CALL_RVA, &CONSTRUCT_CALL_BYTES, construct_hook as *const () as usize) {
            Ok(()) => tracing::info!(rows = row_count, script_time = time_ok, "enginehook: script-fixes installed"),
            Err(e) => tracing::warn!(%e, "enginehook: script-fixes hook failed"),
        }
    }
}

unsafe fn install_script_time(base: usize, slots: Vec<Slot>) -> bool {
    const UPDATE_CALL_RVA: usize = 0x29e_d097;
    const UPDATE_CALL_BYTES: [u8; 5] = [0xe8, 0x74, 0xf0, 0x3f, 0x01];
    const UPDATE_TARGET_RVA: usize = 0x3de_c110;
    const CODE_TABLE_PROBE_RVA: usize = 0x3de_25d7;
    const CODE_TABLE_PROBE_BYTES: [u8; 7] = [0x4c, 0x8d, 0x25, 0x22, 0x13, 0x77, 0x02];
    const CODE_TABLE_RVA: usize = 0x655_3900;
    const STEP_PROBE_RVA: usize = 0x14_12f0;
    const STEP_PROBE_BYTES: [u8; 6] = [0x8b, 0x2d, 0x7e, 0x24, 0x80, 0x0a];
    const STEP_RVA: usize = 0xa94_3774;
    const NEXT3_RVA: usize = 0x3de_263c;
    const NEXT3_BYTES: [u8; 8] = [0xc5, 0xfb, 0x10, 0x46, 0x03, 0x49, 0x89, 0xf7];
    const NEXT6_RVA: usize = 0x3de_6fb7;
    const NEXT6_BYTES: [u8; 10] = [0x49, 0x83, 0x45, 0x00, 0x08, 0xe9, 0xde, 0x22, 0x00, 0x00];
    const SPARE3_CODE: usize = 264;
    const SPARE3_RVA: usize = 0x3de_365d;
    const SPARE3_BYTES: [u8; 7] = [0x48, 0x8b, 0x45, 0x48, 0x49, 0x89, 0xf7];
    const SPARE6_CODE: usize = 411;
    const SPARE6_RVA: usize = 0x3de_3ec1;
    const SPARE6_BYTES: [u8; 9] = [0x0f, 0xb7, 0x44, 0x24, 0x30, 0x49, 0x8b, 0x4d, 0x00];

    // SAFETY: mapped title image before title threads start.
    unsafe {
        if !matches_at(base, UPDATE_CALL_RVA, &UPDATE_CALL_BYTES)
            || !matches_at(base, CODE_TABLE_PROBE_RVA, &CODE_TABLE_PROBE_BYTES)
            || !matches_at(base, STEP_PROBE_RVA, &STEP_PROBE_BYTES)
            || !matches_at(base, NEXT3_RVA, &NEXT3_BYTES)
            || !matches_at(base, NEXT6_RVA, &NEXT6_BYTES)
            || !matches_at(base, SPARE3_RVA, &SPARE3_BYTES)
            || !matches_at(base, SPARE6_RVA, &SPARE6_BYTES)
        {
            tracing::warn!("script-time: site bytes mismatch, skipped");
            return false;
        }
        let table = (base + CODE_TABLE_RVA) as *const usize;
        if table.add(SPARE3_CODE).read() != base + SPARE3_RVA || table.add(SPARE6_CODE).read() != base + SPARE6_RVA {
            tracing::warn!("script-time: interpreter jump table mismatch, skipped");
            return false;
        }

        for slot in &slots {
            SLOTS[usize::from(slot.number)].store(slot.rule.plain(slot.constant), Ordering::Relaxed);
        }
        NEXT_OF_3.store(base + NEXT3_RVA, Ordering::Release);
        NEXT_OF_6.store(base + NEXT6_RVA, Ordering::Release);

        let update: UpdateFn = std::mem::transmute(base + UPDATE_TARGET_RVA);
        if RUNNING_TIME
            .set(RunningTime {
                update,
                step_addr: base + STEP_RVA,
                slots,
                clock: Mutex::new(Clock::new()),
            })
            .is_err()
        {
            return false;
        }
        if let Err(e) = caipi_loader::call_site(base + UPDATE_CALL_RVA, &UPDATE_CALL_BYTES, script_update_hook as *const () as usize) {
            tracing::warn!(%e, "script-time: update hook failed");
            return false;
        }
        let p3 = caipi_loader::patch(
            base + CODE_TABLE_RVA + SPARE3_CODE * 8,
            &(base + SPARE3_RVA).to_le_bytes(),
            &(load_of_3 as *const () as usize).to_le_bytes(),
        );
        let p6 = caipi_loader::patch(
            base + CODE_TABLE_RVA + SPARE6_CODE * 8,
            &(base + SPARE6_RVA).to_le_bytes(),
            &(load_of_6 as *const () as usize).to_le_bytes(),
        );
        match (p3, p6) {
            (Ok(()), Ok(())) => true,
            (e3, e6) => {
                tracing::warn!(?e3, ?e6, "script-time: jump table patch failed");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_script_tables_parse_and_validate() {
        let combined = format!("{FIX_ROWS_TOML}\n{TIME_ROWS_TOML}");
        let (rows, slots) = parse_tables(&combined).expect("valid embedded tables");
        assert!(rows.len() >= 100, "rows={}", rows.len());
        assert!(!slots.is_empty(), "slots empty");
        let default_rows: Vec<_> = rows.iter().filter(|r| DEFAULT_ON_FIXES.contains(&r.fix.as_str())).collect();
        assert!(default_rows.len() >= 60, "default_rows={}", default_rows.len());
    }

    #[test]
    fn script_clock_scales_30_to_60_fps() {
        let mut c = Clock::new();
        // At 30 FPS, 10 frames stays 10.
        assert_eq!(Rule::Count.bits(10.0, 10, &c), 10);
        // Feed 100 frames at 60 FPS (1/60 s each).
        for _ in 0..100 {
            c.add(1.0 / 60.0);
        }
        assert_eq!(Rule::Count.bits(10.0, 10, &c), 20);
        let step60 = f32::from_bits(Rule::Step.bits(0.01, 0.01f32.to_bits(), &c));
        assert!((step60 - 0.005).abs() < 1e-4, "step60={step60}");
    }
}
