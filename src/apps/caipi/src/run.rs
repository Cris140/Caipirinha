use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, Unimplemented};

/// Match `title_opt`'s opt-ins (including the legacy CAS alias). Skip even the
/// installer's log and stores when no direct guest CPU patch was requested.
fn title_opt_requested(mut get: impl FnMut(&str) -> Option<String>) -> bool {
    let mut flag = |key: &str| match get(key)?.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    };
    let cas = flag("CAIPI_CAS_TO_LOCK_ADD")
        .unwrap_or(false);
    cas
        || flag("CAIPI_PSO_CACHE").unwrap_or(false)
        || flag("CAIPI_RT_COLLECTOR_PREFETCH").unwrap_or(false)
        || flag("CAIPI_FAST_SCAN_4D9D9F0").unwrap_or(false)
        || flag("CAIPI_FAST_SCAN_4DA9EC0").unwrap_or(false)
        || flag("CAIPI_DIV4_PATCH").unwrap_or(false)
        || flag("CAIPI_FAST_TANF").unwrap_or(false)
}

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Option<Console>,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    title_args: &[String],
) -> Result<()> {
    use std::sync::Arc;
    use caipi_hle::{HleResolver, HostPolicy};
    use caipi_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // A title that relaunched itself: the old process must be gone first.
    caipi_hle::modules::lifecycle::wait_for_previous();
    let cfg = caipi_core::Config::load()?;
    let original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let prepared = caipi_loader::prepare(&original)?;
    let original_hash = prepared.original_hash.clone();
    let hash = prepared.original_hash.to_hex();
    let build = caipi_game::identify(&hash);
    match build {
        Some(build) => println!("build          {} ({hash})", build.label),
        None => println!("build          unknown ({hash})"),
    }

    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = caipi_hle::runtime::Title::from_manifest(&manifest);
    let settings = cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini");
    let keep = caipi_hle::settings::layer_value(&settings, "keep_graphics_pipelines");
    let keep_env = std::env::var_os("CAIPI_KEEP_GRAPHICS_PIPELINES");
    caipi_hle::modules::d3d12x::configure_graphics_pipeline_residency(keep_graphics_pipelines(
        keep_env.as_deref(),
        keep.as_deref(),
    ));
    let images = cfg.cache_subdir("images")?;
    caipi_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?, pipelines_dir(&cfg, &settings)?);
    // Our replacement shaders, before the title starts.
    caipi_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    // DirectStorage's decoded results, beside the translations.
    caipi_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    // Keep an owner in this scope until the watchdog guard has joined its worker.
    // `CAIPI_CPU_PACK`: the title's thread variables, read with no call.
    caipi_loader::title_tls_in_slot(caipi_gpu::pack::asked(caipi_gpu::pack::Part::Tls));
    let image = Arc::new(caipi_loader::load(&prepared, &images)?);
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`caipi_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) = caipi_loader::watchdog_heartbeat(image.base(), &original_hash) {
        caipi_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }

    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    caipi_hle::runtime::set_main_image(image.base());
    caipi_hle::runtime::set_image_path(image.base(), exe);
    caipi_hle::modules::kernel::set_title_args(exe, title_args);
    println!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let storage = cfg.data_subdir(&format!("{:08X}/storage", title.id))?;
    println!(
        "title          {:08X}, storage {} ({} MB)",
        title.id,
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    caipi_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{:08X}/temp", title.id))?;
    caipi_hle::modules::files::mount_at('T', &temp);
    caipi_hle::runtime::set_title(caipi_hle::runtime::Title { storage, ..title });
    // The command line's console, else the one chosen in the settings menu
    // (kept beside the settings file), else Series X.
    let chosen = caipi_hle::settings::chosen_console(&caipi_hle::runtime::title().settings_file());
    caipi_hle::settings::console_from_command_line(console.is_some());
    let console = console.unwrap_or(if chosen == Some(true) { Console::SeriesS } else { Console::SeriesX });
    caipi_hle::console::set(match console {
        Console::SeriesX => caipi_hle::console::Console::SeriesX,
        Console::SeriesS => caipi_hle::console::Console::SeriesS,
    });
    println!("console        {}", caipi_hle::console::current().name());
    caipi_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let dlls = caipi_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        println!("title dll      {name} at {:#x}", dll.base());
        caipi_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // CAIPI_SKIP_BINK / CAIPI_SKIP_INTRO ask for it (bound as before otherwise).
    let with_dlls = caipi_hle::modules::bink::SkipMovies { inner: &with_dlls };
    // `CAIPI_NATIVE_RENDER`: the title's memory and device are the native
    // renderer's, for its own DLLs (Bink) too. (Without it, nothing is added.)
    let native = crate::native::asked();
    if native
        && execute
        && let Some(why) = crate::native::not_for(&hash)
    {
        crate::native::without(&why)?;
    }
    if native {
        crate::native::answer_imports(image.base());
    }
    let with_dlls = crate::native::Imports { inner: &with_dlls };
    let show = |name: &str, report: BindReport| {
        println!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            println!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        println!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    // Discord Rich Presence while the title runs (CAIPI_DISCORD_APP_ID).
    // (With the native renderer once that is in place: a run that goes on
    // without it is another process, with a presence of its own.)
    if !native {
        crate::discord::start();
    }
    // Native PlayStation button prompts (Cross / Circle / Square / Triangle / L1-R2 / Touchpad)
    // and PC Keyboard key-cap prompts:
    //   CAIPI_PROMPTS=auto (default):
    //     CAIPI_CONTROLS=auto: follow the last device used, prompts already on
    //       screen included (key caps after a key or the mouse; PlayStation
    //       symbols after a DualSense/DS4; stock Xbox prompts after another
    //       pad). Until anything is used, as below.
    //     otherwise, chosen once at start:
    //       CAIPI_CONTROLS=mnk                      -> keyboard key caps
    //       a DualSense/DS4 pad is connected       -> PlayStation prompts
    //       CAIPI_CONTROLS=pad, or an XInput pad    -> stock Xbox prompts
    //       no controller at all                   -> keyboard key caps
    //   CAIPI_PROMPTS=playstation|ps|dualsense: force PlayStation prompts
    //   CAIPI_PROMPTS=keys|keycaps|keyboard|kb: force PC keyboard key-cap prompts
    //   CAIPI_PROMPTS=xbox|pad: keep stock Xbox prompts
    {
        use caipi_game::prompts::Style;
        let prompts_env = std::env::var("CAIPI_PROMPTS").ok();
        let env_lc = prompts_env.as_deref().map(|s| s.trim().to_ascii_lowercase());
        // `Some(at_start)` for auto (no value, `auto` or a value not known).
        let (asked_auto, at_start) = match env_lc.as_deref() {
            Some("xbox" | "pad") => (false, None),
            Some("playstation" | "ps" | "dualsense") => (false, Some(Style::PlayStation)),
            Some("keys" | "keycaps" | "keyboard" | "kb") => (false, Some(Style::KeyCaps)),
            _ => (true, auto_prompt_style()),
        };
        let live = asked_auto
            && caipi_hle::modules::gameinput::mouse::controls_mode()
                == caipi_hle::modules::gameinput::mouse::ControlsMode::Auto;
        let plan: Option<(Vec<Style>, caipi_game::prompts::hook::Pick, &str)> = if live {
            Some((
                vec![Style::KeyCaps, Style::PlayStation],
                Box::new(move || {
                    follow_last_input(caipi_hle::modules::gameinput::last_input(), at_start)
                }),
                "Following the last device used",
            ))
        } else {
            at_start.map(|style| {
                let label = match style {
                    Style::PlayStation => "PlayStation symbols",
                    Style::KeyCaps => "Keyboard key caps",
                };
                let pick: caipi_game::prompts::hook::Pick = Box::new(move || Some(style));
                (vec![style], pick, label)
            })
        };
        if let Some((styles, pick, label)) = plan {
            if styles.contains(&Style::KeyCaps) {
                if caipi_hle::modules::gameinput::is_pc_controls() {
                    let keys = caipi_hle::modules::gameinput::mnk::bound_keys();
                    if !keys.is_empty() {
                        caipi_game::prompts::use_bound_keys(keys);
                    }
                } else if caipi_hle::modules::gameinput::mouse::mnk_enabled() {
                    caipi_game::prompts::use_bound_keys(
                        caipi_hle::modules::gameinput::mouse::bound_keys(),
                    );
                }
            }

            if let Some(b) = build {
                match unsafe { caipi_game::prompts::hook::install(&image, b.key_prompts, styles, pick) } {
                    Ok(()) => println!("prompts        {label}: hook placed"),
                    Err(refused) => println!("prompts        {label}: {refused}"),
                }
            }
        }
        caipi_hle::modules::gameinput::install_dualsense_triggers();
    }
    // Reserve a virtual-only cushion below 4 GiB before the host D3D12 device
    // (e.g. AMD `amdxc64.dll`) is created, so the title's 32-bit descriptor
    // heap reservation always fits.
    // (Not where the native renderer takes its short addresses, below 2 GiB:
    // with the cushion there it got 768 MiB of them, and they ran out.)
    caipi_hle::modules::xmem::reserve_low4g_cushion(if native { 2 << 30 } else { 0 });
    // Release DualSense adaptive triggers and stop pad rumble if `run` returns
    // normally or unwinds after startup.
    struct PadReleaseGuard;
    impl Drop for PadReleaseGuard {
        fn drop(&mut self) {
            caipi_hle::modules::gameinput::shutdown();
        }
    }
    let _pad_release = PadReleaseGuard;
    // The pack of processor savings (`CAIPI_CPU_PACK`), before the hooks that ask it.
    caipi_gpu::pack::start();
    caipi_gpu::title_tasks::start();
    // Which processors title threads run on, before anything starts one.
    caipi_hle::modules::placement::start();
    // The settings file before the hooks that read it.
    caipi_hle::settings::load(caipi_hle::runtime::title().settings_file());
    if let Some(res) = caipi_hle::settings::requested_resolution() {
        let series_s = matches!(console, Console::SeriesS);
        if crate::hooks::wider_than_16_9(res) {
            anyhow::ensure!(
                !(native && caipi_hle::modules::d3d12x::virtual_hud()),
                "the experimental virtual HUD does not work with the native renderer (CAIPI_NATIVE_RENDER)"
            );
            let legacy = if caipi_hle::modules::d3d12x::virtual_hud() {
                anyhow::ensure!(!series_s, "experimental virtual HUD requires Series X");
                let size = caipi_hle::modules::d3d12x::selected_virtual_size(res)
                    .context("HUD dimensions exceed supported texture limits")?;
                crate::hud_virtual::install(image.base(), &hash, &original, res)?;
                size
            } else {
                (3840, 2160)
            };
            // SAFETY: the mapped image is live and no title thread has started.
            unsafe { crate::hooks::ultrawide_output(&hash, image.base(), series_s, res, legacy)? };
            let _ = caipi_core::NATIVE_OUTPUT.set(res);
            println!("resolution     native SDR display mode {}x{}", res.0, res.1);
        } else {
            // A size the title's list lacks takes its 3840x2160 entry.
            // SAFETY: the mapped image is live and no title thread has started.
            unsafe { crate::hooks::title_mode_for(&hash, image.base(), res)? };
            // With changes taken live the pool's size is read from a word of ours.
            let live = !series_s && crate::output_live::asked() && crate::output_live::install(image.base(), &hash, Some(res));
            if !live {
                crate::hooks::ui_pool_for_resolution(&hash, image.base(), series_s, res);
            }
        }
    } else if matches!(console, Console::SeriesS) {
        caipi_hle::modules::d3d12x::set_default_present_cap(1920, 1080);
    } else if crate::output_live::asked() {
        crate::output_live::install(image.base(), &hash, None);
    }
    drop(original);
    caipi_loader::report_crashes();
    caipi_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    caipi_hle::modules::kernel::report_host_aborts();
    caipi_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    caipi_hle::modules::d3d12x::stacks_at_stall(caipi_loader::dump_stacks);
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base());
    // What the native renderer replaces or does itself is not hooked with it
    // (`!native`): most of these stand at the same places, and all of them
    // are there for the layer that translates.
    if !native {
        bvh_builder(&image, &hash)?;
        crate::hooks::constant_uploads(&hash, image.base());
        crate::hooks::fence_wait(&hash, image.base());
    }
    crate::hooks::audio_mix_unlock(&hash, image.base());
    crate::hooks::spatial_audio_init(&hash, image.base());
    crate::audio_cmd_ring::start(image.base());
    crate::buffer_deadline::install(&hash, image.base())?;
    crate::phone_exposure::install(&hash, image.base());
    if !native {
        crate::hooks::capacities(&hash, image.base());
    }
    crate::hooks::transient_pages(&hash, image.base());
    // SAFETY: the mapped image is live and no title thread has started.
    unsafe { crate::weather::apply(&hash, image.base()) };
    // After the weather's patches: the rain's detour compares the bytes they leave.
    crate::rain::install(&hash, image.base(), image.info().size_of_image as usize);
    // Draw-record pool room and full-pool guard (off unless CAIPI_RECORD_POOL is set).
    if !native {
        crate::record_room::install(&hash, image.base());
    }
    crate::hooks::range_allocator(&hash, image.base());
    if !native {
        crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
        crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
        crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
        crate::hooks::streamed_final(&hash, image.base());
    }
    // Task-graph join wake (byte-verified retail build only; opt-in CAIPI_JOIN_WAKE=1).
    // SAFETY: mapped title image; no title thread runs yet.
    unsafe { caipi_hle::joinwake::install(&hash, image.base()) };
    if native {
        // Behind the join wake, which compares a function this changes a call
        // of; before `dlss`, whose preparing makes the host device (the
        // renderer has to be told of it first).
        if let Err(why) = crate::native::install(&hash, image.base(), stream_budget.map(|mb| mb << 20)) {
            crate::native::without(&why)?;
        }
        // Producer-only async compute context lending (3-context pool + 256-slot order ring).
        // SAFETY: mapped title image, after subrender + native install, before any title thread starts.
        unsafe { crate::async_lend::install(&image, &hash)? };
        let lend_mask = crate::async_lend::enabled_mask();
        tracing::info!(on = lend_mask != 0, mask = format_args!("{lend_mask:#x}"), "CAIPI_ASYNC_LEND");
        if lend_mask != 0 {
            // SAFETY: as above.
            if let Err(e) = unsafe { crate::subrender::install_async_lend_seams(image.base(), true) } {
                tracing::warn!("async_lend: native seams failed ({e})");
            }
        }
        if !crate::native::only_checks() {
            crate::discord::start();
        }
    } else {
        crate::hooks::render_phases(&hash, image.base());
        crate::hooks::render_phases_create(&hash, image.base());
    }
    crate::hooks::reflex(&hash, image.base());
    if !native {
        crate::hooks::job_futex(image.base());
    }
    crate::hooks::global_tables(&hash, image.base());
    if !native {
        crate::hooks::descriptor_tables(&hash, image.base());
        crate::hooks::wcheap_final(&hash, image.base());
    }
    dlss(&hash, &image)?;
    // Native renderer already installs `rays_room::install` on the same `size_structures` call site (`0xbfb0d8`).
    if !native {
        crate::rt_bvh_pool::install(&hash, image.base(), caipi_gpu::adapter_memory());
    }
    if caipi_hle::modules::d3d12x::virtual_hud()
        && let Some(mode) = caipi_game::hooks::hooks(&hash).and_then(|hooks| hooks.upscaler_mode)
        && let Some(&output) = caipi_core::NATIVE_OUTPUT.get()
        && crate::hooks::frame_reset_for_hud(image.base(), &mode)
    {
        crate::hud_virtual::configure_live(image.base(), image.base() + mode.reset_request, output);
    }
    if crate::output_live::installed()
        && let Some(mode) = caipi_game::hooks::hooks(&hash).and_then(|hooks| hooks.upscaler_mode)
        && crate::hooks::frame_reset_for_hud(image.base(), &mode)
    {
        caipi_hle::settings::set_output_size_live();
    }
    if !native {
        crate::hooks::view_pool_free(&hash, image.base());
    }
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::aim_vignette(&hash, image.base());
    crate::hooks::population(&hash, image.base());
    crate::hooks::first_person(&hash, image.base());
    crate::hooks::turn_limit(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    crate::hooks::auto_account_picker(&hash, image.base());
    // Input hooks: either the PC controls backend (`CAIPI_CONTROLS_BACKEND=pc`)
    // or Lote 13's default Caipi controls backend (`mapmouse` + `mousehook` + `vehicle`).
    let pc_controls = caipi_hle::modules::gameinput::is_pc_controls();
    if pc_controls {
        tracing::info!("controls backend: PC (bindings.ini + mouselook + native_actions)");
        caipi_hle::mouselook::install_for(&hash, image.base());
    } else {
        // The mouse on the world map (build 1.0.2.1 only), before the title runs.
        // SAFETY: the mapped title image; no title thread runs yet.
        unsafe { caipi_hle::mapmouse::install(image.base()) };
    }
    if !native {
        crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    }
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    if native {
        crate::heap_events::without_the_feed(&hash, image.base());
    } else {
        crate::hooks::video_planes(&hash, image.base());
        crate::heap_events::heap_events(&hash, image.base());
    }
    // Where the player is and in what, for the Discord presence.
    caipi_hle::vehicle::status::note_image(&hash, image.base());
    if pc_controls {
        caipi_hle::vehicle::install_for(&hash, image.base());
        caipi_hle::native_actions::install_for(&hash, image.base());
    } else {
        // Direct 1:1 mouse camera (`CAIPI_MOUSE_CAMERA=direct`), before the title runs.
        // SAFETY: the mapped title image; no title thread runs yet.
        unsafe { caipi_hle::mousehook::install(image.base()) };
        // Keyboard driving and the vehicle camera auto-center switch (both opt-in).
        // SAFETY: the mapped title image; no title thread runs yet.
        unsafe { caipi_hle::vehicle::install(&hash, image.base()) };
    }
    // The title's lock, job queue pop and frame heap (`CAIPI_TTAS_SPINFIX`,
    // off unless 1): last, as other hooks check the
    // lock's entry bytes, and the join wake the queue pop's, when they are placed.
    crate::spinfix::install(&hash, image.base());
    // A race of the title's in its sound mixer, in both renderers.
    crate::mix_effects::install(&hash, image.base());
    // Direct guest CPU micro-architectural patches to the engine:
    // SAFETY: mapped title image; no title thread runs yet.
    unsafe { caipi_hle::color_filter::install(&hash, image.base()) };
    // EngineHook inline CPU optimizations (`batch-list-fill`, `sound-flags`), anti-crash title fixes,
    // and in-memory script bug fixes + high-FPS script timing (all byte-verified, retail build only).
    // SAFETY: mapped title image; no title thread runs yet.
    unsafe {
        crate::enginehook_patches::install(&hash, image.base());
        crate::script_fixes::install(&hash, image.base());
    }
    // byte-verified, opt-in per switch; skipped completely if none is enabled.
    if title_opt_requested(|key| std::env::var(key).ok()) {
        crate::title_opt::install(&hash, image.base(), image.info());
    }
    // What the title may update less often, by the menu's choice
    // (`fast_simulation`): compared before the next two change some of the
    // same functions, and placed after they compared theirs.
    let fast_simulation = crate::title_tasks::fast_simulation::compare(&hash, image.base());
    // Jobs of the title's own done by code of ours (`CAIPI_TITLE_TASKS`),
    // compared with the image by hash.
    crate::title_tasks::install(&hash, image.base());
    // What six of the title's loops read next, asked for ahead
    // (`CAIPI_CPU_PACK`, its `prefetch` part, and `CAIPI_TITLE_TASKS`): byte-verified.
    crate::title_prefetch::install(&hash, image.base(), image.info());
    fast_simulation.install();
    // Functions of the title's own done by code of ours (`CAIPI_NATIVE_PACK`),
    // compared with the image by hash.
    crate::native_pack::install(&hash, image.base());
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    caipi_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    if native && crate::native::only_checks() {
        println!("native         everything is in place; the title is not started (CAIPI_NATIVE_CHECK)");
        std::process::exit(0);
    }
    // Start only after setup succeeds, immediately before title code can run.
    // The guard joins its worker before the mapped image is released.
    let _title_watchdog = quiet_title_watchdog(image.base(), &original_hash);
    // SAFETY: imports are bound; from here on we run title code.
    let main =
        unsafe { image.clone().spawn_main(dlls, caipi_hle::modules::placement::title_thread)? };
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    drop(_title_watchdog);
    crate::audio_cmd_ring::log_exit();
    crate::mips::log_budget_summary();
    println!("title exited with {code}");
    Ok(())
}

/// The folder compiled pipelines are kept in: `CAIPI_PIPELINE_CACHE_DIR`,
/// else `pipeline_cache_dir` of the title's settings file (read here, before
/// the title starts), else the cache's `pipelines`. A folder asked for that
/// is inside the source tree or cannot be made is said once, and the
/// cache's is used.
fn pipelines_dir(cfg: &caipi_core::Config, settings: &Path) -> Result<std::path::PathBuf> {
    use caipi_core::config::{PipelinesFrom, cache_dir_at, pipelines_override};
    let setting = caipi_hle::settings::layer_value(settings, "pipeline_cache_dir");
    let env = std::env::var_os("CAIPI_PIPELINE_CACHE_DIR");
    if let Some((dir, from)) = pipelines_override(env.as_deref(), setting.as_deref()) {
        let by = match from {
            PipelinesFrom::Env => "CAIPI_PIPELINE_CACHE_DIR".to_owned(),
            PipelinesFrom::Settings => format!("pipeline_cache_dir in {}", settings.display()),
        };
        match cache_dir_at(&dir) {
            Ok(dir) => {
                let fixed = from == PipelinesFrom::Env && pipelines_override(None, setting.as_deref()).is_some();
                println!(
                    "pipelines      kept in {} (from {by}){}",
                    dir.display(),
                    if fixed { "; fixed by the environment: pipeline_cache_dir (CAIPI_PIPELINE_CACHE_DIR)" } else { "" }
                );
                return Ok(dir);
            }
            Err(e) => tracing::warn!(
                "pipeline cache: {} (from {by}) cannot be used ({e:#}); the cache's pipelines folder is used",
                dir.display()
            ),
        }
    }
    cfg.cache_subdir("pipelines")
}

/// Whether warmed graphics pipelines stay resident: `CAIPI_KEEP_GRAPHICS_PIPELINES`
/// when set, else `keep_graphics_pipelines` in settings.ini. The variable is read
/// trimmed, as `CAIPI_PRELOAD` is: cmd's `set CAIPI_KEEP_GRAPHICS_PIPELINES=1 && ...`
/// leaves `1 `, which was read as off with no word. Any value but `0` or `1` is
/// still off, and is now said.
fn keep_graphics_pipelines(env: Option<&std::ffi::OsStr>, setting: Option<&str>) -> bool {
    let Some(value) = env else {
        return setting == Some("on");
    };
    match value.to_str().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => {
            tracing::warn!(
                value = ?value,
                "CAIPI_KEEP_GRAPHICS_PIPELINES: not 0 or 1, graphics pipelines are not kept resident"
            );
            false
        }
    }
}

#[cfg(test)]
mod pipeline_residency_tests {
    use super::keep_graphics_pipelines;
    use std::ffi::OsStr;

    #[test]
    fn residency_is_opt_in_and_environment_overrides_the_settings_file() {
        assert!(!keep_graphics_pipelines(None, None));
        assert!(!keep_graphics_pipelines(None, Some("default")));
        assert!(!keep_graphics_pipelines(None, Some("off")));
        assert!(keep_graphics_pipelines(None, Some("on")));
        assert!(keep_graphics_pipelines(Some(OsStr::new("1")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("invalid")), Some("on")));
    }

    #[test]
    fn the_environment_value_is_read_trimmed() {
        // cmd's `set NAME=1 && caipi ...` keeps the space before `&&`.
        assert!(keep_graphics_pipelines(Some(OsStr::new("1 ")), None));
        assert!(keep_graphics_pipelines(Some(OsStr::new(" 1\t")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0 ")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("11")), None));
    }
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `caipi_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(image: &caipi_loader::LoadedImage, hash: &str) -> Result<()> {
    use caipi_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!("hook: {symbol} (host ray tracing)");
    }
    use windows_sys::Win32::System::Diagnostics::Debug::{IMAGE_SCN_MEM_DISCARDABLE, IMAGE_SCN_MEM_READ};
    for s in &image.info().sections {
        let len = if s.virtual_size == 0 { s.file_size } else { s.virtual_size } as usize;
        if matches!(s.name.as_str(), ".rdata" | ".data")
            && s.characteristics & IMAGE_SCN_MEM_READ != 0
            && s.characteristics & IMAGE_SCN_MEM_DISCARDABLE == 0
            && len != 0
        {
            // SAFETY: the main title image stays mapped for the run. Its
            // globals and vtables are in data sections never used as guards.
            unsafe { bvh::register_rt_read_range(image.base() + s.rva as usize, len) };
        }
    }
    bvh::now_hooked(console_prebuild);
    Ok(())
}

