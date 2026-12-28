//! Ray Reconstruction's side of a DLSS dispatch (`crate::rr`, `CAIPI_RR`):
//! a feature of its own beside SR's, made, refused and evaluated apart from
//! it, so that a frame RR cannot upscale is SR's as when RR is off, and a
//! refused RR creation never leaves a frame without an upscaler.
//! Recorded inside the dispatch's body ([`super::dispatch`]),
//! so it runs where the body does: on the title's thread, or written down for
//! the thread that translates the list (`CAIPI_DLSS_DEFER`).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use super::{
    Context, DLSS_AUTO_EXPOSURE, DLSS_DEPTH_INVERTED, DLSS_IS_HDR, DLSS_MV_JITTERED, DLSS_MV_LOW_RES, FFX_AUTO_EXPOSURE,
    FFX_DEPTH_INVERTED, FFX_DISPLAY_RESOLUTION_MV, FFX_HDR, FFX_MV_JITTERED, Feature, History, Map, Ngx, Params, lock,
    make_feature, perf_quality, result_text, succeeded, usable_pre_exposure,
};
use crate::host::HostList;

const NGX_FEATURE_SUPER_SAMPLING_DENOISING: i32 = 13;

/// What the card's time in RR's making and evaluation goes under
/// (`crate::cardzones`).
pub(crate) const CARD_RR: &str = "layer: DLSS Ray Reconstruction";

/// What an RR feature is asked for: the render size it is made for (the
/// context's largest), the output size, and whether it finds the exposure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Request {
    pub(super) render: [u32; 2],
    pub(super) output: [u32; 2],
    pub(super) auto_exposure: bool,
}

/// A context's RR feature, and what the last one that could not be made
/// was asked for: not asked again while the title asks the same (SR's own
/// refusal is apart, `Context::refused`).
#[derive(Default)]
pub(super) struct Slot {
    inner: Mutex<Inner>,
    /// Whether `inner` holds a feature: read at each dispatch with RR off,
    /// to let one go ([`release_idle`]).
    resident: AtomicBool,
}

#[derive(Default)]
struct Inner {
    feature: Option<Arc<Feature>>,
    refused: Option<Request>,
}

/// What a dispatch's feature is to be: the one held, none (refused before
/// for the same request), or one made now.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Held,
    Refused,
    Make,
}

/// The made feature's sizes, exposure and preset, as [`choose`] compares them.
#[derive(Clone, Copy)]
struct Made {
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
    preset: u32,
}

impl Made {
    fn of(f: &Feature) -> Made {
        Made { render: f.render, output: f.output, auto_exposure: f.auto_exposure, preset: f.preset }
    }
}

/// A held feature serves a dispatch of render size `render` that fits in
/// it, of its output, with its preset, and an exposure it can do; else one
/// is made, unless that same request was refused.
fn choose(held: Option<Made>, refused: Option<Request>, request: Request, render: [u32; 2], preset: u32) -> Choice {
    let fits = held.is_some_and(|f| {
        f.output == request.output
            && render[0] <= f.render[0]
            && render[1] <= f.render[1]
            && (f.auto_exposure || !request.auto_exposure)
            && f.preset == preset
    });
    if fits {
        Choice::Held
    } else if refused == Some(request) {
        Choice::Refused
    } else {
        Choice::Make
    }
}

impl Slot {
    /// The feature for `request`, made on `list` if it is not yet: with
    /// whether one was made (NGX recorded into the list then, failed or
    /// not), and NGX's refusal of it.
    fn ensure(
        &self,
        ngx: &Ngx,
        ctx: &Context,
        list: *mut c_void,
        render: [u32; 2],
        request: Request,
        packed: bool,
    ) -> (Result<Arc<Feature>, Option<u32>>, bool) {
        let preset = crate::rr::preset();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match choose(inner.feature.as_deref().map(Made::of), inner.refused, request, render, preset) {
            Choice::Held => return (inner.feature.clone().ok_or(None), false),
            Choice::Refused => return (Err(None), false),
            Choice::Make => {}
        }
        let made = {
            let _held = lock();
            make(ngx, ctx.flags, list, request, packed, preset)
        };
        inner.refused = made.is_err().then_some(request);
        let feature = made.map(Arc::new);
        let old = std::mem::replace(&mut inner.feature, feature.as_ref().ok().cloned());
        self.resident.store(inner.feature.is_some(), Relaxed);
        drop(inner);
        // The slot's share of a feature replaced goes outside the lock (its
        // release takes NGX's).
        drop(old);
        (feature.map_err(Some), true)
    }
}

