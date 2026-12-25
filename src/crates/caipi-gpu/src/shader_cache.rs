//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content, by the translator
//! that translated it (the BLAKE3 of its sources and settings, [`build`]),
//! and by the rules by hash that apply to the container's program
//! (`caipi_shader::emit::rules_for`), so a changed translator never serves
//! an old translation, one that did not change keeps its translations
//! through a rebuild, and a rule by hash edited, added or removed translates
//! again only the programs it applies to. Entries go through
//! `caipi-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use caipi_pipeline::{Cache, Converter};
use caipi_shader::emit::{DirectConstant, HostShader, StaticSampler, Strips, UserData};
use caipi_shader::resource::RootIndexedView;
use caipi_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
/// The cache's folder, for the pinned translator's sources ([`pinned_sources`]).
static DIR: OnceLock<PathBuf> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    let _ = DIR.set(dir.clone());
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "shader cache: cannot be opened, every shader is translated afresh"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// What identifies this translator: the BLAKE3 of its sources
/// (`caipi_shader::sources`: the rules by hash are not among them, each
/// program's key takes its own, [`cached`]), of this file (the entries' encoding), of
/// and of the translation settings it runs with (the loop limit, the view heap's null slot and the
/// end of the title's slots there, the clean-up passes, and every
/// `CAIPI_` switch a translation reads, `caipi_shader::SWITCHES`).
fn build_hash_with(
    sources: &[u8],
    limit: u32,
    view_heap_limit: u32,
    view_title_limit: u32,
    wave32: bool,
    w32_opt: bool,
    native_f16: bool,
    nvidia: bool,
    f16_rtz: bool,
    shader_opt: u32,
    mut env_var: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(sources);
    hash.update(&limit.to_le_bytes());
    // So are the view heap's null slot (it differs by host GPU) and the
    // null slot that ends the title's slots there (it follows from the
    // host's own regions, `descriptor/host.rs`): a translation cached
    // with another clamp must not be served.
    hash.update(&view_heap_limit.to_le_bytes());
    hash.update(&view_title_limit.to_le_bytes());
    // And whether the host runs waves of 32 (wave64 programs are made
    // for them then) and whether Wave32 barrier optimization is active.
    hash.update(&[u8::from(wave32), u8::from(w32_opt)]);
    // And whether native SM 6.2 16-bit floats are lowered to.
    hash.update(&[u8::from(native_f16)]);
    // And whether the host is NVIDIA's, whose graphics stages read user
    // data at rows the driver cannot know (`caipi_shader::emit::USER_ZERO`).
    hash.update(&[u8::from(nvidia)]);
    // And whether its own f32 -> f16 conversion rounds toward zero, which narrowings toward
    // zero then take (`caipi_shader::emit::f16_rtz_native`).
    hash.update(&[u8::from(f16_rtz)]);
    // So are the switches a translation reads: without them here a
    // run with a translator switch set is served the translations an
    // earlier run of the same executable cached with the switch unset.
    for name in caipi_shader::SWITCHES {
        hash.update(name.as_bytes());
        hash.update(b"=");
        if let Some(value) = env_var(name) {
            hash.update(value.as_encoded_bytes());
        }
        hash.update(&[0]);
    }
    // And which clean-up passes ran over the translated code.
    hash.update(&shader_opt.to_le_bytes());
    *hash.finalize().as_bytes()
}

/// The translator's sources as its hash takes them: each one's length (8
/// bytes, little end first) and text, `caipi_shader::sources` and this file.
fn live_sources() -> Vec<u8> {
    let mut out = Vec::new();
    for source in caipi_shader::sources().iter().copied().chain([include_str!("shader_cache.rs")]) {
        out.extend_from_slice(&(source.len() as u64).to_le_bytes());
        out.extend_from_slice(source.as_bytes());
    }
    out
}

/// The file of the pinned translator's sources, in the cache's folder.
const PINNED: &str = "pinned-translator.bin";

