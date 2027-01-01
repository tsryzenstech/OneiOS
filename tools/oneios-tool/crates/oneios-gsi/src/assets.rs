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
const S24U_RC: &str = include_str!("../../../../../scripts/treble/oneios-s24u.rc");
const S24U_INIT: &str = include_str!("../../../../../scripts/treble/oneios-s24u-init.sh");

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

/// `/system/etc/init/oneios-treble.rc` of the Galaxy S24 Ultra's standalone image.
pub fn render_s24u_rc() -> String {
    S24U_RC.to_owned()
}

/// `/system/bin/oneios-treble-init` of the Galaxy S24 Ultra's standalone image.
pub fn render_s24u_init() -> String {
    S24U_INIT.to_owned()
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

    /// Runs the S24 Ultra's service script against a fake phone. `xnuhost` is `body`, with `$S` the session folder, `$F`
    /// the fake root and `$N` the number of the start. Returns the script's log, the properties it set and the starts.
    #[cfg(unix)]
    fn run_s24u(tag: &str, setup: &dyn Fn(&Path), body: &str) -> (String, String, usize) {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("oneios-s24u-init-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let put = |path: &str, text: &str| {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        for tool in ["getprop", "sync", "mount", "getevent"] {
            put(&format!("stub/{tool}"), "#!/bin/sh\nexit 0\n");
        }
        for tool in ["ip", "iptables"] {
            put(
                &format!("stub/{tool}"),
                &format!("#!/bin/sh\necho \"{tool} $*\" >> {}/props\nexit 1\n", dir.display()),
            );
        }
        put("stub/setprop", &format!("#!/bin/sh\necho \"$*\" >> {}/props\n", dir.display()));
        put("stub/unshare", "#!/bin/sh\nshift\nexec \"$@\"\n");
        let xnuhost = format!(
            "#!/bin/sh\n[ \"$1\" != --ro-bind ] || exit 0\nF={0}\nS=$F/stage/session\necho \"$*\" >> $F/starts\n\
             N=$(wc -l < $F/starts)\n{body}\n",
            dir.display()
        );
        for root in ["stage/runtime", "embedded"] {
            put(&format!("{root}/bin/xnuhost"), &xnuhost);
            put(&format!("{root}/bin/ikernel"), "#!/bin/sh\n");
        }
        put("stage/ikernel-root/sbin/launchd", "#!/bin/sh\n");
        put("sys/class/power_supply/battery/temp", "300\n");
        put("sys/class/power_supply/battery/lrp", "300\n");
        put("sys/class/power_supply/battery/capacity", "80\n");
        put("sys/class/power_supply/battery/status", "Discharging\n");
        put("sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq", "2000000\n");
        put("sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq", "2000000\n");
        put("sys/devices/system/cpu/cpufreq/policy0/cpuinfo_min_freq", "300000\n");
        put("sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq", "900000\n");
        put("sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit", "-1\n");
        put("proc/self/mountinfo", "30 1 0:1 / /data rw - f2fs x rw\n");
        fs::create_dir_all(dir.join("proc/self/ns")).unwrap();
        fs::create_dir_all(dir.join("proc/1/ns")).unwrap();
        symlink("mnt:[2]", dir.join("proc/self/ns/mnt")).unwrap();
        symlink("mnt:[1]", dir.join("proc/1/ns/mnt")).unwrap();
        setup(&dir);
        let at = |name: &str| dir.join(name).display().to_string();
        let script = render_s24u_init()
            .replace("STAGE=/data/local/tmp/oneios", &format!("STAGE={}", at("stage")))
            .replace("SYS=/sys", &format!("SYS={}", at("sys")))
            .replace("PROC=/proc", &format!("PROC={}", at("proc")))
            .replace("SELF=/system/bin/oneios-treble-init", &format!("SELF={}", at("init.sh")))
            .replace("EMBEDDED=/system/etc/oneios/runtime", &format!("EMBEDDED={}", at("embedded")))
            .replace("TICK=5", "TICK=1")
            .replace("GRACE=20", "GRACE=2")
            .replace("PACE_LOOKS=8", "PACE_LOOKS=2")
            .replace("HOLD_LOOKS=0", "HOLD_LOOKS=4")
            .replace("/dev/kmsg", &at("kmsg"))
            .replace("/system/bin/sh ", "bash ")
            // The stage is bound over /data in the session's namespace.
            .replace("base=/data\n", &format!("base={}\n", at("stage")))
            .replace("/data/", &format!("{}/", at("stage")))
            .replace(&format!("$STAGE{}/", at("stage")), "$STAGE/data/");
        fs::write(dir.join("init.sh"), script).unwrap();
        let status = std::process::Command::new("bash")
            .arg(dir.join("init.sh"))
            .env("PATH", format!("{}:{}", at("stub"), std::env::var("PATH").unwrap()))
            .stdout(std::process::Stdio::null())
            .status()
            .unwrap();
        let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap_or_default();
        let log = read("stage/logs/standalone.log") + &read("stage/logs/xnuhost.log");
        assert!(status.success(), "{status}: {log}");
        let out = (log, read("props"), read("starts").lines().count());
        fs::remove_dir_all(&dir).unwrap();
        out
    }

    /// Runs until the script stops it, and then lets the battery cool.
    #[cfg(unix)]
    const UNTIL_STOPPED: &str = "trap 'cat $F/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq >> $F/props; \
echo 410 > $F/sys/class/power_supply/battery/temp; exit 0' TERM\nn=0\nwhile [ $n -lt 300 ]; do sleep 0.1; n=$((n + 1)); done\nexit 9";

    #[cfg(unix)]
    #[test]
    fn s24u_stops_ios_at_55_degrees_and_starts_it_again_when_cool() {
        let body = format!(
            "touch $S/ready\n[ $N = 1 ] || exit 0\necho 555 > $F/sys/class/power_supply/battery/temp\n{UNTIL_STOPPED}"
        );
        let (log, props, starts) = run_s24u("hot", &|_| (), &body);
        assert!(log.contains("stopping iOS: hot (battery 555"), "{log}");
        assert!(props.contains("1200000"), "the 60 % ceiling must hold until iOS has ended: {props}");
        assert_eq!(starts, 2, "{log}");
        assert!(props.contains("sys.powerctl shutdown,userrequested"), "{props}");
    }

    /// What the One UI switch does for the start of a session: a slower CPU until iOS is up, and the ceiling
    /// Samsung's camera library leaves behind lifted again.
    #[cfg(unix)]
    #[test]
    fn s24u_paces_the_start_and_lifts_samsungs_ceiling() {
        let limit = |dir: &Path| {
            fs::write(dir.join("sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"), "1843200\n").unwrap();
        };
        let body = "touch $S/ready\nC=$F/sys/devices/system/cpu\nread_all() { echo \"$1 $(cat $C/cpufreq/policy0/scaling_max_freq \
$C/cpufreq/policy0/scaling_min_freq $C/cpufreq_limit/cpufreq_max_limit | \
tr '\\n' ' ')\" >> $F/props; }\nread_all first\nsleep 3.5\nread_all later\nexit 0";
        let (log, props, _) = run_s24u("pace", &limit, body);
        assert!(props.contains("first 1240000 300000 1843200 "), "{props} {log}");
        assert!(props.contains("later 2000000 300000 -1 "), "{props} {log}");
        assert!(log.contains("CPU cap 62 %") && log.contains("iOS is starting"), "{log}");

        let off = |dir: &Path| {
            fs::create_dir_all(dir.join("stage/config")).unwrap();
            fs::write(dir.join("stage/config/xnuhost.conf"), "standalone-boot-pace=0\n").unwrap();
        };
        let (log, props, _) = run_s24u("nopace", &off, body);
        assert!(props.contains("first 2000000 ") && !log.contains("62 %"), "{props} {log}");
    }

    #[cfg(unix)]
    #[test]
    fn s24u_clears_what_a_killed_session_left() {
        let left = |dir: &Path| {
            for (path, text) in [
                ("stage/data/ikernel-scratch/hotspot/hostapd.conf", "wpa_passphrase\n"),
                ("sys/class/leds/led:switch_0/brightness", "1\n"),
                ("proc/sys/net/ipv4/ip_forward", "1\n"),
            ] {
                fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
                fs::write(dir.join(path), text).unwrap();
            }
            // Only this phone has the rules: `iptables` finds them.
            let stub = dir.join("stub/iptables");
            fs::write(stub, format!("#!/bin/sh\necho \"iptables $*\" >> {}/props\n", dir.display())).unwrap();
        };
        let body = "echo \"files $(ls $F/stage/data/ikernel-scratch | wc -l) led $(cat $F/sys/class/leds/led:switch_0/brightness) \
forward $(cat $F/proc/sys/net/ipv4/ip_forward)\" | tr -s ' ' >> $F/props\n\
touch $S/ready\nexit 0";
        let (log, props, _) = run_s24u("left", &left, body);
        assert!(props.contains("files 0 led 0 forward 0"), "{props} {log}");
        for rule in [
            "iptables -w 5 -t filter -D INPUT -i swlan0 -j oneios_hs_in",
            "iptables -w 5 -t mangle -D FORWARD -o swlan0 -j oneios_hs_mss",
            "iptables -w 5 -t nat -D POSTROUTING -j oneios_hs_nat",
            "iptables -w 5 -t nat -X oneios_hs_nat",
            "ip -4 route flush table 210",
        ] {
            assert!(props.contains(rule), "{rule}: {props}");
        }

        // Nothing left behind: nothing is touched.
        let (_, props, _) = run_s24u("clean", &|_| (), "touch $S/ready\nexit 0");
        assert!(!props.contains("oneios_hs_nat") && !props.contains("ip -4"), "{props}");
    }

    #[cfg(unix)]
    #[test]
    fn s24u_powers_off_when_the_battery_stays_hot_or_runs_empty() {
        let hot = |dir: &Path| fs::write(dir.join("sys/class/power_supply/battery/temp"), "610\n").unwrap();
        let (log, props, starts) = run_s24u("boiling", &hot, "exit 0");
        assert_eq!(starts, 0, "{log}");
        assert!(props.contains("sys.powerctl shutdown,thermal,battery"), "{props} {log}");

        let empty = |dir: &Path| fs::write(dir.join("sys/class/power_supply/battery/capacity"), "0\n").unwrap();
        let (log, props, _) = run_s24u("empty", &empty, &format!("touch $S/ready\n{UNTIL_STOPPED}"));
        assert!(props.contains("sys.powerctl shutdown,battery"), "{props} {log}");
    }

    #[cfg(unix)]
    #[test]
    fn s24u_watches_the_battery_while_ios_is_off() {
        let hot = |dir: &Path| {
            fs::remove_file(dir.join("stage/ikernel-root/sbin/launchd")).unwrap();
            fs::write(dir.join("sys/class/power_supply/battery/temp"), "605\n").unwrap();
        };
        let (log, props, starts) = run_s24u("held-hot", &hot, "exit 0");
        assert!(starts == 0 && log.contains("no iOS in"), "{log}");
        assert!(props.contains("sys.oneios.standalone.held 1"), "{props}");
        assert!(props.contains("sys.powerctl shutdown,thermal,battery"), "{props} {log}");
    }

    #[cfg(unix)]
    #[test]
    fn s24u_reads_the_batterys_reason_from_the_log_of_xnuhost() {
        // The battery has cooled again by the time the script looks: still the safeguard, not the owner's wish.
        let body = format!(
            "touch $S/ready\n[ $N = 1 ] || exit 0\necho 'BATTERY SAFEGUARD: battery 55.1 C'\n\
             echo 'OneiOS.app requested return to Android' > $S/return.request\n{UNTIL_STOPPED}"
        );
        let (log, _, starts) = run_s24u("reason", &|_| (), &body);
        assert!(log.contains("stopping iOS: hot"), "{log}");
        assert_eq!(starts, 2, "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn s24u_ends_on_a_request_and_restarts_when_ios_restarts() {
        let request = format!("touch $S/ready\n[ $N = 2 ] || exit 3\necho x > $S/return.request\n{UNTIL_STOPPED}");
        let (log, props, starts) = run_s24u("ask", &|_| (), &request);
        assert_eq!(starts, 2, "{log}");
        assert!(props.contains("sys.powerctl shutdown,userrequested"), "{props} {log}");

        let stay = |dir: &Path| {
            fs::create_dir_all(dir.join("stage/config")).unwrap();
            fs::write(dir.join("stage/config/xnuhost.conf"), "standalone-end = stay\n").unwrap();
        };
        let (log, props, _) = run_s24u("stay", &stay, &request);
        assert!(log.contains("iOS stays off") && !props.contains("powerctl"), "{props} {log}");
    }

    #[cfg(unix)]
    #[test]
    fn s24u_falls_back_to_the_images_runtime_and_then_leaves_adb_only() {
        let (log, props, starts) = run_s24u("broken", &|_| (), "exit 2");
        assert_eq!(starts, 4, "{log}");
        assert!(log.contains("using the system image's own"), "{log}");
        assert!(log.contains("iOS stays off: 4 starts in a row failed"), "{log}");
        assert!(!props.contains("powerctl"), "{props}");
    }

    /// A start that crashes the phone: every boot runs the script afresh, with only the count on /data left.
    #[cfg(unix)]
    #[test]
    fn s24u_ends_a_loop_of_starts_that_crash_the_phone() {
        let left_by = |count: &'static str| {
            move |dir: &Path| {
                fs::create_dir_all(dir.join("stage/control")).unwrap();
                fs::write(dir.join("stage/control/standalone.failures"), count).unwrap();
            }
        };
        // The fourth start uses the image's runtime and is counted before it can take the phone down.
        let (log, _, starts) = run_s24u("loop3", &left_by("3\n"), "cat $F/stage/control/standalone.failures\nexit 2");
        assert!(log.contains("using the system image's own") && log.contains("start 4)"), "{log}");
        assert!(log.lines().any(|l| l == "4"), "{log}");
        assert_eq!(starts, 1, "{log}");
        let (log, _, starts) = run_s24u("loop4", &left_by("4\n"), "exit 2");
        assert!(starts == 0 && log.contains("4 starts in a row failed"), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn s24u_starts_without_a_namespace_and_skips_ios_on_volume_down() {
        let shared = |dir: &Path| {
            fs::write(dir.join("proc/self/mountinfo"), "30 1 0:1 / /data rw shared:5 - f2fs x rw\n").unwrap();
        };
        let (log, _, starts) = run_s24u("shared", &shared, "touch $S/ready\necho \"$*\"\nexit 0");
        assert!(log.contains("no mount namespace of its own") && log.contains("--set ikernel-root="), "{log}");
        assert_eq!(starts, 1, "{log}");

        let held = |dir: &Path| {
            let stub = dir.join("stub/getevent");
            fs::write(stub, "#!/bin/sh\necho '    KEY (0001): KEY_VOLUMEDOWN*   KEY_POWER'\n").unwrap();
        };
        let (log, _, starts) = run_s24u("held", &held, "exit 0");
        assert!(starts == 0 && log.contains("Volume Down was held"), "{log}");
    }

    #[test]
    fn s24u_service_keeps_the_generic_name_and_outlives_ios() {
        let rc = render_s24u_rc();
        // `phone gsi recover` looks for exactly this line.
        assert!(rc.lines().any(|l| l == "service oneios_treble /system/bin/sh /system/bin/oneios-treble-init"));
        // /product sets another USB mode, and adb is the only way in: this must not depend on the service.
        assert!(rc.contains("\non boot\n    setprop sys.usb.config adb\n"));
        assert!(rc.contains("    class late_start\n") && rc.contains("    seclabel u:r:su:s0\n"));
        assert!(rc.contains("    oom_score_adjust -1000\n") && rc.contains("    oneshot\n"));
        let init = render_s24u_init();
        // init ends iOS with the service's group: it must not run on without its battery watch.
        assert!(!init.contains("/sys/fs/cgroup") && !init.contains("$SYS/fs/cgroup"));
        assert!(init.contains("STOP_AT=550\n"), "the battery safeguard's threshold must stay 55 C");
        assert!(!init.contains("/sys/power/") && !init.contains("$SYS/power/"));
    }
}
