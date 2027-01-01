//! `phone ikernel power`: the battery's drain at rest or while a command runs.
//!
//! Charging is left alone: unplug the phone and use adb over Wi-Fi for a number that means something. Only
//! `--suspend-charging` suspends it, with Samsung's `batt_slate_mode` (a value left behind once kept a phone from
//! charging for hours), and on this phone that also drops the USB link. So nothing
//! that puts it back depends on this computer or on adb: `power/guard.sh` runs on the phone as two processes in
//! sessions of their own, a watchdog that is there before charging stops and the measurement. Each restores the value
//! when the other ends. The watchdog also restores after a fixed time, when the heartbeat this side sends stops, when
//! the battery passes a limit, and on SIGTERM or SIGINT. What only a restart of the phone, or a SIGKILL of both at
//! once, can leave behind, `--restore` puts right.
use super::refused;
use crate::adb::{last_lines, Adb, BUSYBOX};
use anyhow::{bail, ensure, Context, Result};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const GUARD: &str = include_str!("power/guard.sh");
const DIR: &str = "/data/local/tmp/oneios-power";
const BATTERY: &str = "/sys/class/power_supply/battery";
const LOG: &str = "/data/local/tmp/oneios/session/xnuhost.log";
/// Seconds the current settles after charging stops, before the first sample.
const SETTLE: u64 = 3;
/// Seconds without a new heartbeat after which the watchdog restores charging.
const GRACE: u64 = 10;
/// Seconds over the settling and the samples after which the watchdog restores charging whatever happens.
const MARGIN: u64 = 15;
const MIN_LEVEL: u32 = 25;
/// Tenths of a degree C, as the battery's `temp` file has it.
const MAX_TEMP: u32 = 400;
const BEAT: Duration = Duration::from_secs(2);

#[derive(clap::Args, Clone, Debug)]
pub struct Options {
    /// Seconds of samples, five a second. With a command, the most: the samples stop when it ends
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(5..=900))]
    seconds: u64,
    /// Save the samples as CSV (uptime in seconds, battery current in mA, voltage in uV, drain in mW)
    #[arg(long, value_name = "FILE")]
    save: Option<PathBuf>,
    /// Go on without this computer's heartbeat when the USB link drops with charging. Only the fixed time then limits
    /// how long charging stays suspended
    #[arg(long)]
    detached: bool,
    /// Suspend charging meanwhile (batt_slate_mode). The phone puts it back by itself; without this it is not touched
    #[arg(long)]
    suspend_charging: bool,
    /// Put charging back by hand, ending a measurement that runs
    #[arg(long, conflicts_with_all = ["save", "detached", "last", "command", "suspend_charging"])]
    restore: bool,
    /// Report what the last measurement left on the phone, e.g. after the link came back
    #[arg(long, conflicts_with_all = ["detached", "command", "suspend_charging"])]
    last: bool,
    /// A command to run on this computer meanwhile, after `--`
    #[arg(last = true, value_name = "COMMAND")]
    command: Vec<String>,
}

/// What the guard script is made with. The tests use a folder in place of the battery and shorter times.
struct Guard<'a> {
    dir: &'a str,
    battery: &'a str,
    log: &'a str,
    shell: &'a str,
    seconds: u64,
    settle: u64,
    max: u64,
    grace: u64,
    detached: bool,
    suspend: bool,
}

impl Guard<'static> {
    fn phone(seconds: u64, detached: bool, suspend: bool) -> Self {
        let max = seconds + SETTLE + MARGIN;
        Guard {
            dir: DIR,
            battery: BATTERY,
            log: LOG,
            shell: "sh",
            seconds,
            settle: SETTLE,
            max,
            grace: GRACE,
            detached,
            suspend,
        }
    }
}

impl Guard<'_> {
    fn script(&self) -> String {
        GUARD
            .replace("@DIR@", self.dir)
            .replace("@BATTERY@", self.battery)
            .replace("@LOG@", self.log)
            .replace("@SH@", self.shell)
            .replace("@BUSYBOX@", BUSYBOX)
            .replace("@SECONDS@", &self.seconds.to_string())
            .replace("@SETTLE@", &self.settle.to_string())
            .replace("@MAX@", &self.max.to_string())
            .replace("@GRACE@", &self.grace.to_string())
            .replace("@DETACHED@", if self.detached { "1" } else { "0" })
            .replace("@SUSPEND@", if self.suspend { "1" } else { "0" })
            .replace("@MIN_LEVEL@", &MIN_LEVEL.to_string())
            .replace("@MAX_TEMP@", &MAX_TEMP.to_string())
    }

    /// Puts the script in its folder and runs one of its modes. A new file each time: a shell reads its script as it
    /// goes, and a watchdog may still be running the old one.
    fn install_and(&self, mode: &str) -> String {
        format!(
            r#"D={dir}
if [ -L "$D" ]; then echo "@@REFUSED $D is a link"; exit 3; fi
mkdir -p "$D" && [ -O "$D" ] && chmod 700 "$D" || {{ echo "@@REFUSED $D is not root's own folder"; exit 3; }}
cat > "$D/power.new" <<'ONEIOS_POWER_GUARD'
{script}ONEIOS_POWER_GUARD
mv -f "$D/power.new" "$D/power.sh" || exit 1
{shell} "$D/power.sh" {mode} </dev/null
"#,
            dir = self.dir,
            script = self.script(),
            shell = self.shell,
        )
    }
}

