use super::*;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;

#[test]
fn the_script_writes_no_sysfs_file_but_the_one_that_suspends_charging() {
    let guard = Guard::phone(30, false, true);
    let script = guard.install_and("start");
    assert!(!script.contains('@') || script.lines().filter(|l| l.contains('@')).all(|l| l.contains("@@")), "{script}");
    let code: Vec<&str> = script
        .lines()
        .map(|l| l.split_once(" # ").map_or(l, |(code, _)| code))
        .filter(|l| !l.starts_with('#'))
        .collect();
    for forbidden in ["/sys/power", "scaling_", "cpufreq", "kgsl", "wake_lock", "reboot", "svc ", "setprop", "tee "] {
        assert!(!code.iter().any(|l| l.contains(forbidden)), "{forbidden}");
    }
    // every redirection goes to the folder, to a descriptor or to the one node
    let target = regex::Regex::new(r#"[0-9]?>\s*("?[^\s;&)]+)"#).unwrap();
    for line in &code {
        for to in target.captures_iter(line).map(|c| c.get(1).unwrap().as_str()) {
            let ok = to.starts_with("\"$D/") || to == "\"$NODE\"" || to == "/dev/null";
            assert!(ok, "{to} in {line}");
        }
    }
    assert_eq!(code.iter().filter(|l| l.contains("/sys/")).count(), 1, "one sysfs folder, the battery's");
    assert!(script.contains("NODE=$B/batt_slate_mode"));
    assert!(script.len() < 60_000, "adb takes the script in one pipe write");
}

#[test]
fn the_fixed_time_covers_the_samples_and_little_more() {
    for seconds in [5, 30, 900] {
        let guard = Guard::phone(seconds, false, true);
        assert_eq!(guard.max, seconds + 18);
        assert!(guard
            .script()
            .contains(&format!("RUN={seconds} SETTLE=3 MAX={} GRACE=10 DETACHED=0 SUSPEND=1", seconds + 18)));
    }
    assert!(Guard::phone(30, true, false).script().contains("DETACHED=1 SUSPEND=0"));
}

#[test]
fn the_report_counts_drain_as_positive() {
    let mut text = String::from(
        "@@state ended\n@@outcome restored=ok value=0 why=the measurement is complete\n@@before 78 332 Discharging\n\
         @@after 77 340 Not charging\n@@node 0\n@@now 77 340 Charging\n@@sleep sleep\n@@thermal [ 1.0] thermal: 30 s\n@@samples\n",
    );
    for i in 0..100 {
        text += &format!("{}.{:02} -{} 4000000\n", 100 + i / 5, i % 5 * 20, 500 + i);
    }
    text += "120.0 -5\n@@end\n";
    let report = Report::parse(&text).unwrap();
    assert_eq!(report.samples.len(), 100, "the line cut short is left out");
    assert!(report.restored && report.charging_is_back() && report.sleeps_itself);
    assert_eq!(report.now.status, "Charging");
    assert_eq!(report.after.status, "Not charging");
    let drain = Spread::of(report.samples.iter().map(Sample::drain));
    assert_eq!((drain.mean, drain.median, drain.p95), (2198.0, 2198.0, 2376.0));
    let said = report.text();
    assert!(said.contains("mean 2198 mW, median 2198 mW, p95 2376 mW (550 mA at 4.00 V"), "{said}");
    assert!(said.contains("78%, 33.2 C before, 77%, 34.0 C after") && !said.contains("warning"), "{said}");
    assert!(report.csv().contains("\n100.00,-500,4000000,2000.0\n"));

    assert!(Report::parse(text.trim_end().trim_end_matches("@@end")).is_err(), "a report cut short");
    let micro = Report::parse("@@samples\n1.0 -600000 4000000\n2.0 100000 4000000\n@@end\n").unwrap();
    assert_eq!(micro.samples[0].drain(), 2400.0);
    assert!(micro.text().contains("1 samples show current into the battery"));
    assert!(!micro.charging_is_back());
}

#[test]
fn spread_of_few_values() {
    assert_eq!(Spread::of([].into_iter()), Spread::default());
    assert_eq!(Spread::of([3.0].into_iter()), Spread { mean: 3.0, median: 3.0, p95: 3.0 });
    assert_eq!(Spread::of([4.0, 1.0].into_iter()), Spread { mean: 2.5, median: 2.5, p95: 4.0 });
}

// ---------------------------------------------------------------- the script itself, against a stand-in battery

const FILES: [(&str, &str); 6] = [
    ("batt_slate_mode", "0"),
    ("capacity", "80"),
    ("temp", "310"),
    ("current_now", "-512"),
    ("voltage_now", "4100000"),
    ("status", "Discharging"),
];

/// A battery folder, the script in its own folder beside it, and the shell that runs it.
struct Stand {
    root: PathBuf,
    shell: &'static str,
    suspend: bool,
    _temp: oneios_common::job::Temp,
}

impl Stand {
    fn new(name: &str, shell: &'static str) -> Self {
        let file = shell.replace('/', "_");
        let root = std::env::temp_dir().join(format!("oneios-power-{name}{file}-{}", std::process::id()));
        fs::create_dir_all(root.join("battery")).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        let temp = oneios_common::job::temp(&root);
        for (name, value) in FILES {
            fs::write(root.join("battery").join(name), format!("{value}\n")).unwrap();
        }
        if !Path::new("/usr/bin/setsid").exists() {
            // macOS has none; the phone's forks too when its caller leads a process group
            let setsid = root.join("bin/setsid");
            let perl = "#!/bin/sh\nexec perl -e 'use POSIX; exit 0 if fork; POSIX::setsid(); exec @ARGV' -- \"$@\"\n";
            fs::write(&setsid, perl).unwrap();
            fs::set_permissions(&setsid, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Stand { root, shell, suspend: true, _temp: temp }
    }

    fn set(&self, name: &str, value: &str) {
        fs::write(self.root.join("battery").join(name), format!("{value}\n")).unwrap();
    }

    fn mode(&self) -> String {
        fs::read_to_string(self.root.join("battery/batt_slate_mode")).unwrap().trim().to_owned()
    }

    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.root.join("run").join(name)).unwrap_or_default().trim().to_owned()
    }

    fn script(&self, mode: &str, seconds: u64, max: u64, grace: u64, detached: bool) -> String {
        Guard {
            dir: self.root.join("run").to_str().unwrap(),
            battery: self.root.join("battery").to_str().unwrap(),
            log: self.root.join("xnuhost.log").to_str().unwrap(),
            shell: self.shell,
            seconds,
            settle: 0,
            max,
            grace,
            detached,
            suspend: self.suspend,
        }
        .install_and(mode)
    }

    fn command(&self, script: &str) -> Command {
        let path = format!("{}:{}", self.root.join("bin").display(), std::env::var("PATH").unwrap());
        let mut cmd = Command::new(self.shell);
        cmd.env("PATH", path).args(["-c", script]);
        cmd
    }

    fn run(&self, script: &str) -> String {
        let out = self.command(script).stdin(Stdio::null()).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn start(&self, seconds: u64, max: u64, grace: u64, detached: bool) {
        let said = self.run(&self.script("start", seconds, max, grace, detached));
        assert!(said.contains("@@STARTED"), "{said} {}", self.file("watchdog.err"));
    }

    fn wait(&self, what: &str, seconds: u64, done: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(seconds);
        while !done() {
            let (state, why) = (self.file("state"), self.file("outcome"));
            assert!(Instant::now() < until, "{} {what}: mode {}, state {state}, {why}", self.shell, self.mode());
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn suspended(&self) {
        self.wait("charging suspended", 15, || self.mode() == "1" && self.file("state") == "measuring");
    }

    /// Charging is back, the watchdog said so, and the battery's other files are as they were.
    fn restored(&self, seconds: u64, why: &str) {
        self.wait("charging restored", seconds, || self.file("state") == "ended");
        let outcome = self.file("outcome");
        assert!(outcome.starts_with("restored=ok value=0 ") && outcome.contains(why), "{}: {outcome}", self.shell);
        self.untouched();
    }

    fn untouched(&self) {
        assert_eq!(self.mode(), "0", "{}", self.shell);
        let mut left: Vec<_> =
            fs::read_dir(self.root.join("battery")).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left.len(), FILES.len(), "{left:?}");
        for name in ["current_now", "voltage_now", "status"] {
            let want = FILES.iter().find(|f| f.0 == name).unwrap().1;
            assert_eq!(fs::read_to_string(self.root.join("battery").join(name)).unwrap().trim(), want);
        }
    }

    fn kill(&self, name: &str, signal: i32) {
        let pid = self.file(&format!("{name}.pid")).split(' ').next().unwrap().parse().unwrap();
        // SAFETY: a signal to a process this test started.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }
}

/// Every shell here that the script may meet a relative of: mksh is the phone's; ksh too has a `sleep` of its own.
fn on_each_shell(name: &str, test: impl Fn(&Stand) + Sync) {
    std::thread::scope(|scope| {
        for shell in ["/bin/sh", "/bin/dash", "/bin/ksh", "/bin/mksh"] {
            if Path::new(shell).exists() {
                let (test, stand) = (&test, Stand::new(name, shell));
                scope.spawn(move || test(&stand));
            }
        }
    });
}

#[test]
fn a_whole_measurement_restores_and_reports() {
    on_each_shell("whole", |stand| {
        fs::write(stand.root.join("xnuhost.log"), "[ 1.0] a\n[ 2.0] thermal: 30 s: x; battery 31.0 C\n").unwrap();
        stand.start(3, 30, 20, false);
        stand.suspended();
        let again = stand.run(&stand.script("start", 3, 30, 20, false));
        assert!(again.contains("@@REFUSED a measurement is running"), "{again}");
        stand.restored(15, "the measurement is complete");
        let report = Report::parse(&stand.run(&stand.script("report", 3, 30, 20, false))).unwrap();
        assert!(report.restored && report.charging_is_back() && report.samples.len() >= 5, "{report:?}");
        assert_eq!(report.before, Condition::parse("80 310 Discharging"));
        assert!(report.samples.iter().all(|s| (s.drain() - 2099.2).abs() < 0.01));
        assert!(report.thermal.contains("battery 31.0 C"));
    });
}

#[test]
fn killing_the_parent_brings_charging_back() {
    on_each_shell("parent", |stand| {
        // The host's session: it starts the measurement, then carries the heartbeat, all in one process group.
        let run = stand.root.join("run/power.sh");
        let script =
            format!("{}\n{} {} beat", stand.script("start", 60, 90, 3, false), stand.shell, run.to_str().unwrap());
        let mut parent =
            stand.command(&script).stdin(Stdio::piped()).stdout(Stdio::piped()).process_group(0).spawn().unwrap();
        let mut to = parent.stdin.take().unwrap();
        let began = Instant::now();
        let mut beat = 0;
        // well past the grace: the heartbeat is what keeps charging suspended
        while began.elapsed() < Duration::from_secs(7) {
            beat += 1;
            writeln!(to, "{beat}").unwrap();
            std::thread::sleep(Duration::from_millis(500));
        }
        assert_eq!((stand.mode(), stand.file("state")), ("1".into(), "measuring".into()), "{}", stand.shell);
        let group = parent.id() as i32;
        for signal in [libc::SIGHUP, libc::SIGKILL] {
            // SAFETY: the process group this test made.
            unsafe { libc::killpg(group, signal) };
        }
        parent.wait().unwrap();
        stand.restored(12, "no heartbeat");
    });
}

#[test]
fn either_process_restores_when_the_other_is_killed() {
    on_each_shell("killed-measure", |stand| {
        stand.start(60, 90, 60, false);
        stand.suspended();
        stand.kill("measure", libc::SIGKILL);
        stand.restored(10, "the measurement was killed");
    });
    on_each_shell("killed-watchdog", |stand| {
        stand.start(60, 90, 60, false);
        stand.suspended();
        stand.kill("watchdog", libc::SIGKILL);
        stand.wait("charging restored", 10, || stand.mode() == "0" && !stand.file("finished").is_empty());
        assert_eq!(stand.file("finished"), "the watchdog was killed");
        stand.untouched();
    });
}

#[test]
fn signals_restore() {
    for (name, signal) in [("term", libc::SIGTERM), ("int", libc::SIGINT)] {
        on_each_shell(name, |stand| {
            // dash has no job control without a terminal, so it cannot trap SIGINT: the end of the samples restores
            let dash = fs::canonicalize(stand.shell).unwrap().ends_with("dash");
            let seconds = if dash && signal == libc::SIGINT { 6 } else { 60 };
            for (process, why) in
                [("watchdog", "the watchdog got a signal"), ("measure", "the measurement got a signal")]
            {
                stand.start(seconds, 90, 60, false);
                stand.suspended();
                stand.kill("watchdog", libc::SIGHUP);
                stand.kill(process, signal);
                stand.restored(20, if seconds == 60 { why } else { "the " });
            }
        });
    }
}

#[test]
fn the_fixed_time_ends_a_detached_measurement() {
    on_each_shell("fixed", |stand| {
        stand.start(60, 5, 1, true);
        stand.suspended();
        stand.restored(15, "the fixed maximum of 5 s");
    });
}

#[test]
fn a_limit_passed_meanwhile_restores() {
    on_each_shell("limits", |stand| {
        for (name, value, back, why) in [
            ("temp", "401", "310", "above 40 C"),
            ("capacity", "24", "80", "below 25%"),
            ("temp", "", "310", "unreadable"),
        ] {
            stand.start(60, 90, 60, false);
            stand.suspended();
            stand.set(name, value);
            stand.restored(10, why);
            stand.set(name, back);
        }
    });
}

#[test]
fn it_refuses_before_it_touches_charging() {
    on_each_shell("refuse", |stand| {
        for (name, value, why) in [
            ("capacity", "24", "the battery is at 24%, below 25%"),
            ("temp", "401", "the battery is at 40 C, above 40 C"),
            ("temp", "?", "temperature cannot be read"),
        ] {
            let good = FILES.iter().find(|f| f.0 == name).unwrap().1;
            stand.set(name, value);
            let said = stand.run(&stand.script("start", 5, 30, 10, false));
            assert!(said.contains("@@REFUSED") && said.contains(why), "{said}");
            stand.set(name, good);
            stand.untouched();
        }
        stand.set("batt_slate_mode", "1");
        let said = stand.run(&stand.script("start", 5, 30, 10, false));
        assert!(said.contains("@@REFUSED batt_slate_mode is already 1"), "{said}");
        // what the one-off script left behind: nothing recorded, charging off
        let said = stand.run(&stand.script("restore", 5, 30, 10, false));
        assert!(said.contains("@@OUTCOME restored=ok value=0 why=by hand"), "{said}");
        stand.untouched();
    });
}

#[test]
fn restore_by_hand_ends_a_measurement() {
    on_each_shell("hand", |stand| {
        stand.start(60, 90, 60, true);
        stand.suspended();
        let said = stand.run(&stand.script("restore", 5, 30, 10, false));
        assert!(said.contains("@@OUTCOME restored=ok value=0"), "{said}");
        stand.wait("the measurement gone", 5, || !stand.file("finished").is_empty());
        stand.untouched();
    });
}

#[test]
fn the_heartbeat_follows_a_command_and_reopens_a_dropped_link() {
    let stand = Stand::new("follow", "/bin/sh");
    stand.start(60, 90, 20, false);
    let run = stand.root.join("run/power.sh");
    let mut opened = 0;
    let open = || {
        opened += 1;
        let mut cmd = Command::new("/bin/sh");
        if opened == 1 {
            cmd.args(["-c", "exit 1"]); // adb while the phone is away
        } else {
            cmd.arg(&run).arg("beat");
        }
        Link::spawn(cmd)
    };
    let command: Vec<String> =
        ["/bin/sh", "-c", "sleep 1; [ \"$ANDROID_SERIAL\" = phone ] && exit 7"].map(String::from).into();
    let status = follow(open, &command, "phone", Instant::now() + Duration::from_secs(40)).unwrap();
    assert_eq!(status, Some(7));
    assert!(opened >= 2);
    stand.restored(5, "the measurement is complete");
}

#[test]
fn charging_is_left_alone_unless_it_is_asked_for() {
    for shell in ["/bin/sh", "/bin/dash", "/bin/ksh", "/bin/mksh"].into_iter().filter(|s| Path::new(s).exists()) {
        for node in [true, false] {
            let mut stand = Stand::new(if node { "left" } else { "no-node" }, shell);
            stand.suspend = false;
            let file = stand.root.join("battery/batt_slate_mode");
            // Limits protect a battery that is not charged; here they would only stop a hot bench.
            stand.set("capacity", "12");
            stand.set("temp", "440");
            if !node {
                fs::remove_file(&file).unwrap();
            }
            let written = || fs::metadata(&file).ok().map(|m| m.modified().unwrap());
            let before = written();
            stand.start(2, 30, 20, false);
            stand.wait("the samples", 15, || stand.file("state") == "ended");
            assert!(stand.file("outcome").contains("why=the measurement is complete"), "{}", stand.file("outcome"));
            assert_eq!(written(), before, "{shell}: batt_slate_mode was written");
            let report = Report::parse(&stand.run(&stand.script("report", 2, 30, 20, false))).unwrap();
            assert!(report.charging_is_back() && !report.suspended && report.samples.len() >= 4, "{report:?}");
            let said = report.text();
            assert!(said.contains("charging left as it was") && !said.contains("warning: the battery said"), "{said}");
        }
    }
    let plugged = "@@suspend 0\n@@before 80 310 Charging\n@@sleep sleep\n@@samples\n1.0 -500 4000000\n@@end\n";
    assert!(Report::parse(plugged).unwrap().text().contains("the battery said \"Charging\""));
}
