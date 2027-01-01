//! The Galaxy S24 Ultra's standalone image: the phone's own One UI `system` without its apps, zygote and
//! SurfaceFlinger, whose init starts iOS (docs/port-handoff/s24u-standalone-rom.md).
//!
//! Every driver result of the native iKernel engine was obtained on this `system` next to this `vendor`, so the base
//! is kept and only what an Android UI needs is taken out. The generic Treble transform does not fit this phone: it
//! comments out `class_start main` and `late_start`, which start the modem, the DSPs, cnss-daemon and the thermal
//! engine here, and strips the audio, media and network daemons iOS's bridges use.
//!
//! The result contains Samsung's files. It is for the phone the base came from and must never be published.

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::assets::{render_s24u_init, render_s24u_rc, validate_ios_build, GsiEngine};
use crate::erofs::Erofs;
use crate::ext4::{self, NodeMeta};
use crate::image::{copy_tree, dir_size_bytes, sha256_file, walk, ImageBuildReport, TempDirGuard};
use crate::sparse::{self, BlockSource};
use crate::superimg::{read_layout, LogicalPartition};
use crate::transform::{patch_init_rc_lines, set_build_prop, should_comment_init_rc_line, TransformReport};

const SYSTEM_LABEL: &str = "u:object_r:system_file:s0";
const ADB_KEYS_LABEL: &str = "u:object_r:adb_keys_file:s0";
const RUNTIME_DIR: &str = "system/etc/oneios/runtime";
const POLICY: &str = "system/etc/selinux/plat_sepolicy.cil";
/// One UI 9's `system` partition on the SM-S928B; a `super` image given as the base says its own.
const SYSTEM_PARTITION: u64 = 8_675_188_736;

/// What only an Android UI uses. The camera data, the AI models, fonts and media stay: Samsung's daemons, `lpm`
/// (the charging screen) and the camera HAL read them.
const STRIP_DIRS: &[&str] = &["system/app", "system/priv-app", "system/framework", "system/preload", "system/hidden"];

/// Services left out. `bootchecker` restarts the phone when no Android framework reports a finished boot; `lmkd` is
/// critical (init restarts the phone after four crashes) and kills only what ActivityManager registers; the others
/// are stopped in a One UI session too, or start the framework.
const STRIP_RCS: &[&str] = &[
    "bootanim.rc",
    "bootchecker.rc",
    "cameraserver.rc",
    "gpuservice.rc",
    "lmkd.rc",
    "mediaextractor.rc",
    "odsign.rc",
    "perfmond.rc",
    "surfaceflinger.rc",
    "zygote_next.rc",
];

/// What iOS's bridges and the way to a working modem, Wi-Fi and sound need. Missing: not the expected base.
const REQUIRED_RCS: &[&str] = &[
    "audioserver.rc",
    "init.sec-charger.rc",
    "mediametrics.rc",
    "mediaserver.rc",
    "netbpfload.rc",
    "netd.rc",
    "servicemanager.rc",
    "vold.rc",
];

#[derive(Clone, Debug)]
pub struct S24uOptions {
    /// `system.img` or a whole `super.img`, sparse or raw.
    pub base_image: PathBuf,
    pub out_image: PathBuf,
    pub raw_only: bool,
    pub size_mib: Option<u64>,
    /// An Apple-free runtime for the image: iOS starts from it while `/data` has none, and when that one fails.
    pub stage_runtime: Option<PathBuf>,
    /// The public keys adbd accepts. No Android UI is there to accept one later.
    pub adb_keys: Vec<PathBuf>,
    pub ios_build: String,
}

/// Whether the image leaves this path of the base out.
pub fn is_stripped(path: &str) -> bool {
    if STRIP_DIRS.contains(&path) {
        return true;
    }
    let Some(rc) = path.strip_prefix("system/etc/init/") else { return false };
    STRIP_RCS.contains(&rc)
        || rc.strip_prefix("hw/").is_some_and(|name| {
            (name.starts_with("init.zygote") || name.starts_with("init.boringssl.zygote")) && name.ends_with(".rc")
        })
}

