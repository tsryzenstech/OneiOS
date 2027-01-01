// SPDX-License-Identifier: GPL-3.0-or-later

//! Faster cores for the work SpringBoard's main thread does between a touch and the first frame the compositor
//! begins (iDroid #3668): no frame exists yet, so no frame hint speaks for it. Only the deadline crosses processes;
//! SpringBoard places its own thread. The slow cores are left out of the thread's own affinity, inside whatever
//! cpuset and frequency limits the thermal code set, for 80 ms at most, and the thread gets its cores back then.
//!
//! Opening an app (`app-open`): the transition is laid out after the finger is up, on the same thread, and frames of
//! the touch itself say nothing about it. So the end of a touch opens a window of 300 ms and the spawn of an app one of
//! a second, which the compositor's frames do not end.
//! Explicit --p-cores / --e-cores lists can also narrow a program's inherited set at exec (iDroid #3886).

mod programs;
pub use programs::Programs;

use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::features::{self, Feature};
use crate::shm;

const kLimitMs: u32 = 80;
/// After a finger is up: the work before the first frame of a transition (no frame for 226 to 261 ms in the four
/// launches measured on 2026-12-31).
const kLiftMs: u32 = 300;
/// After the spawn of an app: its opening animation and the first scene updates.
const kOpenMs: u32 = 1000;
pub const kSpringBoard: &[u8] = b"/System/Library/CoreServices/SpringBoard.app/SpringBoard";

/// The current request, in the shared arena; null when off.
static REQUEST: AtomicPtr<Request> = AtomicPtr::new(core::ptr::null_mut());
static FAST: OnceLock<Option<libc::cpu_set_t>> = OnceLock::new();
static POLICY: OnceLock<programs::Policy> = OnceLock::new();

/// Times in monotonic milliseconds, 0 for none.
#[repr(C)]
#[derive(Default)]
pub(crate) struct Request {
    /// The end of the request: the word the watcher sleeps on.
    until: AtomicU32,
    /// A frame of the compositor does not end the request before this.
    hold: AtomicU32,
    /// An app was spawned in this request.
    app: AtomicU32,
}

impl Request {
    fn wake(&self) {
        shm::futex_wake_all(&self.until);
    }

    /// A finger went down: until the compositor's next frame, without shortening a transition under way.
    fn touch(&self, now: u32) {
        if remaining(self.hold.load(Ordering::SeqCst), now) < kLimitMs {
            self.until.store(now.wrapping_add(kLimitMs).max(1), Ordering::SeqCst);
            self.wake();
        }
    }

    /// A transition begins: `ms` from now whatever the compositor draws, or longer if an earlier one says so.
    fn open(&self, ms: u32, now: u32) {
        if remaining(self.hold.load(Ordering::SeqCst), now) < ms {
            let end = now.wrapping_add(ms).max(1);
            self.hold.store(end, Ordering::SeqCst);
            self.until.store(end, Ordering::SeqCst);
            self.wake();
        }
    }

    /// A frame began. Called for each one: no clock is read while there is no request.
    fn frame(&self, now: impl FnOnce() -> u32) {
        if self.until.load(Ordering::SeqCst) == 0 {
            return;
        }
        let hold = self.hold.load(Ordering::SeqCst);
        if hold == 0 || remaining(hold, now()) == 0 {
            self.end();
        }
    }

    fn end(&self) {
        if self.until.load(Ordering::SeqCst) != 0 && self.until.swap(0, Ordering::SeqCst) != 0 {
            self.wake();
        }
    }
}

fn request() -> Option<&'static Request> {
    // SAFETY: null, or a block of the arena, which is never freed.
    unsafe { REQUEST.load(Ordering::Acquire).as_ref() }
}

fn now_ms() -> u32 {
    // SAFETY: clock_gettime fills the local.
    unsafe {
        let mut ts: libc::timespec = zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
    }
}

fn remaining(end: u32, now: u32) -> u32 {
    let left = end.wrapping_sub(now); // the milliseconds wrap
    if end != 0 && left <= kOpenMs {
        left
    } else {
        0
    }
}

fn cpu_list(list: &str) -> Vec<usize> {
    let mut cpus = Vec::new();
    for word in list.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|w| !w.is_empty()) {
        let (a, b) = word.split_once('-').unwrap_or((word, word));
        if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
            cpus.extend((a..=b).take(1024).filter(|c| *c < libc::CPU_SETSIZE as usize));
        }
    }
    cpus
}