/// Unless `CAIPI_UPSCALER=off`: the title's FidelityFX upscaler is answered
/// by DLSS, FSR or DittoSR (`caipi_gpu::dlss`, `caipi_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX, AMD's runtime and DittoSR's on the host device);
/// each one missing is said, and with none the title is left as it is.
fn dlss(hash: &str, image: &caipi_loader::LoadedImage) -> Result<()> {
    use caipi_hle::dlss;
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let mode = caipi_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode);
    if !dlss::wanted() {
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
        return Ok(());
    }
    let not_used = |why: &str| {
        println!("dlss           not used: {why}");
        dlss::not_used(why);
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
    };
    let Some(mode) = mode else {
        println!("dlss           not used: no hooks for this build (the upscaler's pick)");
        dlss::not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    // Each upscaler readied by itself: one missing leaves the other.
    let mut ready = false;
    let (amd, ditto) = (caipi_hle::ffx::Library::Amd, caipi_hle::ffx::Library::Ditto);
    // XeSS (Intel's libxess.dll, not shipped) only where the settings chose
    // it: otherwise its runtime is never loaded. Missing, the upscaler
    // falls back to DLSS or FSR (`caipi_gpu::dlss`).
    let xess = dlss::xess_asked().then(|| (dlss::XESS, "XeSS", caipi_hle::xess::prepare()));
    for (upscaler, name, prepared) in [
        (dlss::DLSS, "DLSS", dlss::prepare()),
        (dlss::FSR, "FSR", caipi_hle::fsr::prepare(amd)),
        (dlss::DITTO, "DittoSR", caipi_hle::fsr::prepare(ditto)),
    ]
    .into_iter()
    .chain(xess)
    {
        match prepared {
            Ok(line) => {
                println!("dlss           {name}: {line}");
                ready = true;
            }
            Err(why) => {
                println!("dlss           {name} not there: {why}");
                dlss::missing(upscaler, &why);
            }
        }
    }
    if !ready {
        not_used("neither DLSS, FSR nor DittoSR is there");
        // Frame generation goes by the layer's upscaler, and the menu
        // still takes it; said here, with what an UPDATE package alone lacks.
        println!("dlss           no frame generation in this run either: it goes by the layer's upscaler");
        if let Some(hint) = std::env::current_exe().ok().as_deref().and_then(Path::parent).and_then(runtimes_hint) {
            println!("dlss           {hint}");
        }
        return Ok(());
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (CAIPI_UPSCALER)");
    }
    if crate::hooks::upscaler_mode(image.base(), &mode) {
        // Frame generation goes by the upscaler dispatch's inputs.
        crate::hooks::camera_source(hash, image.base());
        // Each generator's answer: NGX's where DLSS's prepare made it
        // ready, AMD's where its runtime loads (`caipi_hle::ffx::prepare`).
        for line in caipi_hle::dlssfg::prepare() {
            println!("dlss           {line}");
        }
    }
    Ok(())
}

