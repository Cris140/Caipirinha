//! Cards with little memory of their own (under 10 GiB: the 8 GB RTX 3060 Ti/4060 and laptops,
//! the 6 GB RTX 2060, Radeons of 8 GB), and what the layer does differently on them (17/12):
//! heaps of placed buffers and of streamed textures cut smaller
//! (`crate::heaps`, `crate::texheap`), small buffers of the card packed together
//! (`crate::card_pool`), and residency priorities (`crate::residency`), so the system keeps the
//! frame's targets on the card before streamed textures when the card is full. None of them
//! changes what is drawn.
//!
//! `CAIPI_SMALL_CARD`: `auto` (unset) by the adapter's own memory; `off` never; `8` or `6` take the
//! card as one of 8 or 6 GB whatever it is (to try the items on a larger card).
//! Each item has its own switch too (`CAIPI_SMALL_CARD_HEAPS`, `CAIPI_CARD_POOL`,
//! `CAIPI_RESIDENCY_PRIORITY`): unset, on where the card is small; `0` off, `1` on on any card.

use std::sync::OnceLock;

/// How small the card is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// Under 10 GiB of its own (8 GB cards).
    Small,
    /// Under 7 GiB of its own (6 GB cards and less).
    Tiny,
}

const SMALL: u64 = 10 << 30;
const TINY: u64 = 7 << 30;

/// The class of a card with `dedicated` bytes of its own memory (0: not known).
pub(crate) fn class_of(dedicated: u64) -> Option<Class> {
    match dedicated {
        0 => None,
        d if d < TINY => Some(Class::Tiny),
        d if d < SMALL => Some(Class::Small),
        _ => None,
    }
}

/// What `CAIPI_SMALL_CARD` says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Said {
    Auto,
    Off,
    As(Class),
}

fn said(value: Option<&str>) -> Said {
    match value.map(|v| v.trim().to_ascii_lowercase()) {
        None => Said::Auto,
        Some(v) if v.is_empty() || v == "auto" => Said::Auto,
        Some(v) if matches!(v.as_str(), "0" | "off" | "false" | "no") => Said::Off,
        Some(v) if v == "6" => Said::As(Class::Tiny),
        Some(v) if v == "8" || matches!(v.as_str(), "1" | "on" | "true" | "yes") => Said::As(Class::Small),
        Some(v) => {
            tracing::warn!("CAIPI_SMALL_CARD: {v:?} is not auto, off, 8 or 6; read as auto");
            Said::Auto
        }
    }
}

/// The card's class, once the host's adapter is known (`None` before, and for a card of 10 GiB
/// or more). Said once in the log.
pub(crate) fn class() -> Option<Class> {
    static CLASS: OnceLock<Option<Class>> = OnceLock::new();
    if let Some(&c) = CLASS.get() {
        return c;
    }
    let said = said(std::env::var("CAIPI_SMALL_CARD").ok().as_deref());
    let dedicated = match said {
        Said::Auto => {
            // Not known before the host is: asked again later, nothing kept.
            let d = crate::host::host_if_initialized().map_or(0, crate::host::Host::adapter_memory);
            if d == 0 {
                return None;
            }
            d
        }
        _ => crate::host::host_if_initialized().map_or(0, crate::host::Host::adapter_memory),
    };
    *CLASS.get_or_init(|| {
        let c = match said {
            Said::Auto => class_of(dedicated),
            Said::Off => None,
            Said::As(c) => Some(c),
        };
        tracing::info!(
            class = ?c,
            dedicated_mb = dedicated >> 20,
            how = ?said,
            "small card: the card's class for its memory (CAIPI_SMALL_CARD; heaps, small-buffer pool, residency \
             priorities)"
        );
        c
    })
}

/// Whether the item of switch `name` is on: as the switch says where it is set, else where the
/// card is small ([`class`]).
pub(crate) fn item_on(name: &str) -> bool {
    match std::env::var_os(name) {
        Some(v) if !v.is_empty() => caipi_core::switch::on(name),
        _ => class().is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_by_the_cards_own_memory() {
        let gib = |n: u64| n << 30;
        assert_eq!(class_of(0), None);
        assert_eq!(class_of(gib(24)), None);
        assert_eq!(class_of(gib(10)), None, "a 10 GB RTX 3080 is not small");
        assert_eq!(class_of(gib(8)), Some(Class::Small));
        assert_eq!(class_of(gib(8) - (300 << 20)), Some(Class::Small), "a laptop's 8 GB as reported");
        assert_eq!(class_of(gib(6)), Some(Class::Tiny));
        assert_eq!(class_of(gib(4)), Some(Class::Tiny));
    }

    #[test]
    fn the_switch_words() {
        assert_eq!(said(None), Said::Auto);
        assert_eq!(said(Some("auto")), Said::Auto);
        assert_eq!(said(Some(" ")), Said::Auto);
        assert_eq!(said(Some("off")), Said::Off);
        assert_eq!(said(Some("0")), Said::Off);
        assert_eq!(said(Some("8")), Said::As(Class::Small));
        assert_eq!(said(Some("1")), Said::As(Class::Small));
        assert_eq!(said(Some("6")), Said::As(Class::Tiny));
    }
}
