// SPDX-License-Identifier: MIT
//! The vendor's fingerprint HAL (`android.hardware.biometrics.fingerprint.IFingerprint/default`), and the gatekeeper HAL
//! that signs the token an enrollment needs. During an iOS session system_server is gone and the HAL has no session, so
//! this process can hold one.
//!
//! One UI's fingerprints belong to Android's users (0 and, for the other profiles, 10 and up). Ours belong to a user of
//! their own, [`USER`], that no Android has: the HAL keeps one set of templates per user, and a session sees only its
//! user's. That is checked before anything else ([`only_ours`]): a session that lists a finger this program did not
//! enroll is not used at all, and only fingers from our own list are ever removed.
//!
//! No template or picture leaves the sensor's trusted application: this side sees numbers of fingers and yes or no.
//! Method codes and parcels: the frozen AIDL of version 3 (AOSP hardware/interfaces, biometrics/fingerprint/aidl_api,
//! biometrics/common/aidl_api, gatekeeper/aidl_api, security/keymint/aidl_api). [I] until a phone answers.

use super::{aidl, error_text, parcel, Hal, Object, Parcel, Reader};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const FINGERPRINT: &str = "android.hardware.biometrics.fingerprint.IFingerprint";
pub const FINGERPRINT_INSTANCE: &str = "android.hardware.biometrics.fingerprint.IFingerprint/default";
pub const SESSION: &str = "android.hardware.biometrics.fingerprint.ISession";
pub const CALLBACK: &str = "android.hardware.biometrics.fingerprint.ISessionCallback";
pub const CANCELLATION: &str = "android.hardware.biometrics.common.ICancellationSignal";
pub const GATEKEEPER: &str = "android.hardware.gatekeeper.IGatekeeper";
pub const GATEKEEPER_INSTANCE: &str = "android.hardware.gatekeeper.IGatekeeper/default";

/// The Android user our fingers are kept under. Samsung uses 0, 10 and up, 90, 95 and 150; Android's last is 21473.
pub const USER: i32 = 20727;

// IFingerprint
pub const GET_SENSOR_PROPS: u32 = 1;
pub const CREATE_SESSION: u32 = 2; // createSession(int sensorId, int userId, ISessionCallback)
                                   // ISession
pub const GENERATE_CHALLENGE: u32 = 1;
pub const REVOKE_CHALLENGE: u32 = 2;
pub const ENROLL: u32 = 3; // enroll(HardwareAuthToken): ICancellationSignal
pub const AUTHENTICATE: u32 = 4; // authenticate(long operationId): ICancellationSignal
pub const ENUMERATE: u32 = 6;
pub const REMOVE: u32 = 7; // removeEnrollments(int[])
pub const RESET_LOCKOUT: u32 = 10; // resetLockout(HardwareAuthToken)
pub const CLOSE: u32 = 11;
pub const POINTER_DOWN: u32 = 12; // onPointerDown(int pointerId, int x, int y, float minor, float major)
pub const POINTER_UP: u32 = 13; // onPointerUp(int pointerId)
const CANCEL: u32 = 1; // ICancellationSignal.cancel(), one way

// IGatekeeper. Its code 1 is deleteAllUsers(), which would take One UI's screen lock with it, and 2 deleteUser(int):
// neither is ever sent, and neither has a name here.
pub const GK_ENROLL: u32 = 3; // enroll(int uid, byte[] oldHandle, byte[] oldPassword, byte[] password)
pub const GK_VERIFY: u32 = 4; // verify(int uid, long challenge, byte[] handle, byte[] password)

/// A sensor under the display that reads by ultrasound (FingerprintSensorType).
pub const ULTRASONIC: i32 = 2;

fn read<T>(r: &Reader<'_>, value: T) -> Result<T, i32> {
    if r.is_bad() {
        Err(-libc::EPROTO)
    } else {
        Ok(value)
    }
}

/// Past the end of a parcelable, whatever it still holds (what a newer HAL added).
fn finish(r: &mut Reader<'_>, end: usize) -> Result<(), i32> {
    if r.is_bad() || r.position() > end {
        return Err(-libc::EPROTO);
    }
    r.set_position(end);
    Ok(())
}

/// The part of SensorProps this side needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SensorProps {
    pub id: i32,
    pub strength: i32, // 0 convenience, 1 weak, 2 strong
    pub most_fingers: i32,
    pub kind: i32,
    /// Centre and radius on the display, in its pixels.
    pub places: Vec<(i32, i32, i32)>,
    /// It finds the finger by itself; else it waits for the touches of the screen (onPointerDown).
    pub finds_finger: bool,
    pub lights_screen: bool,
}

impl SensorProps {
    pub fn decode_all(r: &mut Reader<'_>) -> Result<Vec<SensorProps>, i32> {
        let n = r.i32();
        if r.is_bad() || !(0..=8).contains(&n) {
            return Err(-libc::EPROTO);
        }
        (0..n).map(|_| SensorProps::decode(r)).collect()
    }

    fn decode(r: &mut Reader<'_>) -> Result<SensorProps, i32> {
        let end = r.parcelable().ok_or(-libc::EPROTO)?;
        let common = r.parcelable().ok_or(-libc::EPROTO)?;
        let mut o = SensorProps { id: r.i32(), strength: r.i32(), most_fingers: r.i32(), ..Default::default() };
        finish(r, common)?; // componentInfo: serial numbers, not read
        o.kind = r.i32();
        let n = r.i32();
        if r.is_bad() || !(-1..=8).contains(&n) {
            return Err(-libc::EPROTO);
        }
        for _ in 0..n {
            let place = r.parcelable().ok_or(-libc::EPROTO)?;
            let _display = r.i32();
            o.places.push((r.i32(), r.i32(), r.i32()));
            finish(r, place)?;
        }
        let _navigation = r.i32();
        let _detect_interaction = r.i32();
        o.finds_finger = r.i32() != 0;
        o.lights_screen = r.i32() != 0;
        finish(r, end)?;
        Ok(o)
    }

