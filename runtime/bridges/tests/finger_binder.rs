// SPDX-License-Identifier: MIT
//! fingerctl against a fake servicemanager, fingerprint HAL and gatekeeper on a real binder driver (a binderfs in a user
//! namespace; skipped, with the reason printed, without one). It proves this client's protocol: the session under our
//! user, the callbacks into fingerctl, the challenge that comes back in the gatekeeper's token, and that a sensor with a
//! foreign finger is left alone. What the vendor's HAL accepts is the phone's to show.
//! The fake runs in a child of this program (FAKE_FINGERS set: the fingers it has at the start).

use onebridges::hal::aidl::{self, Connection, Object, Parcel, Reader};
use onebridges::hal::fingerprint::*;
use onebridges::hal::{binderfs, SERVICE_MANAGER, SM_GET_SERVICE};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};

const HAL: u64 = 1;
const GK: u64 = 2;
const OUR_SESSION: u64 = 3;
const STOP: u64 = 4;

static CONN: OnceLock<Connection> = OnceLock::new();
static FINGERS: Mutex<Vec<i32>> = Mutex::new(Vec::new());
static CLIENT: Mutex<u32> = Mutex::new(0);

fn tell(code: u32, body: impl FnOnce(&mut Parcel)) {
    let mut p = Parcel::with_token(CALLBACK);
    body(&mut p);
    let client = *CLIENT.lock().unwrap();
    CONN.get().unwrap().oneway(client, code, &p).unwrap();
}

fn ids(p: &mut Parcel, ids: &[i32]) {
    p.put_i32(ids.len() as i32);
    ids.iter().for_each(|&id| p.put_i32(id));
}

fn token() -> AuthToken {
    AuthToken { challenge: 4242, mac: vec![9; 32], ..Default::default() }
}

fn sensor(p: &mut Parcel) {
    p.put_i32(1);
    p.put_parcelable(|p| {
        p.put_parcelable(|p| [0, 2, 5, 0].iter().for_each(|&v| p.put_i32(v))); // id, strong, 5 fingers, no component
        p.put_i32(ULTRASONIC);
        p.put_i32(0);
        [0, 1, 1, 1].iter().for_each(|&v| p.put_i32(v));
        p.put_i32(0);
    });
}

fn incoming(object: u64, code: u32, r: &mut Reader<'_>) -> Result<Parcel, i32> {
    let mut reply = Parcel::new();
    let descriptor = match object {
        0 => SERVICE_MANAGER,
        HAL => FINGERPRINT,
        GK => GATEKEEPER,
        OUR_SESSION => SESSION,
        _ => CANCELLATION,
    };
    if let Some(answer) = aidl::standard(code, descriptor, 3, "fake") {
        return Ok(answer);
    }
    if !r.token(descriptor) {
        return Err(aidl::BAD_TYPE);
    }
    reply.put_ok();
    let mut fingers = FINGERS.lock().unwrap();
    match (object, code) {
        (0, SM_GET_SERVICE) => match r.string(127).as_deref() {
            Some(FINGERPRINT_INSTANCE) => reply.put_local(HAL),
            Some(GATEKEEPER_INSTANCE) => reply.put_local(GK),
            _ => reply.put_null_binder(),
        },
        (HAL, GET_SENSOR_PROPS) => sensor(&mut reply),
        (HAL, CREATE_SESSION) => {
            let (_sensor, user) = (r.i32(), r.i32());
            let Object::Handle(client) = r.binder() else { return Err(aidl::BAD_TYPE) };
            if user != USER {
                reply.clear();
                reply.put_service_error(1);
                return Ok(reply);
            }
            CONN.get().unwrap().acquire(client)?;
            *CLIENT.lock().unwrap() = client;
            reply.put_local(OUR_SESSION);
        }
        (GK, GK_ENROLL) => {
            let (user, old, old_password) = (r.i32(), r.bytes().unwrap().len(), r.bytes().unwrap().len());
            assert_eq!((user, old, old_password, r.bytes().unwrap().len()), (USER, 0, 0, 32));
            reply.put_parcelable(|p| {
                ids(p, &[0]); // the status is this 1 ("enroll again"), the timeout 0
                p.put_i64(77);
                p.put_bytes(b"a handle");
            });
        }
        (GK, GK_VERIFY) => {
            let (user, challenge) = (r.i32(), r.i64());
            let fine =
                user == USER && challenge == 4242 && r.bytes() == Some(b"a handle") && r.bytes().unwrap().len() == 32;
            reply.put_parcelable(|p| {
                p.put_i32(if fine { 0 } else { -1 });
                p.put_i32(0);
                token().encode(p);
            });
        }
        (OUR_SESSION, GENERATE_CHALLENGE) => tell(1, |p| p.put_i64(4242)),
        (OUR_SESSION, REVOKE_CHALLENGE) => tell(2, |p| p.put_i64(4242)),
        (OUR_SESSION, ENROLL) => {
            assert_eq!(AuthToken::decode(r), Ok(token()));
            let id = 1000 + fingers.len() as i32;
            fingers.push(id);
            for left in [1, 0] {
                tell(3, |p| ids(p, &[0])); // acquired: GOOD, vendor 0
                tell(5, |p| [id, left].iter().for_each(|&v| p.put_i32(v)));
            }
            reply.put_local(STOP);
        }
        (OUR_SESSION, AUTHENTICATE) => {
            tell(7, |_| {});
            tell(6, |p| {
                p.put_i32(fingers[0]);
                token().encode(p);
            });
            reply.put_local(STOP);
        }
        (OUR_SESSION, ENUMERATE) => tell(12, |p| ids(p, &fingers)),
        (OUR_SESSION, REMOVE) => {
            let gone = r.i32s(8).unwrap();
            fingers.retain(|f| !gone.contains(f));
            tell(13, |p| ids(p, &gone));
        }
        (OUR_SESSION, CLOSE) => tell(16, |_| {}),
        (STOP, 1) => {}
        _ => return Err(aidl::UNKNOWN_TRANSACTION),
    }
    Ok(reply)
}

