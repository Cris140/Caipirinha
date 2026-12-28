//! `CAIPI_NATIVE_RENDER=1`: the title's graphics functions are replaced by a
//! renderer written for the PC's Direct3D 12 (`caipi-native`, adapted from
//! GPL-3.0-or-later code of another project) instead of having each of its
//! console calls translated (`caipi-gpu`).
//!
//! What this file does is tie the two together. The host device and its
//! graphics queue stay `caipi-gpu`'s, and with them everything that works on a
//! finished picture: the window, the upscalers, Ray Reconstruction, frame
//! generation, the F10 menu. The native renderer draws the picture and hands
//! it over ([`caipi_gpu::native`]); reads of files stay `caipi-hle`'s, which
//! asks the renderer where a texture's bytes go
//! (`caipi_hle::modules::dstorage::native`).
//!
//! Off (the default) nothing here runs and no import or instruction of the
//! title's is other than before.
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, ensure};
use caipi_hle::modules::dstorage;
use caipi_loader::{ImportResolver, Provenance, Resolution};

/// Whether the native renderer is asked for.
pub fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("CAIPI_NATIVE_RENDER").is_ok_and(|v| on(&v)))
}

fn on(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

/// If this process was started by a run of ours only to compile the
/// renderer's pipelines: does that ([`caipi_native::compiled_alone`]).
///
/// The driver maps Windows' file of finished programs whole, 50 GB on a PC
/// that has played for weeks, and what is read of it stays in the process: 18
/// of 32 GB were taken a minute after its start. With no more than
/// `COMPILER_MEMORY` it is as fast.
pub fn compiled_alone() -> Option<std::result::Result<(), String>> {
    use windows_sys::Win32::System::Memory::{QUOTA_LIMITS_HARDWS_MAX_ENABLE, QUOTA_LIMITS_HARDWS_MIN_DISABLE, SetProcessWorkingSetSizeEx};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const COMPILER_MEMORY: usize = 5 << 30;
    if std::env::var("CAIPI_PC_RENDER_COMPILE").is_ok_and(|v| !matches!(v.trim(), "" | "0")) {
        // SAFETY: a limit for this process alone, which plays no game.
        let set = unsafe {
            SetProcessWorkingSetSizeEx(GetCurrentProcess(), 64 << 20, COMPILER_MEMORY, QUOTA_LIMITS_HARDWS_MIN_DISABLE | QUOTA_LIMITS_HARDWS_MAX_ENABLE)
        };
        if set == 0 {
            tracing::warn!(error = %std::io::Error::last_os_error(), "native renderer: the process that compiles may take as much memory as it likes");
        }
    }
    caipi_native::compiled_alone()
}

// ---- What the title imports ------------------------------------------------

/// The imports the native renderer answers, once the title's image is mapped.
static IMPORTS: OnceLock<Vec<(&'static str, &'static str, usize)>> = OnceLock::new();

/// The native renderer's answers first (its memory, its device), then
/// `inner`'s. Without the native renderer it has none.
pub struct Imports<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for Imports<'_> {
    fn resolve(&self, dll: &str, symbol: &caipi_pe::ImportSymbol) -> Resolution {
        match IMPORTS.get().and_then(|all| ours(all, dll, symbol)) {
            Some(address) => Resolution::Found { address, provenance: Provenance::Hle },
            None => self.inner.resolve(dll, symbol),
        }
    }
}

fn ours(all: &[(&'static str, &'static str, usize)], dll: &str, symbol: &caipi_pe::ImportSymbol) -> Option<usize> {
    let caipi_pe::ImportSymbol::Name { name, .. } = symbol else { return None };
    all.iter().find(|(library, function, _)| library.eq_ignore_ascii_case(dll) && function == name).map(|&(.., at)| at)
}

/// Before the image at `base` has its imports bound.
pub fn answer_imports(base: usize) {
    let mut all = caipi_native::imports(base);
    all.extend(PAGES.map(|name| ("xmem.dll", name, no_pages as *const () as usize)));
    let _ = IMPORTS.set(all);
}

/// Functions for single pages of the console's memory. The renderer's memory
/// has none to give, and in the title nothing it replaces is left that asks
/// (the separate native version saw no call in 10,800 frames); `caipi-hle`'s
/// would put pages of its own over the renderer's.
const PAGES: [&str; 6] = [
    "XMemAllocatePhysicalPages",
    "XMemFreePhysicalPages",
    "XMemMapPhysicalPages",
    "XMemMapPhysicalPagesScatter",
    "XMemTransferMemory",
    "XMemGetWorkingSetStatistics",
];

/// In place of each of [`PAGES`]: `FALSE`.
extern "system" fn no_pages() -> i32 {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::error!("native renderer: the title asks for pages of the console's memory; it gets none (said once)"));
    0
}

