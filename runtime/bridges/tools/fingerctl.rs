// SPDX-License-Identifier: MIT
//! fingerctl: the phone's fingerprint sensor through the vendor's HAL, under a user of our own (hal/fingerprint.rs).
//! Run as root.
//!   fingerctl [status]      what the HAL says of the sensor; makes no session, so it can run beside One UI too
//!   fingerctl enroll [S]    enroll a finger within S seconds (default 90)
//!   fingerctl match [S]     wait for an enrolled finger, S seconds (default 20): exit 0 only for a match
//!   fingerctl list          how many of our fingers the sensor has
//!   fingerctl remove        remove our fingers from the sensor
//! All but status refuse while Android's system_server runs, as the sensor's session is One UI's then, and end within a
//! second or so when it comes back. One UI's fingers
//! are never read, matched or removed: a sensor that lists a finger this program did not enroll is left alone.
//! Kept in ONEIOS_FINGER_DIR (default /data/local/tmp/oneios/config/fingerprint, root's only): the numbers of our
//! fingers, and the password of our own gatekeeper user, which is good for enrolling under that user and nothing else.
//! Off the phone: ONEIOS_BINDER (the binder device).

use onebridges::hal::fingerprint::{
    self as fp, system_server_running, Event, Fingerprint, SensorProps, Store, Verdict,
};
use std::process::ExitCode;
use std::time::Duration;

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
    if let Ok(place) = std::fs::read_to_string("/sys/class/fingerprint/fingerprint/position") {
        println!("the driver's own place: {}", place.trim());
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
    let store = Store::open();
    let ours = store.fingers()?;
    if what != "status" && system_server_running() {
        return Err("system_server runs: the sensor is One UI's".into());
    }
    let _in_use = if what == "status" { None } else { Some(store.use_sensor()?) };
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
            println!("touch the sensor");
            let count = store.enroll(&mut session, |c| store.token(c), most, say)?;
            println!("enrolled: {count} finger(s) of ours");
            Ok(true)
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
            println!("removed: {}", store.remove(&mut session, None)?);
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