/// The generic list without the class starts, BPF programs and statsd: those work on the phone's own `system`.
fn comment_line(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().take(2).collect();
    !matches!(words.as_slice(), ["class_start", _] | ["trigger", "load-bpf-programs"] | ["start", "statsd"])
        && should_comment_init_rc_line(line)
}

/// The declarations in a policy (CIL) that added rules can refer to.
struct Declared<'a> {
    /// Types and attributes.
    names: HashSet<&'a str>,
    /// Permissions of a class, without those of its common.
    classes: HashMap<&'a str, HashSet<&'a str>>,
    commons: HashMap<&'a str, HashSet<&'a str>>,
    common_of: HashMap<&'a str, &'a str>,
}

/// The words of a CIL statement, without its parentheses.
fn words(statement: &str) -> Vec<&str> {
    statement.split(|c: char| c.is_whitespace() || c == '(' || c == ')').filter(|w| !w.is_empty()).collect()
}

impl<'a> Declared<'a> {
    fn read(policy: &'a str) -> Self {
        let mut d = Declared {
            names: HashSet::new(),
            classes: HashMap::new(),
            commons: HashMap::new(),
            common_of: HashMap::new(),
        };
        for line in
            policy.lines().map(str::trim).filter(|l| ["(type", "(class", "(common"].iter().any(|k| l.starts_with(k)))
        {
            match words(line).as_slice() {
                ["type" | "typeattribute", name] => {
                    d.names.insert(name);
                }
                ["class", name, permissions @ ..] => {
                    d.classes.insert(name, permissions.iter().copied().collect());
                }
                ["common", name, permissions @ ..] => {
                    d.commons.insert(name, permissions.iter().copied().collect());
                }
                ["classcommon", class, common] => {
                    d.common_of.insert(class, common);
                }
                _ => {}
            }
        }
        d
    }

    fn name(&self, name: &str) -> Result<()> {
        ensure!(self.names.contains(name), "the policy does not define the type or attribute {name}");
        Ok(())
    }

    /// Init compiles the policy at boot and restarts the phone when it cannot, so an unknown word in an added rule is
    /// a phone that never starts.
    fn check(&self, rules: &str) -> Result<()> {
        for line in rules.lines().filter(|l| l.starts_with('(')) {
            match words(line).as_slice() {
                ["typepermissive", name] => self.name(name)?,
                ["typeattributeset", attribute, name] => {
                    self.name(attribute)?;
                    self.name(name)?;
                }
                ["allow", source, target, class, permissions @ ..] if !permissions.is_empty() => {
                    self.name(source)?;
                    self.name(target)?;
                    let own = self.classes.get(class).with_context(|| format!("the policy has no class {class}"))?;
                    let common = self.common_of.get(class).and_then(|c| self.commons.get(c));
                    for p in permissions {
                        ensure!(
                            own.contains(p) || common.is_some_and(|c| c.contains(p)),
                            "the policy's class {class} has no permission {p}"
                        );
                    }
                }
                _ => bail!("the added policy rule {line:?} cannot be checked"),
            }
        }
        Ok(())
    }
}

const SU_RULES: &str = "\
(typepermissive su)
(typeattributeset mlstrustedsubject (su))
(allow init su (process (transition siginh rlimitinh noatsecure)))
(allow adbd adbd (process (setcurrent)))
(allow adbd su (process (dyntransition)))
(allow domain su (process (sigchld signull getattr)))
(allow domain su (fd (use)))
(allow domain su (binder (call transfer)))
(allow domain su (fifo_file (ioctl read write getattr append lock)))
(allow domain su (unix_stream_socket (connectto ioctl read write getattr getopt setopt shutdown)))
(allow domain su (unix_dgram_socket (sendto ioctl read write getattr getopt setopt)))
(allow domain su (dir (getattr open read search)))
(allow domain su (file (getattr open read)))
(allow domain su (lnk_file (getattr read)))
";

