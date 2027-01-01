// SPDX-License-Identifier: GPL-3.0-or-later

//! What the panel showed, for the scanout link's ten-second line: the time between the pictures it finished, counted in
//! its own refreshes. The times of the commits (`gpu-host: the scanout: ... commits:`) say when a frame was given to
//! the panel, where two refreshes of work can still hide or a late commit still make its refresh. These are the times
//! the kernel signalled each frame's own fence (`PP_DONE` on Qualcomm command mode), so a gap of two refreshes is one
//! that showed the same picture twice. A 60 fps picture on a 120 Hz panel does that too: read it beside the content.

/// A longer gap is a pause: nothing moved.
const PAUSE_NS: u64 = 50_000_000;
/// The first pictures after a pause are counted on their own: the start of a gesture.
const START: u32 = 8;
/// More than ten seconds of any panel here.
const MOST: usize = 2400;

#[derive(Default)]
pub(super) struct PanelPace {
    last_ns: u64,
    /// Since the last pause.
    shown: u32,
    /// Missed refreshes in a row, on each of the last frames.
    run: u32,
    intervals_us: Vec<u32>,
    missed: u32,
    longest_run: u32,
    starts: u32,
    late_starts: u32,
}

impl PanelPace {
    /// A picture finished at `done_ns` (CLOCK_MONOTONIC) on a panel of `refresh_mhz`.
    pub(super) fn record(&mut self, done_ns: u64, refresh_mhz: u32) {
        let last = std::mem::replace(&mut self.last_ns, done_ns);
        if refresh_mhz == 0 || last == 0 || done_ns <= last || done_ns - last > PAUSE_NS {
            (self.shown, self.run) = (0, 0);
            return;
        }
        let gap = done_ns - last;
        let period = 1_000_000_000_000 / u64::from(refresh_mhz);
        let missed = ((gap + period / 2) / period).saturating_sub(1) as u32;
        self.missed += missed;
        self.run = if missed == 0 { 0 } else { self.run + missed };
        self.longest_run = self.longest_run.max(self.run);
        if self.shown < START {
            self.shown += 1;
            self.starts += 1;
            self.late_starts += u32::from(missed != 0);
        }
        if self.intervals_us.len() < MOST {
            self.intervals_us.push(((gap + 500) / 1000) as u32);
        }
    }

    /// The end of the line, and a new window. None: no fence had a time.
    pub(super) fn take(&mut self) -> Option<String> {
        let mut us = std::mem::take(&mut self.intervals_us);
        let old = std::mem::take(self);
        (self.last_ns, self.shown, self.run) = (old.last_ns, old.shown, old.run);
        if us.is_empty() {
            return None;
        }
        us.sort_unstable();
        // Nearest rank.
        let at = |percent: usize| f64::from(us[(us.len() * percent).div_ceil(100) - 1]) / 1000.0;
        Some(format!(
            "; panel: {} intervals, {} missed, {} in a row, p95 {:.2} ms, p99 {:.2} ms, {} of {} late after a pause",
            us.len(),
            old.missed,
            old.longest_run,
            at(95),
            at(99),
            old.late_starts,
            old.starts
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn misses_are_counted_in_refreshes_and_pauses_are_not() {
        let mut p = PanelPace::default();
        let mut at = 1_000_000_000;
        let mut show = |p: &mut PanelPace, refreshes: u64| {
            at += refreshes * 8_322_830; // the S24 Ultra's own period, a little under 1/120 s
            p.record(at, 120_000);
        };
        assert_eq!(p.take(), None);
        (0..91).for_each(|_| show(&mut p, 1));
        show(&mut p, 2);
        show(&mut p, 3);
        show(&mut p, 1);
        show(&mut p, 15); // 125 ms between two flicks
        show(&mut p, 2);
        (0..6).for_each(|_| show(&mut p, 1));
        assert_eq!(
            p.take().as_deref(),
            Some("; panel: 100 intervals, 4 missed, 3 in a row, p95 8.32 ms, p99 16.65 ms, 1 of 15 late after a pause")
        );
        // The stream goes on in the next window, without the old counts.
        show(&mut p, 1);
        assert_eq!(
            p.take().as_deref(),
            Some("; panel: 1 intervals, 0 missed, 0 in a row, p95 8.32 ms, p99 8.32 ms, 0 of 1 late after a pause")
        );
    }

    #[test]
    fn jitter_within_half_a_refresh_is_no_miss_and_a_bad_clock_is_a_pause() {
        let mut p = PanelPace::default();
        for at in [100_000_000, 111_000_000, 117_000_000, 117_000_000, 125_000_000, 90_000_000, 98_000_000] {
            p.record(at, 120_000);
        }
        assert!(p.take().unwrap().starts_with("; panel: 4 intervals, 0 missed, 0 in a row"));
        p.record(200_000_000, 0);
        assert_eq!(p.take(), None);
    }
}
