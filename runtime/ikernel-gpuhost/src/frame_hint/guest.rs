//! Bounded main-thread accounting for the guest ADPF session (iDroid #3871).
use std::{fs::File, os::unix::fs::FileExt};
const SCAN: i64 = 500_000_000;
const STALE: i64 = 2_000_000_000;
#[derive(Default)]
struct Counter {
    tid: i32,
    last: Option<(i64, u64)>,
    load: u64,
}
#[derive(Default)]
pub(super) struct Work {
    apps: Vec<Counter>,
    cursor: usize,
    active: i32,
    preferred_until: i64,
    fd: Option<File>,
    previous: Option<(i64, i64, u64)>,
    /// Count the time a thread waited for a core as well (`IKERNEL_HINT_RUN_DELAY=1`).
    run_delay: bool,
}
/// A `schedstat`: the time on a core, and with `run_delay` the time spent ready for one.
fn busy_ns(schedstat: &str, run_delay: bool) -> Option<u64> {
    let mut fields = schedstat.split_ascii_whitespace().map(str::parse::<u64>);
    let ran = fields.next()?.ok()?;
    if run_delay {
        ran.checked_add(fields.next()?.ok()?)
    } else {
        Some(ran)
    }
}
/// `delta` of a counter over `dt`, or None if it cannot belong there. The kernel adds a wait for a core only when it
/// ends, so with `run_delay` a wait that began before the last sample shows up whole in this one: it fills `dt`.
fn within(delta: u64, dt: i64, run_delay: bool) -> Option<u64> {
    let dt = u64::try_from(dt).ok()?;
    if run_delay {
        Some(delta.min(dt))
    } else {
        (delta <= dt).then_some(delta)
    }
}
fn busy(tid: i32, file: &mut Option<File>, run_delay: bool) -> Option<u64> {
    if file.is_none() {
        *file = File::open(format!("/proc/{tid}/schedstat")).ok();
    }
    let mut buf = [0; 96];
    let n = file.as_ref()?.read_at(&mut buf, 0).ok()?;
    busy_ns(std::str::from_utf8(&buf[..n]).ok()?, run_delay)
}
impl Work {
    pub(super) fn new() -> Self {
        let run_delay = std::env::var_os("IKERNEL_HINT_RUN_DELAY").as_deref() == Some("1".as_ref());
        Self { run_delay, ..Self::default() }
    }
    pub(super) fn members(&mut self, ids: Vec<i32>) {
        let resume = self
            .apps
            .iter()
            .cycle()
            .skip(self.cursor)
            .take(self.apps.len())
            .find_map(|a| ids.iter().position(|&id| id == a.tid));
        self.cursor = resume.unwrap_or(0);
        if !ids.contains(&self.active) {
            self.select(0);
        }
        self.apps = ids
            .into_iter()
            .map(|tid| {
                self.apps
                    .iter_mut()
                    .find(|a| a.tid == tid)
                    .map(std::mem::take)
                    .unwrap_or(Counter { tid, ..Default::default() })
            })
            .collect();
    }
    pub(super) fn forget(&mut self, tid: i32) {
        if self.active == tid {
            self.select(0);
        }
        if let Some(c) = self.apps.iter_mut().find(|a| a.tid == tid) {
            c.last = None;
            c.load = 0;
        }
    }
    pub(super) fn prioritize(&mut self, tid: i32, until: i64) {
        if let Some(index) = self.apps.iter().position(|c| c.tid == tid) {
            self.select(tid);
            self.cursor = index;
            self.preferred_until = until;
            self.previous = None;
        }
    }

    pub(super) fn active(&self) -> i32 {
        self.active
    }