/// Add a usable `su` domain to a `user` build's policy, which declares the type and grants it nothing.
///
/// These are the rules an `userdebug` build has (init and adbd may enter it, it is permissive) and the ones KernelSU
/// adds for its own domain on this phone today: the HALs and daemons may answer calls, use descriptors and reap
/// children that come from it. No other domain gains anything of anybody else.
pub fn patch_policy(policy: &str) -> Result<String> {
    const MARK: &str = "; OneiOS standalone: the domain of the service that runs iOS";
    if policy.contains(MARK) {
        return Ok(policy.to_owned());
    }
    Declared::read(policy).check(SU_RULES)?;
    let mut out = policy.trim_end().to_owned();
    out.push('\n');
    out.push_str(MARK);
    out.push('\n');
    out.push_str(SU_RULES);
    Ok(out)
}

/// Public adb keys for `/adb_keys`, without their comments (which name a person and a computer).
fn adb_keys(files: &[PathBuf]) -> Result<String> {
    let mut out = String::new();
    for path in files {
        let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        ensure!(!text.contains("PRIVATE KEY"), "{} is a private key: give the .pub file", path.display());
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let key = line.split_whitespace().next().unwrap_or_default();
            let valid = key.len() > 600 && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b));
            ensure!(valid, "{} does not hold an adb public key", path.display());
            out.push_str(key);
            out.push_str(" oneios\n");
        }
    }
    ensure!(
        !out.is_empty(),
        "--device s24u needs --adb-key FILE (usually ~/.android/adbkey.pub): without it nothing can reach the phone"
    );
    Ok(out)
}

fn prop<'a>(props: &'a str, key: &str) -> Option<&'a str> {
    props.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
}

/// The base must be this phone's: the stripped lists, the partition and the vendor side were read from it.
fn check_base(props: &str) -> Result<String> {
    let model = prop(props, "ro.product.system.model").unwrap_or_default();
    let name = prop(props, "ro.product.system.name").unwrap_or_default();
    ensure!(
        model.starts_with("SM-S928") && name.starts_with("e3q"),
        "the base is {model:?} ({name:?}), not a Galaxy S24 Ultra's system image"
    );
    let build = prop(props, "ro.build.version.incremental").context("the base has no build number")?;
    ensure!(prop(props, "ro.build.version.sdk") == Some("37"), "only One UI 9 (Android 17) bases are supported");
    Ok(build.to_owned())
}

struct Tree<'a> {
    root: &'a Path,
    added: Vec<NodeMeta>,
}

impl Tree<'_> {
    fn label(&mut self, path: &str, mode: u16, label: &str) {
        let xattrs = vec![("security.selinux".to_owned(), format!("{label}\0").into_bytes())];
        self.added.push(NodeMeta { path: path.to_owned(), mode, uid: 0, gid: 0, xattrs });
    }

    fn file(&mut self, path: &str, content: &str, mode: u16, label: &str) -> Result<()> {
        let to = self.root.join(path);
        // Never write through a link of the base (/adb_keys points into /product).
        if fs::symlink_metadata(&to).is_ok() {
            fs::remove_file(&to).with_context(|| format!("replace {}", to.display()))?;
        }
        fs::write(&to, content).with_context(|| format!("write {}", to.display()))?;
        self.label(path, 0o100000 | mode, label);
        Ok(())
    }
}

