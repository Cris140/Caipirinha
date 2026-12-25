//! A small window that says how far the pipelines are which the native
//! renderer has compiled before play ([`crate::native`]).
//!
//! After a new driver, or on a PC that never had them, that takes many
//! minutes, and until it is over there is no window of the title's. Without
//! this one it looks as if nothing started. Its button cuts the waiting short:
//! the title starts as soon as what it is known to draw with is there, and what
//! is missing then is compiled when it is first drawn with.
//!
//! It is Windows' own window for progress, on a thread of its own: the thread
//! that asks for it is the one the title starts from, and a library that has
//! windows would change it.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{IProgressDialog, PROGDLG_NORMAL, PROGDLG_NOTIME};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};
use windows::core::{GUID, HSTRING, IUnknown};

/// Windows' window for progress (`CLSID_ProgressDialog`).
const WINDOW: GUID = GUID::from_u128(0xf8383852_fcd3_11d1_a6b9_006097df5bd4);
/// How often it looks whether something is new.
const LOOK: Duration = Duration::from_millis(100);
/// A step shorter than this has no window.
const SHORT: Duration = Duration::from_secs(2);
/// Before it knows how long the rest takes, it has to have seen this much:
/// so many thousandths of the work, for so long.
const SEEN: (u32, Duration) = (10, Duration::from_secs(20));

/// How far it is, for the window.
struct Now {
    /// Of the work, in thousandths. (Not of the pipelines: the heavy ones come
    /// first, and a count would seem to stand still.)
    part: AtomicU32,
    over: AtomicBool,
}

static NOW: Now = Now { part: AtomicU32::new(0), over: AtomicBool::new(false) };

/// So far it is. The first call has the window made; `stop` runs when the
/// player does not want to wait any more.
pub fn is(part: f64, stop: fn()) {
    static MADE: OnceLock<()> = OnceLock::new();
    NOW.part.store((part.clamp(0.0, 1.0) * 1000.0) as u32, Relaxed);
    MADE.get_or_init(|| {
        let made = std::thread::Builder::new().name("caipi-progress".into()).spawn(move || {
            if let Err(e) = window(stop) {
                tracing::warn!(error = %e, "no window for the progress of the pipelines; the log has it");
            }
        });
        if let Err(e) = made {
            tracing::warn!(error = %e, "no thread for the window of the pipelines' progress");
        }
    });
}

/// Nothing is waited for any more: the window goes.
pub fn over() {
    NOW.over.store(true, Relaxed);
}

fn window(stop: fn()) -> windows::core::Result<()> {
    let began = Instant::now();
    while began.elapsed() < SHORT {
        if NOW.over.load(Relaxed) {
            return Ok(());
        }
        std::thread::sleep(LOOK);
    }
    // SAFETY: this thread's own use of COM, ended below.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok()?;
    let shown = show(stop);
    // SAFETY: as above; what `show` had of it is gone.
    unsafe { CoUninitialize() };
    shown
}

fn show(stop: fn()) -> windows::core::Result<()> {
    let words = Words::of(caipi_core::i18n::language());
    let text = |s: &str| HSTRING::from(s);
    // SAFETY: plain calls of an object of this thread's.
    unsafe {
        let window: IProgressDialog = CoCreateInstance(&WINDOW, None, CLSCTX_INPROC_SERVER)?;
        window.SetTitle(&text(words.title))?;
        window.SetCancelMsg(&text(words.stopping), None)?;
        window.StartProgressDialog(None, None::<&IUnknown>, PROGDLG_NORMAL | PROGDLG_NOTIME, None)?;
        window.SetLine(1, &text(words.what), false, None)?;
        window.SetLine(3, &text(words.stop), false, None)?;
        let mut pace = Pace::from(NOW.part.load(Relaxed), Instant::now());
        let (mut said, mut stopped) = (String::new(), false);
        while !NOW.over.load(Relaxed) {
            let part = NOW.part.load(Relaxed);
            let far = words.far(part, pace.left(part, Instant::now()));
            if far != said {
                window.SetProgress(part, 1000)?;
                window.SetLine(2, &text(&far), false, None)?;
                said = far;
            }
            if !stopped && window.HasUserCancelled().as_bool() {
                stopped = true;
                stop();
            }
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            std::thread::sleep(LOOK);
        }
        window.StopProgressDialog()
    }
}

/// How long the rest takes, going by what was done since the window is there.
struct Pace {
    from: (u32, Instant),
    last: u32,
    ends: Option<Instant>,
}

