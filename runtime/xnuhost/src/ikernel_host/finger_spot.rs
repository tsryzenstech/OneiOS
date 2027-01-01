// SPDX-License-Identifier: MIT
//! Touches on the fingerprint sensor's place, for a HAL that does not find the finger by itself (`finger_link.rs`).
//! The touch reader looks here after each touch frame: one atomic load while no such sensor waits for a finger.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Mutex;

use onebridges::hal::fingerprint::Event;

/// The sensor's centre and radius, and the panel, all in the panel's pixels.
pub struct Spot {
    pub x: i32,
    pub y: i32,
    pub radius: i32,
    pub panel: (u32, u32),
}

struct Waiting {
    spot: Spot,
    sender: Sender<Event>,
    down: bool,
}

static ARMED: AtomicBool = AtomicBool::new(false);
static WAITING: Mutex<Option<Waiting>> = Mutex::new(None);

/// The touches go to the sensor until this is dropped.
pub struct Armed(());

pub fn arm(spot: Spot, sender: Sender<Event>) -> Armed {
    *WAITING.lock().unwrap_or_else(|e| e.into_inner()) = Some(Waiting { spot, sender, down: false });
    ARMED.store(true, Ordering::Release);
    Armed(())
}

impl Drop for Armed {
    fn drop(&mut self) {
        ARMED.store(false, Ordering::Release);
        *WAITING.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub fn armed() -> bool {
    ARMED.load(Ordering::Acquire)
}

/// The fingers on the screen now, as shares of the panel. Told on once per change: down on the sensor, or gone.
pub fn moved(mut fingers: impl Iterator<Item = (f32, f32)>) {
    let mut waiting = WAITING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(w) = waiting.as_mut() else { return };
    let (width, height) = (w.spot.panel.0 as f32, w.spot.panel.1 as f32);
    let at = fingers.find_map(|(x, y)| {
        let (x, y) = (x * width, y * height);
        let (dx, dy) = (x - w.spot.x as f32, y - w.spot.y as f32);
        (dx.hypot(dy) <= w.spot.radius as f32).then_some((x as i32, y as i32))
    });
    if at.is_some() != w.down {
        w.down = at.is_some();
        let _ = w.sender.send(Event::Touch(at));
    }
}