    #[cfg(test)]
    fn encode(&self, p: &mut Parcel) {
        p.put_parcelable(|p| {
            p.put_parcelable(|p| {
                p.put_i32(self.id);
                p.put_i32(self.strength);
                p.put_i32(self.most_fingers);
                p.put_i32(1); // one ComponentInfo
                p.put_parcelable(|p| (0..5).for_each(|_| p.put_str("x")));
            });
            p.put_i32(self.kind);
            p.put_i32(self.places.len() as i32);
            for &(x, y, radius) in &self.places {
                p.put_parcelable(|p| {
                    [0, x, y, radius].iter().for_each(|&v| p.put_i32(v));
                    p.put_str(""); // display
                    p.put_i32(0); // CIRCLE
                });
            }
            [0, 1, self.finds_finger as i32, self.lights_screen as i32].iter().for_each(|&v| p.put_i32(v));
            p.put_i32(0); // no touchDetectionParameters
        });
    }
}

/// HardwareAuthToken: the gatekeeper's word, signed with a key only the phone's trusted applications share, that a
/// password was entered for one challenge.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthToken {
    pub challenge: i64,
    pub user_id: i64,
    pub authenticator_id: i64,
    pub kind: i32,
    pub at_ms: i64,
    pub mac: Vec<u8>,
}

impl AuthToken {
    pub fn decode(r: &mut Reader<'_>) -> Result<AuthToken, i32> {
        let end = r.parcelable().ok_or(-libc::EPROTO)?;
        let (challenge, user_id, authenticator_id, kind) = (r.i64(), r.i64(), r.i64(), r.i32());
        let time = r.parcelable().ok_or(-libc::EPROTO)?;
        let at_ms = r.i64();
        finish(r, time)?;
        let mac = r.bytes().ok_or(-libc::EPROTO)?.to_vec();
        finish(r, end)?;
        Ok(AuthToken { challenge, user_id, authenticator_id, kind, at_ms, mac })
    }

    pub fn encode(&self, p: &mut Parcel) {
        p.put_parcelable(|p| {
            p.put_i64(self.challenge);
            p.put_i64(self.user_id);
            p.put_i64(self.authenticator_id);
            p.put_i32(self.kind);
            p.put_parcelable(|p| p.put_i64(self.at_ms));
            p.put_bytes(&self.mac);
        });
    }
}

/// What the HAL tells a session (ISessionCallback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Challenge(i64),
    ChallengeRevoked,
    /// What it thinks of the picture: (AcquiredInfo, the vendor's code).
    Acquired(i32, i32),
    /// (Error, the vendor's code). The operation is over.
    Error(i32, i32),
    /// (the finger's number, pictures still wanted)
    Progress(i32, i32),
    Matched(i32),
    NoMatch,
    /// Too many misses: for so many ms, or (None) until the lockout is reset.
    Lockout(Option<i64>),
    LockoutCleared,
    Fingers(Vec<i32>),
    Removed(Vec<i32>),
    Closed,
    /// The HAL's process died.
    Died,
    /// Android's system_server came back: the sensor is One UI's again.
    OneUi,
    /// Not the HAL's: whoever asked wants no answer any more ([`Fingerprint::sender`]).
    Stop,
    /// Not the HAL's: the screen saw a finger come down on the sensor's place (its pixels), or go (None). For a HAL that
    /// does not find the finger by itself.
    Touch(Option<(i32, i32)>),
    Other(u32),
}

/// A call into our callback object, after its token.
pub fn event(code: u32, r: &mut Reader<'_>) -> Result<Event, i32> {
    let ids = |r: &mut Reader<'_>| r.i32s(64).ok_or(aidl::BAD_TYPE);
    let e = match code {
        1 => Event::Challenge(r.i64()),
        2 => Event::ChallengeRevoked,
        3 => Event::Acquired(r.i32(), r.i32()),
        4 => Event::Error(r.i32(), r.i32()),
        5 => Event::Progress(r.i32(), r.i32()),
        6 => Event::Matched(r.i32()), // its token is for Android's keystore: not read
        7 => Event::NoMatch,
        8 => Event::Lockout(Some(r.i64())),
        9 => Event::Lockout(None),
        10 => Event::LockoutCleared,
        12 => Event::Fingers(ids(r)?),
        13 => Event::Removed(ids(r)?),
        16 => Event::Closed,
        _ => Event::Other(code),
    };
    if r.is_bad() {
        return Err(aidl::BAD_TYPE);
    }
    Ok(e)
}