/// Require at least 10% spread. Policies within 5% of the slowest form the efficiency cluster.
fn efficiency_ceiling(policies: &[(u64, Vec<usize>)]) -> Option<u64> {
    let slowest = policies.iter().map(|p| p.0).min()?;
    let fastest = policies.iter().map(|p| p.0).max()?;
    if slowest == 0 || fastest - slowest < slowest.div_ceil(10) {
        return None;
    }
    Some(slowest + slowest / 20)
}

/// SpringBoard's transient placement requires at least two faster cores.
fn fast_of(policies: &[(u64, Vec<usize>)]) -> Option<libc::cpu_set_t> {
    let ceiling = efficiency_ceiling(policies)?;
    // SAFETY: a cpu_set_t is plain bits; every index is below CPU_SETSIZE.
    unsafe {
        let mut set: libc::cpu_set_t = zeroed();
        for (_, cpus) in policies.iter().filter(|p| p.0 > ceiling) {
            cpus.iter().for_each(|c| libc::CPU_SET(*c, &mut set));
        }
        (libc::CPU_COUNT(&set) >= 2).then_some(set)
    }
}

fn read_policies(root: &Path, frequency: &str, configured: Option<usize>) -> Vec<(u64, Vec<usize>)> {
    let Ok(dir) = std::fs::read_dir(root.join("cpufreq")) else { return Vec::new() };
    dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("policy"))
        .filter_map(|e| {
            let khz = std::fs::read_to_string(e.path().join(frequency)).ok()?.trim().parse().ok()?;
            let list = match std::fs::read_to_string(e.path().join("related_cpus")) {
                Ok(list) => list,
                Err(_) if configured.is_some() => std::fs::read_to_string(e.path().join("affected_cpus")).ok()?,
                Err(_) => return None,
            };
            let mut cpus = cpu_list(&list);
            if let Some(n) = configured {
                if khz == 0 {
                    return None;
                }
                cpus.retain(|c| *c < n);
                cpus.sort_unstable();
                cpus.dedup();
            }
            (!cpus.is_empty()).then_some((khz, cpus))
        })
        .collect()
}

/// Called in the first process, with the arena mapped.
pub fn init(programs: Programs) {
    let home = features::on(Feature::HomeCores);
    let configured = programs.configured();
    if !home && configured.is_none() {
        return;
    }
    let root = Path::new("/sys/devices/system/cpu");
    let policies = read_policies(root, "cpuinfo_max_freq", configured);
    if home && FAST.get_or_init(|| fast_of(&policies)).is_some() {
        REQUEST.store(shm::make::<Request>(1), Ordering::Release);
    }
    if let Some(n) = configured {
        if let Some(policy) = programs.detect(root, n, &policies) {
            let _ = POLICY.set(policy);
        }
    }
}

/// The first finger went down.
pub fn begin() {
    if let Some(r) = request() {
        r.touch(now_ms());
    }
}

/// The finger went up: what a tap or a swipe opens is laid out now.
pub fn lifted() {
    let Some(r) = request() else { return };
    if features::on(Feature::AppOpen) {
        r.open(kLiftMs, now_ms());
    } else {
        r.end();
    }
}

/// The process of an app is about to be made (any process).
pub fn app_spawned() {
    if let Some(r) = request().filter(|_| features::on(Feature::AppOpen)) {
        r.app.store(1, Ordering::SeqCst);
        r.open(kOpenMs, now_ms());
    }
}

/// The compositor begins a frame.
pub fn frame_begun() {
    if let Some(r) = request() {
        r.frame(now_ms);
    }
}

/// Narrow to a cluster only if that leaves at least two allowed cores and takes some away.
fn choose(cluster: &libc::cpu_set_t, allowed: &libc::cpu_set_t) -> Option<libc::cpu_set_t> {
    // SAFETY: plain bits.
    unsafe {
        let mut both: libc::cpu_set_t = zeroed();
        for c in 0..libc::CPU_SETSIZE as usize {
            if libc::CPU_ISSET(c, cluster) && libc::CPU_ISSET(c, allowed) {
                libc::CPU_SET(c, &mut both);
            }
        }
        (libc::CPU_COUNT(&both) >= 2 && !libc::CPU_EQUAL(&both, allowed)).then_some(both)
    }
}

