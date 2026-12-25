//! A switch that can take turns with itself: `0` and `1`, or several of them with commas between (`0,1`), one for each line of the log. By that two ways
//! to do a thing are measured in one session, a few seconds of the one beside a few of the other.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

pub(crate) struct ByTurns {
    all: Vec<u32>,
    now: AtomicUsize,
}

impl ByTurns {
    /// What the variable `name` says. Without it, or if it says nothing that can be read: on.
    pub(crate) fn of(name: &str) -> ByTurns {
        ByTurns::says(std::env::var(name).ok().as_deref())
    }

    pub(crate) fn says(says: Option<&str>) -> ByTurns {
        let all: Vec<u32> = says.unwrap_or("").split(',').filter_map(|n| n.trim().parse().ok()).collect();
        ByTurns { all: if all.is_empty() { vec![1] } else { all }, now: AtomicUsize::new(0) }
    }

    /// Whether it changes at all.
    pub(crate) fn takes_turns(&self) -> bool {
        self.all.iter().any(|n| *n != self.all[0])
    }

    pub(crate) fn on(&self) -> bool {
        self.number() != 0
    }

    /// For a switch with more than two ways to do it.
    pub(crate) fn number(&self) -> u32 {
        self.all[self.now.load(Relaxed) % self.all.len()]
    }

    /// The next turn begins. How it was until now, in a word for the log.
    pub(crate) fn next(&self) -> &'static str {
        if self.next_number() != 0 { "on" } else { "off" }
    }

    /// The same, for a switch with more than two.
    pub(crate) fn next_number(&self) -> u32 {
        self.all[self.now.fetch_add(1, Relaxed) % self.all.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_is_read_and_takes_its_turns() {
        let of = |says| {
            let t = ByTurns::says(says);
            [0; 3].map(|_| (t.on(), t.next()))
        };
        let (on, off) = ((true, "on"), (false, "off"));
        assert_eq!([None, Some(""), Some("1"), Some("x")].map(of), [[on; 3]; 4]);
        assert_eq!([Some("0"), Some("0, 1"), Some("1,0,0")].map(of), [[off; 3], [off, on, off], [on, off, off]]);
        assert_eq!([None, Some("0"), Some("1,1"), Some("1,0")].map(|says| ByTurns::says(says).takes_turns()), [false, false, false, true]);
        let three = ByTurns::says(Some("2,0,1"));
        assert_eq!([0; 4].map(|_| (three.number(), three.next_number())), [(2, 2), (0, 0), (1, 1), (2, 2)]);
    }
}