/// Turn an extracted `system` into the standalone one. Returns what was added or replaced, with its metadata.
pub fn transform(root: &Path, opts: &S24uOptions) -> Result<(TransformReport, String, Vec<NodeMeta>)> {
    validate_ios_build(&opts.ios_build)?;
    let keys = adb_keys(&opts.adb_keys)?;
    let sys = root.join("system");
    let prop_file = sys.join("build.prop");
    let props = fs::read_to_string(&prop_file).with_context(|| format!("read {}", prop_file.display()))?;
    let build = check_base(&props)?;
    for rc in REQUIRED_RCS {
        ensure!(sys.join("etc/init").join(rc).is_file(), "the base has no /system/etc/init/{rc}");
    }
    ensure!(sys.join("bin/lpm").is_file(), "the base has no /system/bin/lpm (charging while off)");
    let mut report = TransformReport {
        sys_dir: sys.clone(),
        engine: GsiEngine::Ikernel.as_str().to_owned(),
        ios_build: opts.ios_build.clone(),
        seclabel: Some("u:r:su:s0".to_owned()),
        ..TransformReport::default()
    };
    // An extraction that already skipped them has nothing left here.
    let mut paths = Vec::new();
    walk(root, &mut |p| {
        if is_stripped(p) {
            paths.push(p.to_owned());
        }
    })?;
    for path in paths {
        let at = root.join(&path);
        if at.is_dir() {
            fs::remove_dir_all(&at)?;
            report.removed_dirs += 1;
        } else {
            fs::remove_file(&at)?;
            report.removed_rcs += 1;
        }
    }
    report.kept_apex = fs::read_dir(sys.join("apex")).map_or(0, Iterator::count);

    let mut tree = Tree { root, added: Vec::new() };
    let init_rc = sys.join("etc/init/hw/init.rc");
    let text = fs::read_to_string(&init_rc).with_context(|| format!("read {}", init_rc.display()))?;
    for class in ["main", "late_start"] {
        ensure!(text.contains(&format!("class_start {class}")), "init.rc does not start the class {class}");
    }
    let (text, count) = patch_init_rc_lines(&text, comment_line);
    fs::write(&init_rc, text)?;
    report.init_rc_patched_lines = count;

    let policy_file = root.join(POLICY);
    let policy = fs::read_to_string(&policy_file).with_context(|| format!("read {}", policy_file.display()))?;
    let patched = patch_policy(&policy)?;
    // init uses the policy the vendor compiled as long as these sums match, and compiles the CIL files otherwise.
    fs::write(sys.join("etc/selinux/plat_sepolicy_and_mapping.sha256"), format!("{:x}\n", Sha256::digest(&patched)))?;
    fs::write(&policy_file, patched)?;

    tree.file("system/etc/init/oneios-treble.rc", &render_s24u_rc(), 0o644, SYSTEM_LABEL)?;
    tree.file("system/bin/oneios-treble-init", &render_s24u_init(), 0o755, SYSTEM_LABEL)?;
    tree.file("adb_keys", &keys, 0o644, ADB_KEYS_LABEL)?;

    for (key, value) in [
        ("ro.oneios.treble.standalone", "1"),
        ("ro.oneios.treble.device", "s24u"),
        ("ro.oneios.treble.engine", GsiEngine::Ikernel.as_str()),
        ("ro.oneios.treble.ios_build", opts.ios_build.as_str()),
        // adbd as root, only for the keys of /adb_keys.
        ("ro.debuggable", "1"),
        ("ro.adb.secure", "1"),
        ("service.adb.root", "1"),
    ] {
        set_build_prop(&prop_file, key, value)?;
    }
    Ok((report, build, tree.added))
}

