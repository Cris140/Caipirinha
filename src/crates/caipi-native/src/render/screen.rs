//! The screen: what the engine shows goes to whoever has the window (`docs/PC_RENDER.md`, "Present").
//!
//! The engine presents its picture and, in most modes, a second one over it: the interface, in a size of its own, its colours multiplied by how
//! much they cover. The console's display lays one over the other. Here those outside do ([`crate::outside::Outside::show`]), when the engine's
//! thread that feeds the queues comes to the present: what drew the pictures is on its way by then, on the same queue.
//!
//! [`frames`] counts what is shown.
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12Resource};

use super::frames;
use super::slow::{self, On};
use super::submit::lock;
use super::textures::{Tex, Textures};
use crate::outside::{Shown, outside};
use crate::title::get;

/// The pictures of so many frames stay, whatever the engine does with them: the card may not be through with what shows them.
const IN_THE_AIR: usize = 8;

/// One of the pictures of a present, as the engine describes it. (Each covers the whole screen: it asks for nothing else.)
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const usize,
    part: [usize; 2],
    colours: u32,
    rest: [u32; 7],
}
const _: () = assert!(size_of::<Plane>() == 72);
/// The colours of a picture for a screen in HDR (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
const BRIGHT: u32 = 12;

pub(crate) struct Screen(Mutex<State>);

struct State {
    device: ID3D12Device,
    textures: Arc<Textures>,
    /// What the last frames showed.
    air: VecDeque<Vec<Arc<Tex>>>,
    /// The device is gone, and the log has heard of it.
    gone: bool,
    shown: u64,
    covered: u64,
    microseconds: u64,
    whys: BTreeMap<String, u64>,
}

impl Screen {
    pub(crate) fn new(device: &ID3D12Device, textures: Arc<Textures>) -> Screen {
        Screen(Mutex::new(State {
            device: device.clone(),
            textures,
            air: VecDeque::new(),
            gone: false,
            shown: 0,
            covered: 0,
            microseconds: 0,
            whys: BTreeMap::new(),
        }))
    }

    /// The engine shows a frame of `count` pictures.
    ///
    /// # Safety
    /// So many of them are at `first`, as the engine describes them. What draws them was given to the queue.
    pub(crate) unsafe fn show(&self, count: u32, first: *const Plane) {
        let mut s = lock(&self.0);
        if count == 0 || first.is_null() {
            return;
        }
        let began = Instant::now();
        // SAFETY: the caller's.
        let done = s.show(unsafe { std::slice::from_raw_parts(first, count as usize) });
        s.microseconds += began.elapsed().as_micros() as u64;
        slow::spent(On::Screen, began.elapsed());
        if let Err(why) = done {
            note(&mut s.whys, why);
        }
    }

    pub(crate) fn line(&self) -> String {
        let s = lock(&self.0);
        format!(
            "screen: {} frames shown, {} with something laid over the picture; {:.1} ms in that; not shown: {:?}",
            s.shown,
            s.covered,
            s.microseconds as f64 / 1000.0,
            s.whys
        )
    }
}

/// Something was not shown. The log has it once.
fn note(whys: &mut BTreeMap<String, u64>, why: String) {
    if !whys.contains_key(&why) {
        tracing::warn!("PC renderer: not shown: {why}");
    }
    *whys.entry(why).or_default() += 1;
}

/// Whether a window shows pictures of a format: those of eight, ten and sixteen bits a colour.
fn is_shown(format: u32) -> bool {
    matches!(format, 27..=29 | 87 | 90 | 91 | 23 | 24 | 9 | 10)
}

impl State {
    fn show(&mut self, planes: &[Plane]) -> Result<(), String> {
        self.look();
        // The picture is the one for a bright screen, if there is one (it comes second then); else the first.
        let under = planes.iter().position(|p| p.colours == BRIGHT).unwrap_or(0);
        let texture = |p: &Plane| -> Result<(Arc<Tex>, usize), String> {
            if p.count == 0 || p.resources.is_null() {
                return Err("a present without a picture".into());
            }
            // SAFETY: the engine's array of as many resources.
            let object = unsafe { get::<usize>(p.resources as usize) };
            let tex = self.textures.get(object).ok_or("nothing was drawn into its picture")?;
            if is_shown(tex.format) { Ok((tex, object)) } else { Err(format!("no window shows format {}", tex.format)) }
        };
        let (picture, picture_object) = texture(&planes[under])?;
        let over: Vec<(Arc<Tex>, usize)> = planes.iter().enumerate().filter(|&(i, _)| i != under).map(|(_, p)| texture(p)).collect::<Result<_, _>>()?;
        {
            let over: Vec<(&ID3D12Resource, usize)> = over.iter().map(|(t, object)| (&t.resource, *object)).collect();
            (outside().show)(&Shown {
                picture: &picture.resource,
                picture_object,
                over: &over,
                hdr10: planes[under].colours == BRIGHT,
                frame: frames::so_far() + 1,
            });
        }
        self.covered += u64::from(!over.is_empty());
        self.air.push_back(std::iter::once(picture).chain(over.into_iter().map(|(t, _)| t)).collect());
        while self.air.len() > IN_THE_AIR {
            self.air.pop_front();
        }
        self.shown += 1;
        frames::shown();
        // (Whoever shows it may be the first to notice.)
        self.look();
        Ok(())
    }

    /// A device that is gone does not come back: the log hears once all that is known of it. (What becomes of the game is for those outside to say.)
    fn look(&mut self) {
        // SAFETY: a plain query.
        if !self.gone && unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            self.gone = true;
            tracing::error!("PC renderer: at a present{}", super::crash::told(&self.device));
        }
    }
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
