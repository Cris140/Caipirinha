//! Puts the renderer together and in the engine's place (`docs/PC_RENDER.md`, "Switches").
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL};

use super::ahead::{self, Drawn, Lists, Wanted};
use super::broken::Broken;
use super::card;
use super::compiled::{self, Compiled};
use super::device::{self, Device, Parts};
use super::driver;
use super::engine::Engine;
use super::files::Files;
use super::frames;
use super::handles;
use super::hooks;
use super::met::Met;
use super::objects::Objects;
use super::pace::Pace;
use super::pack::Pack;
use super::pipelines::{Pipelines, kept_here};
use super::prepare;
use super::programs::Programs;
use super::recorder::Renderer;
use super::sampler_places;
use super::screen::Screen;
use super::space::Space;
use super::submit::Submission;
use super::textures::Textures;
use super::views::{Views, Writer};

/// The buffer of the tables' words: one for every persistent view, twice, and what draws of [`super::space`]'s frames in flight need besides.
const TABLES: u64 = 64 << 20;
/// Threads that make pipelines.
const PIPELINE_THREADS: usize = 8;
/// Threads that lay out textures which came whole with their resource.
const LOAD_THREADS: usize = 2;
/// How long a draw waits for its pipeline before it is left out.
const WAIT: Duration = Duration::from_secs(5);
/// A turn of the pipelines ([`Pipelines::turn`]).
const TURN: Duration = Duration::from_secs(1);

/// Where this renderer finds its things.
pub struct Places {
    /// The pack with the PC programs ([`super::pack`]). Beside it, with the ending `pipelines`, lies the list of the engine's pipelines.
    pub programs: PathBuf,
    /// The folder for what is kept of pipelines from run to run.
    pub pipelines: PathBuf,
}

/// The folder for what is kept of pipelines (`CAIPI_PC_RENDER_KEEP=0`: nothing is).
pub(super) fn folder(places: &Places) -> Option<PathBuf> {
    let kept = !std::env::var("CAIPI_PC_RENDER_KEEP").is_ok_and(|v| v.trim() == "0");
    kept.then(|| places.pipelines.join("pc"))
}

/// The lists of the engine's pipelines: what it was seen to create anywhere, a file beside the pack; what else it created on this PC ([`met`]), also
/// with the renderer before this one. (A few are created only where the game needs them, so no single run knows them all.)
pub(super) fn known(places: &Places) -> Vec<PathBuf> {
    vec![places.programs.with_extension("pipelines"), prepare::own_list(places), places.pipelines.join("created-pipelines.bin")]
}

/// What the driver made of pipelines in earlier runs, and what those drew with. Without a folder, or if somebody else is at its files, the renderer
/// does without: all is compiled at its first use. Behind what this PC drew with stands what others did ([`ahead::shipped`]).
pub(super) fn kept(device: &ID3D12Device, queue: &ID3D12CommandQueue, places: &Places) -> (Option<Compiled>, Option<Drawn>, Vec<Wanted>) {
    let lists = Lists::asked();
    let others = if lists.shipped { ahead::shipped(&places.programs) } else { Vec::new() };
    let Some(folder) = folder(places) else { return (None, None, others) };
    let folder = folder.as_path();
    let say = |why: String| tracing::warn!(why, "PC renderer: pipelines are not kept");
    let compiled = compiled::card(device).and_then(|head| Compiled::open(folder, head));
    let compiled = compiled.and_then(|all| sampler_places::hold(device, queue, folder).map(|()| all)).map_err(say).ok();
    if compiled.is_some() {
        let off = driver::without_its_own(device);
        tracing::info!(off, "PC renderer: compiled pipelines are kept in {}; the driver's own cache", folder.display());
    }
    if !lists.own {
        tracing::info!("PC renderer: as on a PC the game is new to: what this one drew with counts for nothing, others' list has {}", others.len());
        return (compiled, None, others);
    }
    match Drawn::open(folder) {
        Ok((drawn, before)) => {
            let own = before.len();
            let all = ahead::with_others(before, others);
            tracing::info!("PC renderer: {} pipelines are made at the start: {own} this PC drew with before, the rest others did", all.len());
            (compiled, Some(drawn), all)
        }
        Err(why) => {
            say(why);
            (compiled, None, others)
        }
    }
}

