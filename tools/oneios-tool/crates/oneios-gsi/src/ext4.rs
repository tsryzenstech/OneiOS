//! Builds an ext4 image from a folder and gives every path the owner, mode, label and capabilities it must have.
//!
//! `mke2fs -d` takes them from the host's files, where they are the builder's own user's and no SELinux label exists.
//! `debugfs` then writes the wanted values into the finished image: no root, fakeroot or `e2fsdroid` needed, and it
//! works the same on Linux and macOS.

use anyhow::{bail, ensure, Context, Result};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What one path of the image must have. `path` has no leading slash; the root is "".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeMeta {
    pub path: String,
    /// The full `st_mode`, type bits included.
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub xattrs: Vec<(String, Vec<u8>)>,
}

/// The features every kernel of the supported phones mounts; nothing the newest e2fsprogs turns on by itself.
const FEATURES: &str = "none,ext_attr,dir_index,filetype,extent,64bit,flex_bg,sparse_super,large_file,huge_file,\
dir_nlink,extra_isize";

/// Find an e2fsprogs tool. Homebrew keeps its copies out of `PATH`, where a Mac with the Android SDK has only an
/// `mke2fs` that cannot fill an image from a folder, so the Homebrew ones win.
pub fn tool_path(name: &str) -> OsString {
    ["/opt/homebrew/opt/e2fsprogs", "/usr/local/opt/e2fsprogs"]
        .iter()
        .flat_map(|keg| ["sbin", "bin"].map(|dir| Path::new(keg).join(dir).join(name)))
        .find(|path| path.is_file())
        .map_or_else(|| name.into(), PathBuf::into_os_string)
}

fn run(name: &str, args: &[&str]) -> Result<std::process::Output> {
    Command::new(tool_path(name))
        .args(args)
        .output()
        .with_context(|| format!("cannot run {name} (install e2fsprogs; on a Mac: brew install e2fsprogs)"))
}

fn text(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| format!("{} is not a UTF-8 path", path.display()))
}

/// Files to write before debugfs runs, with their content.
type ValueFiles = Vec<(PathBuf, Vec<u8>)>;

/// The debugfs commands that apply `nodes`, and the xattr values they read from files.
fn metadata_script(nodes: &[NodeMeta], values_dir: &Path) -> Result<(String, ValueFiles)> {
    let mut script = String::new();
    let mut values: HashMap<&[u8], usize> = HashMap::new();
    let mut files = Vec::new();
    for node in nodes {
        ensure!(!node.path.contains(['\n', '"']), "/{}: this name cannot be passed to debugfs", node.path);
        let path = &node.path;
        writeln!(script, "set_inode_field \"/{path}\" mode 0{:o}", node.mode)?;
        writeln!(script, "set_inode_field \"/{path}\" uid {}", node.uid)?;
        writeln!(script, "set_inode_field \"/{path}\" gid {}", node.gid)?;
        for (name, value) in &node.xattrs {
            let next = values.len();
            let index = *values.entry(value).or_insert(next);
            let file = values_dir.join(format!("v{index}"));
            writeln!(script, "ea_set -f \"{}\" \"/{path}\" {name}", text(&file)?)?;
            if index == next {
                files.push((file, value.clone()));
            }
        }
    }
    Ok((script, files))
}

/// Everything debugfs reports is an error, except its version banner.
fn debugfs_errors(stderr: &str) -> Vec<&str> {
    stderr.lines().filter(|l| !l.trim().is_empty() && !l.starts_with("debugfs 1.")).collect()
}

fn apply_metadata(image: &Path, nodes: &[NodeMeta], work: &Path) -> Result<()> {
    let dir = work.join("metadata");
    fs::create_dir_all(&dir)?;
    let (script, values) = metadata_script(nodes, &dir)?;
    for (path, value) in values {
        fs::write(&path, value).with_context(|| format!("write {}", path.display()))?;
    }
    let file = dir.join("script");
    fs::write(&file, script)?;
    let out = run("debugfs", &["-w", "-f", text(&file)?, text(image)?])?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    let errors = debugfs_errors(&stderr);
    if !out.status.success() || !errors.is_empty() {
        bail!(
            "debugfs could not set the owners and labels: {}",
            errors.iter().take(5).copied().collect::<Vec<_>>().join("; ")
        );
    }
    Ok(())
}

