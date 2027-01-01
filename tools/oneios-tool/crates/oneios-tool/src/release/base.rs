//! `--base ARCHIVE`: take the parts a fork does not change from a published runtime package instead of building
//! them: the hosted kernels, the Adreno and Radeon plug-ins, the capture plug-in, the Reims renderer with its guest
//! bundle, the macOS guest files and the Gunyah host files. Everything else is built from HEAD.
//! A part whose sources changed since the base's commit is refused (`--allow-stale-base` overrides it).

use super::{git, git_ok, runtime, Args, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Every iOS part that OneiOS's phones use. The last four are opt-in for the plain builder.
const GUEST_PARTS: &str = "audio,camera,dns,gpsd,misd,ultra-island,vpn-auth,boot-guard,status-bar,camera-zoom,\
                           oneios-app,installer,passcode,face-id,headset,wallet";

/// What is taken from the base, with the sources it is built from.
const CARRIED: &[(&str, &[&str])] = &[
    ("the hosted kernels", &["kernel/patches", "kernel/release-kernel.txt"]),
    ("the Adreno plug-ins", &["userland/metal", "drivers/brightness"]),
    ("the capture plug-in", &["userland/camera"]),
    ("the Radeon plug-ins", &["userland/metal-amd"]),
    ("the Gunyah host files", &["runtime/gunyah/patches", "runtime/gunyah/shim"]),
    (
        "the Reims renderer and its guest bundle",
        &[
            "runtime/ikernel-gpuhost/patches/reims-vgpu",
            "runtime/ikernel-gpuhost/patches/metal2vulkan",
            "runtime/ikernel-gpuhost/patches/metal2vulkan-base",
        ],
    ),
];

/// The base's layout under `out/release-local/base/<digest>/`.
#[derive(Clone, Debug)]
pub(super) struct Base {
    dir: PathBuf,
}

impl Base {
    /// The unpacked package.
    pub fn stage(&self) -> PathBuf {
        self.dir.join("stage")
    }

    /// The default build's kernel, then the others.
    pub fn kernels(&self) -> Result<(PathBuf, Vec<PathBuf>)> {
        let kernel = self.stage().join("kernel");
        let more = subdirs(&kernel, "xnu.macho")?;
        Ok((kernel, more))
    }
}

fn error(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

/// The directories below `dir` that hold `member`, sorted.
fn subdirs(dir: &Path, member: &str) -> Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| error(dir, e))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join(member).exists())
        .collect();
    found.sort();
    Ok(found)
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to.parent().expect("a path below the layout")).map_err(|e| error(to, e))?;
    // -p keeps the modes. Both paths are ours, and `to` does not exist yet.
    super::checked_output(Command::new("cp").arg("-Rp").arg(from).arg(to)).map(|_| ())
}

fn manifest(stage: &Path) -> Result<(String, String)> {
    let path = stage.join("runtime.json");
    let json: Value =
        serde_json::from_slice(&fs::read(&path).map_err(|e| error(&path, e))?).map_err(|e| error(&path, e))?;
    let commit = json["git"]["commit"].as_str().unwrap_or_default();
    let version = json["version"].as_str().unwrap_or_default();
    if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) || version.is_empty() {
        return Err(format!("{}: no version and git commit", path.display()));
    }
    Ok((version.to_owned(), commit.to_owned()))
}

