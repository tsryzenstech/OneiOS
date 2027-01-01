//! What the frames' own spacing says that their swap-to-picture times do not: a short pause inside a gesture, and a
//! frame that missed its refresh before it ever reached this process.

const SHORT_PAUSE_NS: i64 = 50_000_000;
/// On-time frames in a row, as far as they count.
const FULL: u32 = 8;
/// What is left of them after a pause or what a late frame needs: the first frames of the next flick still count.
const SOME: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    None,
    /// The first frame after a pause of 50 to 250 ms in an animation: two flicks of a scroll.
    Resume,
    /// A frame at least half a refresh late in a stream that ran at the panel's rate.
    Late,
}

#[derive(Default)]
pub(super) struct Motion {
    /// On-time frames lately: one up for each, two down for each late one, so a 30 or 60 fps picture soon has none.
    run: u32,
}

impl Motion {
    pub(super) fn frame(&mut self, gap: i64, period: i64) -> Event {
        if gap <= 0 || period <= 0 {
            return Event::None;
        }
        if gap > super::K_IDLE_GAP_NS {
            self.run = 0; // a whole idle gap has its own rule
            return Event::None;
        }
        if gap > SHORT_PAUSE_NS {
            let moving = self.run >= FULL;
            self.run = if moving { SOME } else { 0 };
            return if moving { Event::Resume } else { Event::None };
        }
        if gap * 2 >= period * 3 {
            let late = self.run >= SOME;
            self.run = self.run.saturating_sub(2);
            return if late { Event::Late } else { Event::None };
        }
        self.run = (self.run + 1).min(FULL);
        Event::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const P: i64 = 8_333_333;

    fn feed(m: &mut Motion, gap: i64, n: usize) -> Vec<Event> {
        (0..n).map(|_| m.frame(gap, P)).filter(|e| *e != Event::None).collect()
    }

    #[test]
    fn a_pause_between_flicks_resumes_once_and_idle_ticks_never() {
        let mut m = Motion::default();
        assert!(feed(&mut m, 100_000_000, 20).is_empty(), "ten updates a second are no motion");
        assert!(feed(&mut m, P, 8).is_empty());
        assert_eq!(feed(&mut m, 126_000_000, 3), [Event::Resume], "one resume a pause, not one a tick");
        assert!(feed(&mut m, P, 7).is_empty());
        assert!(feed(&mut m, 126_000_000, 1).is_empty(), "too short a motion");
        feed(&mut m, P, 8);
        assert!(feed(&mut m, 300_000_000, 1).is_empty(), "the idle gap's own rule asks there");
    }

    #[test]
    fn a_missed_refresh_is_late_but_a_slower_picture_is_not() {
        let mut m = Motion::default();
        feed(&mut m, P, 8);
        assert_eq!(m.frame(2 * P, P), Event::Late);
        feed(&mut m, P, 8);
        m.frame(126_000_000, P);
        assert_eq!(m.frame(14_000_000, P), Event::Late, "the first frames of the next flick count");
        feed(&mut m, P, 8);
        for gap in [2 * P, 4 * P] {
            assert!(feed(&mut m, gap, 600).len() <= 3, "a 60 or 30 fps video is not late for ever");
        }
        assert!(feed(&mut m, 2 * P, 600).is_empty());
        let mut sixty = Motion::default();
        assert!((0..600).all(|_| sixty.frame(2 * P, 2 * P) == Event::None), "a panel at 60 Hz");
    }
}