/// The sources the translator's hash takes: its own, or, with
/// `CAIPI_SHADER_CACHE_PIN=1` (development, for A/B runs of a translator
/// switch), those kept in [`PINNED`] (written from its own the first time).
/// Pinned, a run is served the translations of the translator pinned for
/// every program whose settings and switches it ran with: a change to the
/// translator behind a switch that is off then costs nothing, the switch
/// on translates afresh (once). Any change to what a translation is with
/// no switch needs the pin off (or the file deleted): its translations
/// would not be made.
fn pinned_sources(live: Vec<u8>) -> Vec<u8> {
    if !caipi_core::switch::on("CAIPI_SHADER_CACHE_PIN") {
        return live;
    }
    let Some(dir) = DIR.get() else {
        tracing::warn!("CAIPI_SHADER_CACHE_PIN: no shader cache folder, the translator's own sources count");
        return live;
    };
    let path = dir.join(PINNED);
    match std::fs::read(&path) {
        Ok(pinned) if pinned == live => {
            tracing::info!(file = %path.display(), "CAIPI_SHADER_CACHE_PIN: the translator is the one pinned");
            pinned
        }
        Ok(pinned) if !pinned.is_empty() => {
            let when = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            tracing::warn!(
                file = %path.display(),
                pinned_bytes = pinned.len(),
                own_bytes = live.len(),
                pinned_at = ?when,
                "CAIPI_SHADER_CACHE_PIN: the translator's sources differ from those pinned; translations of the \
                 pinned translator are served where a run's settings and switches were seen (delete the file, or \
                 unset the switch, after a change that is not behind a switch)"
            );
            pinned
        }
        _ => {
            let tmp = dir.join(format!("{PINNED}.tmp"));
            match std::fs::write(&tmp, &live).and_then(|()| std::fs::rename(&tmp, &path)) {
                Ok(()) => tracing::info!(file = %path.display(), "CAIPI_SHADER_CACHE_PIN: this translator's sources pinned"),
                Err(e) => tracing::warn!(error = %e, "CAIPI_SHADER_CACHE_PIN: the sources cannot be pinned, its own count"),
            }
            live
        }
    }
}

fn build() -> &'static [u8; 32] {
    static BUILD: OnceLock<[u8; 32]> = OnceLock::new();
    BUILD.get_or_init(|| {
        let limit = caipi_shader::emit::loop_limit();
        if limit != caipi_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::info!(
                limit,
                "CAIPI_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        // (lane pairs for the sun's two tiled cascade shadow programs, `CAIPI_SHADOW_PAIRS`,
        // which asks for `CAIPI_PAIR_BALLOT_FIX` too)
        use caipi_shader::emit::{ShadowPairs, pair_ballot_fix, shadow_pairs_asked_now};
        match (shadow_pairs_asked_now(), pair_ballot_fix()) {
            (ShadowPairs::Off, _) => {}
            (ShadowPairs::On, true) => tracing::info!(
                "CAIPI_SHADOW_PAIRS: the sun's cascade shadows (be6ce5d849d51127, 922e1d0ee1e19a85) run in lane pairs"
            ),
            (ShadowPairs::On, false) => tracing::warn!(
                "CAIPI_SHADOW_PAIRS refused: lane pairs for the sun's cascade shadows need CAIPI_PAIR_BALLOT_FIX on"
            ),
            (ShadowPairs::Force, fix) => tracing::warn!(
                fix,
                "CAIPI_SHADOW_PAIRS=force: the sun's cascade shadows run in lane pairs whatever CAIPI_PAIR_BALLOT_FIX says (A/B only)"
            ),
        }
        // (`CAIPI_SHADOW_WAVE32`: the same two programs in waves of 32 of their own; lane pairs win)
        if caipi_shader::emit::shadow_wave32() && !caipi_shader::emit::shadow_pairs() {
            tracing::info!(
                "CAIPI_SHADOW_WAVE32: the sun's cascade shadows (be6ce5d849d51127, 922e1d0ee1e19a85) run as waves of 32 of their own (approximate)"
            );
        }
        crate::descriptor::host::probe_view_limit();
        build_hash_with(
            &pinned_sources(live_sources()),
            limit,
            caipi_shader::emit::view_heap_limit(),
            caipi_shader::emit::view_title_limit(),
            caipi_shader::emit::host_uses_wave32(),
            caipi_shader::emit::w32_barrier_opt(),
            caipi_shader::emit::host_uses_native_f16(),
            caipi_shader::emit::host_nvidia(),
            caipi_shader::emit::host_f16_rtz(),
            caipi_shader::emit::shader_opt(),
            |name| std::env::var_os(name),
        )
    })
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| caipi_shader::emit::translate(c).map_err(|e| e.to_string());
    translation(container, "shader.dxil", translate)
}

