// SPDX-License-Identifier: GPL-3.0-or-later

//! PosterBoard's record of when each poster extension last gave its dynamic descriptors, kept over a switch.
//!
//! PosterBoard asks an extension again when 8 hours have passed. It keeps the date in
//! `PFTemporaryDirectory/TransientInfo-<extension>-<kern.bootsessionuuid>.plist` of mobile's temporary folder, so a
//! restart loses it twice: iOS's `dirs_cleaner` empties the folder, and the name holds the boot. An iPhone restarts
//! rarely. Here every switch from One UI is a restart, and each one starts all 22 poster extensions, a UIKit and Metal
//! process each, while SpringBoard draws its first frames (`poster-refresh`, the default, is that behaviour).
//!
//! With `ikernel-features=-poster-refresh` the folder is moved aside before launchd starts, only the records stay in
//! it, under the new boot's name, and PosterBoard's start moves it back. The dates are not touched: PosterBoard still
//! asks every extension whose descriptors are older than its own limit.

use std::path::{Path, PathBuf};

const TEMP: &str = "private/var/mobile/tmp/PFTemporaryDirectory";
const HOLD: &str = "private/var/oneios/poster-refresh";
const PREFIX: &str = "TransientInfo-";
const SUFFIX: &str = ".plist";
/// The boot's UUID at the end of a record's name, before `SUFFIX`.
const UUID: usize = 36;

pub fn is_posterboard(path: &[u8]) -> bool {
    path == b"/Applications/PosterBoard.app/PosterBoard"
}

/// A folder itself, not a link a guest may have put there.
fn is_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

