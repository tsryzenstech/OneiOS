// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps the code that draws every frame in memory (`ikernel-resident-frames=1`, `IKERNEL_RESIDENT_FRAMES=1`).
//!
//! With the host's swappiness at 0 the kernel can only drop file pages when memory runs short, and the first ones are
//! the render server's own instructions: each is then read from flash again in the middle of a frame. `mlock2` with
//! `MLOCK_ONFAULT` reads nothing by itself; a page stays from its first use. The page cache is shared, so the other
//! guest processes keep the same frameworks too. The locks end with the process.

use core::ffi::c_int;

use super::readahead;

/// The most address space one process may pin this way. Only the pages it used count as memory.
const LIMIT: u64 = 192 << 20;

/// What the render server runs for a swap: Core Animation, Metal, the surfaces and the libraries under them.
const RENDER: &[&[u8]] = &[
    b"/System/Library/Frameworks/QuartzCore.framework/QuartzCore",
    b"/System/Library/Frameworks/Metal.framework/Metal",
    b"/System/Library/Frameworks/IOSurface.framework/IOSurface",
    b"/System/Library/PrivateFrameworks/IOMobileFramebuffer.framework/IOMobileFramebuffer",
    b"/System/Library/Frameworks/IOKit.framework/Versions/A/IOKit",
    b"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation",
    b"/usr/lib/libobjc.A.dylib",
    b"/usr/lib/libc++.1.dylib",
    b"/usr/lib/libc++abi.dylib",
    b"/usr/lib/system/libdispatch.dylib",
    b"/usr/lib/system/libdyld.dylib",
    b"/usr/lib/system/libsystem_blocks.dylib",
    b"/usr/lib/system/libsystem_c.dylib",
    b"/usr/lib/system/libsystem_kernel.dylib",
    b"/usr/lib/system/libsystem_m.dylib",
    b"/usr/lib/system/libsystem_malloc.dylib",
    b"/usr/lib/system/libsystem_platform.dylib",
    b"/usr/lib/system/libsystem_pthread.dylib",
];

/// What SpringBoard's main thread runs between two swaps, on top of that.
const SHELL: &[&[u8]] = &[
    b"/System/Library/PrivateFrameworks/SpringBoard.framework/SpringBoard",
    b"/System/Library/PrivateFrameworks/SpringBoardHome.framework/SpringBoardHome",
    b"/System/Library/PrivateFrameworks/SpringBoardFoundation.framework/SpringBoardFoundation",
    b"/System/Library/PrivateFrameworks/CoverSheet.framework/CoverSheet",
    b"/System/Library/PrivateFrameworks/UIKitCore.framework/UIKitCore",
    b"/System/Library/PrivateFrameworks/BaseBoard.framework/BaseBoard",
    b"/System/Library/PrivateFrameworks/FrontBoard.framework/FrontBoard",
    b"/System/Library/PrivateFrameworks/FrontBoardServices.framework/FrontBoardServices",
    b"/System/Library/PrivateFrameworks/CoreAutoLayout.framework/CoreAutoLayout",
    b"/System/Library/PrivateFrameworks/AttributeGraph.framework/AttributeGraph",
    b"/System/Library/Frameworks/SwiftUICore.framework/SwiftUICore",
    b"/System/Library/Frameworks/Foundation.framework/Foundation",
    b"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",
    b"/usr/lib/swift/libswiftCore.dylib",
];

/// The files outside the cache on the same path: this engine and the guest's Metal driver.
const FILES: &[&str] = &["ikernel", "reims-graphics"];

/// The private, read-only mappings of the files called `names` in a `/proc/PID/maps`.
fn file_ranges<'a>(maps: &'a str, names: &'a [&str]) -> impl Iterator<Item = (u64, u64)> + 'a {
    maps.lines().filter_map(move |line| {
        let path = &line[line.find('/')?..];
        let mut fields = line.split_ascii_whitespace();
        let (lo, hi) = fields.next()?.split_once('-')?;
        if !matches!(fields.next()?, "r--p" | "r-xp") || !names.contains(&path.rsplit('/').next()?) {
            return None;
        }
        let (lo, hi) = (u64::from_str_radix(lo, 16).ok()?, u64::from_str_radix(hi, 16).ok()?);
        (hi > lo).then_some((lo, hi - lo))
    })
}