/// RR off (or given up): the context's RR feature let go, with the guides.
/// One atomic load where it has none.
pub(super) fn release_idle(ctx: &Context) {
    if !ctx.rr.resident.load(Relaxed) {
        return;
    }
    let old = {
        let mut inner = ctx.rr.inner.lock().unwrap_or_else(|e| e.into_inner());
        ctx.rr.resident.store(false, Relaxed);
        inner.feature.take()
    };
    if old.is_some() {
        crate::raw_shadows::stopped();
        tracing::info!("Ray Reconstruction: off; its feature and guides let go, DLSS SR upscales");
    }
    drop(old);
    crate::rr::release_guides();
}

/// The flags of a feature made for a context of flags `ctx_flags`
/// (`DLSS.Feature.Create.Flags`), as SR's (`make_feature`).
fn creation_flags(ctx_flags: u32, auto_exposure: bool) -> i32 {
    let mut flags = 0;
    if ctx_flags & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ctx_flags & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ctx_flags & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ctx_flags & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    flags
}

/// Makes an RR feature on `list` (NGX's `SuperSamplingDenoising`); Err:
/// NGX's result. `packed`: the roughness is in the normals' alpha.
pub(super) fn make(ngx: &Ngx, ctx_flags: u32, list: *mut c_void, request: Request, packed: bool, preset: u32) -> Result<Feature, u32> {
    let _zone = caipi_tracy::zone!("upscaler: make the Ray Reconstruction feature");
    let Request { render, output, auto_exposure } = request;
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        return Err(result);
    }
    let map = Map { params, layout: ngx.layout };
    let quality = perf_quality(render[0] as f32 / output[0].max(1) as f32);
    let flags = creation_flags(ctx_flags, auto_exposure);
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", 0);
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    // Denoising by the unified model; the roughness where the guides have it;
    // the depth as the title wrote it (not linear).
    map.set_i32(c"DLSS.Denoise.Mode", 1);
    map.set_i32(c"DLSS.Roughness.Mode", i32::from(packed));
    map.set_i32(c"DLSS.Use.HW.Depth", 1);
    for hint in [
        c"RayReconstruction.Hint.Render.Preset.DLAA",
        c"RayReconstruction.Hint.Render.Preset.Quality",
        c"RayReconstruction.Hint.Render.Preset.Balanced",
        c"RayReconstruction.Hint.Render.Preset.Performance",
        c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
        c"RayReconstruction.Hint.Render.Preset.UltraQuality",
    ] {
        map.set_u32(hint, preset);
    }
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    let mut handle = std::ptr::null_mut();
    memory("right before the DLSS Ray Reconstruction feature is made");
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list, NGX_FEATURE_SUPER_SAMPLING_DENOISING, params, &mut handle) };
    memory("right after the DLSS Ray Reconstruction feature is made");
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        return Err(result);
    }
    super::CREATED.fetch_add(1, Relaxed);
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = %super::preset_name(preset),
        flags = format_args!("{flags:#x}"),
        packed_roughness = packed,
        "DLSS: Ray Reconstruction feature made"
    );
    Ok(Feature {
        handle: handle as usize,
        params: params as usize,
        history: History::default(),
        render,
        output,
        auto_exposure,
        preset,
    })
}

/// The projection RR is told (`ViewToClipMatrix`, row vectors), from the
/// FidelityFX description's camera planes and vertical field of view; none
/// for values no camera has.
fn view_to_clip(planes: [f32; 2], fov: f32, aspect: f32, depth_inverted: bool) -> Option<[[f32; 4]; 4]> {
    let near = planes[0].min(planes[1]);
    let far = planes[0].max(planes[1]);
    if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
        return None;
    }
    let sx = 1.0 / ((fov / 2.0).tan() * aspect);
    let sy = 1.0 / (fov / 2.0).tan();
    let (a, b) = if depth_inverted {
        (near / (far - near), near * far / (far - near))
    } else {
        (far / (near - far), near * far / (near - far))
    };
    Some([[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]])
}

/// Room on the card for an SR feature made beside RR's ahead of need: a
/// budget of 10 GiB or more with 2 GiB of it free.
fn prewarm_room(budget: u64, used: u64) -> bool {
    budget >= 10 << 30 && budget.saturating_sub(used) >= 2 << 30
}