impl Pace {
    fn from(part: u32, now: Instant) -> Pace {
        Pace { from: (part, now), last: part, ends: None }
    }

    /// Reckoned anew when more is done, and counted down until then.
    fn left(&mut self, part: u32, now: Instant) -> Option<Duration> {
        let (made, gone) = (part.saturating_sub(self.from.0), now.duration_since(self.from.1));
        if part != self.last && made >= SEEN.0 && gone >= SEEN.1 {
            self.last = part;
            self.ends = Some(now + gone.mul_f64(f64::from(1000u32.saturating_sub(part)) / f64::from(made)));
        }
        self.ends.map(|ends| ends.saturating_duration_since(now))
    }
}

/// What it says.
struct Words {
    title: &'static str,
    what: &'static str,
    /// Before and after the time that is left.
    left: [&'static str; 2],
    last: &'static str,
    unknown: &'static str,
    stop: &'static str,
    stopping: &'static str,
}

impl Words {
    const ENGLISH: Words = Words {
        title: "Caipirinha: preparing the graphics",
        what: "Preparing the pipelines for your card. This is needed once, and again after a new driver.",
        left: ["about ", " left"],
        last: "less than a minute left",
        unknown: "working out how long it takes...",
        stop: "Cancel = play as soon as the essential ones are ready.",
        stopping: "Finishing the essential ones. The game opens by itself in a few minutes...",
    };
    const PORTUGUESE: Words = Words {
        title: "Caipirinha: preparando os gráficos",
        what: "Preparando as pipelines para a sua placa. Só na primeira vez e quando o driver mudar.",
        left: ["faltam uns ", ""],
        last: "falta menos de um minuto",
        unknown: "calculando o tempo que falta...",
        stop: "Cancelar = jogar assim que o essencial estiver pronto.",
        stopping: "Terminando o essencial. O jogo abre sozinho em alguns minutos...",
    };

    fn of(language: &str) -> Words {
        if language.to_ascii_lowercase().starts_with("pt") { Self::PORTUGUESE } else { Self::ENGLISH }
    }

    fn far(&self, part: u32, left: Option<Duration>) -> String {
        let minutes = left.map(|left| left.as_secs().div_ceil(60));
        let time = match minutes {
            None => self.unknown.to_owned(),
            Some(0 | 1) => self.last.to_owned(),
            Some(m) => {
                let time = match (m / 60, m % 60) {
                    (0, m) => format!("{m} min"),
                    (h, 0) => format!("{h} h"),
                    (h, m) => format!("{h} h {m} min"),
                };
                let [before, after] = self.left;
                format!("{before}{time}{after}")
            }
        };
        format!("{} %  -  {time}", part / 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_speaks_the_language_of_the_launcher() {
        let minutes = |m: u64| Some(Duration::from_secs(m * 60));
        assert_eq!(Words::of("pt-BR").far(423, minutes(11)), "42 %  -  faltam uns 11 min");
        assert_eq!(Words::of("pt-BR").far(5, None), "0 %  -  calculando o tempo que falta...");
        assert_eq!(Words::of("pt-BR").far(990, Some(Duration::from_secs(20))), "99 %  -  falta menos de um minuto");
        assert_eq!(Words::of("en-US").far(100, minutes(75)), "10 %  -  about 1 h 15 min left");
        assert_eq!(Words::of("en-US").far(100, minutes(120)), "10 %  -  about 2 h left");
        assert!(Words::of("de-DE").title.contains("preparing"));
    }

    #[test]
    fn the_rest_takes_as_long_as_what_was_done() {
        let began = Instant::now();
        let at = |seconds| began + Duration::from_secs(seconds);
        // Begun at 100 of 1000 (an earlier run made them): they took no time now.
        let mut pace = Pace::from(100, began);
        assert_eq!(pace.left(100, at(30)), None, "nothing is done yet");
        assert_eq!(pace.left(140, at(10)), None, "too early to know");
        assert_eq!(pace.left(200, at(60)), Some(Duration::from_secs(480)), "800 left at 100 a minute");
        assert_eq!(pace.left(200, at(70)), Some(Duration::from_secs(470)), "it counts down in between");
        assert_eq!(pace.left(1000, at(500)), Some(Duration::ZERO));
        assert_eq!(pace.left(1000, at(900)), Some(Duration::ZERO), "and never below nothing");
    }
}