/// The carried parts whose sources differ between the base's commit and HEAD. Documentation does not count.
fn changed_parts(root: &Path, commit: &str) -> Result<Vec<&'static str>> {
    git_ok(root, &["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .map_err(|_| format!("the base's commit {commit} is not in this checkout: git fetch upstream first"))?;
    let mut changed = Vec::new();
    for (part, paths) in CARRIED {
        let mut diff = git(root, &["diff", "--quiet", commit, "HEAD", "--"]);
        let status = diff.args(*paths).arg(":(exclude)*.md").status().map_err(|e| format!("git diff: {e}"))?;
        match status.code() {
            Some(0) => {}
            Some(1) => changed.push(*part),
            _ => return Err(format!("git diff {commit} HEAD: {status}")),
        }
    }
    Ok(changed)
}

/// Check and unpack the archive once, and lay its parts out the way the builders leave them.
fn unpack(root: &Path, archive: &Path) -> Result<Base> {
    let archive = archive.canonicalize().map_err(|e| error(archive, e))?;
    let digest = oneios_common::sha256_file(&archive).map_err(|e| format!("{e:#}"))?.1;
    let sum = PathBuf::from(format!("{}.sha256", archive.display()));
    let expected = fs::read_to_string(&sum).map_err(|e| error(&sum, e))?;
    if expected.split_whitespace().next() != Some(digest.as_str()) {
        return Err(format!("{}: does not match its .sha256", archive.display()));
    }
    let dir = root.join("out/release-local/base").join(&digest[..16]);
    let base = Base { dir: dir.clone() };
    if dir.join("complete").is_file() {
        return Ok(base);
    }
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| error(&dir, e))?;
    }
    let stage = base.stage();
    fs::create_dir_all(&stage).map_err(|e| error(&stage, e))?;
    let tar = |args: &[&str]| {
        let mut command = Command::new("tar");
        command.args(["--use-compress-program", "zstd -d"]).args(args).arg(&archive);
        command
    };
    let members = super::checked_output(&mut tar(&["-tf"]))?;
    if let Some(bad) = members.lines().find(|name| !runtime::allowed_member(name)) {
        return Err(format!("{}: unexpected member {bad}", archive.display()));
    }
    super::checked_output(tar(&["-xf"]).arg("-C").arg(&stage))?;
    manifest(&stage)?;

    let guest = stage.join("lib/guest");
    for (from, to) in std::iter::once((guest.clone(), dir.join("metal"))).chain(
        subdirs(&guest, "NativeAdrenoMetal.bundle")?
            .into_iter()
            .map(|from| (from.clone(), dir.join("metal-more").join(from.file_name().expect("a named directory")))),
    ) {
        for name in ["NativeAdrenoMetal.bundle", "NativeAdrenoMetal.build.json", "camera"] {
            copy(&from.join(name), &to.join(name))?;
        }
        // The record the release tool keeps beside a build: this backend, and never the legacy one.
        fs::write(to.join("NativeAdrenoMetal.runtime"), "nativemetal\n").map_err(|e| error(&to, e))?;
    }
    for (from, to) in [
        ("OneiOSRadeonMetal.bundle", "OneiOSRadeonMetal.bundle"),
        ("OneiOSRadeonMetal.build.json", "OneiOSRadeonMetal.build.json"),
        ("OneiOSRadeonGL.bundle", "gl/OneiOSRadeonGL.bundle"),
        ("OneiOSRadeonGL.build.json", "gl/OneiOSRadeonGL.build.json"),
    ] {
        copy(&guest.join(from), &dir.join("metal-amd").join(to))?;
    }
    fs::write(dir.join("complete"), format!("{digest}\n")).map_err(|e| error(&dir, e))?;
    Ok(base)
}

/// Point the release options at the base's parts. What the caller chose itself stays.
pub(super) fn prepare(root: &Path, args: &mut Args) -> Result<Option<Base>> {
    let Some(archive) = &args.base else { return Ok(None) };
    let base = unpack(root, &root.join(archive))?;
    let (version, commit) = manifest(&base.stage())?;
    let changed = changed_parts(root, &commit)?;
    if !changed.is_empty() {
        let list = changed.join(", ");
        if !args.allow_stale_base {
            return Err(format!(
                "sources changed since the base {version} ({commit}) for {list}: build without --base, or pass \
                 --allow-stale-base to ship the base's older files"
            ));
        }
        eprintln!("release: {list}: older files of {version}, although the sources changed");
    }
    eprintln!("release: unchanged parts come from the runtime package {version} ({commit})");
    if args.metal_dir.is_none() {
        args.metal_dir = Some(base.dir.join("metal"));
        args.metal_more_dir = subdirs(&base.dir.join("metal-more"), "NativeAdrenoMetal.bundle")?;
    }
    if args.metal_amd_dir.is_none() && !args.no_metal_amd {
        args.metal_amd_dir = Some(base.dir.join("metal-amd"));
    }
    if args.gunyah_host_dir.is_none() && !args.no_gunyah {
        args.gunyah_host_dir = Some(base.stage().join("lib/gunyah"));
    }
    Ok(Some(base))
}