fn is_uuid(s: &str) -> bool {
    s.len() == UUID
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// The part of a record's name before the boot's UUID, with its last dash.
fn record_stem(name: &str) -> Option<&str> {
    let body = name.strip_suffix(SUFFIX)?;
    let at = body.len().checked_sub(UUID)?;
    let (stem, uuid) = (body.get(..at)?, body.get(at..)?);
    (stem.starts_with(PREFIX) && stem.ends_with('-') && stem.len() > PREFIX.len() && is_uuid(uuid)).then_some(stem)
}

fn remove(path: &Path) {
    // (a link is removed, not followed)
    let _ = if is_dir(path) { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
}

/// Before launchd: moves the folder aside and gives its records this boot's name. Returns how many there are.
/// Without `keep` it only removes what an earlier session left.
pub fn stash(root: &Path, boot: &str, keep: bool) -> usize {
    let (temp, hold) = (root.join(TEMP), root.join(HOLD));
    if !keep || !is_uuid(boot) {
        remove(&hold);
        return 0;
    }
    // A session that ended before PosterBoard started left the records in HOLD: they are used again.
    if is_dir(&temp) {
        remove(&hold);
        let made = hold.parent().is_some_and(|p| std::fs::create_dir_all(p).is_ok());
        if !made || std::fs::rename(&temp, &hold).is_err() {
            return 0;
        }
    }
    if !is_dir(&hold) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(&hold) else { return 0 };
    let mut records: Vec<(String, std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let stem = entry.file_name().to_str().and_then(record_stem).map(str::to_owned);
        match (stem, std::fs::symlink_metadata(&path)) {
            (Some(stem), Ok(m)) if m.file_type().is_file() => {
                records.push((stem, m.modified().unwrap_or(std::time::UNIX_EPOCH), path));
            }
            _ => remove(&path),
        }
    }
    // The newest record of an extension first; an older boot's is of no use.
    records.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    // (all the older ones go before a rename can take one of their names)
    records.dedup_by(|later, first| {
        let same = later.0 == first.0;
        if same {
            remove(&later.2);
        }
        same
    });
    let mut count = 0;
    for (stem, _, path) in records {
        if std::fs::rename(&path, hold.join(format!("{stem}{boot}{SUFFIX}"))).is_ok() {
            count += 1;
        } else {
            remove(&path);
        }
    }
    if count == 0 {
        remove(&hold);
    }
    count
}

/// As PosterBoard starts: moves the records back. One lstat when there is nothing to move.
pub fn restore(root: &Path) -> usize {
    let (temp, hold) = (root.join(TEMP), root.join(HOLD));
    if !is_dir(&hold) {
        return 0;
    }
    let names: Vec<_> =
        std::fs::read_dir(&hold).map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default();
    // The folder keeps its owner and attributes. SpringBoard may have made a new one already: then only the records go.
    if std::fs::symlink_metadata(&temp).is_err() && std::fs::rename(&hold, &temp).is_ok() {
        return names.len();
    }
    let mut count = 0;
    if is_dir(&temp) {
        for name in names {
            let to = temp.join(&name);
            if std::fs::symlink_metadata(&to).is_err() && std::fs::rename(hold.join(&name), to).is_ok() {
                count += 1;
            }
        }
    }
    remove(&hold);
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "11111111-2222-3333-4444-555555555555";
    const OLDER: &str = "01111111-2222-3333-4444-555555555555";
    const NEW: &str = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE";

    struct Root(PathBuf);
    impl Root {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("ikernel-poster-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(p.join("private/var/mobile/tmp")).unwrap();
            Self(p)
        }
        fn put(&self, name: &str, data: &str) {
            std::fs::create_dir_all(self.0.join(TEMP)).unwrap();
            std::fs::write(self.0.join(TEMP).join(name), data).unwrap();
        }
        fn names(&self, dir: &str) -> Vec<String> {
            let mut v: Vec<_> = std::fs::read_dir(self.0.join(dir))
                .map(|d| d.flatten().map(|e| e.file_name().into_string().unwrap()).collect())
                .unwrap_or_default();
            v.sort();
            v
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn record(ext: &str, boot: &str) -> String {
        format!("TransientInfo-c1a55-{ext}-{boot}.plist")
    }

    #[test]
    fn records_cross_a_restart_under_the_new_boot() {
        let r = Root::new("cross");
        r.put(&record("aa", OLD), "weather");
        r.put(&record("bb", OLD), "clock");
        std::fs::create_dir_all(r.0.join(TEMP).join("SandboxExtendedURLRW-x")).unwrap();
        r.put("other.plist", "x");
        assert_eq!(stash(&r.0, NEW, true), 2);
        // dirs_cleaner finds nothing of it, and nothing else is kept.
        assert!(!r.0.join(TEMP).exists());
        assert_eq!(r.names(HOLD), [record("aa", NEW), record("bb", NEW)]);
        assert_eq!(restore(&r.0), 2);
        assert_eq!(r.names(TEMP), [record("aa", NEW), record("bb", NEW)]);
        assert_eq!(std::fs::read(r.0.join(TEMP).join(record("aa", NEW))).unwrap(), b"weather");
        assert!(!r.0.join(HOLD).exists());
        // PosterBoard started again in the same boot.
        assert_eq!(restore(&r.0), 0);
    }

    #[test]
    fn a_folder_made_before_posterboard_keeps_its_files() {
        let r = Root::new("merge");
        r.put(&record("aa", OLD), "old");
        r.put(&record("bb", OLD), "old");
        assert_eq!(stash(&r.0, NEW, true), 2);
        r.put(&record("aa", NEW), "this boot");
        r.put("springboard", "x");
        assert_eq!(restore(&r.0), 1);
        assert_eq!(r.names(TEMP), [record("aa", NEW), record("bb", NEW), "springboard".to_owned()]);
        assert_eq!(std::fs::read(r.0.join(TEMP).join(record("aa", NEW))).unwrap(), b"this boot");
        assert!(!r.0.join(HOLD).exists());
    }

    #[test]
    fn the_newest_record_wins_and_a_session_without_posterboard_loses_nothing() {
        let r = Root::new("newest");
        r.put(&record("aa", OLDER), "older");
        let old = std::fs::File::options().write(true).open(r.0.join(TEMP).join(record("aa", OLDER))).unwrap();
        old.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000)).unwrap();
        r.put(&record("aa", OLD), "newer");
        assert_eq!(stash(&r.0, OLDER, true), 1);
        assert_eq!(stash(&r.0, NEW, true), 1);
        assert_eq!(r.names(HOLD), [record("aa", NEW)]);
        assert_eq!(std::fs::read(r.0.join(HOLD).join(record("aa", NEW))).unwrap(), b"newer");
    }

    #[test]
    fn the_default_changes_nothing_and_drops_leftovers() {
        let r = Root::new("off");
        r.put(&record("aa", OLD), "x");
        std::fs::create_dir_all(r.0.join(HOLD)).unwrap();
        assert_eq!(stash(&r.0, NEW, false), 0);
        assert_eq!(r.names(TEMP), [record("aa", OLD)]);
        assert!(!r.0.join(HOLD).exists());
        assert_eq!(restore(&r.0), 0);
    }

    #[test]
    fn links_are_not_followed() {
        let r = Root::new("links");
        let out = r.0.join("outside");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join(record("aa", OLD)), "x").unwrap();
        std::os::unix::fs::symlink(&out, r.0.join(TEMP)).unwrap();
        assert_eq!(stash(&r.0, NEW, true), 0);
        std::fs::create_dir_all(r.0.join("private/var/oneios")).unwrap();
        std::os::unix::fs::symlink(&out, r.0.join(HOLD)).unwrap();
        assert_eq!(restore(&r.0), 0);
        assert_eq!(stash(&r.0, NEW, false), 0);
        assert!(out.join(record("aa", OLD)).exists());
    }

    #[test]
    fn only_posterboards_records_are_recognized() {
        assert_eq!(record_stem(&record("aa", OLD)), Some("TransientInfo-c1a55-aa-"));
        for name in
            ["TransientInfo-.plist", "TransientInfo-aa-bb.plist", "Info-aa-11111111-2222-3333-4444-555555555555.plist"]
        {
            assert_eq!(record_stem(name), None, "{name}");
        }
        assert!(is_posterboard(b"/Applications/PosterBoard.app/PosterBoard"));
        assert!(!is_posterboard(b"/Applications/PosterBoard.app/PlugIns/X.appex/X"));
    }
}