/// What to say where neither the `fsr` nor the `dlss` folder is in
/// `exe_dir` (caipi.exe's): an UPDATE package extracted into a new folder
/// has neither, and then no upscaler or frame generation of the layer's.
fn runtimes_hint(exe_dir: &Path) -> Option<&'static str> {
    (!exe_dir.join("fsr").is_dir() && !exe_dir.join("dlss").is_dir()).then_some(
        "neither an fsr nor a dlss folder is beside caipi.exe: the FULL package carries both, the UPDATE package neither (it goes over a FULL install)",
    )
}

#[cfg(test)]
mod runtimes_hint_tests {
    /// The UPDATE package alone has no `fsr` folder.
    #[test]
    fn the_hint_is_given_only_where_both_folders_are_missing() {
        let dir = std::env::temp_dir().join(format!("caipi-runtimes-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(super::runtimes_hint(&dir).is_some());
        std::fs::create_dir_all(dir.join("fsr")).unwrap();
        assert!(super::runtimes_hint(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    caipi_loader::dump_stacks_on_schedule();
    caipi_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &caipi_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !caipi_hle::registry().iter().any(|m| m.serves(dll))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: caipi_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: caipi_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, caipi_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, caipi_loader::BindReport),
    ) -> Result<Option<usize>> {
        use caipi_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = caipi_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = caipi_hle::HleResolver::new(self.host.clone());
                let old = caipi_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = caipi_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                // As at startup: Bink imports of DLLs loaded later too.
                let resolver = caipi_hle::modules::bink::SkipMovies { inner: &resolver };
                let resolver = crate::native::Imports { inner: &resolver };
                for (name, dll) in &new {
                    println!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        // Released on every path out of `hold`, including a panicking `f`:
        // otherwise a panic inside a DLL load leaves the count at 1 and the
        // owner at a dead thread, and every later `hold` waits forever.
        struct Release<'a>(&'a LoaderLock);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut owner = self.0.owner.lock().unwrap_or_else(|e| e.into_inner());
                owner.1 -= 1;
                if owner.1 == 0 {
                    owner.0 = None;
                    self.0.free.notify_one();
                }
            }
        }
        let _release = Release(self);
        f()
    }
}

#[cfg(test)]
mod loader_lock_tests {
    use super::LoaderLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A panicking closure inside `hold` must not leak the lock: later
    /// `hold`s from other threads must still get in (pre-fix they hang,
    /// because the owner stays `Some(dead thread)` and the count at 1).
    #[test]
    fn hold_releases_the_lock_when_the_closure_panics() {
        let lock = Arc::new(LoaderLock::default());
        let panicked = {
            let lock = lock.clone();
            // Keep the panic message out of the test log.
            let hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(|_| {}));
            let result = std::thread::spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lock.hold(|| panic!("dll load failed"))))
            })
            .join()
            .expect("the worker thread itself must not panic");
            std::panic::set_hook(hook);
            result
        };
        assert!(panicked.is_err(), "the panic must propagate out of hold");

        let counter = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let lock = lock.clone();
            let counter = counter.clone();
            std::thread::spawn(move || {
                lock.hold(|| {
                    counter.fetch_add(1, Ordering::SeqCst);
                });
                let _ = tx.send(());
            })
        };
        // Fail rather than hang if the lock leaked.
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "hold() deadlocked after a panicking load"
        );
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        let _ = worker.join();
    }
}