/// The translation of a console shader container with every table constant
/// view read through the lists (`caipi_shader::emit::translate_with_lists`),
/// for a program with a replacement (`crate::shader_replace`), whose code
/// reads them so: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_with_lists(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| caipi_shader::emit::translate_with_lists(c).map_err(|e| e.to_string());
    translation(container, "shader-lists.dxil", translate)
}

/// The quad mask variant of a pixel program's translation
/// (`caipi_shader::emit::translate_quad_masked`), from the cache when there
/// is one: an entry of its own, beside the program's translation.
pub(crate) fn host_shader_quad_masked(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| caipi_shader::emit::translate_quad_masked(c).map_err(|e| e.to_string());
    translation(container, "shader-quad-mask.dxil", translate)
}

fn translation(
    container: &[u8],
    id: &'static str,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let strips = postfx_strips(container);
    let translate = |c: &[u8]| caipi_shader::emit::with_postfx_strips(strips, || translate(c));
    let out = match CACHE.get() {
        Some(cache) => cached(
            cache,
            id,
            build(),
            caipi_shader::emit::host_uses_wave32(),
            caipi_shader::emit::differs_by_diagnostics(container),
            &postfx_key(caipi_shader::emit::rules_for(container), strips),
            container,
            translate,
        ),
        None => translate(container),
    };
    if strips.any() {
        stripped(container, id, strips, &out);
    }
    out
}

/// Whether each screen effect is kept, as the settings asked (`ask_depth_of_field`,
/// `ask_vignette`, `ask_dark_edges`, `ask_heat_haze`); kept unless asked otherwise.
static KEEP_DEPTH_OF_FIELD: AtomicBool = AtomicBool::new(true);
static KEEP_VIGNETTE: AtomicBool = AtomicBool::new(true);
static KEEP_DARK_EDGES: AtomicBool = AtomicBool::new(true);
static KEEP_HEAT_HAZE: AtomicBool = AtomicBool::new(true);
static ASKED: OnceLock<Strips> = OnceLock::new();

pub fn ask_depth_of_field(kept: bool) {
    ask(&KEEP_DEPTH_OF_FIELD, kept, "depth_of_field", |s| s.dof);
}

pub fn ask_vignette(kept: bool) {
    ask(&KEEP_VIGNETTE, kept, "vignette", |s| s.vignette);
}

pub fn ask_dark_edges(kept: bool) {
    ask(&KEEP_DARK_EDGES, kept, "dark_edges", |s| s.gradient);
}

pub fn ask_heat_haze(kept: bool) {
    ask(&KEEP_HEAT_HAZE, kept, "heat_haze", |s| s.heat_haze);
}

fn ask(keep: &AtomicBool, kept: bool, row: &str, left_out: fn(Strips) -> bool) {
    keep.store(kept, Ordering::Relaxed);
    if let Some(&asked) = ASKED.get()
        && left_out(asked) == kept
    {
        tracing::warn!(
            row,
            kept,
            "screen effects: asked after the first translation, it takes effect at the next start"
        );
    }
}

fn strips_of(depth_of_field: bool, vignette: bool, dark_edges: bool, heat_haze: bool) -> Strips {
    Strips {
        vignette: !vignette,
        gradient: !dark_edges,
        dof: !depth_of_field,
        heat_haze: !heat_haze,
    }
}

pub(crate) fn postfx_asked() -> Strips {
    *ASKED.get_or_init(|| {
        let asked = strips_of(
            KEEP_DEPTH_OF_FIELD.load(Ordering::Relaxed),
            KEEP_VIGNETTE.load(Ordering::Relaxed),
            KEEP_DARK_EDGES.load(Ordering::Relaxed),
            KEEP_HEAT_HAZE.load(Ordering::Relaxed),
        );
        if asked.any() {
            tracing::info!(
                depth_of_field = !asked.dof,
                vignette = !asked.vignette,
                dark_edges = !asked.gradient,
                heat_haze = !asked.heat_haze,
                "screen effects left out (F10 depth_of_field / vignette / dark_edges / heat_haze): \
                 the programs they change are translated without them"
            );
        }
        asked
    })
}

