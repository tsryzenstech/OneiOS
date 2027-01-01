// SPDX-License-Identifier: GPL-3.0-or-later
//! An encode session's raw frames in memory that `oneios-encoder` reads in place, instead of each going through two
//! sockets (six copies). The layout is `runtime/bridges/encoder/frames.rs`'s: a page of state, then the slots. The
//! first u32 is 1 once the helper has mapped it; each slot has a u32, 64 bytes apart, 1 while it is taken.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

const HEAD: usize = 4096;
/// One being written, one being read, one between them.
const SLOTS: usize = 3;
/// Smaller pictures (stills' tiles, thumbnails) are not worth the memory.
const MIN_FRAME: usize = if cfg!(test) { 128 * 128 * 3 / 2 } else { 640 * 360 * 3 / 2 };

pub(super) struct FramePool {
    at: *mut u8,
    size: usize,
    slot: usize,
}

// SAFETY: a mapping of its own; the state words are atomics.
unsafe impl Send for FramePool {}

impl FramePool {
    /// The memory for frames of `frame` bytes and the descriptor to send. None: they go through the socket.
    pub fn new(frame: usize) -> Option<(Self, OwnedFd)> {
        if frame < MIN_FRAME {
            return None;
        }
        let slot = frame.next_multiple_of(HEAD);
        let size = HEAD + SLOTS * slot;
        // SAFETY: a fresh memfd, sized and sealed before its one mapping, which Drop ends.
        unsafe {
            let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
            let fd = libc::syscall(libc::SYS_memfd_create, c"ikernel-encode".as_ptr(), flags) as libc::c_int;
            if fd < 0 {
                return None;
            }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) != 0
                || libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK) != 0
            {
                return None;
            }
            let (rw, shared) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED);
            let at = libc::mmap(ptr::null_mut(), size, rw, shared, fd.as_raw_fd(), 0);
            (at != libc::MAP_FAILED).then(|| (Self { at: at.cast(), size, slot }, fd))
        }
    }

    /// `MSG_ENC_FRAMES`'s payload.
    pub fn describe(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&(self.size as u64).to_le_bytes());
        b[8..].copy_from_slice(&(self.slot as u64).to_le_bytes());
        b
    }

    fn word(&self, index: usize) -> &AtomicU32 {
        // SAFETY: inside the state's page, aligned, mapped for as long as self lives.
        unsafe { &*self.at.add(index * 64).cast::<AtomicU32>() }
    }

    /// A free slot, taken. The lowest, so that the others' pages are touched only when the encoder falls behind.
    /// None: the helper has not mapped the memory, or reads every slot still.
    pub fn take(&self) -> Option<u32> {
        if self.word(0).load(Ordering::Acquire) != 1 {
            return None;
        }
        let free = (0..SLOTS).find(|i| self.word(1 + i).load(Ordering::Acquire) == 0)?;
        self.word(1 + free).store(1, Ordering::Release);
        Some(free as u32)
    }

    /// A slot that [`Self::take`] gave, to write the frame.
    pub fn frame(&mut self, index: u32) -> &mut [u8] {
        assert!((index as usize) < SLOTS);
        // SAFETY: inside the mapping; the helper reads a taken slot only after its MSG_ENC_FEED_AT.
        unsafe { std::slice::from_raw_parts_mut(self.at.add(HEAD + index as usize * self.slot), self.slot) }
    }

    /// Gives back a slot that was not sent.
    pub fn give_back(&self, index: u32) {
        self.word(1 + index as usize).store(0, Ordering::Release);
    }
}

impl Drop for FramePool {
    fn drop(&mut self) {
        // SAFETY: the mapping made in new(), which nothing borrows any more.
        unsafe { libc::munmap(self.at.cast(), self.size) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_are_taken_once_mapped_and_reused_when_read() {
        assert!(FramePool::new(96 * 96 * 3 / 2).is_none());
        let (mut pool, fd) = FramePool::new(1920 * 1080 * 3 / 2).unwrap();
        // SAFETY: fcntl of the pool's memfd.
        assert_ne!(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) } & libc::F_SEAL_SHRINK, 0);
        let said = pool.describe();
        let (size, slot) =
            (u64::from_le_bytes(said[..8].try_into().unwrap()), u64::from_le_bytes(said[8..].try_into().unwrap()));
        assert_eq!((size - 4096) % slot, 0);
        assert!(slot % 4096 == 0 && slot >= 1920 * 1080 * 3 / 2);
        assert_eq!(pool.take(), None, "not mapped by the helper yet");
        pool.word(0).store(1, Ordering::Release);
        assert_eq!([pool.take(), pool.take(), pool.take(), pool.take()], [Some(0), Some(1), Some(2), None]);
        pool.give_back(1);
        assert_eq!(pool.take(), Some(1));
        pool.frame(2).fill(7);
        assert_eq!(pool.frame(2).len() as u64, slot);
    }
}