/// The prompt style `CAIPI_PROMPTS=auto` picks, once at start: key caps when
/// mouse & keyboard is asked for (`CAIPI_CONTROLS=mnk`) or no controller is
/// connected, PlayStation symbols for a DualSense/DS4, else the stock Xbox
/// prompts (`None`).
fn auto_prompt_style() -> Option<caipi_game::prompts::Style> {
    use caipi_hle::modules::gameinput::{self, mouse::ControlsMode};
    let mode = gameinput::mouse::controls_mode();
    let style = pick_prompt_style(
        mode,
        gameinput::playstation_pad_present,
        gameinput::xinput_pad_present,
    );
    tracing::info!(
        controls = match mode {
            ControlsMode::Mnk => "mnk",
            ControlsMode::Pad => "pad",
            ControlsMode::Auto => "auto",
        },
        style = match style {
            Some(caipi_game::prompts::Style::KeyCaps) => "key caps",
            Some(caipi_game::prompts::Style::PlayStation) => "PlayStation",
            None => "Xbox",
        },
        "prompts: CAIPI_PROMPTS=auto picked the button style"
    );
    style
}

/// What `CAIPI_PROMPTS=auto` shows under `CAIPI_CONTROLS=auto` for the last
/// device used: key caps for the keyboard and mouse, PlayStation symbols for
/// a native DualSense/DS4, and for another pad (XInput or SDL, which do not
/// say what it is) PlayStation symbols when a PlayStation pad was there at
/// start, else the stock Xbox prompts (`None`). `at_start` until anything is
/// used.
fn follow_last_input(
    last: Option<caipi_hle::modules::gameinput::LastInput>,
    at_start: Option<caipi_game::prompts::Style>,
) -> Option<caipi_game::prompts::Style> {
    use caipi_game::prompts::Style;
    use caipi_hle::modules::gameinput::LastInput;
    match last {
        None => at_start,
        Some(LastInput::KeyboardMouse) => Some(Style::KeyCaps),
        Some(LastInput::PlayStationPad) => Some(Style::PlayStation),
        Some(LastInput::Pad) => (at_start == Some(Style::PlayStation)).then_some(Style::PlayStation),
    }
}