fn affinity(tid: libc::pid_t) -> Option<libc::cpu_set_t> {
    // SAFETY: the call fills the local.
    unsafe {
        let mut set: libc::cpu_set_t = zeroed();
        (libc::sched_getaffinity(tid, size_of::<libc::cpu_set_t>(), &mut set) == 0).then_some(set)
    }
}

fn set_affinity(tid: libc::pid_t, set: &libc::cpu_set_t) -> bool {
    // SAFETY: the call reads the set.
    unsafe { libc::sched_setaffinity(tid, size_of::<libc::cpu_set_t>(), set) == 0 }
}

struct Placement {
    main: libc::pid_t,
    /// The thread's cores before the first placement. The kernel cuts them to the cpuset of the moment when they
    /// are given back, so a cpuset that thermal code narrowed and widened again does not stay with the thread.
    own: libc::cpu_set_t,
    /// The cores it was put on, while it is.
    placed: Option<libc::cpu_set_t>,
    /// SpringBoard is what this process runs (an exec can leave the watcher behind).
    enabled: bool,
}

impl Placement {
    fn place(&mut self, fast: &libc::cpu_set_t) {
        if !self.enabled || self.placed.is_some() {
            return;
        }
        let Some(allowed) = affinity(self.main) else { return };
        if POLICY.get().is_some() {
            // Preserve any change to the program's selection since exec.
            self.own = allowed;
        }
        self.placed = choose(fast, &allowed).filter(|set| set_affinity(self.main, set));
    }

    fn restore(&mut self) {
        let Some(set) = self.placed else { return };
        let current = affinity(self.main);
        let explicit = POLICY.get().is_some();
        if explicit && current.is_none() {
            return;
        }
        // SAFETY: plain bits.
        let outside = current.is_some_and(|now| unsafe {
            if explicit {
                return !libc::CPU_EQUAL(&set, &now);
            }
            // A core that is not of the placement: somebody else changed the affinity. (Fewer: the cpuset shrank.)
            (0..libc::CPU_SETSIZE as usize).any(|c| libc::CPU_ISSET(c, &now) && !libc::CPU_ISSET(c, &set))
        });
        if !outside && !set_affinity(self.main, &self.own) {
            logf!("home-cores: cannot restore the affinity (errno %d)", crate::sys::errno());
            return;
        }
        self.placed = None;
    }
}

/// A process-local lock serializes image replacement, fork and the transient touch watcher.
pub struct Placements {
    home: Option<Placement>,
    launch: Option<Placement>,
    image: Option<programs::SavedAffinity>,
}

static PLACEMENT: Mutex<Placements> = Mutex::new(Placements { home: None, image: None, launch: None });
/// The process the placement belongs to: a fork inherits the mutex's bytes, but not the watcher.
static OWNER: AtomicU32 = AtomicU32::new(0);

fn placement() -> MutexGuard<'static, Placements> {
    PLACEMENT.lock().unwrap_or_else(|e| e.into_inner())
}

// A launch owns only its main thread. One timed futex releases its placement
// even if dyld makes no further calls. A new exec invalidates the old timer.
const LAUNCH_MS: u32 = 1500;
static LAUNCH_PID: AtomicU32 = AtomicU32::new(0);
static LAUNCH_EPOCH: AtomicU32 = AtomicU32::new(0);
static LAUNCH_END: AtomicU32 = AtomicU32::new(0);

fn launch_left(end: u32, now: u32) -> u32 {
    let n = end.wrapping_sub(now);
    if n <= LAUNCH_MS {
        n
    } else {
        0
    }
}

fn finish_launch(p: &mut Placements) {
    if let Some(mut l) = p.launch.take() {
        l.restore();
    }
    LAUNCH_PID.store(0, Ordering::Release);
    LAUNCH_EPOCH.fetch_add(1, Ordering::AcqRel);
    shm::futex_wake_all(&LAUNCH_EPOCH);
}