/// What the dispatch's body read before it ([`super::dispatch`]), and the
/// host copies of the title's inputs.
pub(super) struct Asked {
    pub dispatch: u64,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    /// The render size features are made for: the context's largest.
    pub wanted_render: [u32; 2],
    pub jitter: [f32; 2],
    pub scale: [f32; 2],
    pub frame_ms: f32,
    pub pre_exposure: f32,
    pub reset: bool,
    pub planes: [f32; 2],
    pub fov: f32,
    pub color: *mut c_void,
    pub depth: *mut c_void,
    pub vectors: *mut c_void,
    pub exposure: Option<*mut c_void>,
    pub reactive: Option<*mut c_void>,
    pub transparency: Option<*mut c_void>,
    pub out: *mut c_void,
}

/// RR's evaluation of a dispatch on `list`, in place of SR's: the reset it
/// was evaluated with, or none where SR is to upscale the frame (said and
/// counted, `crate::rr`). `state` is told of whatever of ours or NGX's this
/// leaves on the list.
pub(super) fn dispatch(ngx: &Ngx, ctx: &Context, list: &HostList, state: &mut crate::draw::State, a: &Asked) -> Option<bool> {
    if !crate::rr::ready() {
        return None;
    }
    let evaluated = evaluate(ngx, ctx, list, state, a);
    if evaluated.is_none() {
        crate::rr::water::skipped();
        crate::rr::took(false);
    }
    evaluated
}