fn embed_runtime(root: &Path, runtime: &Path) -> Result<Vec<NodeMeta>> {
    let to = root.join(RUNTIME_DIR);
    copy_tree(runtime, &to)?;
    let mut tree = Tree { root, added: Vec::new() };
    tree.label("system/etc/oneios", 0o040755, SYSTEM_LABEL);
    tree.label(RUNTIME_DIR, 0o040755, SYSTEM_LABEL);
    let mut paths = Vec::new();
    walk(&to, &mut |p| paths.push(p.to_owned()))?;
    for p in paths {
        let meta = fs::symlink_metadata(to.join(&p))?;
        let mode = if meta.is_dir() {
            0o040755
        } else if meta.file_type().is_symlink() {
            0o120777
        } else if is_executable(&meta) {
            0o100755
        } else {
            0o100644
        };
        tree.label(&format!("{RUNTIME_DIR}/{p}"), mode, SYSTEM_LABEL);
    }
    Ok(tree.added)
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

/// Build the image. Reads the base only; nothing is downloaded and no phone is touched.
pub fn build_image(opts: &S24uOptions) -> Result<ImageBuildReport> {
    // The cheap refusals first: unpacking takes minutes.
    adb_keys(&opts.adb_keys)?;
    if let Some(dir) = &opts.stage_runtime {
        ensure!(dir.is_dir(), "runtime stage directory not found: {}", dir.display());
        if let Some(lacks) = crate::kit::check(dir)? {
            eprintln!("warning: {lacks}");
        }
        if let Err(stop) = oneios_package::pack::check(dir) {
            bail!("refusing to embed runtime stage into the image: {stop:?}");
        }
    }
    write_image(opts)
}

fn write_image(opts: &S24uOptions) -> Result<ImageBuildReport> {
    let parent = opts.out_image.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;
    let stage = oneios_common::progress::stage_pipeline(
        "Build the S24 Ultra standalone image",
        &["Read the base", "Extract system", "Transform & embed runtime", "Write ext4 & labels", "Convert & checksum"],
    );

    stage.enter_stage(0);
    let image = sparse::open(&opts.base_image)?;
    let base_format = crate::image::detect_image_format(&opts.base_image)?;
    let part;
    let (source, partition): (&dyn BlockSource, u64) = if read_layout(image.as_ref()).is_ok() {
        part = LogicalPartition::open(image.as_ref(), "system")?;
        (&part, part.len())
    } else {
        (image.as_ref(), SYSTEM_PARTITION)
    };
    let erofs =
        Erofs::open(source).with_context(|| format!("{} holds no stock (EROFS) system", opts.base_image.display()))?;
    let entries = erofs.list(&is_stripped)?;

    let work = parent.join(format!(".oneios-s24u-work-{}", std::process::id()));
    let _guard = TempDirGuard(work.clone());
    let root = work.join("rootfs");
    fs::create_dir_all(&root)?;
    stage.enter_stage(1);
    erofs.extract(&entries, &root)?;

    stage.enter_stage(2);
    let (transform, base_build, mut added) = transform(&root, opts)?;
    if let Some(dir) = &opts.stage_runtime {
        added.extend(embed_runtime(&root, dir)?);
    }
    let mut nodes: Vec<NodeMeta> = entries
        .into_iter()
        .map(|e| NodeMeta { path: e.path, mode: e.mode, uid: e.uid, gid: e.gid, xattrs: e.xattrs })
        .filter(|n| fs::symlink_metadata(root.join(&n.path)).is_ok() && !added.iter().any(|a| a.path == n.path))
        .collect();
    nodes.extend(added);

    stage.enter_stage(3);
    let content = dir_size_bytes(&root)?;
    let size = match opts.size_mib {
        Some(mib) => mib << 20,
        // Room for the inode tables and block maps of a read-only file system.
        None => (content + content / 20 + (64 << 20)).next_multiple_of(4 << 20),
    };
    ensure!(
        size <= partition,
        "the image would be {} MiB, the system partition has {} MiB",
        size >> 20,
        partition >> 20
    );
    // Not in the tree: e2fsprogs makes it.
    nodes.push(NodeMeta {
        path: "lost+found".to_owned(),
        mode: 0o040700,
        uid: 0,
        gid: 0,
        xattrs: vec![("security.selinux".to_owned(), b"u:object_r:rootfs:s0\0".to_vec())],
    });
    let raw = work.join("system.raw.img");
    ext4::build(&root, &nodes, &raw, size, &work)?;
    fs::copy(root.join(POLICY), suffixed(&opts.out_image, ".plat_sepolicy.cil"))?;

    stage.enter_stage(4);
    if opts.raw_only {
        fs::rename(&raw, &opts.out_image)?;
    } else {
        sparse::write_sparse(sparse::open(&raw)?.as_ref(), &opts.out_image)?;
    }
    let sha256 = sha256_file(&opts.out_image)?;
    stage.finish();
    let report = ImageBuildReport {
        out_image: opts.out_image.clone(),
        sha256: sha256.clone(),
        size_bytes: fs::metadata(&opts.out_image)?.len(),
        sparse: !opts.raw_only,
        base_format,
        embedded_runtime: opts.stage_runtime.is_some(),
        transform,
        device: Some("s24u".to_owned()),
        base_build: Some(base_build),
        redistributable: false,
    };
    let name = opts.out_image.file_name().and_then(|s| s.to_str()).unwrap_or("system.img");
    fs::write(suffixed(&opts.out_image, ".sha256"), format!("{sha256}  {name}\n"))?;
    fs::write(suffixed(&opts.out_image, ".json"), serde_json::to_string_pretty(&report)? + "\n")?;
    Ok(report)
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROPS: &str = "ro.build.version.sdk=37\nro.build.version.incremental=S928BXXTEST\nro.debuggable=0\n\
ro.product.system.model=SM-S928B\nro.product.system.name=e3qxxx\n";
    const POLICY_CIL: &str = "\
(common file (ioctl read write getattr lock append open))
(common socket (ioctl read write getattr shutdown getopt setopt sendto))
(class process (transition sigchld signull getattr noatsecure siginh rlimitinh dyntransition setcurrent ))
(class fd (use ))
(class binder (call transfer ))
(class dir (search ))
(classcommon dir file)
(class file (entrypoint ))
(classcommon file file)
(class lnk_file ())
(classcommon lnk_file file)
(class fifo_file ())
(classcommon fifo_file file)
(class unix_stream_socket (connectto ))
(classcommon unix_stream_socket socket)
(class unix_dgram_socket ())
(classcommon unix_dgram_socket socket)
(typeattribute domain)
(typeattribute mlstrustedsubject)
(type init)
(type su)
(type adbd)
";
    const INIT_RC: &str = "\
import /system/etc/init/hw/init.${ro.zygote}.rc
on late-fs
    trigger load-bpf-programs
on zygote-start
    wait_for_prop odsign.verification.done 1
    start statsd
    start zygote
on nonencrypted
    class_start main
    class_start late_start
";

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oneios-s24u-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The base as an EROFS image: One UI's layout in small.
    fn base(props: &str) -> Vec<u8> {
        const DIR: u16 = 0o040755;
        const FILE: u16 = 0o100644;
        let rcs: Vec<String> = REQUIRED_RCS
            .iter()
            .chain(["lmkd.rc", "surfaceflinger.rc"].iter())
            .map(|r| format!("system/etc/init/{r}"))
            .collect();
        let mut files: Vec<(&str, u16, u16, &[u8])> = vec![
            ("", DIR, 0, b""),
            ("adb_keys", 0o120777, 0, b"/product/etc/security/adb_keys"),
            ("system", DIR, 0, b""),
            ("system/apex", DIR, 0, b""),
            ("system/apex/com.android.adbd.apex", FILE, 0, b"apex"),
            ("system/app", DIR, 0, b""),
            ("system/app/Calendar.apk", FILE, 0, b"apk"),
            ("system/framework", DIR, 0, b""),
            ("system/framework/framework.jar", FILE, 0, b"jar"),
            ("system/bin", 0o040751, 2000, b""),
            ("system/bin/lpm", 0o100755, 2000, b"lpm"),
            ("system/build.prop", 0o100600, 0, props.as_bytes()),
            ("system/etc", DIR, 0, b""),
            ("system/etc/selinux", DIR, 0, b""),
            (POLICY, FILE, 0, POLICY_CIL.as_bytes()),
            ("system/etc/selinux/plat_sepolicy_and_mapping.sha256", FILE, 0, b"old\n"),
            ("system/etc/init", DIR, 0, b""),
            ("system/etc/init/hw", DIR, 0, b""),
            ("system/etc/init/hw/init.rc", 0o100750, 2000, INIT_RC.as_bytes()),
            ("system/etc/init/hw/init.zygote64.rc", FILE, 0, b"service zygote /x\n"),
        ];
        files.extend(rcs.iter().map(|p| (p.as_str(), FILE, 0u16, &b"service x /x\n"[..])));
        crate::erofs::tests::pack(&files)
    }

    fn options(dir: &Path) -> S24uOptions {
        let key = dir.join("adbkey.pub");
        fs::write(&key, format!("{} somebody@a-computer\n", "QAAA".repeat(175))).unwrap();
        S24uOptions {
            base_image: dir.join("base.img"),
            out_image: dir.join("out/system.img"),
            raw_only: false,
            size_mib: None,
            stage_runtime: None,
            adb_keys: vec![key],
            ios_build: "24C69".to_owned(),
        }
    }

    #[test]
    fn builds_a_labelled_image_from_a_stock_system() {
        if std::process::Command::new(ext4::tool_path("debugfs")).arg("-V").output().is_err() {
            eprintln!("skipped: no e2fsprogs");
            return;
        }
        let dir = temp("build");
        let mut opts = options(&dir);
        fs::write(&opts.base_image, base(PROPS)).unwrap();
        let runtime = dir.join("runtime");
        crate::kit::tests::stand_in(&runtime, "#!/system/bin/sh\n");
        for bin in ["xnuhost", "ikernel", "ikernel-gpuhost"] {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(runtime.join("bin").join(bin), fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        opts.stage_runtime = Some(runtime);
        // Not OneiOS's own iOS code: only the image is under test.
        assert!(build_image(&opts).unwrap_err().to_string().contains("refusing to embed"));
        let report = write_image(&opts).unwrap();
        assert_eq!(report.base_build.as_deref(), Some("S928BXXTEST"));
        assert!(report.sparse && report.embedded_runtime && !report.redistributable);
        assert_eq!(detect(&opts.out_image), crate::image::ImageFormat::AndroidSparse);

        // Read the result back as the phone would see it.
        let raw = dir.join("raw.img");
        let src = sparse::open(&opts.out_image).unwrap();
        let mut bytes = vec![0u8; src.len() as usize];
        src.read_at(0, &mut bytes).unwrap();
        fs::write(&raw, bytes).unwrap();
        let ask = |cmd: &str| {
            let out = std::process::Command::new(ext4::tool_path("debugfs"))
                .args(["-R", cmd, raw.to_str().unwrap()])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
        };
        for gone in
            ["app", "framework", "etc/init/lmkd.rc", "etc/init/surfaceflinger.rc", "etc/init/hw/init.zygote64.rc"]
        {
            assert!(ask(&format!("stat /system/{gone}")).contains("not found"), "{gone}");
        }
        let init = ask("stat /system/etc/init/hw/init.rc");
        assert!(init.contains("Mode:  0750") && init.contains("Group:  2000"), "{init}");
        let service = ask("stat /system/bin/oneios-treble-init");
        assert!(service.contains("Mode:  0755") && service.contains("User:     0"), "{service}");
        assert!(ask(&format!("stat /{RUNTIME_DIR}/bin/ikernel")).contains("Mode:  0755"));
        assert!(ask(&format!("ea_get /{RUNTIME_DIR}/bin/ikernel security.selinux")).contains(SYSTEM_LABEL));
        assert!(ask("stat /adb_keys").contains("Type: regular"));
        assert!(ask("ea_get /adb_keys security.selinux").contains(ADB_KEYS_LABEL));
        let keys = ask("cat /adb_keys");
        assert!(keys.contains(" oneios\n") && !keys.contains("somebody"), "{keys}");
        let props = ask("cat /system/build.prop");
        assert!(props.contains("ro.debuggable=1") && props.contains("ro.adb.secure=1"), "{props}");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn detect(path: &Path) -> crate::image::ImageFormat {
        crate::image::detect_image_format(path).unwrap()
    }

    #[test]
    fn init_rc_keeps_the_classes_the_modem_and_wifi_are_in() {
        let (rc, _) = patch_init_rc_lines(INIT_RC, comment_line);
        for kept in [
            "    class_start main\n",
            "    class_start late_start\n",
            "    trigger load-bpf-programs\n",
            "    start statsd\n",
        ] {
            assert!(rc.contains(kept), "{kept}: {rc}");
        }
        for gone in
            ["\nimport /system/etc/init/hw/init.${ro.zygote}.rc", "\n    start zygote", "\n    wait_for_prop odsign"]
        {
            assert!(!rc.contains(gone), "{gone}: {rc}");
        }
    }

    #[test]
    fn policy_opens_su_only_and_once() {
        let once = patch_policy(POLICY_CIL).unwrap();
        assert!(once.starts_with(POLICY_CIL) && once.contains("(typepermissive su)"));
        assert_eq!(patch_policy(&once).unwrap(), once);
        for line in once[POLICY_CIL.len()..].lines().filter(|l| l.starts_with("(allow")) {
            let words: Vec<&str> = line.split(' ').collect();
            assert!(words[2] == "su" || line == "(allow adbd adbd (process (setcurrent)))", "{line}");
        }
        // A word init's compiler would not know is a phone that does not start.
        for (gone, want) in [
            ("(type su)\n", "attribute su"),
            ("(typeattribute mlstrustedsubject)\n", "mlstrustedsubject"),
            ("(class binder (call transfer ))\n", "no class binder"),
            ("(classcommon fifo_file file)\n", "fifo_file has no permission"),
            (" dyntransition", "process has no permission dyntransition"),
        ] {
            assert!(POLICY_CIL.contains(gone), "{gone}");
            let err = patch_policy(&POLICY_CIL.replace(gone, "")).unwrap_err().to_string();
            assert!(err.contains(want), "{gone}: {err}");
        }
    }

    #[test]
    fn refuses_other_phones_missing_keys_and_private_keys() {
        let dir = temp("refuse");
        let mut opts = options(&dir);
        for (props, want) in [
            (PROPS.replace("SM-S928B", "SM-S918B"), "not a Galaxy S24 Ultra"),
            (PROPS.replace("sdk=37", "sdk=36"), "only One UI 9"),
        ] {
            fs::write(&opts.base_image, base(&props)).unwrap();
            let err = format!("{:#}", build_image(&opts).unwrap_err());
            assert!(err.contains(want), "{err}");
        }
        opts.adb_keys.clear();
        assert!(build_image(&opts).unwrap_err().to_string().contains("--adb-key"));
        let key = dir.join("adbkey");
        fs::write(&key, "-----BEGIN PRIVATE KEY-----\n").unwrap();
        opts.adb_keys.push(key);
        assert!(build_image(&opts).unwrap_err().to_string().contains("private key"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The text files of a real phone: `ONEIOS_S24U_SYSTEM` names a folder with its `etc/init` and `etc/selinux`, and
    /// `ONEIOS_S24U_OUT` gets the changed `init.rc` and policy.
    #[test]
    fn patches_the_real_init_rc_and_policy_when_given() {
        let (Some(from), Some(to)) = (std::env::var_os("ONEIOS_S24U_SYSTEM"), std::env::var_os("ONEIOS_S24U_OUT"))
        else {
            return;
        };
        let (from, to) = (PathBuf::from(from), PathBuf::from(to));
        for rc in REQUIRED_RCS {
            assert!(from.join("etc/init").join(rc).is_file(), "{rc}");
        }
        let missing: Vec<_> = STRIP_RCS.iter().filter(|r| !from.join("etc/init").join(r).is_file()).collect();
        assert!(missing.is_empty(), "not on the phone: {missing:?}");
        let text = fs::read_to_string(from.join("etc/init/hw/init.rc")).unwrap();
        fs::write(to.join("init.rc"), patch_init_rc_lines(&text, comment_line).0).unwrap();
        let policy = fs::read_to_string(from.join("etc/selinux/plat_sepolicy.cil")).unwrap();
        fs::write(to.join("plat_sepolicy.cil"), patch_policy(&policy).unwrap()).unwrap();
    }
}