extern "C" fn expire_launch(arg: *mut c_void) -> *mut c_void {
    let epoch = arg as usize as u32;
    let left = launch_left(LAUNCH_END.load(Ordering::Acquire), now_ms());
    if left != 0 {
        shm::wait(&LAUNCH_EPOCH, epoch, i64::from(left) * 1_000_000, None);
    }
    let mut p = placement();
    if LAUNCH_EPOCH.load(Ordering::Acquire) == epoch {
        finish_launch(&mut p);
    }
    core::ptr::null_mut()
}

pub(crate) fn begin_launch() {
    let Some(Some(fast)) = FAST.get() else { return };
    // Program-specific affinity always wins. A live SpringBoard watcher
    // also keeps ownership across an exec in that process.
    // SAFETY: getpid and gettid have no preconditions.
    let (pid, tid) = unsafe { (libc::getpid(), libc::gettid()) };
    if pid != tid
        || POLICY.get().is_some()
        || OWNER.load(Ordering::Acquire) == pid as u32
        || LAUNCH_PID.load(Ordering::Acquire) != 0
    {
        return;
    }
    let Some(own) = affinity(tid) else { return };
    if choose(fast, &own).is_none() {
        return;
    }
    let mut p = placement();
    let epoch = LAUNCH_EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    LAUNCH_END.store(now_ms().wrapping_add(LAUNCH_MS), Ordering::Release);
    let mut thread = 0;
    // No active placement yet. The timer inherits the full allowed mask.
    if crate::signals::create_host_thread(&mut thread, core::ptr::null(), expire_launch, epoch as usize as *mut c_void)
        != 0
    {
        return;
    }
    // SAFETY: pthread_create returned a joinable helper.
    unsafe {
        libc::pthread_detach(thread);
    }
    let mut launch = Placement { main: tid, own, placed: None, enabled: true };
    launch.place(fast);
    p.launch = Some(launch);
    LAUNCH_PID.store(pid as u32, Ordering::Release);
}

pub struct CloneGuard {
    held: MutexGuard<'static, Placements>,
    pid: libc::pid_t,
    main: bool,
    /// SpringBoard's main thread was on its faster cores.
    home: bool,
}
impl Drop for CloneGuard {
    fn drop(&mut self) {
        // SAFETY: getpid has no preconditions. A forked child owns no timer.
        if unsafe { libc::getpid() } != self.pid {
            self.held.launch = None;
            LAUNCH_PID.store(0, Ordering::Release);
            return;
        }
        if self.main && self.held.launch.is_some() && launch_left(LAUNCH_END.load(Ordering::Acquire), now_ms()) != 0 {
            if let (Some(launch), Some(Some(fast))) = (self.held.launch.as_mut(), FAST.get()) {
                launch.place(fast);
            }
        }
        if self.home {
            if let (Some(home), Some(Some(fast)), Some(r)) = (self.held.home.as_mut(), FAST.get(), request()) {
                if remaining(r.until.load(Ordering::SeqCst), now_ms()) != 0 {
                    home.place(fast);
                }
            }
        }
    }
}

/// A thread or a process inherits its creator's affinity, so the placement ends before one is made, and the watcher
/// stays out until it is.
pub fn before_clone() -> Option<CloneGuard> {
    guard_clone(false)
}

/// Even a fork by a worker must copy the mutex while we hold it, so the child can release
/// its copy. A watcher holding the parent's lock at fork would never release the child's.
pub fn before_fork() -> Option<CloneGuard> {
    guard_clone(true)
}

fn guard_clone(fork: bool) -> Option<CloneGuard> {
    // SAFETY: getpid and gettid have no preconditions.
    let (pid, tid) = unsafe { (libc::getpid(), libc::gettid()) };
    let owner = OWNER.load(Ordering::Acquire) == pid as u32;
    let launching = LAUNCH_PID.load(Ordering::Acquire) == pid as u32;
    let main = (owner || launching) && pid == tid;
    let guard_fork = fork && (owner || request().is_some() || POLICY.get().is_some());
    if !main && !guard_fork {
        return None;
    }
    let mut p = placement();
    let mut home = false;
    if main {
        if let Some(p) = &mut p.home {
            home = p.placed.is_some();
            p.restore();
        }
        if let Some(p) = &mut p.launch {
            p.restore();
        }
    }
    Some(CloneGuard { held: p, pid, main, home })
}

