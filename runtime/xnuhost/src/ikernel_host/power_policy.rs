// SPDX-License-Identifier: MIT
//! What iOS's Low Power Mode and a warm case change on the Android side.
//!
//! One place decides, from two inputs, and the strictest answer wins:
//! - Low Power Mode: powerd announces it, `oneios-misd` passes it to ikernel, the panel link's `IDLP` brings it here.
//! - The case temperature, in three early and gentle stages (`ikernel-features=early-thermal`, off by default: not
//!   measured on a phone yet).
//!
//! The answer goes to machinery that already exists and already restores itself: the frame rate (`IDRC`), the GPU
//! floor and the UI threads' `uclamp.min` (`kgsl_boost.rs`), and the guest threads' `uclamp.max` (`thermal_link.rs`).
//! No clock limit of the kernel is written, so nothing of this can outlive the session. The 55 C battery safeguard and
//! every existing thermal step stay as they are: a limit here can only be stricter than they are.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use xh_core::logi;

use super::kgsl_boost::{KgslBoost, ThermalTier};
use super::panel::Panel;
use super::realtime::UCLAMP_MAX_UNBOUNDED;

/// Every other beat of the 120 Hz panel. 90 and 80 Hz do not divide the panel's fixed 120 Hz scanout: frames would be
/// shown for one beat, then two, which looks worse than an even 60.
const LOW_REFRESH_HZ: u32 = 60;

/// Early heat stages by case temperature (tenths of a degree C): below `kgsl_boost.rs`'s first step at 43 C.
const STAGE_UP_DECI_C: [i32; 3] = [390, 420, 450];
const STAGE_HYSTERESIS_DECI_C: i32 = 15;
const STAGE_RISE_DWELL_NS: u64 = 5_000_000_000;
const STAGE_FALL_DWELL_NS: u64 = 20_000_000_000;

/// What is allowed now. `UCLAMP_MAX_UNBOUNDED` and 0 Hz mean no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub refresh_hz: u32,
    /// The GPU floor and the UI boost go at most as high as this step allows.
    pub gpu: ThermalTier,
    /// `uclamp.max` of low-priority background threads.
    pub background: u32,
    /// `uclamp.max` of every other normal thread of the session.
    pub foreground: u32,
}

impl Limits {
    pub const NONE: Self = Self {
        refresh_hz: 0,
        gpu: ThermalTier::Full,
        background: UCLAMP_MAX_UNBOUNDED,
        foreground: UCLAMP_MAX_UNBOUNDED,
    };
    const LOW_POWER: Self =
        Self { refresh_hz: LOW_REFRESH_HZ, gpu: ThermalTier::Critical, background: 256, foreground: 768 };

    fn of_stage(stage: usize) -> Self {
        match stage {
            0 => Self::NONE,
            1 => Self { gpu: ThermalTier::Warm, background: 448, ..Self::NONE },
            // The prime core's last steps cost the most heat for the least speed.
            2 => Self { gpu: ThermalTier::Hot, background: 320, foreground: 896, ..Self::NONE },
            _ => Self { refresh_hz: LOW_REFRESH_HZ, gpu: ThermalTier::Hot, background: 192, foreground: 768 },
        }
    }

    fn strictest(self, other: Self) -> Self {
        Self {
            refresh_hz: match (self.refresh_hz, other.refresh_hz) {
                (0, hz) | (hz, 0) => hz,
                (a, b) => a.min(b),
            },
            gpu: self.gpu.max(other.gpu),
            background: self.background.min(other.background),
            foreground: self.foreground.min(other.foreground),
        }
    }
}

/// The case's stage with hysteresis and a dwell, so one sample or a short burst never changes the refresh rate.
#[derive(Clone, Copy, Debug, Default)]
struct HeatStage {
    stage: usize,
    /// Where it wants to go (true: up) and since when.
    pending: Option<(bool, u64)>,
}