pub(crate) fn postfx_strips(container: &[u8]) -> Strips {
    let asked = postfx_asked();
    if !asked.any() {
        return Strips::default();
    }
    caipi_shader::emit::postfx_strips_for(container, asked)
}

fn postfx_key(rules: [u8; 32], strips: Strips) -> [u8; 32] {
    if !strips.any() {
        return rules;
    }
    let mut hasher = blake3::Hasher::new();
    hasher.update(&rules);
    hasher.update(b"postfx strips");
    hasher.update(&[
        u8::from(strips.vignette),
        u8::from(strips.gradient),
        u8::from(strips.dof),
        u8::from(strips.heat_haze),
    ]);
    *hasher.finalize().as_bytes()
}

fn stripped(container: &[u8], id: &'static str, strips: Strips, out: &Result<HostShader, String>) {
    let hash = blake3::hash(container).to_hex();
    let hash = &hash[..16];
    match out {
        Err(e) => tracing::warn!(
            hash,
            entry = id,
            ?strips,
            error = %e,
            "screen effects left out: the program does not translate without them"
        ),
        Ok(_) => tracing::debug!(hash, entry = id, ?strips, "screen effects left out of this program"),
    }
}

/// The cache entry's converter: the build, host wave mode, diagnostics mark,
/// rules and container in ([`KEYED`] bytes before the container), the encoded
/// translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    /// The converter's name: the translation or its quad mask variant.
    id: &'static str,
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        self.id
    }
    fn version(&self) -> u32 {
        // Version 1 did not distinguish translations made for 32-lane hosts; 2 had no
        // `direct_constants`.
        3
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[KEYED..]).map_err(anyhow::Error::msg)?;
        let _zone = caipi_tracy::zone!("shader cache: encode");
        Ok(encode(&shader))
    }
}

/// The key's bytes before the container: the build, the host wave mode, the
/// diagnostics mark and the rules.
const KEYED: usize = 32 + 1 + 1 + 32;

