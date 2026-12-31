//! Canonical Project Treble GSI init assets (`oneios-treble.rc` and `oneios-treble-init`),
//! embedded from `scripts/treble/` and parameterized for engine, iOS build, and SELinux policy.

use anyhow::{bail, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const DEFAULT_IOS_BUILD: &str = "24C69";

const TREBLE_RC_TEMPLATE: &str = include_str!("../../../../../scripts/treble/oneios-treble.rc");
const TREBLE_INIT_TEMPLATE: &str = include_str!("../../../../../scripts/treble/oneios-treble-init.sh");

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GsiEngine {
    /// Native iKernel runtime (default: full CPU/RAM/GPU resources, zero Gunyah virtualization).
    #[default]
    Ikernel,
    /// Legacy hosted XNU runtime (only for older non-iKernel test images).
    Xnu,
}

impl GsiEngine {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ikernel => "ikernel",
            Self::Xnu => "xnu",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SeclabelMode {
    /// Use `su` where the target policy makes it permissive (userdebug/eng); `u:r:init:s0` everywhere else.
    #[default]
    Auto,
    /// Force `seclabel u:r:su:s0` (LineageOS / rooted AOSP builds with `su` domain).
    Su,
    /// Force `seclabel u:r:init:s0` (stock AOSP / TrebleDroid builds without `su` domain).
    Init,
    /// Omit `seclabel` line (inherit init's default transition).
    None,
}

/// Whether the `/system` tree's policy has a `su` domain a service can really run in.
///
/// A `user` build also declares the type (`(type su)`, seen on One UI 9 / Android 17) but grants it nothing: init
/// cannot start a service there and the service could do nothing. Only `userdebug`/`eng` policies and the profiles
/// that add their own rules make it permissive, which is what is checked.
pub fn rootfs_has_su_sepolicy(sys_dir: &Path) -> bool {
    [
        "etc/selinux/plat_sepolicy.cil",
        "system_ext/etc/selinux/system_ext_sepolicy.cil",
        "product/etc/selinux/product_sepolicy.cil",
    ]
    .iter()
    .filter_map(|rel| fs::read_to_string(sys_dir.join(rel)).ok())
    .any(|text| text.lines().any(|line| line.trim() == "(typepermissive su)"))
}

/// Resolve the concrete `seclabel` value (or `None` to omit the line).
pub fn resolve_seclabel(mode: SeclabelMode, sys_dir: Option<&Path>) -> Option<&'static str> {
    match mode {
        SeclabelMode::Auto => {
            if sys_dir.is_some_and(rootfs_has_su_sepolicy) {
                Some("u:r:su:s0")
            } else {
                Some("u:r:init:s0")
            }
        }
        SeclabelMode::Su => Some("u:r:su:s0"),
        SeclabelMode::Init => Some("u:r:init:s0"),
        SeclabelMode::None => None,
    }
}

/// Render `/system/etc/init/oneios-treble.rc` for the selected engine, iOS build, and SELinux label.
pub fn render_treble_rc(engine: GsiEngine, ios_build: &str, seclabel: Option<&str>) -> Result<String> {
    validate_ios_build(ios_build)?;
    let mut out = String::with_capacity(TREBLE_RC_TEMPLATE.len() + 64);
    for line in TREBLE_RC_TEMPLATE.lines() {
        if line.trim_start().starts_with("setprop ro.oneios.treble.engine ") {
            out.push_str("    setprop ro.oneios.treble.engine ");
            out.push_str(engine.as_str());
            out.push('\n');
        } else if line.trim_start().starts_with("setprop ro.oneios.treble.ios_build ") {
            out.push_str("    setprop ro.oneios.treble.ios_build ");
            out.push_str(ios_build);
            out.push('\n');
        } else if line.trim_start().starts_with("seclabel ") {
            if let Some(label) = seclabel {
                out.push_str("    seclabel ");
                out.push_str(label);
                out.push('\n');
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    Ok(out)
}

/// Render `/system/bin/oneios-treble-init` (POSIX sh entrypoint).
pub fn render_treble_init(engine: GsiEngine) -> String {
    if engine == GsiEngine::Ikernel {
        TREBLE_INIT_TEMPLATE.to_owned()
    } else {
        TREBLE_INIT_TEMPLATE.replace("[ -n \"$engine\" ] || engine=ikernel", "[ -n \"$engine\" ] || engine=xnu")
    }
}

pub fn validate_ios_build(build: &str) -> Result<()> {
    if build.is_empty() || build.len() > 24 || !build.bytes().all(|b| b.is_ascii_alphanumeric()) {
        bail!("invalid iOS build identifier '{build}' (expected e.g. 24C69 or 24B156)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_fbe_and_ikernel_24c69_rc() {
        let rc = render_treble_rc(GsiEngine::Ikernel, DEFAULT_IOS_BUILD, Some("u:r:init:s0")).unwrap();
        assert!(rc.contains("setprop ro.oneios.treble.engine ikernel"));
        assert!(rc.contains("setprop ro.oneios.treble.ios_build 24C69"));
        assert!(rc.contains("property:ro.crypto.state=encrypted"));
        assert!(rc.contains("vendor.hwcomposer-3"));
        assert!(rc.contains("oom_score_adjust 0"));
        assert!(rc.contains("seclabel u:r:init:s0"));
        assert!(!rc.contains("seclabel u:r:su:s0"));
    }

    #[test]
    fn renders_omitted_seclabel_when_none() {
        let rc = render_treble_rc(GsiEngine::Ikernel, "24C69", None).unwrap();
        assert!(!rc.contains("seclabel "));
    }

    #[test]
    fn init_script_defaults_to_ikernel_and_refuses_gunyah() {
        let init = render_treble_init(GsiEngine::Ikernel);
        assert!(init.contains("--mode ikernel"));
        assert!(init.contains("hw-backend=auto"));
        assert!(init.contains("REFUSING engine=gunyah"));
        assert!(init.contains("session-mode=takeover"));
    }

    /// Runs the rendered init script against a fake phone: `xnuhost` is `body`, nothing outside `dir` is touched.
    #[cfg(unix)]
    fn run_init(tag: &str, body: &str) -> (i32, String, std::time::Duration) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("oneios-treble-init-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let exe = |path: std::path::PathBuf, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        for tool in ["getprop", "setprop", "start", "stop", "sync"] {
            exe(dir.join("stub").join(tool), "#!/bin/sh\nexit 0\n");
        }
        exe(dir.join("stage/runtime/bin/xnuhost"), &format!("#!/bin/sh\nS={}/stage/session\n{body}\n", dir.display()));
        exe(dir.join("stage/runtime/bin/ikernel"), "#!/bin/sh\n");
        exe(dir.join("stage/ikernel-root/sbin/launchd"), "#!/bin/sh\n");
        fs::create_dir_all(dir.join("stage/session")).unwrap();
        fs::write(dir.join("stage/session/return.request"), "left by an earlier session\n").unwrap();
        let fake = dir.join("fake").display().to_string();
        let script = render_treble_init(GsiEngine::Ikernel)
            .replace("STAGE=/data/local/tmp/oneios", &format!("STAGE={}/stage", dir.display()))
            .replace("/sys/", &format!("{fake}/sys/"))
            .replace("/proc/", &format!("{fake}/proc/"))
            .replace("/dev/kmsg", &format!("{fake}/kmsg"))
            .replace("/config/usb_gadget", &format!("{fake}/usb_gadget"));
        fs::write(dir.join("init.sh"), script).unwrap();
        let path = format!("{}:{}", dir.join("stub").display(), std::env::var("PATH").unwrap());
        let begun = std::time::Instant::now();
        let status = std::process::Command::new("sh")
            .arg(dir.join("init.sh"))
            .env("PATH", path)
            .env("ONEIOS_GUARD_TICK", "1")
            .env("ONEIOS_GUARD_GRACE", "2")
            .status()
            .unwrap();
        let log = fs::read_to_string(dir.join("stage/logs/treble-init.log")).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        (status.code().unwrap_or(-1), log, begun.elapsed())
    }

    #[cfg(unix)]
    #[test]
    fn standalone_init_ends_ios_on_a_return_request() {
        // What the battery safeguard does at 55 C: write the request and keep running until somebody stops it.
        let (rc, log, _) = run_init(
            "return",
            "trap 'exit 0' TERM\necho 'battery' > $S/return.request\nn=0\nwhile [ $n -lt 300 ]; do sleep 0.1; n=$((n + 1)); done\nexit 9",
        );
        assert_eq!(rc, 0, "{log}");
        assert!(log.contains("return requested: battery; stopping iOS"), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn standalone_init_kills_an_xnuhost_that_ignores_the_stop() {
        let (rc, log, took) = run_init(
            "stuck",
            "trap '' TERM\necho 'battery' > $S/return.request\nn=0\nwhile [ $n -lt 300 ]; do sleep 0.1; n=$((n + 1)); done\nexit 9",
        );
        assert_eq!(rc, 137, "{log}");
        assert!(log.contains("killing it"), "{log}");
        assert!(took < std::time::Duration::from_secs(25));
    }

    #[cfg(unix)]
    #[test]
    fn standalone_init_ignores_an_old_request_and_keeps_the_exit_code() {
        let (rc, log, _) = run_init("old", "sleep 2.5\nexit 5");
        assert_eq!(rc, 5, "{log}");
        assert!(!log.contains("return requested"), "{log}");
        assert!(log.contains("rc=5"), "{log}");
    }
}
