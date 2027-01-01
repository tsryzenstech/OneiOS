// SPDX-License-Identifier: MIT
//! The phone's fingerprint sensor for iOS (`<parent of ikernel-root>/finger.sock`, `ikernel-fingerprint`).
//!
//! The guest opens `/dev/oneios-finger`; `ikernel` lets only SpringBoard and Settings do so, connects here and says
//! first which of the two it is (`S` or `P`). Then one request, a line of text, per connection:
//!
//! | request | who | answers |
//! |---|---|---|
//! | `STATUS` | both | `STATUS <x> <y> <radius> <finger>...`: the sensor's place as shares of the panel (0 0 0: not known) and the numbers of iOS's fingers |
//! | `MATCH`, `MATCH RESET` | SpringBoard | `READY`, `PICTURE <code>` while a finger is read, `MISS` for each one that is none of ours, then `MATCH`, `LOCKOUT`, `STOPPED` or `ERROR why` |
//! | `ENROLL` | Settings | `READY`, `PICTURE <code>` and `LEFT <n>`, then `ENROLLED <fingers>`, `STOPPED` or `ERROR why` |
//! | `REMOVE <finger>`, `REMOVE ALL` | Settings | `OK` or `ERROR why` |
//!
//! The sensor is open only between `READY` and the last answer. Any byte or the end of the connection stops it, a new
//! request stops the one under way, and so does the end of the session ([`FingerServer::stop`]) before One UI starts.
//! Nothing here polls: a request waits for the HAL's events. `RESET` ends the sensor's own lockout; SpringBoard says it
//! only after iOS accepted the passcode. A match is the HAL's word and nothing else (`onehal::fingerprint`), and One
//! UI's fingers are neither seen nor touched (docs/hardware.md 7j).

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use onebridges::hal::fingerprint::{
    self as fp, system_server_running, AuthToken, Event, Fingerprint, Port, Store, Verdict,
};
use xh_core::{loge, logi};

use super::finger_spot::{self, Spot};

/// The longest a lock screen may keep the sensor on.
const MATCH_MOST: Duration = Duration::from_secs(300);
const ENROLL_MOST: Duration = Duration::from_secs(120);
/// What the return to One UI waits for the sensor to be closed. The HAL ends the session itself when this process dies.
const STOP_MOST: Duration = Duration::from_millis(1500);
/// AcquiredInfo.START: the HAL's own word for a finger that came down.
const ACQUIRED_START: i32 = 8;
/// Requests at a time; two programs ask, one request each.
const CLIENTS_MOST: usize = 8;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A sensor whose HAL was found; the tests have their own.
pub trait Opened {
    fn sender(&self) -> Sender<Event>;
    /// Centre and radius on the display, in its pixels.
    fn place(&self) -> Option<(i32, i32, i32)>;
    /// Whether the HAL finds the finger without being told of touches.
    fn finds_finger(&self) -> bool;
    fn session(&mut self) -> Result<Box<dyn Port + '_>, String>;
}

pub trait Sensor: Send + Sync {
    fn open(&self) -> Result<Box<dyn Opened>, String>;
    fn token(&self, challenge: i64) -> Result<AuthToken, String>;
}

struct PhoneSensor;

struct PhoneOpened {
    hal: Fingerprint,
    props: fp::SensorProps,
}

impl Sensor for PhoneSensor {
    fn open(&self) -> Result<Box<dyn Opened>, String> {
        let mut hal = Fingerprint::open(None)?;
        hal.watch_one_ui = false;
        let props = hal.sensors()?.into_iter().next().ok_or("the HAL has no sensor")?;
        Ok(Box::new(PhoneOpened { hal, props }))
    }
    fn token(&self, challenge: i64) -> Result<AuthToken, String> {
        Store::open().token(challenge)
    }
}

impl Opened for PhoneOpened {
    fn sender(&self) -> Sender<Event> {
        self.hal.sender()
    }
    fn place(&self) -> Option<(i32, i32, i32)> {
        self.props.places.first().copied()
    }
    fn finds_finger(&self) -> bool {
        self.props.finds_finger
    }
    fn session(&mut self) -> Result<Box<dyn Port + '_>, String> {
        if system_server_running() {
            return Err("system_server runs: the sensor is One UI's".to_owned());
        }
        Ok(Box::new(self.hal.session(self.props.id)?))
    }
}

