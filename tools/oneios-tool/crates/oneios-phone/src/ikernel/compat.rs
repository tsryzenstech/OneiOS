//! `update --compat DIR`: put rebuilt Apple ID and App Store shims, and the FairPlay daemon they talk to, in the staged
//! runtime's boot add-ons.
//!
//! Every session start copies the shims out of the runtime's add-on for the guest's build, after checking it against
//! runtime.json, so replacing them in the SAPD kit alone does not last. This rewrites each add-on, its CDHash list and
//! their runtime.json entries together. The Metal bundle, camera and other daemons in the add-on keep their bytes.
use super::{sha256_file_local, UpdateItem};
use crate::adb::{Adb, STAGE};
use anyhow::{ensure, Context, Result};
use oneios_ios::addon::{self, AddonFile};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

const SHIMS: [&str; 4] =
    ["liboneios-appleid.dylib", "liboneios-activation.dylib", "liboneios-location.dylib", "liboneios-fairplay.dylib"];
/// The App Store hook in the first shim and this daemon share a protocol, so DIR may carry both.
const DAEMON: &str = addon::FAIRPLAYD_DAEMON;

/// The signed shims DIR has. DIR may hold a subset, but not none.
fn shims(dir: &Path) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    for name in SHIMS.into_iter().chain([DAEMON]) {
        let path = dir.join(name);
        if !path.is_file() {
            continue;
        }
        let data = fs::read(&path).with_context(|| path.display().to_string())?;
        if name != DAEMON {
            super::validate_island_header(&data).with_context(|| format!("{name}: not an arm64e Mach-O dylib"))?;
        }
        let slices = oneios_tweaks::macho::describe(&data).map_err(|e| anyhow::anyhow!("{name}: {e}"))?;
        ensure!(matches!(slices.as_slice(), [s] if !s.cdhash.is_empty()), "{name}: not signed");
        out.push((format!("addons/{name}"), data));
    }
    ensure!(!out.is_empty(), "{}: no compatibility shim (run `oneios-tool build guest compat`)", dir.display());
    Ok(out)
}

/// The add-on with the shims it already carries replaced. An add-on without them is left alone (None).
fn replace(blob: &[u8], shims: &[(String, Vec<u8>)]) -> Result<Option<Vec<AddonFile>>> {
    let mut files = addon::read(blob)?;
    let mut changed = false;
    for (name, _, data) in &mut files {
        if let Some((_, new)) = shims.iter().find(|(shim, _)| shim == name) {
            changed |= data != new;
            data.clone_from(new);
        }
    }
    Ok(changed.then_some(files))
}

fn relist(manifest: &mut Value, path: &str, data: &[u8]) -> Result<()> {
    let entry = manifest["files"]
        .as_array_mut()
        .and_then(|rows| rows.iter_mut().find(|row| row["path"] == path))
        .with_context(|| format!("{path} is not in runtime.json"))?;
    entry["size"] = data.len().into();
    entry["sha256"] = format!("{:x}", Sha256::digest(data)).into();
    Ok(())
}

fn addons(manifest: &Value) -> Vec<String> {
    let rows = manifest["files"].as_array().into_iter().flatten();
    rows.filter_map(|row| row["path"].as_str())
        .filter(|path| path.starts_with("kernel/") && path.ends_with("/gpuaddon"))
        .map(str::to_owned)
        .collect()
}

fn pull(adb: &Adb, rel: &str) -> Result<Vec<u8>> {
    let child = adb.exec_out(&adb.root_cmd(&format!("cat {STAGE}/runtime/{rel}")))?;
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "reading runtime/{rel} from the phone failed");
    let sums = adb.root_ok(&format!("sha256sum {STAGE}/runtime/{rel}\n"), "hashing the staged runtime")?;
    ensure!(
        sums.split_whitespace().next() == Some(format!("{:x}", Sha256::digest(&out.stdout)).as_str()),
        "runtime/{rel} changed while it was read"
    );
    Ok(out.stdout)
}