impl HeatStage {
    fn at(case_deci_c: i32) -> usize {
        STAGE_UP_DECI_C.iter().filter(|&&t| case_deci_c >= t).count()
    }

    /// One step at a time in either direction. An unreadable case counts as it was.
    fn step(&mut self, case_deci_c: Option<i32>, now_ns: u64) -> usize {
        let Some(case) = case_deci_c else {
            self.pending = None;
            return self.stage;
        };
        let up = Self::at(case) > self.stage;
        let down = Self::at(case.saturating_add(STAGE_HYSTERESIS_DECI_C)) < self.stage;
        if !up && !down {
            self.pending = None;
            return self.stage;
        }
        match self.pending {
            Some((to, since)) if to == up => {
                let dwell = if up { STAGE_RISE_DWELL_NS } else { STAGE_FALL_DWELL_NS };
                if now_ns.saturating_sub(since) >= dwell {
                    self.stage = if up { self.stage + 1 } else { self.stage - 1 };
                    self.pending = None;
                }
            }
            _ => self.pending = Some((up, now_ns)),
        }
        self.stage
    }
}

struct State {
    low_power: bool,
    heat: HeatStage,
    limits: Limits,
    kgsl: Option<Arc<KgslBoost>>,
}

pub struct PowerPolicy {
    early_thermal: bool,
    stopped: AtomicBool,
    panel: Weak<Panel>,
    state: Mutex<State>,
}

impl PowerPolicy {
    /// Listens to the panel link for Low Power Mode when `low_power` is on.
    pub fn start(panel: &Arc<Panel>, low_power: bool, early_thermal: bool) -> Arc<Self> {
        let policy = Arc::new(Self {
            early_thermal,
            stopped: AtomicBool::new(false),
            panel: Arc::downgrade(panel),
            state: Mutex::new(State { low_power: false, heat: HeatStage::default(), limits: Limits::NONE, kgsl: None }),
        });
        if low_power || early_thermal {
            let me = Arc::downgrade(&policy);
            panel.set_on_low_power(Some(Arc::new(move |on| {
                if let Some(me) = me.upgrade().filter(|_| low_power) {
                    me.set_low_power(on);
                }
            })));
        }
        logi!(
            "ikernel: power policy: iOS's Low Power Mode {}, early heat stages {}",
            if low_power { "followed" } else { "not followed (ikernel-features=-low-power)" },
            if early_thermal { "on" } else { "off (ikernel-features=early-thermal)" }
        );
        policy
    }

    pub fn attach_gpu(&self, kgsl: Option<Arc<KgslBoost>>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(k) = &kgsl {
            k.set_limit(st.limits.gpu);
        }
        st.kgsl = kgsl;
    }