impl Placements {
    /// Finish a touch placement before changing the underlying affinity. Rebuild the watcher's
    /// restore target from the new image, even on an exec that reuses the SpringBoard process.
    fn enter(&mut self, tid: libc::pid_t, owner: bool, selected: bool, policy: Option<&programs::Policy>, path: &[u8]) {
        if owner {
            if let Some(home) = &mut self.home {
                // Without program lists the existing watcher can keep its original restore target.
                if policy.is_none() {
                    home.enabled = selected;
                    if !selected {
                        home.restore();
                    }
                    return;
                }
                home.enabled = false;
                if home.main == tid {
                    home.restore();
                    if home.placed.is_some() {
                        return;
                    }
                }
            }
        }
        // A fork inherits the image placement, but its parent's watcher belongs to another process.
        self.home = None;
        if let Some(policy) = policy {
            programs::apply(&mut self.image, policy.select(path));
        }
        if selected {
            self.home = affinity(tid).map(|own| Placement { main: tid, own, placed: None, enabled: true });
        }
    }
}

/// The process enters a program.
pub fn on_exec(path: &[u8]) {
    if LAUNCH_PID.load(Ordering::Acquire) != 0 {
        finish_launch(&mut placement());
    }
    let policy = POLICY.get();
    let home = request().is_some();
    if !home && policy.is_none() {
        return;
    }
    // SAFETY: getpid and gettid have no preconditions.
    let (pid, tid) = unsafe { (libc::getpid(), libc::gettid()) };
    let owner = OWNER.load(Ordering::Acquire) == pid as u32;
    let selected = home && pid == tid && path == kSpringBoard;
    if !owner && !selected && policy.is_none() {
        return;
    }
    {
        let mut p = placement();
        p.enter(tid, owner, selected, policy, path);
        if owner || p.home.is_none() {
            return;
        }
    }
    // SAFETY: the watcher takes no argument and is never joined.
    let err = unsafe {
        let mut thread: libc::pthread_t = zeroed();
        let err = crate::signals::create_host_thread(&mut thread, core::ptr::null(), watch_main, core::ptr::null_mut());
        if err == 0 {
            libc::pthread_detach(thread);
        }
        err
    };
    if err != 0 {
        logf!("home-cores: cannot start the watcher (error %d)", err);
        return;
    }
    OWNER.store(pid as u32, Ordering::Release);
}

extern "C" fn watch_main(_: *mut c_void) -> *mut c_void {
    if let (Some(r), Some(Some(fast))) = (request(), FAST.get()) {
        loop {
            watch_once(r, fast);
        }
    }
    core::ptr::null_mut()
}

/// The milliseconds a thread has run and has waited for a core (`schedstat`).
fn ran_and_waited(stat: &str) -> Option<(u64, u64)> {
    let mut ns = stat.split_ascii_whitespace().map(|w| w.parse::<u64>());
    Some((ns.next()?.ok()? / 1_000_000, ns.next()?.ok()? / 1_000_000))
}

fn times(tid: libc::pid_t) -> Option<(u64, u64)> {
    ran_and_waited(&std::fs::read_to_string(format!("/proc/self/task/{tid}/schedstat")).ok()?)
}