fn lock_on_fault(addr: u64, len: u64) -> Result<(), c_int> {
    // SAFETY: mlock2 changes only whether the pages of a mapping of ours can be reclaimed; a bad range is an error.
    // The raw call: bionic has it from API 30 only.
    match unsafe { libc::syscall(libc::SYS_mlock2, addr, len, libc::MLOCK_ONFAULT as libc::c_long) } {
        0 => Ok(()),
        _ => Err(crate::sys::errno()),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Kept {
    ranges: u32,
    bytes: u64,
    errno: c_int, // of the first range refused, which ends the walk
}

fn keep(
    ranges: impl IntoIterator<Item = (u64, u64)>,
    limit: u64,
    mut lock: impl FnMut(u64, u64) -> Result<(), c_int>,
) -> Kept {
    let mut kept = Kept::default();
    for (addr, len) in ranges {
        if len > limit - kept.bytes {
            continue;
        }
        if let Err(errno) = lock(addr, len) {
            kept.errno = errno;
            break;
        }
        kept.ranges += 1;
        kept.bytes += len;
    }
    kept
}

fn asked() -> bool {
    std::env::var_os("IKERNEL_RESIDENT_FRAMES").as_deref() == Some("1".as_ref())
}

/// Called once by the render server's swap worker, before its first swap.
pub(crate) fn keep_render_code() {
    if asked() {
        keep_code("backboardd", RENDER);
    }
}

/// Called as `path` is about to start: SpringBoard's frames are made on its main thread.
pub(crate) fn keep_shell_code(path: &[u8]) {
    if path == b"/System/Library/CoreServices/SpringBoard.app/SpringBoard" && asked() {
        keep_code("SpringBoard", &[RENDER, SHELL].concat());
    }
}

fn keep_code(program: &str, names: &[&[u8]]) {
    let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
    let (images, cache) = readahead::frame_ranges(names);
    let kept = keep(file_ranges(&maps, FILES).chain(cache), LIMIT, lock_on_fault);
    logf!(
        "resident frames: %.*s: %u of %u cache images, %u ranges, %llu KiB stay in memory once used (errno %d)",
        program.len() as c_int,
        program.as_ptr().cast::<core::ffi::c_char>(),
        images as libc::c_uint,
        names.len() as libc::c_uint,
        kept.ranges as libc::c_uint,
        (kept.bytes >> 10) as libc::c_ulonglong,
        kept.errno
    );
}

/// This process's major faults so far: a page that had to be read back from flash.
pub(crate) fn major_faults() -> u64 {
    // SAFETY: an all-zero rusage is valid, and getrusage fills it.
    unsafe {
        let mut usage: libc::rusage = core::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage.ru_majflt as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: &str = "\
00200000-0028c000 r--p 00000000 fe:4a 1159487    /data/runtime/bin/ikernel
0028f000-0058f000 r-xp 0008b000 fe:4a 1159487    /data/runtime/bin/ikernel
005b0000-009a1000 rw-p 003a4000 fe:4a 1159487    /data/runtime/bin/ikernel
104164000-104168000 r-xp 00000000 00:00 0
322520000-322698000 r-xp 00000000 fe:4a 3098071  /data/ikernel-root/a b/reims-graphics.bundle/reims-graphics
322700000-322701000 r--s 00000000 fe:4a 3098071  /data/ikernel-root/reims-graphics
700000000-700001000 r-xp 00000000 fe:4a 77       /data/runtime/bin/ikernel-gpuhost
";

    #[test]
    fn takes_only_the_read_only_private_mappings_of_the_named_files() {
        let got: Vec<_> = file_ranges(MAPS, FILES).collect();
        assert_eq!(got, [(0x200000, 0x8c000), (0x28f000, 0x300000), (0x322520000, 0x178000)]);
        assert_eq!(file_ranges("garbage /ikernel\n\nzz-1 r-xp 0 0 0 /ikernel", FILES).count(), 0);
    }

    #[test]
    fn stays_under_the_limit_and_stops_at_the_first_refusal() {
        let ranges = [(1, 40), (2, 70), (3, 60), (4, 1)];
        let mut asked = Vec::new();
        let kept = keep(ranges, 100, |addr, len| {
            asked.push((addr, len));
            Ok(())
        });
        assert_eq!(asked, [(1, 40), (3, 60)]);
        assert_eq!(kept, Kept { ranges: 2, bytes: 100, errno: 0 });
        let mut calls = 0;
        let kept = keep(ranges, 100, |_, _| {
            calls += 1;
            Err(libc::ENOMEM)
        });
        assert_eq!((calls, kept), (1, Kept { ranges: 0, bytes: 0, errno: libc::ENOMEM }));
    }

    #[test]
    fn a_locked_range_keeps_the_pages_it_has_used() {
        let page = crate::vm::host_page();
        // SAFETY: a private mapping of this test's own, unmapped at the end.
        unsafe {
            let p = libc::mmap(
                core::ptr::null_mut(),
                4 * page as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            if lock_on_fault(p as u64, 4 * page).is_ok() {
                (p as *mut u8).write(7);
                let mut present = [0u8; 4];
                assert_eq!(libc::mincore(p, 4 * page as usize, present.as_mut_ptr().cast()), 0);
                assert_eq!(present.map(|b| b & 1), [1, 0, 0, 0], "locked on fault, not read ahead");
                // The kernel refuses to drop a locked page.
                assert_eq!(libc::madvise(p, page as usize, libc::MADV_DONTNEED), -1);
                assert_eq!((p as *const u8).read(), 7);
            }
            libc::munmap(p, 4 * page as usize);
        }
    }
}