/// Build iKernel, its GPU host, the Vulkan driver and every guest part from HEAD, and add the base's Reims files and
/// macOS guest. Returns the directory `build package` takes as IKERNEL_DIR.
pub(super) fn ikernel(lane: &mut super::Lane, base: &Base) -> Result<PathBuf> {
    let out = lane.ctx.out.join("ikernel");
    lane.phase("Building iKernel, its GPU host, driver and guest parts");
    lane.run(
        lane.tool(&["build", "ikernel", "rust", "gpuhost", "gpu", "guest", "--gpu-parts", "driver", "--guest-parts"])
            .arg(GUEST_PARTS)
            .arg("--out")
            .arg(&out),
    )?;
    let stage = base.stage();
    for (from, to) in [
        ("lib/libreims_vgpu.so", "gpu/lib/libreims_vgpu.so"),
        ("bin/reims-vgpu-compile", "gpu/bin/reims-vgpu-compile"),
        ("lib/guest/reims-graphics.bundle", "gpu/reims-graphics.bundle"),
        ("lib/guest/reims-graphics.build.json", "gpu/reims-graphics.build.json"),
        ("lib/guest-mac", "guest-mac"),
    ] {
        copy(&stage.join(from), &out.join(to))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oneios-release-base-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn commit(root: &Path, message: &str) -> String {
        git_ok(root, &["add", "-A"]).unwrap();
        git_ok(
            root,
            &[
                "-c",
                "user.name=Release Test",
                "-c",
                "user.email=release-test@example.invalid",
                "commit",
                "-q",
                "--no-gpg-sign",
                "-m",
                message,
            ],
        )
        .unwrap();
        super::super::checked_output(&mut git(root, &["rev-parse", "HEAD"])).unwrap()
    }

    #[test]
    fn a_changed_source_marks_its_carried_part_and_documentation_does_not() {
        let root = temp("changed");
        git_ok(&root, &["init", "-q"]).unwrap();
        fs::create_dir_all(root.join("userland/metal")).unwrap();
        fs::write(root.join("userland/metal/a.m"), "1").unwrap();
        let first = commit(&root, "first");
        fs::write(root.join("userland/metal/README.md"), "words").unwrap();
        fs::write(root.join("other"), "x").unwrap();
        commit(&root, "docs");
        assert!(changed_parts(&root, &first).unwrap().is_empty());
        fs::write(root.join("userland/metal/a.m"), "2").unwrap();
        commit(&root, "source");
        assert_eq!(changed_parts(&root, &first).unwrap(), ["the Adreno plug-ins"]);
        assert!(changed_parts(&root, &"0".repeat(40)).unwrap_err().contains("is not in this checkout"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_base_without_its_checksum_is_refused_before_unpacking() {
        let root = temp("checksum");
        let archive = root.join("runtime.tar.zst");
        fs::write(&archive, b"not a package").unwrap();
        assert!(unpack(&root, &archive).unwrap_err().contains(".sha256"));
        fs::write(root.join("runtime.tar.zst.sha256"), format!("{}  runtime.tar.zst\n", "0".repeat(64))).unwrap();
        assert!(unpack(&root, &archive).unwrap_err().contains("does not match"));
        assert!(!root.join("out").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