/// [`auto_prompt_style`]'s choice; the pad checks are asked only when needed
/// (an empty XInput slot is slow to answer).
fn pick_prompt_style(
    mode: caipi_hle::modules::gameinput::mouse::ControlsMode,
    playstation_pad: impl FnOnce() -> bool,
    xinput_pad: impl FnOnce() -> bool,
) -> Option<caipi_game::prompts::Style> {
    use caipi_game::prompts::Style;
    use caipi_hle::modules::gameinput::mouse::ControlsMode;
    if mode == ControlsMode::Mnk {
        Some(Style::KeyCaps)
    } else if playstation_pad() {
        Some(Style::PlayStation)
    } else if mode == ControlsMode::Pad || xinput_pad() {
        None
    } else {
        Some(Style::KeyCaps)
    }
}

#[cfg(test)]
mod prompt_style_tests {
    use super::{follow_last_input, pick_prompt_style};
    use caipi_hle::modules::gameinput::LastInput;
    use caipi_game::prompts::Style;
    use caipi_hle::modules::gameinput::mouse::ControlsMode;

    #[test]
    fn mouse_and_keyboard_asked_for_shows_key_caps_even_with_pads() {
        assert_eq!(pick_prompt_style(ControlsMode::Mnk, || true, || true), Some(Style::KeyCaps));
    }