/// A session whose HAL is told of the touches on the sensor's place, from the moment it waits for a finger.
struct Touched<'a> {
    port: Box<dyn Port + 'a>,
    spot: Option<Spot>,
    sender: Sender<Event>,
    armed: Option<finger_spot::Armed>,
}

impl Port for Touched<'_> {
    fn send(&mut self, op: fp::Op<'_>) -> Result<(), i32> {
        let waits = matches!(op, fp::Op::Enroll(_) | fp::Op::Authenticate);
        self.port.send(op)?;
        if waits {
            self.armed = self.spot.take().map(|spot| finger_spot::arm(spot, self.sender.clone()));
        }
        Ok(())
    }
    fn wait(&mut self, most: Duration) -> Option<Event> {
        self.port.wait(most)
    }
}

/// The sensor's place as shares of the panel, when it is one.
fn share((x, y, radius): (i32, i32, i32), (width, height): (u32, u32)) -> Option<[f32; 3]> {
    let at = [x as f32 / width as f32, y as f32 / height as f32, radius as f32 / width as f32];
    (at.iter().all(|v| v.is_finite() && *v > 0.0) && at[0] < 1.0 && at[1] < 1.0 && at[2] < 0.5).then_some(at)
}

struct Shared {
    sensor: Box<dyn Sensor>,
    store: Store,
    panel: (u32, u32),
    /// `ikernel-fingerprint-place`, else the HAL's once it was asked
    place: Mutex<Option<(i32, i32, i32)>>,
    /// The request that has the sensor: what stops it.
    running: Mutex<Option<Sender<Event>>>,
    free: Condvar,
    stopped: AtomicBool,
    clients: AtomicUsize,
}

/// The sensor is this request's until it is dropped.
struct Turn<'a>(&'a Shared);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *lock(&self.0.running) = None;
        self.0.free.notify_all();
    }
}

