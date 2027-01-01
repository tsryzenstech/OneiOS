// SPDX-License-Identifier: MIT
//! An encode session's frames in memory shared with the process that makes them (2027-01-01). A raw frame went through
//! two sockets to MediaCodec, six copies on single threads (75 MB a frame at 3840x2160). Here the maker writes it once
//! and the helper reads it there.
//!
//! The memory is a memfd of the maker's that cannot shrink ([`sealed`]): a page of state, then the slots. The first
//! u32 is 1 once the helper has mapped it; until then, and when every slot is taken, frames go through the socket.
//! Each slot has a u32, 64 bytes apart: the maker sets it to 1 before it writes, the helper to 0 when it has read.
//! `runtime/ikernel/src/codec/frames.rs` is the maker's end.
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};

/// The state's page, before the first slot.
pub const HEAD: usize = 4096;
pub const MAX_SLOTS: usize = 8;
/// A slot's largest size: an 8192x4320 P010 frame.
const MAX_SLOT: u64 = 8192 * 4320 * 3;

/// How many slots of `slot` bytes a memfd of `size` bytes has. None: not a layout of ours.
pub fn slots(size: u64, slot: u64) -> Option<usize> {
    if slot == 0 || slot > MAX_SLOT || slot % HEAD as u64 != 0 {
        return None;
    }
    let count = size.checked_sub(HEAD as u64)? / slot;
    (size == HEAD as u64 + count * slot && (1..=MAX_SLOTS as u64).contains(&count)).then_some(count as usize)
}

/// Whether `fd` holds at least `size` bytes and always will: a file cut short under a mapping kills its readers.
pub fn sealed(fd: BorrowedFd<'_>, size: u64) -> bool {
    // SAFETY: fcntl and fstat of a descriptor that is open for the call, into a local.
    unsafe {
        let seals = libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS);
        let mut st: libc::stat = std::mem::zeroed();
        seals >= 0
            && seals & libc::F_SEAL_SHRINK != 0
            && libc::fstat(fd.as_raw_fd(), &mut st) == 0
            && u64::try_from(st.st_size).is_ok_and(|have| have >= size)
    }
}

/// The helper's mapping of a session's frames.
pub struct Frames {
    at: *mut u8,
    size: usize,
    slot: usize,
    count: usize,
}

// SAFETY: a mapping of its own; the state words are atomics.
unsafe impl Send for Frames {}

impl Frames {
    /// Maps the frames and tells their maker so. None: nothing is shared, the frames keep coming by the socket.
    pub fn map(fd: OwnedFd, size: u64, slot: u64) -> Option<Frames> {
        use std::os::fd::AsFd;
        let count = slots(size, slot)?;
        if !sealed(fd.as_fd(), size) {
            return None;
        }
        // SAFETY: a new shared mapping of a file that cannot become shorter.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if at == libc::MAP_FAILED {
            return None;
        }
        let frames = Frames { at: at.cast(), size: size as usize, slot: slot as usize, count };
        frames.word(0).store(1, Ordering::Release);
        Some(frames)
    }

    fn word(&self, index: usize) -> &AtomicU32 {
        debug_assert!(index <= MAX_SLOTS);
        // SAFETY: inside the state's page, aligned, mapped for as long as self lives.
        unsafe { &*self.at.add(index * 64).cast::<AtomicU32>() }
    }

    pub fn frame(&self, index: u32) -> Option<&[u8]> {
        let index = index as usize;
        // SAFETY: inside the mapping. The maker leaves a taken slot alone; one that does not spoils its own picture.
        (index < self.count)
            .then(|| unsafe { std::slice::from_raw_parts(self.at.add(HEAD + index * self.slot), self.slot) })
    }

    /// The slot is its maker's again.
    pub fn done(&self, index: u32) {
        if (index as usize) < self.count {
            self.word(1 + index as usize).store(0, Ordering::Release);
        }
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        // SAFETY: the mapping made in map(), which nothing borrows any more.
        unsafe { libc::munmap(self.at.cast(), self.size) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{AsFd, FromRawFd};

    fn memfd(size: u64, seal: bool) -> OwnedFd {
        // SAFETY: a fresh memfd of this test.
        unsafe {
            let fd = libc::memfd_create(c"frames".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
            assert!(fd >= 0 && libc::ftruncate(fd, size as libc::off_t) == 0);
            if seal {
                assert_eq!(libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_SHRINK), 0);
            }
            OwnedFd::from_raw_fd(fd)
        }
    }

    #[test]
    fn only_whole_slots_of_a_file_that_cannot_shrink_are_mapped() {
        assert_eq!(slots(4096 + 3 * 8192, 8192), Some(3));
        for (size, slot) in [(4096, 8192), (4096 + 8192, 0), (4096 + 9 * 4096, 4096), (4096 + 100, 100), (10, 4096)] {
            assert_eq!(slots(size, slot), None, "{size}/{slot}");
        }
        assert_eq!(slots(u64::MAX, MAX_SLOT + 4096), None);
        let size = 4096 + 2 * 8192;
        assert!(Frames::map(memfd(size, false), size, 8192).is_none(), "it could be cut short");
        assert!(Frames::map(memfd(size - 1, true), size, 8192).is_none(), "shorter than said");
        let fd = memfd(size, true);
        assert!(sealed(fd.as_fd(), size));
        let frames = Frames::map(fd, size, 8192).unwrap();
        assert_eq!(frames.word(0).load(Ordering::Acquire), 1);
        frames.word(2).store(1, Ordering::Release);
        assert_eq!(frames.frame(1).unwrap().len(), 8192);
        frames.done(1);
        assert_eq!(frames.word(2).load(Ordering::Acquire), 0);
        assert!(frames.frame(2).is_none());
        frames.done(2);
    }
}