    fn select(&mut self, id: i32) {
        if self.active != id {
            self.active = id;
            self.preferred_until = 0;
            self.previous = None;
            self.fd = None;
        }
    }
    pub(super) fn sample(&mut self, now: i64, period: i64) -> i64 {
        let run_delay = self.run_delay;
        self.measure(now, period, |tid, file| busy(tid, file, run_delay))
    }
    fn measure(&mut self, now: i64, period: i64, mut read: impl FnMut(i32, &mut Option<File>) -> Option<u64>) -> i64 {
        if self.apps.is_empty() {
            return 0;
        }
        let run_delay = self.run_delay;
        let i = self.cursor;
        self.cursor = (i + 1) % self.apps.len();
        let c = &mut self.apps[i];
        let tid = c.tid;
        let mut sampled = None;
        if c.last.is_none_or(|(at, _)| now - at >= SCAN) {
            let mut other = None;
            sampled = read(tid, if self.active == tid { &mut self.fd } else { &mut other });
            c.load = c
                .last
                .zip(sampled)
                .and_then(|((at, old), ns)| {
                    let dt = now - at;
                    let delta = within(ns.checked_sub(old)?, dt, run_delay)?;
                    (dt <= STALE).then(|| 1024 * delta / dt as u64)
                })
                .unwrap_or(0);
            c.last = Some((now, sampled.unwrap_or(u64::MAX)));
            let best = self
                .apps
                .iter()
                .filter(|a| a.load >= 128 && a.last.is_some_and(|(at, _)| now - at <= STALE))
                .max_by_key(|a| a.load)
                .map_or(0, |a| a.tid);
            if now >= self.preferred_until {
                self.select(best);
            }
        }
        if self.active == 0 {
            return 0;
        }
        let Some(ns) = sampled.filter(|_| self.active == tid).or_else(|| read(self.active, &mut self.fd)) else {
            self.forget(self.active);
            return 0;
        };
        let Some((at, p, old)) = self.previous.replace((now, period, ns)) else { return 0 };
        let gap = now - at;
        if p != period || !(1..=50_000_000).contains(&period) || !(1..=50_000_000).contains(&gap) || gap >= 4 * period {
            return 0;
        }
        ns.checked_sub(old).and_then(|d| within(d, gap, self.run_delay)).unwrap_or(0) as i64
    }
}
#[test]
fn waiting_for_a_core_counts_only_when_asked() {
    let line = "125948427618 13293366906 192377\n";
    assert_eq!(busy_ns(line, false), Some(125_948_427_618));
    assert_eq!(busy_ns(line, true), Some(139_241_794_524));
    assert_eq!((busy_ns("7", false), busy_ns("7", true), busy_ns("", false)), (Some(7), None, None));
    // A main thread that ran or waited for all of a late frame reports the whole of it.
    for (run_delay, expected) in [(true, 25_000_000), (false, 0)] {
        let mut w = Work { run_delay, ..Work::default() };
        w.members(vec![12]);
        let mut measure = |t, n| w.measure(t, 8_333_333, |_, _| Some(n));
        assert_eq!((measure(0, 0), measure(SCAN, 400_000_000)), (0, 0));
        assert_eq!(measure(SCAN + 25_000_000, 425_200_000), expected);
    }
    // A wait of 30 ms that began 10 ms before the last sample is counted when it ends: the late frame still shows it,
    // and a thread that is never idle keeps its place in the scan.
    for (run_delay, expected, active) in [(true, 25_000_000, 12), (false, 0, 0)] {
        let mut w = Work { run_delay, ..Work::default() };
        w.members(vec![12]);
        let mut measure = |t, n| w.measure(t, 8_333_333, |_, _| Some(n));
        assert_eq!((measure(0, 0), measure(SCAN, SCAN as u64 - 10_000_000)), (0, 0));
        assert_eq!(measure(SCAN + 25_000_000, SCAN as u64 + 21_000_000), expected);
        measure(2 * SCAN, 2 * SCAN as u64 + 10_000_000);
        assert_eq!(w.active(), active);
    }
    // This thread has waited and run: the sum grows no faster than the clock.
    let mut file = None;
    let me = unsafe { libc::getpid() };
    let (ran, all) = (busy(me, &mut file, false), busy(me, &mut file, true));
    assert!(ran.zip(all).is_none_or(|(ran, all)| ran <= all));
}
#[test]
fn launch_sampling_prioritizes_the_new_app_until_exit() {
    let mut w = Work::default();
    w.members(vec![1, 2]);
    w.prioritize(2, 100_000_000);
    assert_eq!(w.measure(1, 10_000_000, |_, _| Some(100)), 0);
    assert_eq!(w.measure(10_000_001, 10_000_000, |id, _| Some(if id == 2 { 2_000_100 } else { 100 })), 2_000_000);
    w.members(vec![1]);
    assert_eq!(w.active(), 0);
}

#[test]
fn only_a_busy_member_with_consecutive_frames_counts() {
    let mut w = Work::default();
    w.members(vec![12]);
    let mut measure = |t, p, n| w.measure(t, p, |_, _| Some(n));
    assert_eq!(measure(0, 8_000_000, 0), 0);
    assert_eq!(measure(SCAN, 8_000_000, 200_000_000), 0);
    assert_eq!(measure(SCAN + 8_000_000, 8_000_000, 206_000_000), 6_000_000);
    assert_eq!(measure(SCAN + 16_000_000, 8_000_000, 220_000_000), 0);
    assert_eq!(measure(SCAN + 24_000_000, 16_000_000, 225_000_000), 0);
    w.members(vec![]);
    assert_eq!(w.measure(SCAN + 32_000_000, 16_000_000, |_, _| panic!()), 0);
}
