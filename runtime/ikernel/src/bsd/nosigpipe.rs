// SPDX-License-Identifier: GPL-3.0-or-later

//! F_SETNOSIGPIPE and F_GETNOSIGPIPE: a write to a pipe or socket nobody reads fails with EPIPE and raises no SIGPIPE.
//!
//! CoreMedia's FigRemoteQueue sets it on the pipe that wakes a camera client, and gives up on EINVAL: without it no app
//! gets a picture from an AVCaptureVideoDataOutput.
//!
//! XNU keeps the flag on the open file, shared by its duplicates and by the processes that inherit it. Linux has no such
//! flag, but keeps one number per open file that only O_ASYNC reads, and the guest never gets O_ASYNC (`F_SETFL`
//! drops it): F_SETSIG. SIGPIPE there is the mark.

use super::*;
use std::sync::atomic::AtomicBool;

const F_SETSIG: c_int = 10;
const F_GETSIG: c_int = 11;

/// Set at this process's first F_SETNOSIGPIPE and kept across fork, so the other processes' writes ask nothing. A
/// process that only received a marked descriptor over a socket still gets the signal.
static USED: AtomicBool = AtomicBool::new(false);

pub(super) fn set(fd: c_int, on: bool) -> Sys {
    if on {
        USED.store(true, Ordering::Relaxed);
    }
    // SAFETY: F_SETSIG takes a signal number; 0 is the default.
    host(unsafe { fcntl(fd, F_SETSIG, if on { SIGPIPE } else { 0 }) })
}

pub(super) fn get(fd: c_int) -> Sys {
    // SAFETY: F_GETSIG takes no argument.
    match unsafe { fcntl(fd, F_GETSIG) } {
        e if e < 0 => host(e),
        signal => Sys::ok(u64::from(signal == SIGPIPE)),
    }
}

/// Runs one write to `fd`. On a marked descriptor the SIGPIPE it raised is taken back before the thread can see it.
pub(super) fn write(fd: c_int, mut call: impl FnMut() -> ssize_t) -> ssize_t {
    // SAFETY: F_GETSIG takes no argument.
    if !USED.load(Ordering::Relaxed) || unsafe { fcntl(fd, F_GETSIG) } != SIGPIPE {
        return call();
    }
    // SAFETY: the sets, the old mask and the zero timeout are locals; the signal calls touch only this thread.
    unsafe {
        let (mut pipe, mut old, mut pending) = (zeroed::<sigset_t>(), zeroed::<sigset_t>(), zeroed::<sigset_t>());
        sigemptyset(&mut pipe);
        sigaddset(&mut pipe, SIGPIPE);
        pthread_sigmask(SIG_BLOCK, &pipe, &mut old);
        sigpending(&mut pending);
        let earlier = sigismember(&pending, SIGPIPE) == 1;
        let result = call();
        let error = errno();
        // Also after a short write: the reader can go away in the middle of one.
        if !earlier {
            sigtimedwait(&pipe, ptr::null_mut(), &zeroed::<timespec>());
        }
        // Only SIGPIPE: a guest signal taken during the write may have changed the rest of the mask.
        if sigismember(&old, SIGPIPE) != 1 {
            pthread_sigmask(SIG_UNBLOCK, &pipe, ptr::null_mut());
        }
        crate::sys::set_errno(error);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(num: c_int, args: &[u64]) -> Sys {
        bsd(&mut Ctx { uc: ptr::null_mut(), th: ptr::null_mut() }, num, args)
    }

    #[test]
    fn a_marked_pipe_reports_epipe_without_the_signal() {
        // SIGPIPE's action is process-wide.
        const CHILD: &str = "IKERNEL_NOSIGPIPE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            for (case, killed) in [("marked", false), ("duplicate", false), ("cleared", true)] {
                use std::os::unix::process::ExitStatusExt;
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap()])
                    .env(CHILD, case)
                    .status()
                    .unwrap();
                assert_eq!(status.signal(), killed.then_some(SIGPIPE), "{case}: {status}");
                assert!(killed || status.success(), "{case}: {status}");
            }
            return;
        }
        let case = std::env::var(CHILD).unwrap();
        let page = vm::test_guest_page();
        let mut fds = [0; 2];
        // SAFETY: the child owns the descriptors, the guest page and its signal action.
        unsafe {
            signal(SIGPIPE, SIG_DFL);
            assert_eq!(pipe(fds.as_mut_ptr()), 0);
            let end = fds[1] as u64;
            assert_eq!(call(B_fcntl, &[end, 74, 0]), Sys::ok(0));
            assert_eq!(call(B_fcntl, &[end, 73, 1]), Sys::ok(0));
            assert_eq!(call(B_fcntl, &[end, 74, 0]), Sys::ok(1));
            assert_eq!(call(B_fcntl, &[fds[0] as u64, 74, 0]), Sys::ok(0));
            assert_eq!(call(B_write, &[end, page, 8]), Sys::ok(8));
            let vector = [page, 8u64];
            assert!(bsd_sysctl::copy_out(page + 64, vector.as_ptr().cast(), 16));
            assert_eq!(call(B_writev, &[end, page + 64, 1]), Sys::ok(8));
            let copy = dup(fds[1]) as u64;
            assert_eq!(call(B_fcntl, &[copy, 74, 0]), Sys::ok(1));
            if case == "cleared" {
                assert_eq!(call(B_fcntl, &[end, 73, 0]), Sys::ok(0));
            }
            close(fds[0]);
            let target = if case == "duplicate" { copy } else { end };
            assert_eq!(call(B_write, &[target, page, 8]), Sys::fail(d::EPIPE_));
            assert_eq!(call(B_writev, &[target, page + 64, 1]), Sys::fail(d::EPIPE_));
            let (mut mask, mut pending) = (zeroed::<sigset_t>(), zeroed::<sigset_t>());
            pthread_sigmask(SIG_BLOCK, ptr::null(), &mut mask);
            sigpending(&mut pending);
            assert_eq!((sigismember(&mask, SIGPIPE), sigismember(&pending, SIGPIPE)), (0, 0));
            assert_eq!(call(B_fcntl, &[u64::MAX, 73, 1]), Sys::fail(d::EBADF_));
        }
    }
}