/// `CAIPI_NATIVE_CHECK=1`: everything is put in place and the title is not
/// started. For a look at whether all hooks fit, without the game.
pub fn only_checks() -> bool {
    std::env::var("CAIPI_NATIVE_CHECK").is_ok_and(|v| on(&v))
}

// ---- Its files -------------------------------------------------------------

/// The pack of the title's programs for the PC and, beside it, the list of its
/// pipelines.
const PACK: &str = "render.pack";

/// The folder with [`PACK`]: `CAIPI_NATIVE_DIR`, else `native` beside the
/// program, else the folder of the separate native version, which has one.
fn folder() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("where the program is")?;
    let beside = exe.parent().unwrap_or(Path::new("."));
    let named = std::env::var_os("CAIPI_NATIVE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    let all: Vec<PathBuf> = match named {
        Some(named) => vec![named],
        None => vec![beside.join("native"), beside.join("..").join("nativo")],
    };
    all.iter()
        .find(|dir| dir.join(PACK).is_file())
        .cloned()
        .ok_or_else(|| anyhow!("CAIPI_NATIVE_RENDER: there is no {PACK} in {}", all.iter().map(|d| d.display().to_string()).collect::<Vec<_>>().join(" or ")))
}

/// Where the driver's pipelines are kept: `CAIPI_NATIVE_CACHE_DIR` (the
/// launcher names a folder of the cache, which outlives a version of the
/// program), else beside the pack.
fn pipelines_in(named: Option<std::ffi::OsString>, folder: &Path) -> PathBuf {
    named.filter(|v| !v.is_empty()).map_or_else(|| folder.join("cache"), PathBuf::from).join("pipelines")
}

// ---- Between the renderer and the rest --------------------------------------

fn show(shown: &caipi_native::Shown<'_>) {
    // (Nothing new, unless the frame's begin was not told: the engine does not
    // wait for one in its films.)
    caipi_gpu::native::frame(caipi_native::frames_now());
    caipi_gpu::native::present(shown.picture, shown.picture_object, shown.over, shown.hdr10);
}

/// Where a read goes; the renderer hears of its end.
fn place(at: usize, bytes: usize) -> dstorage::Place {
    match caipi_native::landing(at, bytes) {
        caipi_native::Landing::There => dstorage::Place::There,
        caipi_native::Landing::Across => dstorage::Place::Nowhere,
        texture => dstorage::Place::Buffer(Box::new(move |ok| caipi_native::landed(texture, bytes, ok))),
    }
}

/// The renderer's counts in the layer's words, for its panel.
fn figures() -> caipi_gpu::native::Figures {
    let f = caipi_native::figures();
    caipi_gpu::native::Figures {
        draws: f.draws,
        pipelines: f.pipelines,
        waiting: f.waiting,
        streamed: f.files,
        textures: f.textures,
        buffers: f.buffers,
        frames: f.frames,
        rays: f.rays,
    }
}

/// Says how far the renderer is with the pipelines it makes before play: at
/// every hundredth of the work. The launcher reads these lines
/// (`Update-NativePrep` in launcher.ps1); a run that goes on to play has a
/// window for it, too.
fn preparing(done: usize, total: usize, part: f64) {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    static SAID: AtomicU32 = AtomicU32::new(u32::MAX);
    let hundredth = (part * 100.0) as u32;
    if SAID.swap(hundredth, Relaxed) != hundredth {
        println!("{}", far(done, total, hundredth));
    }
    if !only_checks() {
        crate::progress::is(part, caipi_native::play_now);
    }
}

fn far(done: usize, total: usize, hundredth: u32) -> String {
    format!("native         preparing pipelines: {hundredth} % ({done} of {total})")
}

// ---- Where it cannot run ----------------------------------------------------

/// What a run ends with that only checks ([`only_checks`]) where the native
/// renderer cannot run. (The launcher knows it, and goes by it.)
const NOT_HERE: i32 = 3;

/// This title, or this copy of the program, has no native renderer: known
/// before anything is made.
pub fn not_for(hash: &str) -> Option<anyhow::Error> {
    if hash != caipi_native::BUILD {
        return Some(anyhow!("it is for build {} of the title only", caipi_native::BUILD));
    }
    folder().err()
}

/// The native renderer cannot run on this PC (a card without what it needs, a
/// file that is missing). The title runs all the same, with its console calls
/// translated: in this program once more, as nothing of what is in place here
/// fits that. This process waits for it and ends as it does.
pub fn without(why: &anyhow::Error) -> Result<std::convert::Infallible> {
    println!("native         not possible here: {why:#}");
    tracing::warn!("the native renderer cannot run here: {why:#}");
    if only_checks() {
        std::process::exit(NOT_HERE);
    }
    // (This process stays until that one ends. With the decoded files still
    // its own, that one had none of them and could keep none.)
    dstorage::leave_cache();
    println!("native         the title is started without it (CAIPI_NATIVE_RENDER=0)");
    let mut again = std::process::Command::new(std::env::current_exe().context("where the program is")?);
    again.args(std::env::args_os().skip(1)).env("CAIPI_NATIVE_RENDER", "0");
    let ended = again.status().context("starting the program without the native renderer")?;
    std::process::exit(ended.code().unwrap_or(1));
}

