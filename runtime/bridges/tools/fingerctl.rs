// SPDX-License-Identifier: MIT
//! fingerctl: the phone's fingerprint sensor through the vendor's HAL, under a user of our own (hal/fingerprint.rs).
//! Run as root.
//!   fingerctl [status]      what the HAL says of the sensor; makes no session, so it can run beside One UI too
//!   fingerctl enroll [S]    enroll a finger within S seconds (default 90)
//!   fingerctl match [S]     wait for an enrolled finger, S seconds (default 20): exit 0 only for a match
//!   fingerctl list          how many of our fingers the sensor has
//!   fingerctl remove        remove our fingers from the sensor
//! All but status refuse while Android's system_server runs, as the sensor's session is One UI's then. One UI's fingers
//! are never read, matched or removed: a sensor that lists a finger this program did not enroll is left alone.
//! Kept in ONEIOS_FINGER_DIR (default /data/local/tmp/oneios/config/fingerprint, root's only): the numbers of our
//! fingers, and the password of our own gatekeeper user, which is good for enrolling under that user and nothing else.
//! Off the phone: ONEIOS_BINDER (the binder device).

use onebridges::hal::fingerprint::{self as fp, Event, Fingerprint, Gatekeeper, SensorProps, Verdict};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

/// Whether One UI's framework runs: a process whose first argument is "system_server".
fn system_server_running() -> bool {
    let Ok(proc) = fs::read_dir("/proc") else { return true };
    proc.flatten().any(|e| {
        fs::read(e.path().join("cmdline")).is_ok_and(|c| c.split(|&b| b == 0).next() == Some(b"system_server"))
    })
}

struct Store(PathBuf);

impl Store {
    fn read(&self, name: &str) -> Result<Vec<u8>, String> {
        match fs::read(self.0.join(name)) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
            other => other.map_err(|e| format!("{name}: {e}")),
        }
    }

    /// Whole or not at all.
    fn write(&self, name: &str, data: &[u8]) -> Result<(), String> {
        let write = || {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.0)?;
            let new = self.0.join(format!("{name}.new"));
            let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
            f.write_all(data)?;
            f.sync_all()?;
            fs::rename(new, self.0.join(name))
        };
        write().map_err(|e: std::io::Error| format!("{}: {e}", self.0.join(name).display()))
    }

    fn fingers(&self) -> Result<Vec<i32>, String> {
        let text = String::from_utf8(self.read("fingers")?).map_err(|_| "fingers: not text".to_owned())?;
        text.lines().map(|l| l.parse().map_err(|_| "fingers: a line is not a number".to_owned())).collect()
    }

    fn set_fingers(&self, ids: &[i32]) -> Result<(), String> {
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
}

fn say(e: &Event) {
    match e {
        Event::Acquired(what, vendor) => println!("picture: {what} (vendor {vendor})"),
        Event::Progress(_, left) => println!("lift the finger and touch again: {left} more"),
        Event::NoMatch => println!("no match"),
        _ => {}
    }
}

fn status(hal: &Fingerprint, sensors: &[SensorProps], ours: usize) {
    println!("fingerprint HAL: version {}, {} sensor(s)", hal.version(), sensors.len());
    for s in sensors {
        let kind =
            if s.kind == fp::ULTRASONIC { "ultrasonic, under the display".into() } else { format!("type {}", s.kind) };
        println!(
            "sensor {}: {kind}, strength {}, at most {} fingers a user, at {:?} (x, y, radius), finds the finger itself: {}, \
             lights the screen itself: {}",
            s.id, s.strength, s.most_fingers, s.places, s.finds_finger, s.lights_screen
        );
    }
    println!("system_server: {}", if system_server_running() { "running (the sensor is One UI's)" } else { "gone" });
    println!("our fingers on record: {ours}");
}

fn run() -> Result<bool, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let what = args.first().map_or("status", String::as_str);
    if !["status", "enroll", "match", "list", "remove"].contains(&what) {
        return Err("usage: fingerctl [status | enroll [S] | match [S] | list | remove]".into());
    }
    let seconds = |default: u64| match args.get(1) {
        None => Ok(Duration::from_secs(default)),
        Some(s) => match s.parse() {
            Ok(n @ 1..=600) => Ok(Duration::from_secs(n)),
            _ => Err(format!("{s}: not 1 to 600 seconds")),
        },
    };
    let dir = std::env::var_os("ONEIOS_FINGER_DIR");
    let store = Store(dir.map_or_else(|| "/data/local/tmp/oneios/config/fingerprint".into(), PathBuf::from));
    let ours = store.fingers()?;
    if what != "status" && system_server_running() {
        return Err("system_server runs: the sensor is One UI's".into());
    }
    let mut hal = Fingerprint::open(None)?;
    let sensors = hal.sensors()?;
    if what == "status" {
        status(&hal, &sensors, ours.len());
        return Ok(true);
    }
    let sensor = sensors.first().ok_or("the HAL has no sensor")?;
    if !sensor.finds_finger {
        println!(
            "this HAL says it waits for the screen's touches, which fingerctl does not send: it may see no finger"
        );
    }
    let mut session = hal.session(sensor.id)?;
    match what {
        "enroll" => {
            let most = seconds(90)?;
            let gk = Gatekeeper::open(None)?;
            let secret = store.secret(&gk)?;
            let (password, handle) = secret.split_at(32);
            println!("touch the sensor");
            // The number is kept from the first picture on: a finger the sensor has and the record does not would
            // look like One UI's.
            let mut kept = Ok(());
            let id = fp::enroll(
                &mut session,
                &ours,
                |c| gk.token(c, handle, password),
                most,
                |e| {
                    say(e);
                    if let Event::Progress(id, _) = e {
                        if *id != 0 && !ours.contains(id) && kept.is_ok() {
                            kept = store.set_fingers(&[&ours[..], &[*id]].concat());
                        }
                    }
                },
            );
            match id {
                Ok(id) => {
                    store.set_fingers(&[&ours[..], &[id]].concat())?;
                    println!("enrolled: {} finger(s) of ours", ours.len() + 1);
                    Ok(true)
                }
                Err(why) => Err(why),
            }
        }
        "match" => {
            println!("touch the sensor");
            let verdict = fp::authenticate(&mut session, &ours, seconds(20)?, say)?;
            println!(
                "{}",
                match verdict {
                    Verdict::Match(_) => "MATCH".to_owned(),
                    Verdict::NoMatch(n) => format!("no match in {n} tries"),
                    Verdict::NoFinger => "no finger".to_owned(),
                    Verdict::Lockout => "locked out: too many misses".to_owned(),
                }
            );
            Ok(matches!(verdict, Verdict::Match(_)))
        }
        "list" => {
            println!("our fingers on the sensor: {}", fp::only_ours(&mut session, &ours)?.len());
            Ok(true)
        }
        _ => {
            let gone = fp::remove_ours(&mut session, &ours)?;
            store.set_fingers(&[])?;
            println!("removed: {}", gone.len());
            Ok(true)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(why) => {
            println!("fingerctl: failed: {why}");
            ExitCode::from(2)
        }
    }
}