/// Make `image` (`size` bytes, volume name "/system" as Android mounts it) from `tree` with exactly the metadata of
/// `nodes`. Every path of `tree` must be in `nodes`: one without a label would be unusable to Android.
pub fn build(tree: &Path, nodes: &[NodeMeta], image: &Path, size: u64, work: &Path) -> Result<()> {
    let known: std::collections::HashSet<&str> = nodes.iter().map(|n| n.path.as_str()).collect();
    let mut missing = Vec::new();
    crate::image::walk(tree, &mut |rel| {
        if !known.contains(rel) {
            missing.push(rel.to_owned());
        }
    })?;
    ensure!(missing.is_empty(), "no owner and label known for /{}", missing[0]);

    fs::File::create(image).with_context(|| format!("create {}", image.display()))?.set_len(size)?;
    let out = run(
        "mke2fs",
        &[
            "-q",
            "-F",
            "-t",
            "ext4",
            "-O",
            FEATURES,
            "-b",
            "4096",
            "-I",
            "256",
            "-m",
            "0",
            "-L",
            "/",
            "-d",
            text(tree)?,
            text(image)?,
        ],
    )?;
    ensure!(out.status.success(), "mke2fs failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    apply_metadata(image, nodes, work)?;
    let out = run("e2fsck", &["-fn", text(image)?])?;
    ensure!(
        out.status.success(),
        "the finished image is damaged: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_modes_labels_and_capabilities_reach_the_image() {
        if run("debugfs", &["-V"]).is_err() || run("mke2fs", &["-V"]).is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("oneios-ext4-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        fs::create_dir_all(tree.join("system/bin")).unwrap();
        fs::write(tree.join("system/bin/a tool"), b"x").unwrap();
        let label = |v: &str| ("security.selinux".to_owned(), format!("{v}\0").into_bytes());
        let node =
            |path: &str, mode: u16, gid: u32, xattrs: Vec<_>| NodeMeta { path: path.into(), mode, uid: 0, gid, xattrs };
        let dir_label = || vec![label("u:object_r:system_file:s0")];
        let mut nodes = vec![
            node("", 0o040755, 0, vec![label("u:object_r:rootfs:s0")]),
            node("system", 0o040755, 0, dir_label()),
            node("system/bin", 0o040751, 2000, dir_label()),
        ];
        let img = dir.join("img");
        // A path nobody described must stop the build.
        let err = build(&tree, &nodes, &img, 8 << 20, &dir).unwrap_err();
        assert!(err.to_string().contains("a tool"), "{err}");
        nodes.push(node(
            "system/bin/a tool",
            0o104750,
            70_000,
            vec![label("u:object_r:su_exec:s0"), ("security.capability".to_owned(), vec![0, 1, 2, 0, 3])],
        ));
        build(&tree, &nodes, &img, 8 << 20, &dir).unwrap();

        let ask = |cmd: &str| {
            let out = run("debugfs", &["-R", cmd, img.to_str().unwrap()]).unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        let stat = ask("stat \"/system/bin/a tool\"");
        assert!(stat.contains("Mode:  04750"), "{stat}");
        assert!(stat.contains("User:     0   Group: 70000"), "{stat}");
        assert!(ask("ea_get \"/system/bin/a tool\" security.selinux").contains("u:object_r:su_exec:s0"));
        assert!(ask("ea_get -x \"/system/bin/a tool\" security.capability").contains("00 01 02 00 03"));
        assert!(ask("stat /system/bin").contains("Mode:  0751"));
        assert!(ask("ea_get / security.selinux").contains("u:object_r:rootfs:s0"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn debugfs_complaints_are_errors() {
        assert!(debugfs_errors("debugfs 1.47.4 (6-Mar-2025)\n").is_empty());
        assert_eq!(debugfs_errors("debugfs 1.47.4 (6-Mar-2025)\n/x: File not found by ext2_lookup \n").len(), 1);
    }

    /// A whole real partition (`ONEIOS_EROFS_IMAGE`) written as ext4 and read back: every owner, mode and label.
    #[test]
    fn a_real_partition_survives_the_move_when_one_is_given() {
        let Some(from) = std::env::var_os("ONEIOS_EROFS_IMAGE") else { return };
        let dir = std::env::temp_dir().join(format!("oneios-ext4-real-{}", std::process::id()));
        fs::create_dir_all(dir.join("tree")).unwrap();
        let src = crate::sparse::open(Path::new(&from)).unwrap();
        let erofs = crate::erofs::Erofs::open(src.as_ref()).unwrap();
        let entries = erofs.list(&|_| false).unwrap();
        erofs.extract(&entries, &dir.join("tree")).unwrap();
        let nodes: Vec<NodeMeta> = entries
            .into_iter()
            .map(|e| NodeMeta { path: e.path, mode: e.mode, uid: e.uid, gid: e.gid, xattrs: e.xattrs })
            .collect();
        let size = (crate::image::dir_size_bytes(&dir.join("tree")).unwrap() * 11 / 10 + (64 << 20)) & !4095;
        let img = dir.join("img");
        build(&dir.join("tree"), &nodes, &img, size, &dir).unwrap();

        let mut script = String::new();
        for n in &nodes {
            script += &format!("stat \"/{0}\"\nea_get \"/{0}\" security.selinux\n", n.path);
        }
        fs::write(dir.join("ask"), script).unwrap();
        let out = run("debugfs", &["-f", dir.join("ask").to_str().unwrap(), img.to_str().unwrap()]).unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let got: Vec<&str> = text.split("debugfs: stat ").skip(1).collect();
        assert_eq!(got.len(), nodes.len());
        for (n, got) in nodes.iter().zip(got) {
            let squeezed = got.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(squeezed.contains(&format!("Mode: {:04o} ", n.mode & 0o7777)), "{n:?} {squeezed}");
            assert!(squeezed.contains(&format!("User: {} Group: {} ", n.uid, n.gid)), "{n:?} {squeezed}");
            for (name, value) in &n.xattrs {
                let label = String::from_utf8_lossy(value);
                assert!(
                    name != "security.selinux" || squeezed.contains(label.trim_end_matches('\0')),
                    "{n:?} {squeezed}"
                );
            }
        }
        eprintln!("{} paths", nodes.len());
        fs::remove_dir_all(&dir).unwrap();
    }
}