/// Puts the native renderer in the place of the title's graphics functions.
/// After everything that aims the title's instructions at moved arrays
/// (`crate::subrender::recording_threads`), before the title's first thread.
/// On an error the title must not be started: it would draw with half of each.
pub fn install(hash: &str, base: usize, stream_budget: Option<u64>) -> Result<()> {
    ensure!(hash == caipi_native::BUILD, "CAIPI_NATIVE_RENDER is for build {} of the title only", caipi_native::BUILD);
    let folder = folder()?;
    caipi_native::before_device();
    // (The device's first samplers are the renderer's: they have to keep their
    // places from run to run, for the pipelines it keeps.)
    caipi_gpu::native::before_anything(caipi_native::device_born);
    let (device, graphics) = caipi_gpu::native::device().context("CAIPI_NATIVE_RENDER: there is no Direct3D 12 device")?;
    let places = caipi_native::Places { programs: folder.join(PACK), pipelines: pipelines_in(std::env::var_os("CAIPI_NATIVE_CACHE_DIR"), &folder) };
    std::fs::create_dir_all(&places.pipelines).with_context(|| format!("creating {}", places.pipelines.display()))?;
    let outside = caipi_native::Outside {
        show,
        begins: caipi_gpu::native::frame,
        awaited: dstorage::destination_in_flight,
        most_frames: caipi_gpu::frame::configured,
        hdr: caipi_gpu::hdr::hdr_enabled,
        wants_rays: caipi_gpu::native::wants_rays,
        targets: caipi_gpu::native::targets,
        camera: caipi_gpu::native::camera,
        wants_water: caipi_gpu::native::keeps_water,
        water: caipi_gpu::native::water,
        raw_shadows_cleans: caipi_gpu::native::raw_shadows_cleans,
        quad_mode: caipi_gpu::native::quad_mode,
        preparing,
        reads: caipi_gpu::native::reads,
        stream_budget,
    };
    // SAFETY: the build the renderer is for, by the hash just compared; it is
    // mapped for the run and none of its code has run.
    let installed = unsafe { caipi_native::install(base, &device, &graphics, &places, outside) };
    crate::progress::over();
    installed.map_err(anyhow::Error::msg)?;
    // From here on the layer knows that no list and no resource of the title's
    // is one of its own.
    caipi_gpu::native::set(caipi_gpu::native::Native {
        with_list: caipi_native::with_list,
        texture: caipi_native::texture,
        through: caipi_native::through,
        figures,
    });
    dstorage::native(place);
    println!("native         the title's graphics functions are replaced (CAIPI_NATIVE_RENDER), with {}", folder.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use caipi_pe::ImportSymbol;

    #[test]
    fn the_switch_is_off_unless_it_says_on() {
        assert!(["1", " on ", "TRUE"].into_iter().all(on));
        assert!(!["", "0", "off", "2"].into_iter().any(on));
    }

    #[test]
    fn pipelines_are_kept_where_the_launcher_says() {
        let beside = Path::new("bin").join("native");
        assert_eq!(pipelines_in(None, &beside), beside.join("cache").join("pipelines"));
        assert_eq!(pipelines_in(Some("".into()), &beside), beside.join("cache").join("pipelines"));
        assert_eq!(pipelines_in(Some("x".into()), &beside), Path::new("x").join("pipelines"));
    }

    #[test]
    fn how_far_it_is_stands_in_one_line() {
        assert_eq!(far(7, 20, 42), "native         preparing pipelines: 42 % (7 of 20)");
    }

    #[test]
    fn another_build_of_the_title_has_no_native_renderer() {
        assert!(not_for("00").is_some_and(|why| why.to_string().contains(caipi_native::BUILD)));
    }

    #[test]
    fn an_import_is_ours_by_its_library_in_any_case_and_its_exact_name() {
        let all = [("xmem.dll", "XMemAlloc", 5), ("d3d12_xs.dll", "D3D12XboxCreateDevice", 7)];
        let name = |name: &str| ImportSymbol::Name { name: name.into(), hint: 0 };
        assert_eq!(ours(&all, "XMEM.DLL", &name("XMemAlloc")), Some(5));
        assert_eq!(ours(&all, "xmem.dll", &name("xmemalloc")), None);
        assert_eq!(ours(&all, "xmem.dll", &name("D3D12XboxCreateDevice")), None);
        assert_eq!(ours(&all, "xmem.dll", &ImportSymbol::Ordinal(1)), None);
    }
}
