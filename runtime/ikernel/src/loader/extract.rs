// SPDX-License-Identifier: GPL-3.0-or-later
//! Downloaded assets are written as ordinary files. STExtractionService asks AppleArchive for APFS-compressed ones
//! (com.apple.decmpfs, with the data in a resource fork up to the file's size), which no Android file system can
//! hold: every asset with such a file ended in an extractor error, and Siri's voices and language models never
//! arrived. AppleArchive already has the plain path, taken when no compression type is asked for.

use super::*;
use sha2::{Digest, Sha256};

struct Writer {
    uuid: [u8; 16],
    /// `tbz flags, #2, plain`: compress only if the caller asked for it.
    site: u64,
    digest: [u8; 32],
}

// From the size check before the decision to the first instruction of the plain path, which the branch goes to.
const BEFORE: u64 = 16;
const LENGTH: usize = 52;
const TARGET: u64 = 32;
const WRITERS: &[Writer] = &[Writer {
    // iOS 27.3 24C69, libAppleArchive in .75.
    uuid: 0x5ecb950532b932afbb5beee0ff200944u128.to_be_bytes(),
    site: 0x2cddd5440,
    digest: [
        0xce, 0xf8, 0x90, 0xbc, 0xd1, 0xc9, 0xea, 0x61, 0x3f, 0x6e, 0x86, 0x2a, 0x27, 0x29, 0x26, 0x98, 0x2b, 0x68,
        0x3c, 0xa4, 0xaa, 0x7a, 0x38, 0x51, 0x5b, 0x72, 0x90, 0x05, 0x41, 0x1e, 0x2a, 0x63,
    ],
}];

fn is_extractor(path: &CStr) -> bool {
    let p = path.to_bytes();
    let p = p
        .strip_prefix(b"/private/preboot/Cryptexes/OS")
        .or_else(|| p.strip_prefix(b"/System/Cryptexes/OS"))
        .unwrap_or(p);
    matches!(
        p.strip_prefix(b"/System/Library/PrivateFrameworks/StreamingExtractor.framework/XPCServices/"),
        Some(
            b"STExtractionService.xpc/STExtractionService"
                | b"STExtractionService.privileged.xpc/STExtractionService.privileged"
        )
    )
}

fn writer(uuid: [u8; 16], ro: &[vm::Range]) -> Option<&'static Writer> {
    WRITERS.iter().find(|w| {
        let first = w.site - BEFORE;
        uuid == w.uuid && ro.iter().any(|r| r.lo <= first && first + LENGTH as u64 <= r.hi)
    })
}

fn plain(w: &Writer, bytes: &[u8]) -> Option<u32> {
    (bytes.len() == LENGTH && Sha256::digest(bytes)[..] == w.digest).then_some(0x1400_0000 | (TARGET / 4) as u32)
}

pub(crate) fn prepare(path: &CStr) {
    if !is_extractor(path) {
        return;
    }
    // SAFETY: the cache was mapped or reused by this single-threaded exec.
    // Its read-only ranges are final and no guest initializer has run.
    let found = unsafe {
        if !*g_cache_ready.get() {
            return;
        }
        writer((*g_cache.get()).uuid, &(&*g_ro_ranges.get())[..*g_nro_ranges.get()])
    };
    let word = found.and_then(|w| {
        // SAFETY: writer() checked the complete window inside one mapped range.
        let bytes = unsafe { core::slice::from_raw_parts((w.site - BEFORE) as *const u8, LENGTH) };
        plain(w, bytes).map(|word| (w.site, word))
    });
    let Some((site, word)) = word else {
        logf!("ikernel: asset extraction: unknown AppleArchive code, compressed files will fail");
        return;
    };
    // Only this process's private copy changes; write_code keeps the next exec from reusing it.
    if vm::write_code(site, (&raw const word).cast(), size_of::<u32>()) {
        logf!("ikernel: asset extraction: files are written uncompressed");
    } else {
        logf!("ikernel: asset extraction: cannot select uncompressed files");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_stock_extractors_with_an_exact_cache_and_complete_window() {
        let dir = "System/Library/PrivateFrameworks/StreamingExtractor.framework/XPCServices";
        for name in [
            "STExtractionService.xpc/STExtractionService",
            "STExtractionService.privileged.xpc/STExtractionService.privileged",
        ] {
            for prefix in ["", "/System/Cryptexes/OS", "/private/preboot/Cryptexes/OS"] {
                let path = std::ffi::CString::new(format!("{prefix}/{dir}/{name}")).unwrap();
                assert!(is_extractor(&path), "{path:?}");
            }
            assert!(!is_extractor(&std::ffi::CString::new(format!("/tmp/{dir}/{name}")).unwrap()));
        }
        assert!(!is_extractor(c"/usr/libexec/mobileassetd"));
        for w in WRITERS {
            let lo = w.site - BEFORE;
            let hi = lo + LENGTH as u64;
            assert_eq!(writer(w.uuid, &[vm::Range { lo, hi }]).unwrap().site, w.site);
            assert!(writer([0; 16], &[vm::Range { lo, hi }]).is_none());
            assert!(writer(w.uuid, &[vm::Range { lo: lo + 1, hi }]).is_none());
            assert!(writer(w.uuid, &[vm::Range { lo, hi: hi - 1 }]).is_none());
            assert_eq!(plain(w, &[0; LENGTH]), None);
        }
    }

    #[test]
    fn branches_inside_the_checked_window() {
        let mut buf = [0x71; LENGTH];
        let w = Writer { uuid: [0; 16], site: 0x4200, digest: Sha256::digest(buf).into() };
        let branch = plain(&w, &buf).unwrap();
        assert_eq!(branch >> 26, 5); // unconditional B
        assert_eq!(u64::from(branch & 0x3ff_ffff) * 4, TARGET);
        assert_eq!(BEFORE + TARGET + 4, LENGTH as u64);
        for i in [0, BEFORE as usize, LENGTH - 1] {
            buf[i] ^= 1;
            assert_eq!(plain(&w, &buf), None);
            buf[i] ^= 1;
        }
    }

    #[test]
    #[ignore = "requires the local 24C69 dyld cache"]
    fn checks_apple_archive_in_the_stock_cache() {
        use std::os::unix::fs::FileExt;
        let dir = std::path::PathBuf::from(std::env::var_os("ONEIOS_TEST_CACHE_24C69").unwrap());
        let base = "dyld_shared_cache_arm64e";
        let mut id = [0; 16];
        std::fs::File::open(dir.join(base)).unwrap().read_exact_at(&mut id, 0x58).unwrap();
        let file = std::fs::File::open(dir.join(format!("{base}.75"))).unwrap();
        let mut offset = [0; 4];
        file.read_exact_at(&mut offset, 16).unwrap();
        let mut map = [0; 32];
        file.read_exact_at(&mut map, u32::from_le_bytes(offset).into()).unwrap();
        let lo = rd_u64(&map);
        let hi = lo + rd_u64(&map[8..]);
        let w = writer(id, &[vm::Range { lo, hi }]).unwrap();
        let mut window = [0; LENGTH];
        file.read_exact_at(&mut window, rd_u64(&map[16..]) + w.site - BEFORE - lo).unwrap();
        // tbz w23, #2, +0x20: the same destination as the branch that replaces it.
        assert_eq!(rd_u32(&window[BEFORE as usize..]), 0x3610_0117);
        assert!(plain(w, &window).is_some());
    }
}