    #[test]
    fn playstation_pad_shows_playstation_symbols() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || true, || false), Some(Style::PlayStation));
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || true, || false), Some(Style::PlayStation));
    }

    #[test]
    fn xbox_pad_or_pad_mode_keeps_xbox_prompts() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || true), None);
        assert_eq!(pick_prompt_style(ControlsMode::Pad, || false, || false), None);
    }

    #[test]
    fn auto_prompts_follow_the_last_device_used() {
        for at_start in [None, Some(Style::KeyCaps), Some(Style::PlayStation)] {
            assert_eq!(follow_last_input(None, at_start), at_start, "nothing used yet");
            assert_eq!(
                follow_last_input(Some(LastInput::KeyboardMouse), at_start),
                Some(Style::KeyCaps),
                "{at_start:?}"
            );
            assert_eq!(
                follow_last_input(Some(LastInput::PlayStationPad), at_start),
                Some(Style::PlayStation),
                "{at_start:?}"
            );
        }
        // Started on key caps with no pad, then picked up an Xbox pad.
        assert_eq!(follow_last_input(Some(LastInput::Pad), Some(Style::KeyCaps)), None);
        assert_eq!(follow_last_input(Some(LastInput::Pad), None), None);
        assert_eq!(
            follow_last_input(Some(LastInput::Pad), Some(Style::PlayStation)),
            Some(Style::PlayStation)
        );
    }

    #[test]
    fn no_controller_shows_key_caps() {
        assert_eq!(pick_prompt_style(ControlsMode::Auto, || false, || false), Some(Style::KeyCaps));
    }

    #[test]
    fn mnk_never_asks_about_pads() {
        let style = pick_prompt_style(
            ControlsMode::Mnk,
            || panic!("PlayStation check asked"),
            || panic!("XInput check asked"),
        );
        assert_eq!(style, Some(Style::KeyCaps));
    }
}