/// What a session is asked to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op<'a> {
    GenerateChallenge,
    RevokeChallenge(i64),
    Enroll(&'a AuthToken),
    Authenticate,
    /// Ends the enrollment or authentication under way.
    Cancel,
    Enumerate,
    Remove(&'a [i32]),
    ResetLockout(&'a AuthToken),
    PointerDown(i32, i32),
    PointerUp,
    Close,
}

/// A session, or the tests' stand-in for one.
pub trait Port {
    fn send(&mut self, op: Op<'_>) -> Result<(), i32>;
    /// The next event; None when none came in time.
    fn wait(&mut self, most: Duration) -> Option<Event>;
}

const ONE_UI_IS_BACK: &str = "One UI is starting: the sensor is left to it";
/// What an operation ended by [`Event::Stop`] fails with.
pub const STOPPED: &str = "stopped";

/// Whether One UI's framework runs: a process whose first argument is "system_server".
pub fn system_server_running() -> bool {
    let Ok(proc) = std::fs::read_dir("/proc") else { return true };
    proc.flatten().any(|e| {
        std::fs::read(e.path().join("cmdline")).is_ok_and(|c| c.split(|&b| b == 0).next() == Some(b"system_server"))
    })
}

/// How long the HAL may take for what needs no finger.
const PROMPT: Duration = Duration::from_secs(5);

fn asked(rc: i32) -> String {
    error_text(rc)
}

/// Sends `op` and waits for the event `pick` takes. Events in between (a lockout cleared, a picture) are passed over.
fn ask<T>(port: &mut dyn Port, op: Op<'_>, what: &str, pick: impl Fn(&Event) -> Option<T>) -> Result<T, String> {
    port.send(op).map_err(|rc| format!("{what}: {}", asked(rc)))?;
    let until = Instant::now() + PROMPT;
    loop {
        match port.wait(until.saturating_duration_since(Instant::now())) {
            None => return Err(format!("{what}: no answer in {} s", PROMPT.as_secs())),
            Some(Event::Died) => return Err(format!("{what}: the HAL's process died")),
            Some(Event::OneUi) => return Err(ONE_UI_IS_BACK.to_owned()),
            Some(Event::Stop) => return Err(STOPPED.to_owned()),
            Some(Event::Error(e, v)) => return Err(format!("{what}: error {e} (vendor {v})")),
            Some(e) => {
                if let Some(v) = pick(&e) {
                    return Ok(v);
                }
            }
        }
    }
}

/// The gate before any other use of a session: every finger it lists is one of `ours`. Ok: those still there.
/// A HAL that ignored our user would list One UI's here; then nothing is enrolled, matched or removed.
pub fn only_ours(port: &mut dyn Port, ours: &[i32]) -> Result<Vec<i32>, String> {
    let there = ask(port, Op::Enumerate, "listing the fingers", |e| match e {
        Event::Fingers(ids) => Some(ids.clone()),
        _ => None,
    })?;
    let foreign = there.iter().filter(|id| !ours.contains(id)).count();
    if foreign != 0 {
        return Err(format!(
            "the sensor lists {foreign} finger(s) this program did not enroll: this HAL does not keep our user apart, \
             so it is left alone"
        ));
    }
    Ok(there)
}

/// Ends the enrollment or authentication under way, and waits for the HAL to say so (it answers a cancel with an error):
/// else that late error would be taken for the answer to the next question.
fn cancel(port: &mut dyn Port) {
    if port.send(Op::Cancel).is_err() {
        return;
    }
    let until = Instant::now() + Duration::from_secs(1);
    while !matches!(
        port.wait(until.saturating_duration_since(Instant::now())),
        None | Some(Event::Error(..) | Event::Died | Event::OneUi)
    ) {}
}

/// Tells the HAL of a finger on the screen; one that finds the finger itself is never told ([`Event::Touch`]).
fn touched(port: &mut dyn Port, at: Option<(i32, i32)>) {
    let _ = port.send(at.map_or(Op::PointerUp, |(x, y)| Op::PointerDown(x, y)));
}

/// Enrolls one more finger: its number. `token` turns the HAL's challenge into the gatekeeper's token; `progress` is
/// told the pictures still wanted. A cancelled or failed enrollment keeps nothing (the HAL's contract).
pub fn enroll(
    port: &mut dyn Port,
    ours: &[i32],
    token: impl FnOnce(i64) -> Result<AuthToken, String>,
    most: Duration,
    mut progress: impl FnMut(&Event),
) -> Result<i32, String> {
    let there = only_ours(port, ours)?;
    let challenge = ask(port, Op::GenerateChallenge, "asking for a challenge", |e| match e {
        Event::Challenge(c) => Some(*c),
        _ => None,
    })?;
    let done = (|| {
        let token = token(challenge)?;
        if token.challenge != challenge || token.mac.is_empty() {
            return Err("the gatekeeper's token is not for this challenge".to_owned());
        }
        port.send(Op::Enroll(&token)).map_err(|rc| format!("starting the enrollment: {}", asked(rc)))?;
        let until = Instant::now() + most;
        loop {
            match port.wait(until.saturating_duration_since(Instant::now())) {
                None => {
                    cancel(port);
                    return Err(format!("the enrollment was not finished in {} s", most.as_secs()));
                }
                Some(Event::Died) => return Err("the HAL's process died".to_owned()),
                Some(Event::OneUi) => return Err(ONE_UI_IS_BACK.to_owned()),
                Some(Event::Stop) => {
                    cancel(port);
                    return Err(STOPPED.to_owned());
                }
                Some(e @ Event::Touch(at)) => {
                    touched(port, at);
                    progress(&e);
                }
                Some(Event::Error(e, v)) => return Err(format!("the enrollment ended: error {e} (vendor {v})")),
                Some(Event::Progress(id, 0)) if id != 0 && !there.contains(&id) => return Ok(id),
                Some(Event::Progress(_, 0)) => {
                    return Err("the HAL gave the new finger no number of its own".to_owned())
                }
                Some(e) => progress(&e),
            }
        }
    })();
    // The challenge is of no more use, however it ended.
    let _ = port.send(Op::RevokeChallenge(challenge));
    done
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Match(i32),
    /// A finger, but none of ours (this many tries).
    NoMatch(u32),
    NoFinger,
    /// Too many misses: only the passcode, for now.
    Lockout,
}

/// Waits for a finger of `ours`. A finger the list does not have, an error, a lockout and a dead HAL never match.
pub fn authenticate(
    port: &mut dyn Port,
    ours: &[i32],
    most: Duration,
    mut progress: impl FnMut(&Event),
) -> Result<Verdict, String> {
    if ours.is_empty() || only_ours(port, ours)?.is_empty() {
        return Err("no finger is enrolled".to_owned());
    }
    port.send(Op::Authenticate).map_err(|rc| format!("starting: {}", asked(rc)))?;
    let until = Instant::now() + most;
    let mut misses = 0;
    loop {
        match port.wait(until.saturating_duration_since(Instant::now())) {
            None => {
                cancel(port);
                return Ok(if misses > 0 { Verdict::NoMatch(misses) } else { Verdict::NoFinger });
            }
            Some(Event::Matched(id)) if ours.contains(&id) => return Ok(Verdict::Match(id)),
            Some(Event::Matched(_)) => return Err("the HAL matched a finger that is not ours: ignored".to_owned()),
            Some(Event::Lockout(_)) => return Ok(Verdict::Lockout),
            Some(Event::Died) => return Err("the HAL's process died".to_owned()),
            Some(Event::OneUi) => return Err(ONE_UI_IS_BACK.to_owned()),
            Some(Event::Stop) => {
                cancel(port);
                return Err(STOPPED.to_owned());
            }
            Some(e @ Event::Touch(at)) => {
                touched(port, at);
                progress(&e);
            }
            Some(Event::Error(e, v)) => return Err(format!("the sensor stopped: error {e} (vendor {v})")),
            Some(e) => {
                misses += u32::from(e == Event::NoMatch);
                progress(&e);
            }
        }
    }
}

/// Removes our fingers, and only those.
pub fn remove_ours(port: &mut dyn Port, ours: &[i32]) -> Result<Vec<i32>, String> {
    remove(port, ours, ours)
}

/// Removes those of our fingers that `which` names: the ones that were there.
pub fn remove(port: &mut dyn Port, ours: &[i32], which: &[i32]) -> Result<Vec<i32>, String> {
    let mut left = only_ours(port, ours)?;
    left.retain(|id| which.contains(id));
    let gone = left.clone();
    if left.is_empty() {
        return Ok(gone);
    }
    let ids = left.clone();
    port.send(Op::Remove(&ids)).map_err(|rc| format!("removing: {}", asked(rc)))?;
    let until = Instant::now() + PROMPT;
    while !left.is_empty() {
        match port.wait(until.saturating_duration_since(Instant::now())) {
            Some(Event::Removed(ids)) => left.retain(|id| !ids.contains(id)),
            Some(Event::Error(e, v)) => return Err(format!("removing: error {e} (vendor {v})")),
            Some(Event::Died) | None => return Err("removing: no answer".to_owned()),
            Some(Event::OneUi) => return Err(ONE_UI_IS_BACK.to_owned()),
            Some(Event::Stop) => return Err(STOPPED.to_owned()),
            Some(_) => {}
        }
    }
    Ok(gone)
}

/// Lets a sensor that locked itself after too many misses match again. `token`: the gatekeeper's, for challenge 0 as
/// Android's own reset. Only for a user who just entered the passcode: the sensor's lockout is what bounds the guesses.
pub fn reset_lockout(port: &mut dyn Port, token: impl FnOnce(i64) -> Result<AuthToken, String>) -> Result<(), String> {
    let token = token(0)?;
    if token.challenge != 0 || token.mac.is_empty() {
        return Err("the gatekeeper's token is not for this reset".to_owned());
    }
    ask(port, Op::ResetLockout(&token), "ending the lockout", |e| (*e == Event::LockoutCleared).then_some(()))
}

/// The HAL, its service found.
pub struct Fingerprint {
    hal: Hal,
    events: Receiver<Event>,
    sender: Sender<Event>,
    /// Look for One UI every second of a wait. Off in xnuhost, which itself ends the session before One UI starts.
    pub watch_one_ui: bool,
}

/// Our callback's id on the connection, and the cookie of the HAL's death.
const OBJ_CALLBACK: u64 = 1;

fn incoming(events: &Mutex<Sender<Event>>, object: u64, code: u32, r: &mut Reader<'_>) -> Result<Parcel, i32> {
    if object != OBJ_CALLBACK {
        return Err(aidl::UNKNOWN_TRANSACTION);
    }
    if let Some(answer) = aidl::standard(code, CALLBACK, 3, "") {
        return Ok(answer);
    }
    if !r.token(CALLBACK) {
        return Err(aidl::BAD_TYPE);
    }
    let event = event(code, r)?;
    let _ = events.lock().unwrap_or_else(|e| e.into_inner()).send(event);
    let mut reply = Parcel::new();
    reply.put_ok();
    Ok(reply)
}

impl Fingerprint {
    /// Looks it up. Nothing is asked of the sensor yet.
    pub fn open(device: Option<&str>) -> Result<Fingerprint, String> {
        let (tx, events) = std::sync::mpsc::channel();
        let died = Mutex::new(tx.clone());
        let sender = tx.clone();
        let tx = Mutex::new(tx);
        let death = Box::new(move |_| {
            let _ = died.lock().unwrap_or_else(|e| e.into_inner()).send(Event::Died);
        });
        let calls = Box::new(move |o: u64, code: u32, _: bool, r: &mut Reader<'_>| incoming(&tx, o, code, r));
        let hal = Hal::open_serving(device, FINGERPRINT_INSTANCE, FINGERPRINT, Some(calls), Some(death))?;
        Ok(Fingerprint { hal, events, sender, watch_one_ui: true })
    }

    pub fn version(&self) -> i32 {
        self.hal.version()
    }

    /// Puts [`Event::Stop`] and [`Event::Touch`] among the HAL's events, from any thread.
    pub fn sender(&self) -> Sender<Event> {
        self.sender.clone()
    }

    pub fn sensors(&self) -> Result<Vec<SensorProps>, String> {
        self.hal.call(GET_SENSOR_PROPS, &parcel(FINGERPRINT), SensorProps::decode_all).map_err(error_text)
    }

    /// A session of [`USER`]. Only while Android's own fingerprint service is not running: the HAL has one session.
    pub fn session(&mut self, sensor: i32) -> Result<Session<'_>, String> {
        let _ = self.hal.conn.watch(self.hal.handle, OBJ_CALLBACK);
        let mut p = parcel(FINGERPRINT);
        p.put_i32(sensor);
        p.put_i32(USER);
        p.put_local(OBJ_CALLBACK);
        let handle = self
            .hal
            .call(CREATE_SESSION, &p, |r| aidl::take_handle(&self.hal.conn, r))
            .map_err(|rc| format!("the HAL made no session for user {USER} ({})", error_text(rc)))?;
        Ok(Session { hal: self, handle, cancel: None, closed: false })
    }
}

/// The HAL's session. Dropped: what runs is cancelled and the session closed, so that One UI finds the sensor free.
/// If this process is killed instead, the HAL sees its callback die and ends the session itself.
pub struct Session<'a> {
    hal: &'a Fingerprint,
    handle: u32,
    cancel: Option<u32>,
    closed: bool,
}

impl Session<'_> {
    fn call(&self, code: u32, p: &Parcel) -> Result<(), i32> {
        self.hal.hal.conn.call_void(self.handle, code, p).map_err(|e| e.rc)
    }

    /// A call whose answer is what cancels it.
    fn start(&mut self, code: u32, p: &Parcel) -> Result<(), i32> {
        self.forget_cancel();
        let conn = &self.hal.hal.conn;
        self.cancel = conn
            .call(self.handle, code, p, |r| match r.binder() {
                Object::Handle(h) => conn.acquire(h).map(|()| Some(h)),
                _ if r.is_bad() => Err(-libc::EPROTO),
                _ => Ok(None),
            })
            .map_err(|e| e.rc)?;
        Ok(())
    }

    fn forget_cancel(&mut self) {
        if let Some(h) = self.cancel.take() {
            self.hal.hal.conn.release(h);
        }
    }
}

impl Port for Session<'_> {
    fn send(&mut self, op: Op<'_>) -> Result<(), i32> {
        let mut p = parcel(SESSION);
        match op {
            Op::GenerateChallenge => self.call(GENERATE_CHALLENGE, &p),
            Op::RevokeChallenge(c) => {
                p.put_i64(c);
                self.call(REVOKE_CHALLENGE, &p)
            }
            Op::Enroll(token) => {
                token.encode(&mut p);
                self.start(ENROLL, &p)
            }
            Op::Authenticate => {
                p.put_i64(0); // operationId: no keystore operation
                self.start(AUTHENTICATE, &p)
            }
            Op::Cancel => {
                let sent = match self.cancel {
                    Some(h) => self.hal.hal.conn.oneway(h, CANCEL, &parcel(CANCELLATION)),
                    None => Ok(()),
                };
                self.forget_cancel();
                sent
            }
            Op::Enumerate => self.call(ENUMERATE, &p),
            Op::Remove(ids) => {
                p.put_i32(ids.len() as i32);
                ids.iter().for_each(|&id| p.put_i32(id));
                self.call(REMOVE, &p)
            }
            Op::ResetLockout(token) => {
                token.encode(&mut p);
                self.call(RESET_LOCKOUT, &p)
            }
            Op::PointerDown(x, y) => {
                [0, x, y].iter().for_each(|&v| p.put_i32(v));
                p.put_f32(0.0);
                p.put_f32(0.0);
                self.call(POINTER_DOWN, &p)
            }
            Op::PointerUp => {
                p.put_i32(0);
                self.call(POINTER_UP, &p)
            }
            Op::Close => {
                self.closed = true;
                self.call(CLOSE, &p)
            }
        }
    }

    /// Looks for One UI every second of a wait: the HAL has one session, and a return to Android must find it free.
    /// system_server needs longer than that from its start to its first session.
    fn wait(&mut self, most: Duration) -> Option<Event> {
        if !self.hal.watch_one_ui {
            return match self.hal.events.recv_timeout(most) {
                Ok(e) => Some(e),
                Err(RecvTimeoutError::Disconnected) => Some(Event::Died),
                Err(RecvTimeoutError::Timeout) => None,
            };
        }
        let until = Instant::now() + most;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.hal.events.recv_timeout(left.min(Duration::from_secs(1))) {
                Ok(e) => return Some(e),
                Err(RecvTimeoutError::Disconnected) => return Some(Event::Died),
                Err(RecvTimeoutError::Timeout) if system_server_running() => return Some(Event::OneUi),
                Err(RecvTimeoutError::Timeout) if left <= Duration::from_secs(1) => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        let _ = self.send(Op::Cancel);
        if !self.closed {
            let _ = ask(self, Op::Close, "closing", |e| (*e == Event::Closed).then_some(()));
        }
        self.hal.hal.conn.release(self.handle);
    }
}

/// The gatekeeper HAL, for [`USER`] only.
pub struct Gatekeeper {
    hal: Hal,
}

fn gk_status(status: i32, timeout_ms: i32) -> Result<(), String> {
    match status {
        0 | 1 => Ok(()), // 1: works, and wants to be enrolled again
        -2 => Err(format!("the gatekeeper asks to wait {timeout_ms} ms")),
        other => Err(format!("the gatekeeper refused (status {other})")),
    }
}

/// GatekeeperEnrollResponse: the handle, which only this phone's trusted application can read.
pub fn decode_enrolled(r: &mut Reader<'_>) -> Result<Result<Vec<u8>, String>, i32> {
    let end = r.parcelable().ok_or(-libc::EPROTO)?;
    let (status, timeout, _sid) = (r.i32(), r.i32(), r.i64());
    let handle = r.bytes().ok_or(-libc::EPROTO)?.to_vec();
    finish(r, end)?;
    read(
        r,
        gk_status(status, timeout).and_then(|()| if handle.is_empty() { Err("no handle".into()) } else { Ok(handle) }),
    )
}

/// GatekeeperVerifyResponse. The token is null in a refusal.
pub fn decode_verified(r: &mut Reader<'_>) -> Result<Result<AuthToken, String>, i32> {
    let end = r.parcelable().ok_or(-libc::EPROTO)?;
    let (status, timeout) = (r.i32(), r.i32());
    if let Err(why) = gk_status(status, timeout) {
        finish(r, end)?;
        return Ok(Err(why));
    }
    let token = AuthToken::decode(r)?;
    finish(r, end)?;
    Ok(Ok(token))
}

impl Gatekeeper {
    pub fn open(device: Option<&str>) -> Result<Gatekeeper, String> {
        Hal::open(device, GATEKEEPER_INSTANCE, GATEKEEPER).map(|hal| Gatekeeper { hal })
    }

    /// Gives [`USER`] a password: its handle, to keep.
    pub fn enroll(&self, password: &[u8]) -> Result<Vec<u8>, String> {
        let mut p = parcel(GATEKEEPER);
        p.put_i32(USER);
        p.put_bytes(&[]);
        p.put_bytes(&[]);
        p.put_bytes(password);
        let answer = self.hal.call(GK_ENROLL, &p, decode_enrolled);
        p.wipe();
        answer.map_err(|rc| format!("gatekeeper: {}", error_text(rc)))?
    }

    /// The token that says the password was entered for `challenge`.
    pub fn token(&self, challenge: i64, handle: &[u8], password: &[u8]) -> Result<AuthToken, String> {
        let mut p = parcel(GATEKEEPER);
        p.put_i32(USER);
        p.put_i64(challenge);
        p.put_bytes(handle);
        p.put_bytes(password);
        let answer = self.hal.call(GK_VERIFY, &p, decode_verified);
        p.wipe();
        answer.map_err(|rc| format!("gatekeeper: {}", error_text(rc)))?
    }
}

/// Our fingers' record, for `fingerctl` and xnuhost: the numbers of our fingers, and the password of our own gatekeeper
/// user, which is good for enrolling under that user and nothing else. Root's only.
pub struct Store(PathBuf);

/// Held while the sensor is used: the HAL has one session, and a second one would end the first.
pub struct InUse(#[allow(dead_code)] fs::File);

impl Store {
    /// ONEIOS_FINGER_DIR, else /data/local/tmp/oneios/config/fingerprint.
    pub fn open() -> Store {
        let dir = std::env::var_os("ONEIOS_FINGER_DIR");
        Store(dir.map_or_else(|| "/data/local/tmp/oneios/config/fingerprint".into(), PathBuf::from))
    }

    pub fn at(dir: PathBuf) -> Store {
        Store(dir)
    }

    fn make_dir(&self) -> std::io::Result<()> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.0)
    }

    /// Err when another process uses the sensor.
    pub fn use_sensor(&self) -> Result<InUse, String> {
        let open = || {
            self.make_dir()?;
            fs::OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(self.0.join("lock"))
        };
        let file = open().map_err(|e: std::io::Error| format!("{}: {e}", self.0.join("lock").display()))?;
        // SAFETY: flock on our open file; it goes with the descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("the sensor is in use (iOS's lock screen or another fingerctl)".to_owned());
        }
        Ok(InUse(file))
    }

    fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        match fs::read(self.0.join(name)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            other => other.map_err(|e| format!("{name}: {e}")),
        }
    }

    /// Whole or not at all.
    fn write(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let write = || {
            self.make_dir()?;
            let new = self.0.join(format!("{name}.new"));
            let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
            f.write_all(data)?;
            f.sync_all()?;
            fs::rename(new, self.0.join(name))
        };
        write().map_err(|e: std::io::Error| format!("{}: {e}", self.0.join(name).display()))
    }

    pub fn fingers(&self) -> Result<Vec<i32>, String> {
        let text = String::from_utf8(self.read("fingers")?).map_err(|_| "fingers: not text".to_owned())?;
        text.lines().map(|l| l.parse().map_err(|_| "fingers: a line is not a number".to_owned())).collect()
    }

    pub fn set_fingers(&self, ids: &[i32]) -> Result<(), String> {
        self.write("fingers", ids.iter().map(|id| format!("{id}\n")).collect::<String>().as_bytes())
    }

    /// Our gatekeeper user's password and handle, made at the first enrollment: 32 bytes, then the handle.
    fn secret(&self, gk: &Gatekeeper) -> Result<Vec<u8>, String> {
        let kept = self.read("gatekeeper")?;
        if kept.len() > 32 {
            return Ok(kept);
        }
        let mut new = vec![0; 32];
        fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut new)).map_err(|e| format!("urandom: {e}"))?;
        let handle = gk.enroll(&new)?;
        new.extend(handle);
        self.write("gatekeeper", &new)?;
        Ok(new)
    }

    /// The gatekeeper's token for `challenge`, under our own user.
    pub fn token(&self, challenge: i64) -> Result<AuthToken, String> {
        let gk = Gatekeeper::open(None)?;
        let secret = self.secret(&gk)?;
        let (password, handle) = secret.split_at(32);
        gk.token(challenge, handle, password)
    }

    /// [`enroll`], the record kept with it: how many fingers of ours there are then.
    pub fn enroll(
        &self,
        port: &mut dyn Port,
        token: impl FnOnce(i64) -> Result<AuthToken, String>,
        most: Duration,
        mut progress: impl FnMut(&Event),
    ) -> Result<usize, String> {
        let ours = self.fingers()?;
        // The number is kept from the first picture on: a finger the sensor has and the record does not would look like
        // One UI's.
        let mut kept = Ok(());
        let id = enroll(port, &ours, token, most, |e| {
            progress(e);
            if let Event::Progress(id, _) = e {
                if *id != 0 && !ours.contains(id) && kept.is_ok() {
                    kept = self.set_fingers(&[&ours[..], &[*id]].concat());
                }
            }
        });
        match id {
            Ok(id) => {
                self.set_fingers(&[&ours[..], &[id]].concat())?;
                Ok(ours.len() + 1)
            }
            Err(why) => {
                // A failed enrollment keeps nothing, so its number goes again. One the sensor kept all the same stays on
                // the record, as does any when the sensor can no longer be asked.
                let record = self.fingers()?;
                if record != ours && why != ONE_UI_IS_BACK {
                    if let Ok(there) = only_ours(port, &record) {
                        self.set_fingers(
                            &record
                                .into_iter()
                                .filter(|id| ours.contains(id) || there.contains(id))
                                .collect::<Vec<_>>(),
                        )?;
                    }
                }
                Err(why)
            }
        }
    }

    /// Removes one of our fingers (None: all), from the sensor and then from the record: how many went.
    pub fn remove(&self, port: &mut dyn Port, which: Option<i32>) -> Result<usize, String> {
        let ours = self.fingers()?;
        let which = which.map_or_else(|| ours.clone(), |id| vec![id]);
        let gone = remove(port, &ours, &which)?;
        self.set_fingers(&ours.into_iter().filter(|id| !which.contains(id)).collect::<Vec<_>>())?;
        Ok(gone.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A sensor with these fingers; `script` is what follows an enrollment or authentication.
    #[derive(Default)]
    struct Fake {
        fingers: Vec<i32>,
        script: Vec<Event>,
        queue: VecDeque<Event>,
        log: Vec<String>,
        /// The finger a cancelled enrollment leaves on this sensor.
        keeps: Option<i32>,
    }

    impl Port for Fake {
        fn send(&mut self, op: Op<'_>) -> Result<(), i32> {
            self.log.push(match op {
                Op::Enroll(t) => format!("enroll {}", t.challenge),
                other => format!("{other:?}"),
            });
            match op {
                Op::GenerateChallenge => self.queue.push_back(Event::Challenge(77)),
                Op::Enumerate => self.queue.push_back(Event::Fingers(self.fingers.clone())),
                Op::Remove(ids) => {
                    self.fingers.retain(|f| !ids.contains(f));
                    ids.iter().for_each(|&id| self.queue.push_back(Event::Removed(vec![id])));
                }
                Op::Enroll(_) | Op::Authenticate => self.queue.extend(self.script.drain(..)),
                Op::Cancel => self.fingers.extend(self.keeps.take()),
                _ => {}
            }
            Ok(())
        }
        fn wait(&mut self, _: Duration) -> Option<Event> {
            self.queue.pop_front()
        }
    }

    const SOON: Duration = Duration::from_secs(1);
    fn token(challenge: i64) -> Result<AuthToken, String> {
        Ok(AuthToken { challenge, mac: vec![1; 32], ..Default::default() })
    }

    #[test]
    fn a_finger_of_one_ui_stops_everything() {
        let mut f = Fake { fingers: vec![5, 9], script: vec![Event::Matched(9)], ..Default::default() };
        assert!(enroll(&mut f, &[5], token, SOON, |_| {}).unwrap_err().contains("left alone"));
        assert!(authenticate(&mut f, &[5], SOON, |_| {}).unwrap_err().contains("left alone"));
        assert!(remove_ours(&mut f, &[5]).unwrap_err().contains("left alone"));
        assert_eq!(f.log, ["Enumerate"; 3]);
        assert_eq!(f.fingers, [5, 9]);
    }

    #[test]
    fn an_enrollment_ends_with_a_new_number_and_revokes_its_challenge() {
        let script = vec![Event::Acquired(1, 0), Event::Progress(8, 1), Event::Progress(8, 0)];
        let mut f = Fake { fingers: vec![5], script, ..Default::default() };
        let mut seen = 0;
        assert_eq!(enroll(&mut f, &[5], token, SOON, |_| seen += 1), Ok(8));
        assert_eq!(seen, 2);
        assert_eq!(f.log, ["Enumerate", "GenerateChallenge", "enroll 77", "RevokeChallenge(77)"]);
        // A token for another challenge is not sent; a finger with an old number is not taken; time runs out.
        let mut f = Fake::default();
        assert!(enroll(&mut f, &[], |c| token(c + 1), SOON, |_| {}).is_err());
        assert!(!f.log.iter().any(|l| l.starts_with("enroll")));
        let mut f = Fake { fingers: vec![5], script: vec![Event::Progress(5, 0)], ..Default::default() };
        assert!(enroll(&mut f, &[5], token, SOON, |_| {}).is_err());
        let mut f = Fake { script: vec![Event::OneUi, Event::Progress(8, 0)], ..Default::default() };
        assert!(enroll(&mut f, &[], token, SOON, |_| {}).unwrap_err().contains("One UI"));
        let mut f = Fake::default();
        assert!(enroll(&mut f, &[], token, SOON, |_| {}).unwrap_err().contains("not finished"));
        assert_eq!(f.log[3..], ["Cancel", "RevokeChallenge(77)"]);
    }

    #[test]
    fn only_our_finger_matches_and_everything_else_fails_closed() {
        let run = |script: Vec<Event>| {
            let mut f = Fake { fingers: vec![5], script, ..Default::default() };
            authenticate(&mut f, &[5, 6], SOON, |_| {})
        };
        assert_eq!(run(vec![Event::NoMatch, Event::Matched(5)]), Ok(Verdict::Match(5)));
        assert_eq!(run(vec![Event::NoMatch, Event::NoMatch]), Ok(Verdict::NoMatch(2)));
        assert_eq!(run(vec![]), Ok(Verdict::NoFinger));
        assert_eq!(run(vec![Event::Lockout(Some(30_000)), Event::Matched(5)]), Ok(Verdict::Lockout));
        assert_eq!(run(vec![Event::Lockout(None)]), Ok(Verdict::Lockout));
        for bad in [Event::Matched(0), Event::Matched(9), Event::Died, Event::OneUi, Event::Error(1, 0)] {
            assert!(run(vec![bad, Event::Matched(5)]).is_err());
        }
        assert!(authenticate(&mut Fake::default(), &[], SOON, |_| {}).is_err());
        assert!(authenticate(&mut Fake::default(), &[5], SOON, |_| {}).is_err());
        // ours, but gone from the sensor
    }

    #[test]
    fn removing_takes_only_what_is_there_and_ours() {
        let mut f = Fake { fingers: vec![5], ..Default::default() };
        assert_eq!(remove_ours(&mut f, &[5, 6]), Ok(vec![5]));
        assert_eq!(f.log, ["Enumerate", "Remove([5])"]);
        assert_eq!(remove_ours(&mut f, &[5]), Ok(vec![]));
    }

    #[test]
    fn a_stop_cancels_and_never_matches() {
        let script = vec![Event::Stop, Event::Matched(5), Event::Error(5, 0), Event::Matched(5)];
        let mut f = Fake { fingers: vec![5], script, ..Default::default() };
        assert_eq!(authenticate(&mut f, &[5], SOON, |_| {}), Err(STOPPED.to_owned()));
        assert_eq!(f.log, ["Enumerate", "Authenticate", "Cancel"]);
        // The late match and the cancel's error went with it.
        assert_eq!(f.queue, [Event::Matched(5)]);
        let mut f =
            Fake { script: vec![Event::Progress(8, 2), Event::Stop, Event::Progress(8, 0)], ..Default::default() };
        assert_eq!(enroll(&mut f, &[], token, SOON, |_| {}), Err(STOPPED.to_owned()));
    }

    #[test]
    fn a_touch_is_handed_to_the_sensor() {
        let script = vec![Event::Touch(Some((720, 2500))), Event::Touch(None), Event::Matched(5)];
        let mut f = Fake { fingers: vec![5], script, ..Default::default() };
        let mut told = Vec::new();
        assert_eq!(authenticate(&mut f, &[5], SOON, |e| told.push(e.clone())), Ok(Verdict::Match(5)));
        assert_eq!(f.log[2..], ["PointerDown(720, 2500)", "PointerUp"]);
        assert_eq!(told, [Event::Touch(Some((720, 2500))), Event::Touch(None)]);
    }

    #[test]
    fn a_lockout_ends_only_with_a_token_for_it() {
        let mut f = Fake { queue: [Event::LockoutCleared].into(), ..Default::default() };
        assert_eq!(reset_lockout(&mut f, token), Ok(()));
        assert!(f.log[0].starts_with("ResetLockout"));
        let mut f = Fake { queue: [Event::LockoutCleared].into(), ..Default::default() };
        assert!(reset_lockout(&mut f, |c| token(c + 1)).is_err());
        assert!(reset_lockout(&mut f, |_| Ok(AuthToken::default())).is_err());
        assert!(f.log.is_empty());
    }

    #[test]
    fn the_record_follows_the_sensor() {
        let dir = std::env::temp_dir().join(format!("oneios-finger-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let store = Store::at(dir.clone());
        assert_eq!(store.fingers(), Ok(vec![]));
        let mut f = Fake { script: vec![Event::Progress(8, 1), Event::Progress(8, 0)], ..Default::default() };
        assert_eq!(store.enroll(&mut f, token, SOON, |_| {}), Ok(1));
        assert_eq!(store.fingers(), Ok(vec![8]));
        // A second one given up half way leaves no number behind.
        let mut f = Fake { fingers: vec![8], script: vec![Event::Progress(9, 1), Event::Stop], ..Default::default() };
        let mut seen = vec![];
        assert_eq!(store.enroll(&mut f, token, SOON, |_| seen.push(store.fingers())), Err(STOPPED.to_owned()));
        assert_eq!(store.fingers(), Ok(vec![8]));
        // Unless the sensor kept it: then it is known as ours.
        let script = vec![Event::Progress(9, 1), Event::Stop];
        let mut f = Fake { fingers: vec![8], script, keeps: Some(9), ..Default::default() };
        assert!(store.enroll(&mut f, token, SOON, |_| {}).is_err());
        assert_eq!(store.fingers(), Ok(vec![8, 9]));
        // One removed, a number that is not ours, then the rest.
        assert_eq!(store.remove(&mut f, Some(77)), Ok(0));
        assert_eq!(store.remove(&mut f, Some(8)), Ok(1));
        assert_eq!((store.fingers(), f.fingers.clone()), (Ok(vec![9]), vec![9]));
        assert_eq!(store.remove(&mut f, None), Ok(1));
        assert_eq!(store.fingers(), Ok(vec![]));
        // One user of the sensor at a time.
        let used = store.use_sensor().unwrap();
        assert!(store.use_sensor().is_err());
        drop(used);
        assert!(store.use_sensor().is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parcels() {
        let s = SensorProps {
            id: 3,
            strength: 2,
            most_fingers: 5,
            kind: ULTRASONIC,
            places: vec![(720, 2500, 130)],
            finds_finger: true,
            lights_screen: false,
        };
        let mut p = Parcel::new();
        p.put_i32(1);
        s.encode(&mut p);
        assert_eq!(SensorProps::decode_all(&mut p.reader()), Ok(vec![s]));
        assert!(SensorProps::decode_all(&mut Reader::new(&p.bytes()[..60], &[])).is_err());

        let t =
            AuthToken { challenge: 77, user_id: -3, authenticator_id: 4, kind: 1, at_ms: 1 << 40, mac: vec![7; 32] };
        let verified = |status: i32| {
            let mut p = Parcel::new();
            p.put_parcelable(|p| {
                p.put_i32(status);
                p.put_i32(30_000);
                if status >= 0 {
                    t.encode(p);
                } else {
                    p.put_i32(0); // a null token
                }
            });
            decode_verified(&mut p.reader()).unwrap()
        };
        assert_eq!(verified(0), Ok(t.clone()));
        assert!(verified(-2).unwrap_err().contains("30000 ms"));
        assert!(verified(-1).is_err());
        let mut p = Parcel::new();
        p.put_parcelable(|p| {
            p.put_i32(0);
            p.put_i32(0);
            p.put_i64(9);
            p.put_bytes(&[1, 2, 3]);
        });
        assert_eq!(decode_enrolled(&mut p.reader()), Ok(Ok(vec![1, 2, 3])));
    }

    #[test]
    fn the_callback_checks_who_and_what_is_called() {
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let mut p = parcel(CALLBACK);
        p.put_i32(8);
        p.put_i32(3);
        assert!(incoming(&tx, OBJ_CALLBACK, 5, &mut p.reader()).is_ok());
        assert_eq!(rx.try_recv(), Ok(Event::Progress(8, 3)));
        assert_eq!(incoming(&tx, 2, 5, &mut p.reader()).err(), Some(aidl::UNKNOWN_TRANSACTION));
        assert!(incoming(&tx, OBJ_CALLBACK, 5, &mut parcel(SESSION).reader()).is_err());
        assert!(incoming(&tx, OBJ_CALLBACK, 6, &mut parcel(CALLBACK).reader()).is_err()); // a match without a number
        assert!(rx.try_recv().is_err());
    }
}