/// `diagnostics`: whether this build's translation of the container is one a
/// build without the diagnostics feature does not make
/// (`caipi_shader::emit::differs_by_diagnostics`). Only those entries are
/// kept apart: every other translation is the same in both builds, which
/// share them. `rules`: the digest of the rules by hash that apply to the
/// container's program (`caipi_shader::emit::rules_for`).
fn cached(
    cache: &Cache,
    id: &'static str,
    build: &[u8; 32],
    wave32: bool,
    diagnostics: bool,
    rules: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], &[u8::from(wave32)], &[u8::from(diagnostics)], &rules[..], container].concat();
    debug_assert_eq!(input.len(), KEYED + container.len());
    let converter = Translate {
        id,
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        let read = {
            let _zone = caipi_tracy::zone!("shader cache: read");
            std::fs::read(&path).ok().and_then(|b| decode(&b))
        };
        if let Some(shader) = read {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(path = %path.display(), "shader cache: {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "shader cache: entry unreadable, translated again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.half_views.len() as u32);
    for &(slot, dword) in &s.half_views {
        word(&mut out, u32::from(slot));
        word(&mut out, dword);
    }
    word(&mut out, s.half_accesses);
    for n in s.lds_meetings {
        word(&mut out, n);
    }
    word(&mut out, s.constant_reads.len() as u32);
    for &(slot, dword, end, computed) in &s.constant_reads {
        for value in [u32::from(slot), dword, end, computed] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.slot_views.len() as u32);
    for &(slot, entry) in &s.slot_views {
        word(&mut out, u32::from(slot));
        word(&mut out, entry);
    }
    word(&mut out, s.direct_constants.len() as u32);
    for d in &s.direct_constants {
        for value in [u32::from(d.root_slot), u32::from(d.table_param), d.entry, d.end] {
            word(&mut out, value);
        }
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.word()? as usize;
    let mut half_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let half_accesses = r.word()?;
    let lds_meetings = [r.word()?, r.word()?];
    let n = r.word()? as usize;
    let mut constant_reads = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        constant_reads.push((u8::try_from(r.word()?).ok()?, r.word()?, r.word()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut slot_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
    }
    let n = r.word()? as usize;
    let mut direct_constants = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        direct_constants.push(DirectConstant {
            root_slot: u8::try_from(r.word()?).ok().filter(|&s| caipi_shader::emit::is_direct_constant_slot(s))?,
            table_param: u8::try_from(r.word()?).ok()?,
            entry: r.word()?,
            // (The host keeps that many bytes readable: none read is no entry's.)
            end: r.word().filter(|end| (1..=1 << 16).contains(end))?,
        });
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        half_views,
        half_accesses,
        lds_meetings,
        constant_reads,
        slot_views,
        direct_constants,
    })
}

/// An entry of a translation with root SRVs of table constant views reads
/// back as it was written, and one cut short or with a slot that is not one
/// of theirs does not.
#[test]
fn direct_constants_read_back_as_written() {
    use caipi_shader::emit::SLOT_DIRECT_BASE;
    let mut s = caipi_shader::emit::host::stub_ps();
    s.root_srvs = vec![SLOT_DIRECT_BASE, SLOT_DIRECT_BASE + 1];
    s.direct_constants = vec![
        DirectConstant { root_slot: SLOT_DIRECT_BASE, table_param: 3, entry: 7, end: 64 },
        DirectConstant { root_slot: SLOT_DIRECT_BASE + 1, table_param: 0, entry: 0, end: 1 << 16 },
    ];
    let bytes = encode(&s);
    assert_eq!(decode(&bytes), Some(s.clone()));
    assert_eq!(decode(&bytes[..bytes.len() - 4]), None);
    let mut other = s.clone();
    other.direct_constants[0].root_slot = caipi_shader::emit::SLOT_TABLES;
    assert_eq!(decode(&encode(&other)), None);
    s.direct_constants.clear();
    assert_ne!(encode(&s), bytes);
}

#[cfg(test)]
#[test]
fn live_sources_hash_as_the_sources_one_by_one() {
    // (The key unpinned is the one of before the pin: the stream is fed as
    // each source's length and text were.)
    let mut one_by_one = blake3::Hasher::new();
    for source in caipi_shader::sources().iter().copied().chain([include_str!("shader_cache.rs")]) {
        one_by_one.update(&(source.len() as u64).to_le_bytes());
        one_by_one.update(source.as_bytes());
    }
    let mut whole = blake3::Hasher::new();
    whole.update(&live_sources());
    assert_eq!(one_by_one.finalize(), whole.finalize());
}

#[cfg(test)]
#[test]
fn w32_barrier_opt_cache_key_matches_on_wave64_and_splits_on_wave32() {
    use std::ffi::OsString;

    let env_unset = |_: &str| -> Option<OsString> { None };
    let env_w32_on = |name: &str| -> Option<OsString> {
        (name == "CAIPI_W32_BARRIER_OPT").then(|| OsString::from("1"))
    };
    let sources = live_sources();

    // Wave64 host: w32_barrier_opt() is effectively false even when CAIPI_W32_BARRIER_OPT=1,
    // and raw CAIPI_W32_BARRIER_OPT is not in crate::SWITCHES, so the build key must stay identical.
    let w64_unset = build_hash_with(&sources, 4096, 999_999, 606_782, false, false, false, false, false, 0x7f, env_unset);
    let w64_env1 = build_hash_with(&sources, 4096, 999_999, 606_782, false, false, false, false, false, 0x7f, env_w32_on);
    assert_eq!(
        w64_unset, w64_env1,
        "Wave64 cache key must not miss when CAIPI_W32_BARRIER_OPT=1 is set"
    );

    // Wave32 host: effective activation bit flips between 0 and 1, splitting the cache key.
    let w32_off = build_hash_with(&sources, 4096, 999_999, 606_782, true, false, false, false, false, 0x7f, env_unset);
    let w32_on = build_hash_with(&sources, 4096, 999_999, 606_782, true, true, false, false, false, 0x7f, env_w32_on);
    assert_ne!(
        w32_off, w32_on,
        "Wave32 cache key must differ when CAIPI_W32_BARRIER_OPT is active"
    );
    assert_ne!(w32_off, w64_unset);
}

#[cfg(test)]
#[path = "../../caipi-shader/tests/page_boundaries/dispatch.rs"]
mod page_boundary;

#[cfg(test)]
#[test]
#[ignore = "requires D3D12 with shader model 6.6"]
fn page_boundary_shader_cache_replays_dispatch() {
    use caipi_shader::emit::{self, host::Host};

    let host = Host::new().expect("D3D12 host");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("caipi-shader-boundary-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("create empty shader cache");
    let lookup = |cache: &Cache, container: &[u8], translate: fn(&[u8]) -> Result<HostShader, String>| {
        let build = build();
        cached(
            cache,
            "shader.dxil",
            build,
            emit::host_uses_wave32(),
            emit::differs_by_diagnostics(container),
            &emit::rules_for(container),
            container,
            translate,
        )
        .expect("load shader translation")
    };

    let before = counts();
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |bytes| emit::translate(bytes).map_err(|e| e.to_string()))
    });
    assert_eq!(counts(), (before.0, before.1 + 1), "cold dispatch must translate");

    let cache = Cache::open(&dir).expect("reopen populated shader cache");
    page_boundary::resident_boundary_load(&host, |container| {
        lookup(&cache, container, |_| panic!("disk cache did not serve the translation"))
    });
    assert_eq!(counts(), (before.0 + 1, before.1 + 1), "warm dispatch must load from disk");
    std::fs::remove_dir_all(dir).expect("remove test shader cache");
}