// ---------------------------------------------------------------- the report

#[derive(Debug, Clone, Copy, PartialEq)]
struct Sample {
    at: f64,
    /// As the phone gives it: below 0 out of the battery.
    ma: f64,
    uv: f64,
}

impl Sample {
    /// Out of the battery, in mW.
    fn drain(&self) -> f64 {
        -self.ma * self.uv / 1e6
    }
}

/// The battery at one moment: level in %, temperature in tenths of a degree, status.
#[derive(Debug, Default, Clone, PartialEq)]
struct Condition {
    level: Option<i64>,
    temp: Option<i64>,
    status: String,
}

impl Condition {
    fn parse(text: &str) -> Self {
        let mut words = text.splitn(3, ' ');
        let mut number = || words.next().and_then(|w| w.parse().ok());
        let (level, temp) = (number(), number());
        Condition { level, temp, status: words.next().unwrap_or("-").trim().to_owned() }
    }

    fn text(&self) -> String {
        let level = self.level.map_or("?".into(), |v| format!("{v}%"));
        let temp = self.temp.map_or("?".into(), |v| format!("{:.1} C", v as f64 / 10.0));
        format!("{level}, {temp}")
    }
}

#[derive(Debug, Default, PartialEq)]
struct Report {
    state: String,
    restored: bool,
    why: String,
    /// batt_slate_mode as read for this report ("none": the phone has no such file).
    node: String,
    /// This measurement suspended charging.
    suspended: bool,
    before: Condition,
    after: Condition,
    now: Condition,
    /// The phone's shell sleeps by itself, so sampling started no process.
    sleeps_itself: bool,
    thermal: String,
    samples: Vec<Sample>,
}

impl Report {
    fn parse(text: &str) -> Result<Self> {
        let mut report = Report::default();
        let mut lines = text.lines();
        for line in lines.by_ref() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "@@state" => report.state = value.into(),
                "@@outcome" => {
                    report.restored = value.starts_with("restored=ok ");
                    report.why = value.split_once("why=").map_or("", |(_, why)| why).into();
                }
                "@@node" => report.node = value.into(),
                "@@suspend" => report.suspended = value == "1",
                "@@before" => report.before = Condition::parse(value),
                "@@after" => report.after = Condition::parse(value),
                "@@now" => report.now = Condition::parse(value),
                "@@sleep" => report.sleeps_itself = value == "sleep",
                "@@thermal" => report.thermal = value.trim().into(),
                "@@samples" => break,
                _ => {}
            }
        }
        let mut whole = false;
        for line in lines {
            if line == "@@end" {
                whole = true;
                break;
            }
            // the last line can be cut short when the measurement was killed
            let mut words = line.split_ascii_whitespace().map(str::parse::<f64>);
            if let (Some(Ok(at)), Some(Ok(ma)), Some(Ok(uv)), None) =
                (words.next(), words.next(), words.next(), words.next())
            {
                report.samples.push(Sample { at, ma, uv });
            }
        }
        ensure!(whole, "the phone's report was cut short");
        // batt_slate_mode is Samsung's, whose current_now is in mA. A driver that follows the kernel's documents gives uA.
        if report.samples.iter().any(|s| s.ma.abs() > 20_000.0) {
            report.samples.iter_mut().for_each(|s| s.ma /= 1000.0);
        }
        Ok(report)
    }

    fn charging_is_back(&self) -> bool {
        matches!(self.node.as_str(), "0" | "none")
    }

    fn text(&self) -> String {
        let mut out = String::new();
        if let (Some(first), Some(last)) = (self.samples.first(), self.samples.last()) {
            let span = last.at - first.at;
            let mut rate = String::new();
            if span > 0.0 {
                rate = format!(", {:.1} a second", (self.samples.len() - 1) as f64 / span);
            }
            let charging = if self.suspended { "charging suspended" } else { "charging left as it was" };
            let _ = writeln!(out, "power: {} samples over {span:.1} s{rate}, {charging}", self.samples.len());
            let drain = Spread::of(self.samples.iter().map(Sample::drain));
            let current = Spread::of(self.samples.iter().map(|s| -s.ma));
            let volts = Spread::of(self.samples.iter().map(|s| s.uv / 1e6));
            let _ = writeln!(
                out,
                "drain: mean {:.0} mW, median {:.0} mW, p95 {:.0} mW ({:.0} mA at {:.2} V on average)",
                drain.mean, drain.median, drain.p95, current.mean, volts.mean
            );
            let into = self.samples.iter().filter(|s| s.ma > 0.0).count();
            if into > 0 {
                let _ =
                    writeln!(out, "warning: {into} samples show current into the battery: charging was not fully off");
            }
            if !self.suspended && self.before.status != "Discharging" {
                let _ = writeln!(
                    out,
                    "warning: the battery said \"{}\", so the charger paid for a part of this: unplug the phone and \
                     measure over adb on Wi-Fi",
                    self.before.status
                );
            }
            if !self.sleeps_itself {
                let _ =
                    writeln!(out, "warning: this phone's shell starts a process per pause: part of the drain is ours");
            }
        } else {
            let _ = writeln!(out, "power: no samples");
        }
        let _ = writeln!(out, "battery: {} before, {} after", self.before.text(), self.after.text());
        if !self.thermal.is_empty() {
            let _ = writeln!(out, "session: {}", self.thermal);
        }
        let _ = writeln!(
            out,
            "charging: batt_slate_mode reads {}, battery status {}; ended by: {}",
            self.node,
            self.now.status,
            if self.why.is_empty() { "nothing recorded" } else { &self.why }
        );
        out
    }

    fn csv(&self) -> String {
        let mut out = String::from("uptime_s,current_ma,voltage_uv,drain_mw\n");
        for s in &self.samples {
            let _ = writeln!(out, "{:.2},{},{:.0},{:.1}", s.at, s.ma, s.uv, s.drain());
        }
        out
    }
}