impl Shared {
    /// Stops the request that has the sensor, waits for it to be closed and takes it.
    fn turn(&self, sender: Sender<Event>) -> Result<Turn<'_>, String> {
        let mut running = lock(&self.running);
        if let Some(other) = running.as_ref() {
            let _ = other.send(Event::Stop);
        }
        let until = Instant::now() + Duration::from_secs(10);
        while running.is_some() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the sensor is still in use".to_owned());
            }
            running = self.free.wait_timeout(running, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        if self.stopped.load(Ordering::Acquire) {
            return Err(fp::STOPPED.to_owned());
        }
        *running = Some(sender);
        Ok(Turn(self))
    }

    fn place(&self) -> Option<(i32, i32, i32)> {
        if let Some(place) = *lock(&self.place) {
            return Some(place);
        }
        let place = match self.sensor.open() {
            Ok(opened) => opened.place(),
            Err(why) => {
                loge!("ikernel: finger: {}", why);
                None
            }
        }?;
        share(place, self.panel)?;
        *lock(&self.place) = Some(place);
        Some(place)
    }

    /// Runs `job` with an open session. The client's next byte, its end, a newer request or the end of iOS stops it.
    fn with_session<T>(
        &self,
        client: &UnixStream,
        job: impl FnOnce(&mut dyn Port) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut opened = self.sensor.open()?;
        let sender = opened.sender();
        let _turn = self.turn(sender.clone())?;
        let _in_use = self.store.use_sensor()?;
        let watch = client.try_clone().map_err(|e| e.to_string())?;
        let wake = client.try_clone().map_err(|e| e.to_string())?;
        let stop = sender.clone();
        std::thread::scope(|scope| {
            // Ends with the client's next byte or end, or with the shutdown below.
            scope.spawn(move || {
                let _ = (&watch).read(&mut [0u8; 1]);
                let _ = stop.send(Event::Stop);
            });
            let place = if opened.finds_finger() { None } else { opened.place() };
            let spot = place.map(|(x, y, radius)| Spot { x, y, radius, panel: self.panel });
            let result = opened.session().and_then(|port| {
                say(client, "READY");
                job(&mut Touched { port, spot, sender, armed: None })
            });
            // SAFETY: only the reading half: the answer is still to be written.
            unsafe { libc::shutdown(wake.as_raw_fd(), libc::SHUT_RD) };
            result
        })
    }

    fn matched(&self, client: &UnixStream, reset: bool) -> Result<String, String> {
        let ours = self.store.fingers()?;
        if ours.is_empty() {
            return Err("no finger is enrolled".to_owned());
        }
        let mut misses = 0;
        let verdict = self.with_session(client, |port| {
            if reset {
                fp::reset_lockout(port, |c| self.sensor.token(c))?;
            }
            fp::authenticate(port, &ours, MATCH_MOST, |e| {
                if *e == Event::NoMatch {
                    misses += 1;
                    say(client, "MISS");
                } else {
                    picture(client, e);
                }
            })
        })?;
        logi!("ikernel: finger: {}", verdict_text(&verdict, misses));
        Ok(match verdict {
            Verdict::Match(_) => "MATCH",
            Verdict::Lockout => "LOCKOUT",
            Verdict::NoMatch(_) | Verdict::NoFinger => "STOPPED",
        }
        .to_owned())
    }

    fn enroll(&self, client: &UnixStream) -> Result<String, String> {
        let count = self.with_session(client, |port| {
            self.store.enroll(
                port,
                |c| self.sensor.token(c),
                ENROLL_MOST,
                |e| match e {
                    Event::Progress(_, left) => say(client, &format!("LEFT {left}")),
                    _ => picture(client, e),
                },
            )
        })?;
        logi!("ikernel: finger: enrolled, {} finger(s) for iOS", count);
        Ok(format!("ENROLLED {count}"))
    }

    fn remove(&self, client: &UnixStream, which: Option<i32>) -> Result<String, String> {
        let gone = self.with_session(client, |port| self.store.remove(port, which))?;
        logi!("ikernel: finger: {} removed", gone);
        Ok("OK".to_owned())
    }

    fn status(&self, settings: bool) -> Result<String, String> {
        let ours = self.store.fingers()?;
        // Without a finger the lock screen has no use for the place, and the HAL is left alone.
        let place = if settings || !ours.is_empty() { self.place() } else { None };
        let [x, y, radius] = place.and_then(|p| share(p, self.panel)).unwrap_or_default();
        Ok(ours.iter().fold(format!("STATUS {x:.4} {y:.4} {radius:.4}"), |line, id| format!("{line} {id}")))
    }

    fn serve(&self, client: &UnixStream) {
        let Some((settings, request)) = request(client) else { return };
        let words: Vec<&str> = request.split(' ').collect();
        let answer = match (settings, &words[..]) {
            (_, ["STATUS"]) => self.status(settings),
            (false, ["MATCH"]) => self.matched(client, false),
            (false, ["MATCH", "RESET"]) => self.matched(client, true),
            (true, ["ENROLL"]) => self.enroll(client),
            (true, ["REMOVE", "ALL"]) => self.remove(client, None),
            (true, ["REMOVE", id]) => match id.parse() {
                Ok(id) => self.remove(client, Some(id)),
                Err(_) => Err("not a finger".to_owned()),
            },
            _ => Err("not a request of this program".to_owned()),
        };
        match answer {
            Ok(line) => say(client, &line),
            Err(why) if why == fp::STOPPED => say(client, "STOPPED"),
            Err(why) => {
                loge!("ikernel: finger: {}: {}", words[0].escape_default(), why);
                say(client, &format!("ERROR {why}"));
            }
        }
    }
}

fn verdict_text(verdict: &Verdict, misses: u32) -> String {
    match verdict {
        Verdict::Match(_) => format!("match after {misses} miss(es)"),
        Verdict::Lockout => format!("the sensor locked itself after {misses} miss(es): the passcode is next"),
        Verdict::NoMatch(_) | Verdict::NoFinger => format!("no match in {} s", MATCH_MOST.as_secs()),
    }
}