/// The runtime files to stage for DIR's shims. `work` keeps the rewritten files until they are pushed.
pub(super) fn items(adb: &Adb, dir: &Path, work: &Path) -> Result<Vec<UpdateItem>> {
    let shims = shims(dir)?;
    let mut manifest: Value = serde_json::from_slice(&pull(adb, "runtime.json")?).context("runtime.json")?;
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut keep = |rel: &str, data: &[u8]| -> Result<()> {
        let local = work.join(rel.replace('/', "_"));
        fs::write(&local, data).with_context(|| local.display().to_string())?;
        out.push((rel.to_owned(), local));
        Ok(())
    };
    for rel in addons(&manifest) {
        let Some(files) = replace(&pull(adb, &rel)?, &shims).with_context(|| rel.clone())? else {
            continue;
        };
        let (blob, hashes) = (addon::pack(&files)?, addon::cdhashes(&files));
        let list = format!("{rel}.cdhashes");
        relist(&mut manifest, &rel, &blob)?;
        relist(&mut manifest, &list, hashes.as_bytes())?;
        keep(&rel, &blob)?;
        keep(&list, hashes.as_bytes())?;
    }
    if out.is_empty() {
        println!("compat: the staged runtime already has these shims");
        return Ok(Vec::new());
    }
    let local = work.join("runtime.json");
    fs::write(&local, serde_json::to_string_pretty(&manifest)? + "\n")?;
    out.push(("runtime.json".into(), local));
    out.into_iter()
        .map(|(rel, local)| {
            Ok(UpdateItem { sha256: sha256_file_local(&local)?, local, rel, mode: "0644", in_root: false })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_carried_shims_change_and_the_manifest_follows() {
        let file = |name: &str, data: &[u8]| (name.to_owned(), 0o644, data.to_vec());
        let blob = addon::pack(&[
            file("addons/liboneios-appleid.dylib", b"old"),
            file("addons/NativeAdrenoMetal.bundle/oneios-target", b"iOS 24C69"),
        ])
        .unwrap();
        let shims = vec![
            ("addons/liboneios-appleid.dylib".to_owned(), b"new".to_vec()),
            ("addons/liboneios-location.dylib".to_owned(), b"not carried".to_vec()),
        ];
        let files = replace(&blob, &shims).unwrap().unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].2, b"new");
        assert_eq!(files[1].2, b"iOS 24C69");
        let next = addon::pack(&files).unwrap();
        assert!(replace(&next, &shims).unwrap().is_none());
        assert!(replace(&next[..next.len() - 1], &shims).is_err());

        let mut manifest = serde_json::json!({"files": [
            {"path": "kernel/24C69/gpuaddon", "size": 1, "sha256": "0", "mode": "0644"},
            {"path": "kernel/24C69/gpuaddon.cdhashes", "size": 1, "sha256": "0", "mode": "0644"},
            {"path": "kernel/gpuaddon", "size": 1, "sha256": "0", "mode": "0644"},
            {"path": "bin/xnuhost", "size": 7, "sha256": "7", "mode": "0755"},
        ]});
        assert_eq!(addons(&manifest), ["kernel/24C69/gpuaddon", "kernel/gpuaddon"]);
        relist(&mut manifest, "kernel/24C69/gpuaddon", &next).unwrap();
        assert_eq!(manifest["files"][0]["size"], next.len());
        assert_eq!(manifest["files"][0]["sha256"], format!("{:x}", Sha256::digest(&next)));
        assert_eq!(manifest["files"][0]["mode"], "0644");
        assert_eq!(manifest["files"][3]["sha256"], "7");
        assert!(relist(&mut manifest, "kernel/24A446/gpuaddon", &next).is_err());
    }

    #[test]
    fn a_folder_without_signed_shims_is_refused() {
        let dir = std::env::temp_dir().join(format!("oneios-compat-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let _cleanup = oneios_common::job::temp(&dir);
        assert!(shims(&dir).is_err());
        fs::write(dir.join(SHIMS[0]), b"not a Mach-O").unwrap();
        assert!(shims(&dir).is_err());
        fs::remove_file(dir.join(SHIMS[0])).unwrap();
        fs::write(dir.join(DAEMON), b"not a Mach-O").unwrap();
        assert!(shims(&dir).is_err());
    }
}