    pub fn limits(&self) -> Limits {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).limits
    }

    pub fn set_low_power(&self, on: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.low_power = on;
        self.apply(&mut st);
    }

    /// One thermal sample (`thermal_link.rs`, once a second).
    pub fn on_case(&self, case_deci_c: Option<i32>, now_ns: u64) {
        if !self.early_thermal {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.heat.step(case_deci_c, now_ns);
        self.apply(&mut st);
    }

    fn apply(&self, st: &mut State) {
        let low = if st.low_power { Limits::LOW_POWER } else { Limits::NONE };
        let next = low.strictest(Limits::of_stage(st.heat.stage));
        if next == st.limits || self.stopped.load(Ordering::Acquire) {
            return;
        }
        st.limits = next;
        logi!(
            "ikernel: power policy: Low Power Mode {}, heat stage {}: refresh cap {} Hz (0: none), GPU floor {:?}, \
             uclamp.max {} (background {})",
            if st.low_power { "on" } else { "off" },
            st.heat.stage,
            next.refresh_hz,
            next.gpu,
            next.foreground,
            next.background
        );
        if let Some(panel) = self.panel.upgrade() {
            panel.set_refresh_cap(next.refresh_hz);
        }
        if let Some(kgsl) = &st.kgsl {
            kgsl.set_limit(next.gpu);
        }
    }

    /// The session ends: what it holds restores itself (`KgslBoost::stop`, `ThermalAlsLink::stop`).
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.state.lock().unwrap_or_else(|e| e.into_inner()).kgsl = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    fn policy(early: bool) -> (Arc<Panel>, Arc<PowerPolicy>) {
        let panel = Panel::new(1, Box::new(|_, _| {}), Box::new(|_, _| {}));
        let policy = PowerPolicy::start(&panel, true, early);
        (panel, policy)
    }

    #[test]
    fn low_power_mode_limits_everything_and_gives_it_all_back() {
        let (_panel, p) = policy(false);
        assert_eq!(p.limits(), Limits::NONE);
        p.set_low_power(true);
        let l = p.limits();
        assert_eq!((l.refresh_hz, l.gpu), (60, ThermalTier::Critical));
        assert!(l.background < l.foreground && l.foreground < UCLAMP_MAX_UNBOUNDED);
        p.set_low_power(false);
        assert_eq!(p.limits(), Limits::NONE);
    }

    #[test]
    fn heat_changes_nothing_unless_it_is_asked_for() {
        let (_panel, p) = policy(false);
        for t in 0..60 {
            p.on_case(Some(480), t * S);
        }
        assert_eq!(p.limits(), Limits::NONE);
    }

    #[test]
    fn heat_goes_up_one_stage_at_a_time_and_waits_to_come_down() {
        let mut h = HeatStage::default();
        assert_eq!(h.step(Some(460), 0), 0);
        assert_eq!(h.step(Some(460), 4 * S), 0);
        assert_eq!(h.step(Some(460), 5 * S), 1);
        assert_eq!(h.step(Some(460), 6 * S), 1, "the next stage has its own dwell");
        assert_eq!(h.step(Some(460), 11 * S), 2);
        h.step(Some(460), 12 * S);
        assert_eq!(h.step(Some(460), 17 * S), 3);
        // 44 C is under 45 but inside the hysteresis.
        h.step(Some(440), 18 * S);
        assert_eq!(h.step(Some(440), 90 * S), 3);
        h.step(Some(430), 91 * S);
        assert_eq!(h.step(Some(430), 110 * S), 3);
        assert_eq!(h.step(Some(430), 111 * S), 2);
        // No reading: nothing moves, and the wait starts again.
        h.step(Some(300), 112 * S);
        assert_eq!(h.step(None, 200 * S), 2);
        assert_eq!(h.step(Some(300), 201 * S), 2);
    }

    #[test]
    fn a_short_spike_is_no_stage() {
        let mut h = HeatStage::default();
        for t in 0..20 {
            assert_eq!(h.step(Some(if t % 4 == 3 { 380 } else { 400 }), t * S), 0);
        }
    }

    #[test]
    fn the_strictest_limit_wins() {
        let (_panel, p) = policy(true);
        for t in 0..30 {
            p.on_case(Some(470), t * S);
        }
        let hot = p.limits();
        assert_eq!(hot, Limits::of_stage(3));
        p.set_low_power(true);
        let both = p.limits();
        assert_eq!(both.gpu, ThermalTier::Critical);
        assert_eq!(both.background, 192, "the heat's, the lower one");
        p.set_low_power(false);
        assert_eq!(p.limits(), hot);
        for stage in 1..4 {
            let (a, b) = (Limits::of_stage(stage - 1), Limits::of_stage(stage));
            assert_eq!(a.strictest(b), b, "each stage is at least as strict as the one before");
        }
    }

    #[test]
    fn nothing_changes_after_the_end() {
        let (_panel, p) = policy(false);
        p.stop();
        p.set_low_power(true);
        assert_eq!(p.limits(), Limits::NONE);
    }
}