/// A finger is on the sensor: the circle shows it. Nothing of the picture but the HAL's AcquiredInfo.
fn picture(client: &UnixStream, e: &Event) {
    match e {
        Event::Acquired(what, _) => say(client, &format!("PICTURE {what}")),
        Event::Touch(Some(_)) => say(client, &format!("PICTURE {ACQUIRED_START}")),
        _ => {}
    }
}

/// One line to the guest. One that is gone shows as the end of its connection, which stops the request.
fn say(mut client: &UnixStream, line: &str) {
    let _ = client.write_all(format!("{line}\n").as_bytes());
}

/// `ikernel`'s word on who asks, then the line. None: neither.
fn request(mut client: &UnixStream) -> Option<(bool, String)> {
    let mut who = [0u8; 1];
    client.read_exact(&mut who).ok()?;
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while client.read_exact(&mut byte).is_ok() && byte[0] != b'\n' {
        if line.len() == 64 {
            return None;
        }
        line.push(byte[0]);
    }
    match who[0] {
        b'S' => Some((false, String::from_utf8(line).ok()?)),
        b'P' => Some((true, String::from_utf8(line).ok()?)),
        _ => None,
    }
}

pub struct FingerServer {
    path: String,
    shared: Arc<Shared>,
    stop: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

impl FingerServer {
    /// `place`: `ikernel-fingerprint-place`, in the panel's pixels.
    pub fn start(path: String, panel: (u32, u32), place: Option<(i32, i32, i32)>) -> Option<Self> {
        Self::start_with(path, panel, place, Box::new(PhoneSensor), Store::open())
    }

    fn start_with(
        path: String,
        panel: (u32, u32),
        place: Option<(i32, i32, i32)>,
        sensor: Box<dyn Sensor>,
        store: Store,
    ) -> Option<Self> {
        let _ = std::fs::remove_file(&path);
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                loge!("ikernel: finger: cannot listen on {}: {}", path, e);
                return None;
            }
        };
        // SAFETY: a new eventfd.
        let efd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if efd < 0 {
            return None;
        }
        // SAFETY: fresh descriptor.
        let stop = unsafe { OwnedFd::from_raw_fd(efd) };
        let stop_t = stop.try_clone().ok()?;
        let shared = Arc::new(Shared {
            sensor,
            store,
            panel,
            place: Mutex::new(place),
            running: Mutex::new(None),
            free: Condvar::new(),
            stopped: AtomicBool::new(false),
            clients: AtomicUsize::new(0),
        });
        let shared_t = shared.clone();
        match shared.store.fingers() {
            Ok(ids) => logi!("ikernel: finger: listening on {}, {} finger(s) for iOS", path, ids.len()),
            Err(why) => loge!("ikernel: finger: {}", why),
        }
        let thread = std::thread::Builder::new()
            .name("xh-ik-finger".into())
            .spawn(move || accept_loop(&listener, &stop_t, &shared_t))
            .ok()?;
        Some(Self { path, shared, stop, thread: Some(thread) })
    }

    /// Closes the sensor's session, so that One UI finds it free. A HAL that does not answer is not waited for longer
    /// than [`STOP_MOST`].
    pub fn stop(&mut self) {
        let Some(thread) = self.thread.take() else { return };
        self.shared.stopped.store(true, Ordering::Release);
        let one: u64 = 1;
        // SAFETY: writes 8 bytes to our eventfd.
        unsafe { libc::write(self.stop.as_raw_fd(), (&raw const one).cast(), 8) };
        let _ = thread.join();
        let _ = std::fs::remove_file(&self.path);
        let running = lock(&self.shared.running);
        if let Some(sender) = running.as_ref() {
            let _ = sender.send(Event::Stop);
        }
        let (running, _) =
            self.shared.free.wait_timeout_while(running, STOP_MOST, |r| r.is_some()).unwrap_or_else(|e| e.into_inner());
        if running.is_some() {
            loge!("ikernel: finger: the HAL did not close the session: it ends with this process");
        } else {
            logi!("ikernel: finger: stopped, the sensor is free");
        }
    }
}