/// The pipelines this driver's compiler crashes on, as far as that is known. The log names them.
pub(super) fn broken(device: &ID3D12Device, folder: Option<&Path>) -> Option<Broken> {
    let broken = Broken::open(folder?, &compiled::card(device).ok()?);
    broken.say();
    Some(broken)
}

/// Replaces the engine's graphics functions. On an error the title must not be started: it would draw with half of each.
///
/// # Safety
/// `base` is where the build all of this is for is mapped, for good, and none of its code has run. Behind [`super::card`]'s `set`.
pub unsafe fn install(base: usize, places: &Places) -> Result<(), String> {
    let card::Card { device, graphics, .. } = card::get().ok_or("PC renderer: there is no device")?;
    let device = device.clone();
    let folder = folder(places);
    prepare::before_play(&device, places);
    super::retranslate::init();
    super::raw_shadows::init();
    let (compiled, drawn, before) = kept(&device, graphics, places);
    let pack = Arc::new(Pack::open(&places.programs)?.with_others(std::env::var_os("CAIPI_PC_RENDER_SWAP").map(Into::into)).with_slim(super::slim::beside(&places.programs)).with_narrow(super::slim::narrow_beside(&places.programs)));
    let before: Vec<_> = before
        .into_iter()
        .filter(|(p, _)| !p.compute.is_some_and(|h| super::retranslate::wants_or_soft_rt(&pack, h)))
        .collect();
    let most = std::env::var("CAIPI_PC_RENDER_PIPELINES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or_else(kept_here);
    let pipelines = Pipelines::with(&device, pack.clone(), PIPELINE_THREADS, compiled)?.at_most(most).without(broken(&device, folder.as_deref()));
    let space = Arc::new(Space::new(&device)?);
    let textures = Arc::new(Textures::new(&device)?);
    let tables = Arc::new(space.near(TABLES)?);
    let files = Files::new(&device)?;
    let views = Views::new(&device, space.clone(), textures.clone(), tables, files.clone())?;
    // A draw waits for its pipeline. What is left out may never come again: the engine fills tables its lighting divides by once, while it
    // starts, and draws into atlases when something appears.
    let wait = if std::env::var("CAIPI_PC_RENDER_WAIT").is_ok_and(|v| v.trim() == "0") { Duration::ZERO } else { WAIT };
    let programs = Programs::new(pipelines, Box::new(device::described), wait)
        .with_fast_ptr(device::described_ptr)
        .noted_in(drawn);
    super::clock::start(&device);
    super::vrs::init(&device);
    {
        let space = space.clone();
        super::crash::ask(Box::new(move |va| space.what_is(va)));
    }
    let lists = Arc::new(Submission::new(&device, graphics.clone(), space.mapper().clone())?);
    let screen = Arc::new(Screen::new(&device, textures.clone()));
    // SAFETY: the caller's.
    let engine = unsafe { Engine::at(base) };
    let met = Arc::new(Met::new(pack));
    let made: &'static Device = Box::leak(Device::new(Parts {
        objects: Objects::new(lists.clone(), screen.clone(), base),
        writer: Writer::new(views.clone(), engine.views),
        files: files.clone(),
        hears: views.clone(),
        met: met.clone(),
        // SAFETY: as above.
        memory: unsafe { crate::system::allocator(base) },
        pace: Pace::new(frames::most, frames::begins),
    }));
    super::libraries::device_is(made.address());
    let r = Arc::new(Renderer::new(&device, engine, space, textures, views.clone(), programs, lists.clone())?);
    let thread = |name: String, f: Box<dyn FnOnce() + Send>| {
        std::thread::Builder::new().name(name).spawn(f).map(drop).map_err(|e| format!("PC renderer: a thread: {e}"))
    };
    {
        let f = files.clone();
        thread("pc-files".into(), Box::new(move || {
            // SAFETY: this thread's own priority; stays ahead of the engine's spinning workers.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            f.work();
        }))?;
    }
    for i in 0..LOAD_THREADS {
        let f = files.clone();
        thread(format!("pc-loads-{i}"), Box::new(move || f.work_loads()))?;
    }
    // (The functions in place of its streaming name textures by handles, and write views of them without the device.)
    if !handles::answer(files, Writer::new(views, r.engine.views)) {
        return Err("PC renderer: it is there already".into());
    }
    if let Some(folder) = folder {
        let known = known(places);
        thread("pc-met".into(), Box::new(move || met.work(&folder, &known)))?;
    }
    {
        let l = lists.clone();
        thread("pc-landed".into(), Box::new(move || l.work()))?;
        let l = lists.clone();
        thread("pc-lists".into(), Box::new(move || l.make_ready()))?;
    }
    {
        let (r, mapper) = (r.clone(), r.space.mapper().clone());
        thread("pc-memory".into(), Box::new(move || {
            // SAFETY: this thread's own priority; stays ahead of the engine's spinning workers.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            r.space.work();
        }))?;
        thread("pc-mapping".into(), Box::new(move || {
            // SAFETY: this thread's own priority.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            mapper.work();
        }))?;
    }
    {
        let (r, lists) = (r.clone(), lists.clone());
        let mut tell = std::env::var("CAIPI_PC_RENDER_LEARN").is_ok_and(|v| v.trim() == "0").then(|| device.clone());
        let turns = move || {
            loop {
                std::thread::sleep(TURN);
                if let Some(Err(why)) = tell.as_ref().map(driver::learnt_nothing) {
                    tracing::warn!(why, "PC renderer: the driver goes on learning");
                    tell = None;
                }
                // SAFETY: a draw has a pipeline in its list, or is through with it, within microseconds; or the title stands still for good.
                unsafe { r.programs.turn(&|when| lists.through(when)) };
            }
        };
        thread("pc-pipelines".into(), Box::new(turns))?;
    }
    {
        let (r, own) = (r.clone(), prepare::own_list(places));
        let ahead = move || {
            r.programs.ahead(&before);
            match driver::wake(&device) {
                Ok(took) => tracing::info!("PC renderer: the driver's compiler is awake after {:.0} ms", took.as_secs_f64() * 1000.0),
                Err(why) => tracing::warn!(why, "PC renderer: the driver's compiler was not woken"),
            }
            // (Behind the game's own threads, and behind what was asked for above: most of that is a compile only where the step before play was left early.)
            // SAFETY: this thread's own priority.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
            let rest = r.programs.keep_the_rest(&before);
            if rest > 0 {
                tracing::info!("PC renderer: {rest} more pipelines that others drew with are compiled and kept");
            }
            let new = r.programs.keep(&own);
            if new > 0 {
                tracing::info!("PC renderer: {new} pipelines the last runs met are compiled and kept");
            }
        };
        thread("pc-ahead".into(), Box::new(ahead))?;
    }
    // (Where this comes from, the same switch also has every thread looked at while a long frame goes on, with functions of its loader's that ours does
    // not have.)
    if std::env::var("CAIPI_PC_RENDER_LOOKS").is_ok_and(|v| v.trim() == "1") {
        tracing::info!("PC renderer: calls into the driver are timed");
        super::slow::time_calls();
    }
    // SAFETY: as above, and no code of the title runs yet.
    unsafe { hooks::install(base, r, lists, screen, made) }.map_err(|e| format!("PC renderer: {e}"))?;
    tracing::info!("PC renderer: it is in the engine's place");
    Ok(())
}