struct Fake(Child);

impl Fake {
    fn start(fingers: &str) -> Fake {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env("FAKE_FINGERS", fingers)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        Fake(child)
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fingerctl(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_fingerctl")).args(args).env("ONEIOS_FINGER_DIR", dir).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap() + &String::from_utf8_lossy(&out.stderr);
    println!("fingerctl {}: {:?}\n{text}", args.join(" "), out.status.code());
    (out.status.code().unwrap_or(-1), text)
}

fn main() {
    if let Ok(fingers) = std::env::var("FAKE_FINGERS") {
        FINGERS.lock().unwrap().extend(fingers.split_whitespace().map(|f| f.parse::<i32>().unwrap()));
        let conn = Connection::open(None, Some(Box::new(|o, c, _, r: &mut Reader<'_>| incoming(o, c, r))), None);
        CONN.set(conn.unwrap_or_else(|e| panic!("binder: {}", e.errno()))).ok().unwrap();
        CONN.get().unwrap().context_manager().unwrap();
        println!("ready");
        loop {
            std::thread::park();
        }
    }
    // Without a binderfs too: the fake's sensor is one the client reads.
    let mut p = Parcel::new();
    sensor(&mut p);
    let read = SensorProps::decode_all(&mut p.reader()).expect("the fake's sensor");
    assert!(read.len() == 1 && read[0].kind == ULTRASONIC && read[0].most_fingers == 5 && read[0].finds_finger);
    match binderfs::enter("ONEIOS_BINDER", "binder") {
        binderfs::Entered::Device(_) => {}
        binderfs::Entered::Skipped(why) => return println!("finger_binder: skipped ({why})"),
        binderfs::Entered::Ran(code) => std::process::exit(code),
    }
    let dir = std::env::temp_dir().join(format!("oneios-finger-{}", std::process::id()));
    let run = |args: &[&str]| fingerctl(&dir, args);
    {
        let _fake = Fake::start("");
        assert!(run(&[]).1.contains("sensor 0: ultrasonic, under the display"));
        assert_eq!(run(&["match", "1"]).0, 2); // nothing enrolled
        assert!(run(&["enroll", "5"]).1.contains("enrolled: 1 finger(s) of ours"));
        let (code, text) = run(&["match", "5"]);
        assert!(code == 0 && text.contains("no match\n") && text.contains("MATCH\n"));
        assert!(run(&["enroll", "5"]).1.contains("enrolled: 2 finger(s)")); // the kept password still works
        assert!(run(&["list"]).1.contains("sensor: 2"));
        assert!(run(&["remove"]).1.contains("removed: 2"));
        assert!(run(&["list"]).1.contains("sensor: 0"));
    }
    {
        // A HAL that ignores the user and lists One UI's finger.
        let _fake = Fake::start("7");
        for what in ["enroll", "remove", "list"] {
            let (code, text) = run(&[what]);
            assert!(code == 2 && text.contains("left alone"));
        }
    }
    let (code, text) = run(&["status"]);
    assert!(code == 2 && text.contains("failed")); // no HAL
    std::fs::remove_dir_all(&dir).unwrap();
    println!("finger_binder: ok");
}