fn evaluate(ngx: &Ngx, ctx: &Context, list: &HostList, state: &mut crate::draw::State, a: &Asked) -> Option<bool> {
    if a.reset {
        // A cut keeps this frame's G-buffer binding, bound before the dispatch.
        crate::rr::reset_guides(Some(crate::queue::presented() + 1));
    }
    let plan = crate::rr::plan(a.render, ctx.flags)?;
    let raw = list.list.as_raw();
    let auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0 || a.exposure.is_none();
    let request = Request { render: a.wanted_render, output: a.upscale, auto_exposure };
    crate::cardzones::own(list, CARD_RR);
    let (feature, made) = ctx.rr.ensure(ngx, ctx, raw, a.render, request, plan.packed());
    let feature = match feature {
        Ok(feature) => feature,
        Err(result) => {
            if made {
                // A failed creation may have set heaps, a root signature or a pipeline of NGX's.
                state.after_foreign(list);
            }
            crate::raw_shadows::stopped();
            crate::rr::creation_failed(&result.map_or_else(|| "refused before for these sizes".to_owned(), result_text));
            return None;
        }
    };
    // SAFETY: the colour's host copy (or the dither filter's texture), alive through the call.
    let color = unsafe { ID3D12Resource::from_raw_borrowed(&a.color) };
    // SAFETY: the depth's host copy, as the colour's.
    let depth = unsafe { ID3D12Resource::from_raw_borrowed(&a.depth) }.filter(|_| ctx.flags & FFX_DEPTH_INVERTED != 0);
    // SAFETY: the title's reactive and transparency masks (optional), alive through the call.
    let reactive = a.reactive.as_ref().and_then(|r| unsafe { ID3D12Resource::from_raw_borrowed(r) });
    let transparency = a.transparency.as_ref().and_then(|t| unsafe { ID3D12Resource::from_raw_borrowed(t) });
    let Some(guides) = crate::rr::gather(list, &plan, a.render, color, depth, reactive, transparency) else {
        // Nothing of the guides was recorded; a creation of this dispatch was.
        if made {
            state.after_foreign(list);
        }
        return None;
    };
    let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
    let world_to_view = guides.view.map(|v| v.world_to_view);
    let aspect = a.render[0] as f32 / a.render[1].max(1) as f32;
    let view_to_clip = view_to_clip(a.planes, a.fov, aspect, ctx.flags & FFX_DEPTH_INVERTED != 0);
    let resource = |r: &Option<ID3D12Resource>| r.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw);
    let matrix = |m: &Option<[[f32; 4]; 4]>| m.as_ref().map_or(std::ptr::null(), |m| m.as_ptr().cast::<c_void>());
    crate::cardzones::own(list, CARD_RR);
    let (result, reset) = {
        let _held = lock();
        let reset = feature.history.needs_reset(a.dispatch, a.reset);
        map.set_resource(c"Color", a.color);
        map.set_resource(c"Output", a.out);
        map.set_resource(c"Depth", a.depth);
        map.set_resource(c"MotionVectors", a.vectors);
        map.set_resource(c"ExposureTexture", a.exposure.unwrap_or(std::ptr::null_mut()));
        map.set_f32(c"Jitter.Offset.X", a.jitter[0]);
        map.set_f32(c"Jitter.Offset.Y", a.jitter[1]);
        map.set_f32(c"MV.Scale.X", if a.scale[0] == 0.0 { 1.0 } else { a.scale[0] });
        map.set_f32(c"MV.Scale.Y", if a.scale[1] == 0.0 { 1.0 } else { a.scale[1] });
        map.set_i32(c"Reset", i32::from(reset));
        map.set_f32(c"Sharpness", 0.0);
        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", a.render[0]);
        map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", a.render[1]);
        map.set_f32(c"DLSS.Pre.Exposure", usable_pre_exposure(a.pre_exposure));
        map.set_f32(c"DLSS.Exposure.Scale", 1.0);
        map.set_f32(c"FrameTimeDeltaInMsec", a.frame_ms);
        map.set_resource(c"DLSS.Input.DiffuseAlbedo", guides.albedo.as_raw());
        map.set_resource(c"DLSS.Input.SpecularAlbedo", guides.specular.as_raw());
        map.set_resource(c"GBuffer.Normals", guides.normals.as_raw());
        map.set_resource(c"GBuffer.Roughness", resource(&guides.roughness));
        map.set_resource(c"DLSSD.SpecularHitDistance", resource(&guides.hit));
        map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", resource(&guides.reactive));
        map.set_resource(c"GBuffer.SpecularMvec", resource(&guides.specular_mv));
        map.set_pointer(c"WorldToViewMatrix", matrix(&world_to_view));
        map.set_pointer(c"ViewToClipMatrix", matrix(&view_to_clip));
        // SAFETY: an open host list, a live feature and its map; the guides
        // and the matrices live through the call.
        let result = unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) };
        feature.history.evaluated(a.dispatch, result);
        (result, reset)
    };
    // NGX (and the guides' pass) left the list in a state of their own.
    state.after_foreign(list);
    // The list's run needs the feature: released only after it.
    list.hold(Box::new(feature));
    // The title's textures go back now; the list keeps their host copies.
    drop(guides);
    if !succeeded(result) {
        crate::raw_shadows::stopped();
        crate::rr::eval_failed(&result_text(result));
        return None;
    }
    crate::raw_shadows::took(true);
    crate::rr::eval_succeeded();
    super::ghost::offer(request, ctx.flags, plan.packed(), crate::rr::preset());
    sr_beside(ngx, ctx, list, state, a, auto_exposure, made);
    Some(reset)
}