#[derive(Debug, Default, PartialEq)]
struct Spread {
    mean: f64,
    median: f64,
    p95: f64,
}

impl Spread {
    fn of(values: impl Iterator<Item = f64>) -> Self {
        let mut v: Vec<f64> = values.collect();
        if v.is_empty() {
            return Self::default();
        }
        v.sort_by(f64::total_cmp);
        let n = v.len();
        let rank = (n * 95).div_ceil(100).max(1) - 1;
        Spread { mean: v.iter().sum::<f64>() / n as f64, median: (v[(n - 1) / 2] + v[n / 2]) / 2.0, p95: v[rank] }
    }
}

// ---------------------------------------------------------------- this computer's side

/// The one connection of a measurement: a number every two seconds, the phone's state back. A process on the phone
/// for each would be part of what is measured.
struct Link {
    child: Child,
    to: ChildStdin,
    from: Receiver<String>,
}

impl Link {
    fn open(adb: &Adb) -> Result<Self> {
        let mut cmd = adb.adb();
        cmd.arg("shell").arg(adb.root_cmd(&format!("sh {DIR}/power.sh beat")));
        Self::spawn(cmd)
    }

    fn spawn(mut cmd: Command) -> Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("cannot start the heartbeat")?;
        let to = child.stdin.take().context("no pipe to the heartbeat")?;
        let out = child.stdout.take().context("no pipe from the heartbeat")?;
        let (tx, from) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(|l| l.ok()) {
                if tx.send(line.trim().to_owned()).is_err() {
                    break;
                }
            }
        });
        Ok(Link { child, to, from })
    }

    fn send(&mut self, line: &str) -> bool {
        writeln!(self.to, "{line}").and_then(|()| self.to.flush()).is_ok()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The command measured, if one was given. It is stopped with the measurement's own failure, never left behind.
struct Load(Option<Child>);

impl Drop for Load {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Beats until the phone says the measurement ended or `until` passes. Gives the command's exit status.
fn follow(
    mut open: impl FnMut() -> Result<Link>,
    command: &[String],
    serial: &str,
    until: Instant,
) -> Result<Option<i32>> {
    let mut link = open()?;
    let mut load = Load(None);
    let mut status = None;
    let mut started = false;
    let mut beat = 0u64;
    loop {
        beat += 1;
        let mut up = link.send(&beat.to_string());
        let next = Instant::now() + BEAT;
        while up {
            match link.from.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(state) if state == "ended" => {
                    // the samples ended first (or were cut short): the command may still finish by itself
                    if let Some(child) = &mut load.0 {
                        status = child.wait()?.code().or(Some(1));
                        load.0 = None;
                    }
                    return Ok(status);
                }
                Ok(state) if state == "measuring" && !started && !command.is_empty() => {
                    started = true;
                    let child = Command::new(&command[0])
                        .args(&command[1..])
                        .env("ANDROID_SERIAL", serial)
                        .stdin(Stdio::null())
                        .spawn()
                        .with_context(|| format!("cannot start {}", command[0]))?;
                    load.0 = Some(child);
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => up = false,
            }
        }
        if let Some(child) = &mut load.0 {
            if let Some(done) = child.try_wait()? {
                status = done.code().or(Some(1));
                load.0 = None;
            }
        }
        if started && load.0.is_none() {
            // sent with every beat from here on: a link that dropped just now loses nothing
            up = up && link.send("stop");
        }
        if Instant::now() >= until {
            return Ok(status);
        }
        if !up {
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            link = open()?;
        }
    }
}

/// The phone's report, asked for again until the link is back.
fn collect(adb: &Adb, until: Instant) -> Result<Report> {
    loop {
        let ran = adb.root(&format!("sh {DIR}/power.sh report </dev/null\n"))?;
        if ran.ok() && ran.out.contains("@@end") {
            return Report::parse(&ran.out);
        }
        if Instant::now() >= until {
            bail!(
                "the phone does not answer on adb ({}). Its watchdog restores charging by itself; when adb is back, \
                 `phone ikernel power --restore` checks that and `--last` gives the samples",
                last_lines(&format!("{}{}", ran.out, ran.err), 2)
            );
        }
        std::thread::sleep(BEAT);
    }
}

fn put_back(adb: &Adb) -> Result<()> {
    let ran = adb.root(&Guard::phone(30, false, false).install_and("restore"))?;
    if let Some(why) = refused(&ran.out) {
        bail!("{why}");
    }
    let find = |key: &str| ran.out.lines().find_map(|l| l.strip_prefix(key)).unwrap_or("").to_owned();
    let (outcome, now) = (find("@@OUTCOME "), Condition::parse(&find("@@NOW ")));
    ensure!(
        ran.ok() && outcome.starts_with("restored=ok "),
        "charging was NOT restored ({}): unplug the phone and plug it in again, or restart it",
        if outcome.is_empty() { last_lines(&format!("{}{}", ran.out, ran.err), 3) } else { outcome }
    );
    println!("charging: batt_slate_mode is 0 again, read back; battery {}, status {}", now.text(), now.status);
    if now.status != "Charging" && now.status != "Full" {
        println!("It can take a few seconds to charge again. If it does not, look at the cable and the charger.");
    }
    Ok(())
}

fn finish(adb: &Adb, report: &Report, save: Option<&Path>) -> Result<()> {
    print!("{}", report.text());
    if let Some(path) = save {
        std::fs::write(path, report.csv()).with_context(|| path.display().to_string())?;
        println!("samples: {}", path.display());
    }
    if !report.charging_is_back() {
        println!("batt_slate_mode is still {}: restoring it now", report.node);
        put_back(adb)?;
    }
    ensure!(!report.samples.is_empty(), "nothing was measured: {}", report.why);
    Ok(())
}

pub(super) fn run(adb: &Adb, opts: &Options) -> Result<i32> {
    if opts.restore {
        return put_back(adb).map(|()| 0);
    }
    if opts.last {
        let report = collect(adb, Instant::now())?;
        ensure!(report.state == "ended", "the last measurement has not ended (state \"{}\")", report.state);
        return finish(adb, &report, opts.save.as_deref()).map(|()| 0);
    }
    let guard = Guard::phone(opts.seconds, opts.detached, opts.suspend_charging);
    let ran = adb.root(&guard.install_and("start"))?;
    if let Some(why) = refused(&ran.out) {
        bail!("{why}");
    }
    ensure!(
        ran.out.contains("@@STARTED"),
        "the measurement did not start (run phone ikernel power --restore to be sure): {}",
        last_lines(&format!("{}{}", ran.out, ran.err), 3)
    );
    if opts.suspend_charging {
        println!(
            "power: charging is suspended for {} s at most; the phone restores it by itself{}",
            guard.max,
            if opts.detached { String::new() } else { format!(", and {GRACE} s after this command stops") }
        );
    } else {
        println!("power: measuring for {} s at most; charging is not touched", guard.max);
    }
    let until = Instant::now() + Duration::from_secs(guard.max + 10);
    let status = follow(|| Link::open(adb), &opts.command, &adb.serial, until)?;
    // after a drop, USB comes back with charging
    let report = collect(adb, until.max(Instant::now()) + Duration::from_secs(60))?;
    if report.why.starts_with("no heartbeat") {
        println!(
            "The link dropped, so the phone ended the measurement early. Use adb over Wi-Fi, or --detached to let the \
             phone go on alone for the fixed time."
        );
    }
    finish(adb, &report, opts.save.as_deref())?;
    Ok(status.unwrap_or(0))
}

#[cfg(test)]
#[path = "power/tests.rs"]
mod tests;