/// The start options chosen in the settings menu (its own file beside the
/// title's settings file, `caipi_hle::settings`): each variable the
/// environment does not set is set from it, each budget the command line
/// does not give is taken from it. Also reads NVIDIA's shader heap for the
/// menu. Run before anything reads them (the advisor, the mods, the title).
pub fn menu_choices(exe: &Path, stream: Option<u64>, card: Option<u64>) -> (Option<u64>, Option<u64>) {
    #[cfg(windows)]
    caipi_hle::settings::shader_heap_is(crate::nvprofile::query_heap_mb("caipi.exe"));
    let Ok(cfg) = caipi_core::Config::load() else { return (stream, card) };
    let title_dir = exe.parent().unwrap_or(Path::new("."));
    let manifest = std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = caipi_hle::runtime::Title::from_manifest(&manifest);
    let Ok(storage) = cfg.data_subdir(&format!("{:08X}/storage", title.id)) else { return (stream, card) };
    let settings = storage.with_file_name("settings.ini");
    let value = |key: &str| caipi_hle::settings::menu_value(&settings, key);
    let vars: [(&str, &'static str, fn(&str) -> Option<&'static str>); 14] = [
        ("controls", "CAIPI_CONTROLS", |v| match v {
            "mnk" => Some("mnk"),
            "pad" => Some("pad"),
            _ => None,
        }),
        ("prompts", "CAIPI_PROMPTS", |v| match v {
            "xbox" => Some("xbox"),
            "playstation" => Some("playstation"),
            "keys" => Some("keys"),
            _ => None,
        }),
        ("ds_triggers", "CAIPI_DS_TRIGGERS", |v| match v {
            "0" => Some("0"),
            "1" => Some("1"),
            _ => None,
        }),
        ("mfg_unlocker", "CAIPI_MFG_UNLOCKER", |v| (v == "1").then_some("1")),
        ("fg_backend", "CAIPI_FG_BACKEND", |v| (v == "streamline").then_some("streamline")),
        ("perf_overlay", "CAIPI_PERF_OVERLAY", |v| match v {
            "mini" => Some("mini"),
            "1" | "medium" => Some("medium"),
            _ => None,
        }),
        ("advisor", "CAIPI_NO_ADVISOR", |v| (v == "0").then_some("1")),
        ("stretch", "CAIPI_STRETCH", |v| (v == "1").then_some("1")),
        ("display_mode", "CAIPI_DISPLAY_MODE", |v| (v == "borderless").then_some("borderless")),
        ("panel_corner", "CAIPI_PANEL_CORNER", |v| match v {
            "top-right" => Some("top-right"),
            "bottom-left" => Some("bottom-left"),
            "bottom-right" => Some("bottom-right"),
            _ => None,
        }),
        ("panel_opacity", "CAIPI_PANEL_OPACITY", |v| match v {
            "0" => Some("0"),
            "25" => Some("25"),
            "75" => Some("75"),
            "100" => Some("100"),
            _ => None,
        }),
        ("panel_small_detail", "CAIPI_PANEL_SMALL_DETAIL", |v| (v == "0").then_some("0")),
        ("panel_scale", "CAIPI_PANEL_SCALE", |v| match v {
            "50" => Some("50"),
            "60" => Some("60"),
            "70" => Some("70"),
            "80" => Some("80"),
            "90" => Some("90"),
            "110" => Some("110"),
            "120" => Some("120"),
            "130" => Some("130"),
            "140" => Some("140"),
            "150" => Some("150"),
            _ => None,
        }),
        ("panel_color", "CAIPI_PANEL_COLOR", |v| match v {
            "plum" => Some("plum"),
            "graphite" => Some("graphite"),
            "navy" => Some("navy"),
            "petrol" => Some("petrol"),
            "forest" => Some("forest"),
            "wine" => Some("wine"),
            "violet" => Some("violet"),
            "brown" => Some("brown"),
            "midnight" => Some("midnight"),
            _ => None,
        }),
    ];
    for (key, var, to) in vars {
        if std::env::var_os(var).is_some() {
            continue;
        }
        if let Some(to) = value(key).as_deref().and_then(to) {
            // SAFETY: at the start, before any thread of ours reads the environment.
            unsafe { std::env::set_var(var, to) };
            caipi_hle::settings::set_by_menu(var);
            println!("settings       menu: {var}={to}");
        }
    }
    let budget = |key: &str| value(key).and_then(|v| crate::parse_budget_mb(&v).ok());
    (stream.or_else(|| budget("stream_budget")), card.or_else(|| budget("card_budget")))
}
/// `CAIPI_TITLE_WATCHDOG=0`: the title's watchdog is told to quit. It ends
/// the process when its heartbeat has not changed for 30 one-second ticks,
/// by writing to address 0 (`+0x23cf683`, which reads as a crash); caipi
/// feeds the heartbeat while a draw waits for its pipeline, but a stall
/// elsewhere (stream-in, a long driver call) still trips it. Every
/// run seen on an RTX 5060 Laptop that ended at
/// `+0x23cf683` had stood 30 s with its frames stopped first. The flag is
/// set again every half second, as the title may clear it while it starts.
/// Off by default: with it a real hang stays a hang instead of ending.
struct QuietTitleWatchdog {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for QuietTitleWatchdog {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // Wake the worker immediately; joining guarantees it can no longer
            // touch the mapped image when run returns and drops it.
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn quiet_title_watchdog(base: usize, hash: &blake3::Hash) -> Option<QuietTitleWatchdog> {
    if !std::env::var("CAIPI_TITLE_WATCHDOG").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let Some(flag) = caipi_loader::watchdog_quit_flag(base, hash) else {
        eprintln!(
            "CAIPI_TITLE_WATCHDOG=0: the title's watchdog is not where it is in 1.0.2.1; left alone"
        );
        return None;
    };
    eprintln!("CAIPI_TITLE_WATCHDOG=0: the title's 30 s watchdog is told to quit");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = std::sync::Arc::clone(&stop);
    let worker = std::thread::Builder::new()
        .name("caipi-watchdog-off".to_owned())
        .spawn(move || {
            // SAFETY: the guard joins this worker before the mapped image is
            // dropped, so this writable byte remains valid for the worker's life.
            let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
            while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::park_timeout(std::time::Duration::from_millis(500));
            }
        });
    match worker {
        Ok(worker) => Some(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        }),
        Err(error) => {
            eprintln!(
                "CAIPI_TITLE_WATCHDOG=0: the title's watchdog could not be told to quit: {error}"
            );
            None
        }
    }
}