/// After an RR evaluation: SR's feature let go (`CAIPI_RR_KEEP_SR=0`), or,
/// at the first RR feature (`made`), an SR one made beside it where SR has
/// none and the card has room (`CAIPI_RR_PREWARM_SR`), so that the first
/// fallback (a fade, a menu) does not stall on its making.
fn sr_beside(ngx: &Ngx, ctx: &Context, list: &HostList, state: &mut crate::draw::State, a: &Asked, auto_exposure: bool, made: bool) {
    if !crate::rr::keep_sr() {
        let old = ctx.feature.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(old);
        return;
    }
    if !made || !crate::rr::prewarm_sr() || !crate::cardmem::figures().is_some_and(|m| prewarm_room(m.budget, m.used)) {
        return;
    }
    // In SR's order: its slot, then its refusal.
    let mut slot = ctx.feature.lock().unwrap_or_else(|e| e.into_inner());
    let refused = ctx.refused.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() || *refused == Some((a.wanted_render, a.upscale, auto_exposure)) {
        return;
    }
    let raw = list.list.as_raw();
    let standby = {
        let _held = lock();
        make_feature(ngx, ctx, raw, a.wanted_render, a.upscale, auto_exposure)
    };
    // A failure leaves SR's refusal as it was: its own first dispatch tries.
    if let Some(feature) = standby {
        tracing::info!("Ray Reconstruction: an SR feature made beside it, for its fallbacks");
        *slot = Some(Arc::new(feature));
    }
    drop(refused);
    drop(slot);
    state.after_foreign(list);
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: Request = Request { render: [1712, 960], output: [2560, 1440], auto_exposure: false };

    fn made(preset: u32) -> Made {
        Made { render: REQUEST.render, output: REQUEST.output, auto_exposure: false, preset }
    }

    #[test]
    fn a_held_feature_serves_what_fits_it() {
        assert_eq!(choose(Some(made(6)), None, REQUEST, [1712, 960], 6), Choice::Held);
        assert_eq!(choose(Some(made(6)), None, REQUEST, [1280, 720], 6), Choice::Held, "a smaller render");
        assert_eq!(choose(Some(made(6)), None, REQUEST, [1713, 960], 6), Choice::Make, "a larger render");
        assert_eq!(choose(Some(made(5)), None, REQUEST, [1712, 960], 6), Choice::Make, "another preset");
        let other = Request { output: [1920, 1080], ..REQUEST };
        assert_eq!(choose(Some(made(6)), None, other, [1280, 720], 6), Choice::Make, "another output");
        let auto = Request { auto_exposure: true, ..REQUEST };
        assert_eq!(choose(Some(made(6)), None, auto, [1712, 960], 6), Choice::Make, "an exposure it cannot find");
    }

    #[test]
    fn a_refused_request_is_not_made_again_but_another_is() {
        assert_eq!(choose(None, None, REQUEST, [1712, 960], 6), Choice::Make);
        assert_eq!(choose(None, Some(REQUEST), REQUEST, [1712, 960], 6), Choice::Refused);
        let other = Request { output: [1920, 1080], ..REQUEST };
        assert_eq!(choose(None, Some(REQUEST), other, [1280, 720], 6), Choice::Make, "the title asks other sizes");
        // A feature that fits is used whatever was refused since.
        assert_eq!(choose(Some(made(6)), Some(other), REQUEST, [1712, 960], 6), Choice::Held);
    }

    #[test]
    fn the_flags_are_made_as_srs() {
        assert_eq!(creation_flags(FFX_HDR | FFX_MV_JITTERED | FFX_DEPTH_INVERTED, false), DLSS_IS_HDR | DLSS_MV_LOW_RES | DLSS_MV_JITTERED | DLSS_DEPTH_INVERTED);
        assert_eq!(creation_flags(FFX_DISPLAY_RESOLUTION_MV, true), DLSS_AUTO_EXPOSURE);
    }

    #[test]
    fn the_projection_maps_the_near_plane_to_reversed_depth_one() {
        let (near, far) = (0.1f32, 1000.0f32);
        let m = view_to_clip([far, near], 1.0, 16.0 / 9.0, true).expect("a camera");
        // A view-space point on the near plane (z = -near), row vector times matrix.
        let clip = |z: f32| {
            let p = [0.0, 0.0, z, 1.0];
            let c: [f32; 4] = std::array::from_fn(|j| (0..4).map(|i| p[i] * m[i][j]).sum());
            c[2] / c[3]
        };
        assert!((clip(-near) - 1.0).abs() < 1e-4, "near: {}", clip(-near));
        assert!(clip(-far).abs() < 1e-4, "far: {}", clip(-far));
        let forward = view_to_clip([near, far], 1.0, 1.0, false).unwrap();
        let p = [0.0f32, 0.0, -near, 1.0];
        let c: [f32; 4] = std::array::from_fn(|j| (0..4).map(|i| p[i] * forward[i][j]).sum());
        assert!((c[2] / c[3]).abs() < 1e-4, "forward depth is 0 at the near plane");
        for bad in [view_to_clip([0.0, 1.0], 1.0, 1.0, true), view_to_clip([1.0, 1.0], 1.0, 1.0, true), view_to_clip([0.1, 10.0], 0.0, 1.0, true), view_to_clip([0.1, f32::INFINITY], 1.0, 1.0, true)] {
            assert!(bad.is_none());
        }
    }

    #[test]
    fn sr_is_made_beside_rr_only_with_room() {
        assert!(!prewarm_room(8 << 30, 1 << 30), "a small card");
        assert!(!prewarm_room(11 << 30, 10 << 30));
        assert!(!prewarm_room(11 << 30, 12 << 30), "past the budget");
        assert!(prewarm_room(11 << 30, 9 << 30));
        assert!(prewarm_room(24 << 30, 12 << 30), "a 3090 in the city");
    }
}