impl Drop for FingerServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn accept_loop(listener: &UnixListener, stop: &OwnedFd, shared: &Arc<Shared>) {
    loop {
        let mut fds = [
            libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: valid pollfds; blocks until a client or the stop.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if fds[1].revents != 0 {
            return;
        }
        let Ok((client, _)) = listener.accept() else { return };
        if !super::haptic::same_uid(client.as_raw_fd()) || shared.clients.load(Ordering::Acquire) >= CLIENTS_MOST {
            continue;
        }
        shared.clients.fetch_add(1, Ordering::AcqRel);
        let shared_t = shared.clone();
        let spawned = std::thread::Builder::new().name("xh-ik-finger-rq".into()).spawn(move || {
            shared_t.serve(&client);
            shared_t.clients.fetch_sub(1, Ordering::AcqRel);
        });
        if spawned.is_err() {
            shared.clients.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fp::Op;
    use std::io::{BufRead, BufReader};
    use std::path::PathBuf;
    use std::sync::mpsc::{channel, Receiver};

    /// A sensor with fingers, a script for what follows an enrollment or a match, and a log of its use.
    #[derive(Default)]
    struct State {
        fingers: Vec<i32>,
        script: Vec<Event>,
        log: Vec<String>,
        open: usize,
        finds_finger: bool,
    }
    #[derive(Clone)]
    struct Fake(Arc<Mutex<State>>);
    struct FakeOpened(Fake, Sender<Event>, Receiver<Event>);
    struct FakePort<'a>(&'a FakeOpened);

    impl Sensor for Fake {
        fn open(&self) -> Result<Box<dyn Opened>, String> {
            let (tx, rx) = channel();
            Ok(Box::new(FakeOpened(self.clone(), tx, rx)))
        }
        fn token(&self, challenge: i64) -> Result<AuthToken, String> {
            Ok(AuthToken { challenge, mac: vec![1; 32], ..Default::default() })
        }
    }
    impl Opened for FakeOpened {
        fn sender(&self) -> Sender<Event> {
            self.1.clone()
        }
        fn place(&self) -> Option<(i32, i32, i32)> {
            Some((720, 2496, 144))
        }
        fn finds_finger(&self) -> bool {
            lock(&self.0 .0).finds_finger
        }
        fn session(&mut self) -> Result<Box<dyn Port + '_>, String> {
            let mut s = lock(&self.0 .0);
            assert_eq!(s.open, 0, "two sessions at once");
            s.open += 1;
            Ok(Box::new(FakePort(self)))
        }
    }
    impl Drop for FakePort<'_> {
        fn drop(&mut self) {
            lock(&self.0 .0 .0).open -= 1;
        }
    }
    impl Port for FakePort<'_> {
        fn send(&mut self, op: Op<'_>) -> Result<(), i32> {
            let mut s = lock(&self.0 .0 .0);
            s.log.push(format!("{op:?}").split('(').next().unwrap().to_owned());
            let tell = |e| self.0 .1.send(e).unwrap();
            match op {
                Op::GenerateChallenge => tell(Event::Challenge(7)),
                Op::Enumerate => tell(Event::Fingers(s.fingers.clone())),
                Op::Remove(ids) => {
                    s.fingers.retain(|f| !ids.contains(f));
                    tell(Event::Removed(ids.to_vec()));
                }
                Op::Enroll(_) | Op::Authenticate => {
                    for e in std::mem::take(&mut s.script) {
                        if let Event::Progress(id, 0) = e {
                            s.fingers.push(id);
                        }
                        tell(e);
                    }
                }
                Op::ResetLockout(_) => tell(Event::LockoutCleared),
                Op::Cancel => tell(Event::Error(5, 0)),
                _ => {}
            }
            Ok(())
        }
        fn wait(&mut self, most: Duration) -> Option<Event> {
            self.0 .2.recv_timeout(most).ok()
        }
    }

    struct Bench {
        dir: PathBuf,
        fake: Fake,
        server: FingerServer,
    }

    impl Bench {
        fn new(name: &str, record: &[i32], state: State) -> Bench {
            let dir = std::env::temp_dir().join(format!("oneios-finger-link-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let store = Store::at(dir.join("store"));
            store.set_fingers(record).unwrap();
            let fake = Fake(Arc::new(Mutex::new(state)));
            let path = dir.join("finger.sock").display().to_string();
            let server = FingerServer::start_with(
                path,
                (1440, 3120),
                None,
                Box::new(fake.clone()),
                Store::at(dir.join("store")),
            )
            .unwrap();
            Bench { dir, fake, server }
        }
        fn ask(&self, request: &str) -> BufReader<UnixStream> {
            let mut c = UnixStream::connect(self.dir.join("finger.sock")).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            c.write_all(request.as_bytes()).unwrap();
            BufReader::new(c)
        }
        fn all(&self, request: &str) -> Vec<String> {
            self.ask(request).lines().map_while(Result::ok).collect()
        }
        fn log(&self) -> Vec<String> {
            std::mem::take(&mut lock(&self.fake.0).log)
        }
        /// Until the sensor waits for a finger.
        fn waiting(&self) {
            let until = Instant::now() + Duration::from_secs(10);
            while lock(&self.fake.0).log.last().is_none_or(|l| l != "Authenticate") {
                assert!(Instant::now() < until);
                std::thread::yield_now();
            }
        }
        fn script(&self, script: Vec<Event>) {
            lock(&self.fake.0).script = script;
        }
    }
    impl Drop for Bench {
        fn drop(&mut self) {
            self.server.stop();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn line(r: &mut BufReader<UnixStream>) -> String {
        let mut s = String::new();
        r.read_line(&mut s).unwrap();
        s.trim_end().to_owned()
    }

    fn found(fingers: Vec<i32>, script: Vec<Event>) -> State {
        State { fingers, script, finds_finger: true, ..Default::default() }
    }

    #[test]
    fn a_finger_is_added_matched_and_removed() {
        let b = Bench::new("life", &[], found(vec![], vec![]));
        // The lock screen without a finger: the sensor is not touched at all.
        assert_eq!(b.all("SSTATUS\n"), ["STATUS 0.0000 0.0000 0.0000"]);
        assert_eq!(b.all("SMATCH\n"), ["ERROR no finger is enrolled"]);
        assert!(b.log().is_empty());

        assert_eq!(b.all("PSTATUS\n"), ["STATUS 0.5000 0.8000 0.1000"]);
        b.script(vec![Event::Acquired(1, 0), Event::Progress(41, 1), Event::Progress(41, 0)]);
        assert_eq!(b.all("PENROLL\n"), ["READY", "PICTURE 1", "LEFT 1", "ENROLLED 1"]);
        assert_eq!(b.all("SSTATUS\n"), ["STATUS 0.5000 0.8000 0.1000 41"]);

        b.script(vec![Event::Acquired(8, 0), Event::NoMatch, Event::Acquired(1, 3), Event::Matched(41)]);
        assert_eq!(b.all("SMATCH\n"), ["READY", "PICTURE 8", "MISS", "PICTURE 1", "MATCH"]);
        assert_eq!(b.all("PREMOVE 7\n"), ["READY", "OK"]);
        assert_eq!(b.all("PSTATUS\n"), ["STATUS 0.5000 0.8000 0.1000 41"]);
        assert_eq!(b.all("PREMOVE ALL\n"), ["READY", "OK"]);
        assert_eq!(b.all("PSTATUS\n"), ["STATUS 0.5000 0.8000 0.1000"]);
        assert_eq!(lock(&b.fake.0).open, 0);
    }

    #[test]
    fn each_program_has_its_own_requests() {
        let b = Bench::new("who", &[5], found(vec![5], vec![Event::Matched(5)]));
        for bad in ["SENROLL\n", "SREMOVE ALL\n", "PMATCH\n", "SMATCH 1\n", "S\n"] {
            assert_eq!(b.all(bad), ["ERROR not a request of this program"], "{bad:?}");
        }
        assert!(b.all("XMATCH\n").is_empty());
        assert!(b.all(&format!("S{}\n", "A".repeat(80))).is_empty());
        assert!(b.log().is_empty());
    }

    #[test]
    fn only_the_sensors_word_is_a_match() {
        let b = Bench::new("word", &[5], found(vec![5], vec![Event::Lockout(None), Event::Matched(5)]));
        assert_eq!(b.all("SMATCH\n"), ["READY", "LOCKOUT"]);
        b.log();
        b.script(vec![Event::Matched(5)]);
        assert_eq!(b.all("SMATCH RESET\n"), ["READY", "MATCH"]);
        assert_eq!(b.log(), ["ResetLockout", "Enumerate", "Authenticate"]);
        b.script(vec![Event::Matched(9)]);
        assert!(b.all("SMATCH\n")[1].starts_with("ERROR"));
        b.script(vec![Event::Died, Event::Matched(5)]);
        assert!(b.all("SMATCH\n")[1].starts_with("ERROR"));
        // A finger of One UI on the sensor: nothing is asked of it.
        lock(&b.fake.0).fingers.push(1);
        b.log();
        assert!(b.all("SMATCH\n")[1].contains("left alone"));
        assert_eq!(b.log(), ["Enumerate"]);
    }

    #[test]
    fn the_client_a_newer_request_and_the_end_of_ios_stop_the_sensor() {
        let mut b = Bench::new("stop", &[5], found(vec![5], vec![]));
        // A byte.
        let mut c = b.ask("SMATCH\n");
        assert_eq!(line(&mut c), "READY");
        c.get_mut().write_all(b"x").unwrap();
        assert_eq!(line(&mut c), "STOPPED");
        assert_eq!(b.log().last().unwrap(), "Cancel");
        // The client's death.
        let mut c = b.ask("SMATCH\n");
        assert_eq!(line(&mut c), "READY");
        drop(c);
        // A newer request, which also proves that the last one let go.
        b.log();
        let mut old = b.ask("SMATCH\n");
        assert_eq!(line(&mut old), "READY");
        b.waiting();
        b.script(vec![Event::Matched(5)]);
        assert_eq!(b.all("SMATCH\n"), ["READY", "MATCH"]);
        assert_eq!(line(&mut old), "STOPPED");
        // The return to One UI.
        let mut last = b.ask("SMATCH\n");
        assert_eq!(line(&mut last), "READY");
        b.server.stop();
        assert_eq!(line(&mut last), "STOPPED");
        assert_eq!(lock(&b.fake.0).open, 0);
        assert!(UnixStream::connect(b.dir.join("finger.sock")).is_err());
    }

    #[test]
    fn a_hal_that_wants_the_touches_gets_them() {
        let b = Bench::new("touch", &[5], State { fingers: vec![5], ..Default::default() });
        let mut c = b.ask("SMATCH\n");
        assert_eq!(line(&mut c), "READY");
        while !finger_spot::armed() {
            std::thread::yield_now();
        }
        finger_spot::moved([(0.5, 0.2)].into_iter()); // elsewhere
        finger_spot::moved([(0.5, 0.2), (0.52, 0.81)].into_iter());
        assert_eq!(line(&mut c), "PICTURE 8");
        finger_spot::moved([(0.5, 0.2)].into_iter());
        c.get_mut().write_all(b"x").unwrap();
        assert_eq!(line(&mut c), "STOPPED");
        assert_eq!(b.log(), ["Enumerate", "Authenticate", "PointerDown", "PointerUp", "Cancel"]);
        assert!(!finger_spot::armed());
    }

    #[test]
    fn a_place_off_the_panel_is_none() {
        assert_eq!(share((720, 2496, 144), (1440, 3120)), Some([0.5, 0.8, 0.1]));
        for bad in [(0, 0, 0), (720, 3200, 100), (-1, 5, 5), (720, 100, 900)] {
            assert_eq!(share(bad, (1440, 3120)), None);
        }
        assert_eq!(share((1, 1, 1), (0, 0)), None);
    }
}
