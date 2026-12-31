// SPDX-License-Identifier: GPL-3.0-or-later

//! Keeps the GPU host's own frame code in memory (`ikernel-resident-frames=1`, `IKERNEL_RESIDENT_FRAMES=1`), as
//! iKernel does for `backboardd` (`loader/resident.rs`). The host's swappiness is 0, so a memory shortage can only
//! drop file pages, and the submit, completion and window threads then wait for flash in the middle of a frame.
//! `MLOCK_ONFAULT` reads nothing by itself: a page stays from its first use, until the process ends.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

/// The most address space pinned this way. Only the pages that were used count as memory.
const LIMIT: u64 = 64 << 20;

/// This program, Reims, the staged Vulkan driver and the C libraries under them.
const FILES: &[&str] = &[
    "ikernel-gpuhost",
    "libreims_vgpu.so",
    "libvulkan_freedreno.so",
    "libvulkan.so",
    "libc.so",
    "libc++.so",
    "libm.so",
];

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

fn lock_on_fault(addr: u64, len: u64) -> io::Result<()> {
    // SAFETY: mlock2 changes only whether the pages of a mapping of ours can be reclaimed; a bad range is an error.
    // The raw call: bionic has it from API 30 only.
    match unsafe { libc::syscall(libc::SYS_mlock2, addr, len, libc::MLOCK_ONFAULT as libc::c_long) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// How many ranges and bytes were locked, and the first refusal, which ends the walk.
fn keep(
    ranges: impl IntoIterator<Item = (u64, u64)>,
    limit: u64,
    mut lock: impl FnMut(u64, u64) -> io::Result<()>,
) -> (u32, u64, Option<io::Error>) {
    let (mut count, mut bytes) = (0, 0);
    for (addr, len) in ranges {
        if len > limit - bytes {
            continue;
        }
        if let Err(error) = lock(addr, len) {
            return (count, bytes, Some(error));
        }
        count += 1;
        bytes += len;
    }
    (count, bytes, None)
}

/// Called once the device is open, when the driver is mapped.
pub fn keep_frame_code(say: fn(&str)) {
    if std::env::var_os("IKERNEL_RESIDENT_FRAMES").as_deref() != Some("1".as_ref()) {
        return;
    }
    let (count, bytes, error) = std::fs::read_to_string("/proc/self/maps")
        .map_or_else(|e| (0, 0, Some(e)), |maps| keep(file_ranges(&maps, FILES), LIMIT, lock_on_fault));
    let refused = error.map_or(String::new(), |e| format!(", then refused ({e})"));
    say(&format!("resident frames: {count} ranges, {} KiB stay in memory once used{refused}", bytes >> 10));
}

/// This process's major faults since the last call: pages that had to be read back from flash.
pub fn major_faults() -> u64 {
    static SEEN: AtomicU64 = AtomicU64::new(0);
    // SAFETY: an all-zero rusage is valid, and getrusage fills it.
    let now = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage.ru_majflt as u64
    };
    now.saturating_sub(SEEN.swap(now, Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_the_read_only_private_mappings_of_the_named_files() {
        let maps = "\
5db4915000-5db49db000 r-xp 00031000 fe:4a 1159508  /data/runtime/bin/ikernel-gpuhost
5db49e6000-5db49e8000 rw-p 000fa000 fe:4a 1159508  /data/runtime/bin/ikernel-gpuhost
7a49068000-7a49490000 r--p 00000000 fe:4a 1161153  /data/runtime/lib/libreims_vgpu.so
7a50000000-7a90000000 rw-s 00000000 00:01 77       /memfd:reims-vgpu (deleted)
7b00000000-7b00001000 r-xp 00000000 fe:01 9        /system/lib64/libhwui.so
";
        assert_eq!(file_ranges(maps, FILES).collect::<Vec<_>>(), [(0x5db4915000, 0xc6000), (0x7a49068000, 0x428000)]);
        assert_eq!(file_ranges("garbage /libc.so\n\nzz-1 r-xp 0 0 0 /libc.so", FILES).count(), 0);
    }

    #[test]
    fn stays_under_the_limit_and_stops_at_the_first_refusal() {
        let ranges = [(1, 40), (2, 70), (3, 60), (4, 1)];
        let mut asked = Vec::new();
        let (count, bytes, error) = keep(ranges, 100, |addr, _| {
            asked.push(addr);
            Ok(())
        });
        assert!(error.is_none());
        assert_eq!((count, bytes, asked), (2, 100, vec![1, 3]));
        let (count, bytes, error) = keep(ranges, 100, |_, _| Err(io::Error::from_raw_os_error(libc::ENOMEM)));
        assert_eq!((count, bytes, error.unwrap().raw_os_error()), (0, 0, Some(libc::ENOMEM)));
    }
}