#[cfg(test)]
#[test]
fn scoped_rules_invalidation_preserves_unaffected_cache_entries() {
    use std::sync::atomic::AtomicUsize;

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("caipi-shader-scoped-{}-{unique}", std::process::id()));
    let cache = Cache::open(&dir).expect("open scoped cache");

    let stub = |tag: u8| -> HostShader {
        HostShader {
            stage: HwStage::Cs,
            dxil: vec![0x44, 0x58, 0x42, 0x43, tag],
            user_data: Vec::new(),
            samplers: Vec::new(),
            static_samplers: Vec::new(),
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            half_views: Vec::new(),
            half_accesses: 0,
            lds_meetings: [0, 0],
            constant_reads: Vec::new(),
            slot_views: Vec::new(),
            direct_constants: Vec::new(),
        }
    };

    let build_digest = [0xAAu8; 32];
    let containers: [&[u8]; 4] = [
        b"bucket-rayquery",
        b"bucket-alike",
        b"bucket-own-bits",
        b"bucket-plain",
    ];
    let base_rules: [[u8; 32]; 4] = [[1u8; 32], [2u8; 32], [3u8; 32], [0u8; 32]];

    let run_pass = |rules: &[[u8; 32]; 4]| -> usize {
        let misses = AtomicUsize::new(0);
        for (i, &c) in containers.iter().enumerate() {
            let tag = i as u8;
            let got = cached(&cache, "shader.dxil", &build_digest, true, false, &rules[i], c, |_| {
                misses.fetch_add(1, Ordering::Relaxed);
                Ok(stub(tag))
            })
            .expect("cached lookup");
            assert_eq!(got.dxil, vec![0x44, 0x58, 0x42, 0x43, tag]);
        }
        misses.load(Ordering::Relaxed)
    };

    // Cold pass: all 4 entries miss.
    assert_eq!(run_pass(&base_rules), 4);
    // Warm pass: all 4 hit on disk.
    assert_eq!(run_pass(&base_rules), 0);

    // Independent change in each scoped bucket invalidates only that 1 entry; 3 remain warm.
    for bucket in 0..3 {
        let mut mutated = base_rules;
        mutated[bucket][0] ^= 0xFF;
        assert_eq!(run_pass(&mutated), 1, "bucket {bucket} flip must miss exactly 1 entry");
        // Immediate replay with the mutated rules is 100% warm again.
        assert_eq!(run_pass(&mutated), 0);
    }

    // Aux-only edit leaves both `build_digest` and `rules` unchanged: 0 misses.
    assert_eq!(run_pass(&base_rules), 0);
    std::fs::remove_dir_all(dir).expect("remove test scoped cache");
}