/// Sleeps until a request, places the thread, and gives its cores back at the end of the request or of its time. A
/// request that is made longer meanwhile keeps the thread where it is.
fn watch_once(r: &Request, fast: &libc::cpu_set_t) {
    let until = &r.until;
    let mut end = until.load(Ordering::SeqCst);
    if end == 0 {
        shm::wait(until, 0, -1, None);
        return;
    }
    let start = now_ms();
    let mut began = None;
    if let Some(p) = placement().home.as_mut() {
        if remaining(end, now_ms()) != 0 && until.load(Ordering::SeqCst) != 0 {
            p.place(fast);
            began = p.placed.and_then(|_| times(p.main));
        }
    }
    while end != 0 {
        let left = remaining(end, now_ms());
        if left != 0 {
            shm::wait(until, end, i64::from(left) * 1_000_000, None);
        } else if until.compare_exchange(end, 0, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
            break;
        }
        end = until.load(Ordering::SeqCst);
    }
    let took = now_ms().wrapping_sub(start);
    let app = r.app.swap(0, Ordering::SeqCst) != 0;
    if let Some(p) = placement().home.as_mut() {
        if let (true, Some(a), Some(b)) = (app, began, app.then(|| times(p.main)).flatten()) {
            logf!(
                "home-cores: app open: %u ms on the faster cores, the main thread ran %llu ms and waited %llu ms for a core",
                took,
                b.0.saturating_sub(a.0),
                b.1.saturating_sub(a.1)
            );
        }
        p.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn set(cpus: &[usize]) -> libc::cpu_set_t {
        // SAFETY: plain bits.
        unsafe {
            let mut s: libc::cpu_set_t = zeroed();
            cpus.iter().for_each(|c| libc::CPU_SET(*c, &mut s));
            s
        }
    }

    pub(super) fn same(a: &libc::cpu_set_t, b: &libc::cpu_set_t) -> bool {
        // SAFETY: plain bits.
        unsafe { libc::CPU_EQUAL(a, b) }
    }

    #[test]
    fn only_the_slowest_cluster_is_left_out() {
        // SM8650: 2 A520, 3 + 2 A720, 1 X4.
        let s24 = [(2265600, vec![0, 1]), (3148800, vec![2, 3, 4]), (2956800, vec![5, 6]), (3302400, vec![7])];
        assert!(fast_of(&s24).is_some_and(|f| same(&f, &set(&[2, 3, 4, 5, 6, 7]))));
        assert!(fast_of(&[(2000000, vec![0, 1, 2, 3]), (2100000, vec![4, 5])]).is_none(), "one speed");
        assert!(fast_of(&[(1800000, vec![0, 1, 2]), (2800000, vec![3])]).is_none(), "one fast core is no choice");
        assert!(fast_of(&[]).is_none());
        assert_eq!(cpu_list("0-2,5 7\n"), [0, 1, 2, 5, 7]);
    }

    #[test]
    fn the_cpuset_limits_the_choice() {
        let fast = set(&[2, 3, 4]);
        assert!(choose(&fast, &set(&[0, 1, 2, 3])).is_some_and(|c| same(&c, &set(&[2, 3]))));
        assert!(choose(&fast, &set(&[0, 1, 2])).is_none(), "one left");
        assert!(choose(&fast, &set(&[2, 3])).is_none(), "nothing to take away");
    }

    #[test]
    fn launch_placement_restores_on_clone_expiry_and_new_image() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let own = affinity(0).unwrap();
        // SAFETY: these operations inspect the mask returned by the host.
        let cpus: Vec<_> = (0..libc::CPU_SETSIZE as usize).filter(|c| unsafe { libc::CPU_ISSET(*c, &own) }).collect();
        if cpus.len() < 3 {
            return;
        }
        let fast = set(&cpus[1..]);
        assert!(FAST.set(Some(fast)).is_ok());
        let mut p = placement();
        p.launch = Some(Placement { main: 0, own, placed: None, enabled: true });
        LAUNCH_PID.store(std::process::id(), Ordering::Release);
        LAUNCH_END.store(now_ms().wrapping_add(LAUNCH_MS), Ordering::Release);
        drop(CloneGuard { held: p, pid: std::process::id() as i32, main: true, home: false });
        assert!(same(&affinity(0).unwrap(), &fast));
        let mut p = placement();
        p.launch.as_mut().unwrap().restore();
        assert!(same(&affinity(0).unwrap(), &own));
        LAUNCH_END.store(now_ms().wrapping_sub(1), Ordering::Release);
        drop(CloneGuard { held: p, pid: std::process::id() as i32, main: true, home: false });
        assert!(same(&affinity(0).unwrap(), &own));
        placement().launch.as_mut().unwrap().place(&fast);
        on_exec(b"/usr/bin/helper");
        assert!(same(&affinity(0).unwrap(), &own));
        assert!(placement().launch.is_none());
    }

    #[test]
    fn launch_deadline_is_bounded_across_clock_wrap() {
        assert_eq!(launch_left(1000, 1000u32.wrapping_sub(LAUNCH_MS)), LAUNCH_MS);
        assert_eq!(launch_left(10, u32::MAX - 9), 20);
        assert_eq!(launch_left(100, 100), 0);
        assert_eq!(launch_left(100, 101), 0);
    }

    #[test]
    fn a_request_is_bounded_across_the_wrap() {
        assert_eq!(remaining(0, 5), 0);
        assert_eq!(remaining(10, u32::MAX - 9), 20);
        assert_eq!(remaining(100, 101), 0);
        assert_eq!(remaining(1000, 100), 900);
        assert_eq!(remaining(100 + kOpenMs, 99), 0);
    }

    #[test]
    fn the_times_of_a_thread() {
        assert_eq!(ran_and_waited("124200000 1500000 77\n"), Some((124, 1)));
        assert_eq!(ran_and_waited(""), None);
        assert_eq!(ran_and_waited("5 x 1"), None);
    }

    #[test]
    fn a_transition_outlives_the_compositors_frames() {
        let r = Request::default();
        let until = || r.until.load(Ordering::SeqCst);
        r.frame(|| panic!("no clock without a request"));
        // A touch alone ends with the next frame.
        r.touch(5000);
        assert_eq!(until(), 5000 + kLimitMs);
        r.frame(|| panic!("nothing holds it"));
        assert_eq!(until(), 0);
        // The finger is up: frames go by, the window ends by its time.
        r.open(kLiftMs, 6000);
        r.frame(|| 6100);
        assert_eq!(until(), 6000 + kLiftMs);
        // The app is spawned inside it, and a later lift or touch does not shorten that.
        r.open(kOpenMs, 6050);
        r.open(kLiftMs, 6100);
        r.touch(6200);
        r.frame(|| 6900);
        assert_eq!(until(), 6050 + kOpenMs);
        r.frame(|| 6050 + kOpenMs);
        assert_eq!(until(), 0);
        // A touch near the end of a window lasts its own time.
        r.open(kLiftMs, 8000);
        r.touch(8000 + kLiftMs - 10);
        assert_eq!(until(), 8000 + kLiftMs - 10 + kLimitMs);
    }

    #[test]
    fn the_watcher_keeps_the_thread_through_a_longer_request() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        // SAFETY: gettid has no precondition.
        let tid = unsafe { libc::gettid() };
        let own = affinity(tid).unwrap();
        // SAFETY: plain bits.
        let cpus: Vec<_> = (0..libc::CPU_SETSIZE as usize).filter(|c| unsafe { libc::CPU_ISSET(*c, &own) }).collect();
        if cpus.len() < 3 {
            return;
        }
        let fast = set(&cpus[1..]);
        placement().home = Some(Placement { main: tid, own, placed: None, enabled: true });
        static R: Request = Request { until: AtomicU32::new(0), hold: AtomicU32::new(0), app: AtomicU32::new(0) };
        R.open(60, now_ms());
        let watcher = std::thread::spawn(move || watch_once(&R, &fast));
        while !same(&affinity(tid).unwrap(), &fast) {
            std::thread::yield_now();
        }
        let long = now_ms();
        R.open(200, long);
        watcher.join().unwrap();
        assert!(now_ms().wrapping_sub(long) >= 199, "given back with the first request");
        assert!(same(&affinity(tid).unwrap(), &own));
        assert_eq!(R.until.load(Ordering::SeqCst), 0);
        placement().home = None;
    }

    #[test]
    fn a_thread_gets_its_cores_back() {
        // SAFETY: gettid has no precondition.
        let tid = unsafe { libc::gettid() };
        let own = affinity(tid).unwrap();
        let cpus: Vec<usize> =
            // SAFETY: plain bits.
            (0..libc::CPU_SETSIZE as usize).filter(|c| unsafe { libc::CPU_ISSET(*c, &own) }).collect();
        if cpus.len() < 3 {
            return;
        }
        let mut p = Placement { main: tid, own, placed: None, enabled: true };
        p.place(&set(&cpus[1..]));
        assert!(same(&affinity(tid).unwrap(), &set(&cpus[1..])));
        p.restore();
        assert!(p.placed.is_none() && same(&affinity(tid).unwrap(), &own));
        // Somebody else's change during the placement stands.
        p.place(&set(&cpus[1..]));
        assert!(set_affinity(tid, &set(&cpus[..1])));
        p.restore();
        assert!(p.placed.is_none() && same(&affinity(tid).unwrap(), &set(&cpus[..1])));
        assert!(set_affinity(tid, &own));
        p.enabled = false;
        p.place(&set(&cpus[1..]));
        assert!(p.placed.is_none() && same(&affinity(tid).unwrap(), &own));
    }
}