/// Reads `N` baked code bytes from a verified readable executable section of `image`.
pub(crate) fn read_baked_code<const N: usize>(
    image: &caipi_loader::LoadedImage,
    name: &str,
    rva: u32,
) -> Option<[u8; N]> {
    let section = image.info().sections.iter().find(|section| section.name == name)?;
    let end = rva.checked_sub(section.rva)?.checked_add(u32::try_from(N).ok()?)?;
    if section.characteristics & 0xe000_0000 != 0x6000_0000
        || end > section.virtual_size.min(section.file_size)
        || rva.checked_add(N as u32)? > image.info().size_of_image
    {
        return None;
    }
    let address = image.base().checked_add(rva as usize)?;
    // SAFETY: image retains the loader mapping and the entire span is in a
    // verified readable executable section, before any title thread runs.
    Some(unsafe { (address as *const [u8; N]).read() })
}

#[cfg(test)]
mod quiet_title_watchdog_tests {
    use super::QuietTitleWatchdog;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn dropping_the_guard_stops_and_joins_its_worker() {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_finished = Arc::clone(&finished);
        let worker = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                std::thread::park();
            }
            worker_finished.store(true, Ordering::Release);
        });

        drop(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        });
        assert!(finished.load(Ordering::Acquire));
    }
}
