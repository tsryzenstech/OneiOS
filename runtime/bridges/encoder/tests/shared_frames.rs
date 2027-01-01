// SPDX-License-Identifier: MIT
//! Frames in shared memory ([`oneencoder::frames`]) through the helper process (the stand-in's encoder): the same coded
//! units as through the socket, and each slot given back.

use oneencoder::backend::Backend;
use oneencoder::backend_helper::HelperBackend;
use oneencoder::frames::HEAD;
use oneencoder::proto::{MEDIA_PIXFMT_HEVC, MEDIA_PIXFMT_NV12};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const SLOT: usize = 8192;
const SIZE: usize = HEAD + 2 * SLOT;

fn word(at: *mut u8, index: usize) -> &'static AtomicU32 {
    // SAFETY: inside the mapping the test keeps to its end.
    unsafe { &*at.add(index * 64).cast() }
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(3), "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn a_frame_in_a_slot_is_coded_like_one_through_the_socket() {
    // SAFETY: a fresh memfd and its mapping, both this test's.
    let (fd, at) = unsafe {
        let fd = libc::memfd_create(c"frames".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
        assert!(fd >= 0 && libc::ftruncate(fd, SIZE as libc::off_t) == 0);
        let (rw, shared) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED);
        let at = libc::mmap(std::ptr::null_mut(), SIZE, rw, shared, fd, 0);
        assert!(at != libc::MAP_FAILED);
        (OwnedFd::from_raw_fd(fd), at.cast::<u8>())
    };
    let helper = HelperBackend::new(env!("CARGO_BIN_EXE_oneios-encoder"));
    let mut session = helper.open(MEDIA_PIXFMT_HEVC, MEDIA_PIXFMT_NV12, 64, 64).expect("a session");
    let copy = || fd.try_clone().unwrap();
    assert!(!session.share_frames(copy(), SIZE as u64, SLOT as u64), "a file that could be cut short");
    // SAFETY: fcntl of the test's memfd.
    assert_eq!(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) }, 0);
    assert!(session.share_frames(copy(), SIZE as u64, SLOT as u64));
    wait_for("the helper mapped the frames", || word(at, 0).load(Ordering::Acquire) == 1);

    let mut units = Vec::new();
    let mut buf = vec![0u8; 1 << 20];
    for (i, slot) in [Some(0), None, Some(1), Some(0)].into_iter().enumerate() {
        let picture = vec![40 + 50 * (i as u8 / 2); 64 * 64 * 3 / 2];
        match slot {
            Some(slot) => {
                let state = word(at, 1 + slot);
                wait_for("the slot is free", || state.load(Ordering::Acquire) == 0);
                state.store(1, Ordering::Release);
                // SAFETY: a slot this test holds.
                unsafe {
                    std::ptr::copy_nonoverlapping(picture.as_ptr(), at.add(HEAD + slot * SLOT), picture.len());
                }
                session.feed_shared(slot as u32, i as i64 * 33_333, i == 0).expect("fed in place");
            }
            None => session.feed(&picture, i as i64 * 33_333, false).expect("fed by the socket"),
        }
        wait_for("its coded unit", || {
            let unit = session.poll(&mut buf).expect("poll");
            if unit.bytes > 0 {
                units.push((unit.pts_us, buf[..unit.bytes].to_vec()));
            }
            unit.bytes > 0
        });
    }
    assert_eq!(units.iter().map(|u| u.0).collect::<Vec<_>>(), [0, 33_333, 66_666, 99_999]);
    wait_for("both slots are back", || (1..3).all(|i| word(at, i).load(Ordering::Acquire) == 0));

    // A slot that is not there is a refused frame, not the helper's end.
    session.feed_shared(7, 133_332, false).expect("sent");
    session.feed(&[9; 64 * 64 * 3 / 2], 166_665, true).expect("fed");
    wait_for("the next frame", || session.poll(&mut buf).expect("poll").pts_us == 166_665);
    drop(session);
    helper.stop();
}
