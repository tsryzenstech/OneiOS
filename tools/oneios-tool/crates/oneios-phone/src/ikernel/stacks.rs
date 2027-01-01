//! `phone ikernel stacks PID|NAME`: where the threads of a running guest process are in iOS's code, sampled from
//! outside. Nothing is stopped or signalled (`phone gsi stacks` asks the process itself, one dump into the session's
//! log): the phone's own `oneios-tool` reads `/proc/PID/task/TID/syscall` for each thread's host stack pointer, finds
//! iKernel's `ThreadHost` at the base of that 256 KiB block, and follows the guest's frame pointers through
//! `/proc/PID/mem`. `ThreadHost::in_call` says exactly where the guest's registers are while a thread is in a system
//! call. A thread that runs guest code has them in the processor only, so it is counted without a stack.
use super::refused;
use crate::adb::{last_lines, Adb};
use anyhow::{bail, ensure, Context, Result};
use oneios_sym::{index, Index, Locate};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// iKernel's guest addresses (runtime/ikernel/src/vm.rs: kGuestLo, kGuestHiMax).
const GUEST: std::ops::Range<u64> = 0x1_0000_0000..0x30_0000_0000;
/// The main cache file's header, which iKernel maps unslid, and its UUID field.
const CACHE_BASE: u64 = 0x1_8000_0000;
const CACHE_UUID: u64 = 88;
// runtime/ikernel/src/signals.rs, ThreadHost: entry.S needs these to stay.
const BLOCK: u64 = 0x4_0000;
const MAGIC: u64 = 0x524f_4944;
const IN_CALL: u64 = 56;
/// uc_mcontext in Linux's arm64 ucontext_t; then fault_address, x0..x30, sp, pc.
const MCONTEXT: u64 = 176;
const MAX_FRAMES: usize = 64;
const UPLOAD: &str = "/data/local/tmp/oneios-stacks.";

#[derive(clap::Args, Clone, Debug)]
pub struct Options {
    /// The guest process: its host PID, or its name as `phone procs` shows it (SpringBoard, backboardd)
    #[arg(value_name = "PID|NAME")]
    target: String,
    /// Sample for this long and count the stacks. 0: one look
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u64).range(0..=120))]
    seconds: u64,
    /// Samples a second. Each costs the phone a few system calls per thread
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=50))]
    hz: u64,
    /// Name the addresses with the matching local dyld_shared_cache_arm64e and its siblings
    #[arg(long, value_name = "MAIN")]
    dyld_cache: Option<PathBuf>,
    /// Different stacks to print of each thread, the most frequent first
    #[arg(long, default_value_t = 3)]
    top: usize,
    /// An Android build of oneios-tool to use for this run, when the staged runtime's is older than this command
    #[arg(long, value_name = "FILE", conflicts_with = "local")]
    phone_tool: Option<PathBuf>,
    /// Read this machine's processes: the part that runs on the phone
    #[arg(long, hide = true, conflicts_with = "dyld_cache")]
    pub(super) local: bool,
}

// ---------------------------------------------------------------- on the phone

/// What one look at one thread gave.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Look {
    state: String,
    /// The guest's pc, its lr, then the return addresses up the stack.
    frames: Vec<u64>,
}

impl Look {
    fn bare(state: &str) -> Self {
        Look { state: state.into(), frames: Vec::new() }
    }
}

trait Memory {
    fn read(&self, addr: u64, out: &mut [u8]) -> bool;

    fn word(&self, addr: u64) -> Option<u64> {
        let mut b = [0; 8];
        self.read(addr, &mut b).then(|| u64::from_le_bytes(b))
    }
}

impl Memory for File {
    fn read(&self, addr: u64, out: &mut [u8]) -> bool {
        self.read_exact_at(out, addr).is_ok()
    }
}

/// Apple's return addresses may carry a pointer signature above the address bits.
fn code(addr: u64) -> u64 {
    addr & 0x7f_ffff_ffff
}

/// A thread's block, from a stack pointer inside it.
fn block(mem: &dyn Memory, sp: u64) -> Option<u64> {
    let base = sp & !(BLOCK - 1);
    (base != 0 && mem.word(base) == Some(MAGIC)).then_some(base)
}

/// The guest's stack while the thread of `block` is in a system call. None: it is not in one, or it left the call
/// while this was read.
fn guest_stack(mem: &dyn Memory, block: u64) -> Option<(i64, Vec<u64>)> {
    let context = mem.word(block + IN_CALL).filter(|&c| c != 0)?;
    let mut raw = [0; 34 * 8];
    if !mem.read(context + MCONTEXT, &mut raw) {
        return None;
    }
    let field = |i: usize| u64::from_le_bytes(raw[i * 8..][..8].try_into().unwrap());
    let register = |n: usize| field(1 + n);
    let (pc, lr) = (field(33), code(register(30)));
    if !GUEST.contains(&pc) {
        return None;
    }
    let mut frames = vec![pc];
    if GUEST.contains(&lr) {
        frames.push(lr);
    }
    let mut fp = register(29);
    let first = frames.len();
    while frames.len() < MAX_FRAMES && GUEST.contains(&fp) && fp % 8 == 0 {
        let mut pair = [0; 16];
        if !mem.read(fp, &mut pair) {
            break;
        }
        let next = u64::from_le_bytes(pair[..8].try_into().unwrap());
        let back = code(u64::from_le_bytes(pair[8..].try_into().unwrap()));
        // a function that has set its own frame up returns to lr: the same address, once
        if GUEST.contains(&back) && !(frames.len() == first && frames.last() == Some(&back)) {
            frames.push(back);
        }
        if next <= fp {
            break;
        }
        fp = next;
    }
    (mem.word(block + IN_CALL) == Some(context)).then(|| (register(16) as i64, frames))
}

/// One thread, from its /proc/PID/task/TID/syscall line. `blocks` keeps each thread's block for the looks that find
/// it on a processor, when the kernel does not give a stack pointer.
fn look(mem: &dyn Memory, tid: u32, line: &str, blocks: &mut HashMap<u32, u64>) -> Look {
    let words: Vec<&str> = line.split_ascii_whitespace().collect();
    let hex = |w: &str| u64::from_str_radix(w.trim_start_matches("0x"), 16).ok();
    let (host, at) = match words.as_slice() {
        ["running"] => match blocks.get(&tid) {
            Some(&at) if mem.word(at) == Some(MAGIC) => ("running".to_owned(), at),
            _ => return Look::bare("running"),
        },
        [number, .., sp, pc] => {
            let (Some(sp), Some(pc)) = (hex(sp), hex(pc)) else { return Look::bare("unreadable") };
            if *number == "-1" && GUEST.contains(&pc) {
                return Look { state: "guest code, waiting for a page or a processor".into(), frames: vec![pc] };
            }
            let Some(at) = block(mem, sp) else { return Look::bare("a thread of iKernel's own") };
            blocks.insert(tid, at);
            (if *number == "-1" { "waiting in the kernel".into() } else { format!("host call {number}") }, at)
        }
        _ => return Look::bare("unreadable"),
    };
    match guest_stack(mem, at) {
        Some((call, frames)) => Look { state: format!("in call {call}, {host}"), frames },
        None if host == "running" => Look::bare("guest code, running"),
        None => Look::bare(&format!("between calls, {host}")),
    }
}

/// The looks at a process, per thread.
#[derive(Default, Debug, PartialEq)]
struct Samples {
    rounds: u64,
    threads: BTreeMap<u32, (String, HashMap<Look, u64>)>,
}

fn sample(proc: &Path, pid: u32, seconds: u64, hz: u64) -> Result<(Samples, File)> {
    let dir = proc.join(pid.to_string());
    let mem = File::open(dir.join("mem")).with_context(|| format!("cannot read process {pid}"))?;
    let mut samples = Samples::default();
    let mut blocks = HashMap::new();
    let begin = Instant::now();
    loop {
        // One process's own threads, never a walk of /proc.
        let Ok(tasks) = fs::read_dir(dir.join("task")) else { break };
        for task in tasks.flatten() {
            let Some(tid) = task.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            let Ok(line) = fs::read_to_string(task.path().join("syscall")) else { continue };
            let seen = look(&mem, tid, &line, &mut blocks);
            let thread = samples.threads.entry(tid).or_insert_with(|| {
                let name = fs::read_to_string(task.path().join("comm")).unwrap_or_default();
                (name.trim().replace(['\t', '\n'], " "), HashMap::new())
            });
            *thread.1.entry(seen).or_default() += 1;
        }
        samples.rounds += 1;
        let next = Duration::from_millis(samples.rounds * 1000 / hz);
        if next >= Duration::from_secs(seconds) {
            break;
        }
        std::thread::sleep(next.saturating_sub(begin.elapsed()));
    }
    ensure!(samples.rounds > 0, "process {pid} ended");
    Ok((samples, mem))
}

/// The file and offset behind each address the shared cache does not explain, from the process's maps.
fn files(maps: &str, addrs: &[u64]) -> BTreeMap<u64, (u64, String)> {
    let mut found = BTreeMap::new();
    for line in maps.lines() {
        let mut words = line.splitn(6, ' ');
        let (Some(range), Some(offset), Some(path)) = (words.next(), words.nth(1), words.nth(2)) else { continue };
        let path = path.trim();
        let hex = |s| u64::from_str_radix(s, 16).ok();
        let Some((from, to)) = range.split_once('-').and_then(|(a, b)| Some((hex(a)?, hex(b)?))) else { continue };
        let Some(offset) = hex(offset).filter(|_| path.starts_with('/') && !path.contains("dyld_shared_cache")) else {
            continue;
        };
        for &a in addrs.iter().filter(|a| (from..to).contains(a)) {
            found.insert(a, (a - from + offset, path.to_owned()));
        }
    }
    found
}

/// `ps` lists the pids, as for `phone procs`; only named files of each are read.
fn find(proc: &Path, target: &str) -> Result<(u32, String)> {
    let comm = |pid: u32| fs::read_to_string(proc.join(format!("{pid}/comm"))).unwrap_or_default().trim().to_owned();
    let guest = |pid: u32| {
        fs::read_link(proc.join(format!("{pid}/exe"))).is_ok_and(|exe| {
            exe.file_name().is_some_and(|n| n.to_string_lossy().trim_end_matches(" (deleted)") == "ikernel")
        })
    };
    if let Ok(pid) = target.parse::<u32>() {
        ensure!(guest(pid), "{pid} is not a guest process of iKernel");
        return Ok((pid, comm(pid)));
    }
    let ps = std::process::Command::new("ps").args(["-A", "-o", "PID="]).output().context("cannot start ps")?;
    // the kernel keeps 15 bytes of a name
    let short = &target.as_bytes()[..target.len().min(15)];
    let found: Vec<u32> = String::from_utf8_lossy(&ps.stdout)
        .split_ascii_whitespace()
        .filter_map(|p| p.parse().ok())
        .filter(|&pid| comm(pid).as_bytes() == short && guest(pid))
        .collect();
    match found.as_slice() {
        [] => bail!("no guest process is named {target} (phone procs lists them)"),
        [pid] => Ok((*pid, comm(*pid))),
        many => bail!("{} guest processes are named {target}: give one of the pids {many:?}", many.len()),
    }
}

fn cache_uuid(mem: &dyn Memory) -> Option<String> {
    let mut head = [0; CACHE_UUID as usize + 16];
    (mem.read(CACHE_BASE, &mut head) && head.starts_with(b"dyld_v1")).then(|| {
        let uuid: [u8; 16] = head[CACHE_UUID as usize..].try_into().unwrap();
        index::uuid_hex(&uuid)
    })
}

/// What goes to the computer: one line per different stack of each thread.
fn write_raw(pid: u32, name: &str, uuid: Option<&str>, samples: &Samples, maps: &str) -> String {
    let mut out = format!("@@process {pid} {}\t{name}\n@@cache {}\n", samples.rounds, uuid.unwrap_or("-"));
    let mut addrs = Vec::new();
    for (tid, (thread, looks)) in &samples.threads {
        for (look, count) in looks {
            let frames: Vec<String> = look.frames.iter().map(|a| format!("{a:x}")).collect();
            let _ = writeln!(out, "@@look {tid}\t{thread}\t{count}\t{}\t{}", look.state, frames.join(" "));
            addrs.extend(&look.frames);
        }
    }
    addrs.sort_unstable();
    addrs.dedup();
    for (a, (offset, path)) in files(maps, &addrs) {
        let _ = writeln!(out, "@@file {a:x} {offset:x} {path}");
    }
    out + "@@end\n"
}

pub(super) fn local(opts: &Options) -> Result<()> {
    let proc = Path::new("/proc");
    let (pid, name) = match find(proc, &opts.target) {
        Ok(found) => found,
        Err(e) => {
            println!("@@REFUSED {e:#}");
            return Ok(());
        }
    };
    let (samples, mem) = sample(proc, pid, opts.seconds, opts.hz)?;
    let maps = fs::read(proc.join(format!("{pid}/maps"))).unwrap_or_default();
    print!("{}", write_raw(pid, &name, cache_uuid(&mem).as_deref(), &samples, &String::from_utf8_lossy(&maps)));
    Ok(())
}

// ---------------------------------------------------------------- on this computer

struct Raw {
    pid: u32,
    name: String,
    uuid: String,
    samples: Samples,
    files: HashMap<u64, (u64, String)>,
}

fn read_raw(text: &str) -> Result<Raw> {
    let mut raw =
        Raw { pid: 0, name: String::new(), uuid: String::new(), samples: Samples::default(), files: HashMap::new() };
    let mut whole = false;
    for line in text.lines() {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        match key {
            "@@process" => {
                let (numbers, name) = value.split_once('\t').context("bad process line")?;
                let (pid, rounds) = numbers.split_once(' ').context("bad process line")?;
                (raw.pid, raw.samples.rounds, raw.name) = (pid.parse()?, rounds.parse()?, name.into());
            }
            "@@cache" => raw.uuid = value.into(),
            "@@look" => {
                let parts: Vec<&str> = value.split('\t').collect();
                let [tid, thread, count, state, frames] = parts[..] else { bail!("bad stack line") };
                let frames =
                    frames.split_ascii_whitespace().map(|a| u64::from_str_radix(a, 16)).collect::<Result<_, _>>()?;
                let entry = raw.samples.threads.entry(tid.parse()?).or_insert_with(|| (thread.into(), HashMap::new()));
                entry.1.insert(Look { state: state.into(), frames }, count.parse()?);
            }
            "@@file" => {
                let mut words = value.splitn(3, ' ');
                let mut next = || words.next().context("bad file line");
                let (a, offset, path) = (next()?, next()?, next()?);
                raw.files.insert(u64::from_str_radix(a, 16)?, (u64::from_str_radix(offset, 16)?, path.into()));
            }
            "@@end" => whole = true,
            _ => {}
        }
    }
    ensure!(whole && raw.pid != 0, "the phone's answer was cut short");
    Ok(raw)
}

/// The name of a frame. A return address is looked up at its call, the instruction before: the call can be a
/// function's last.
fn frame_name(index: Option<&Index>, files: &HashMap<u64, (u64, String)>, addr: u64, is_return: bool) -> String {
    let back = if is_return { 4 } else { 0 };
    if let Some(name) = index.and_then(|i| i.name(addr - back)) {
        return match name.symbol {
            Some((symbol, offset)) => format!("{}  {symbol} + {:#x}", name.image, offset + back),
            None => name.image.to_owned(),
        };
    }
    match files.get(&addr) {
        // a file offset, not an address of the image
        Some((offset, path)) => format!("{}  file offset {offset:#x}", path.rsplit('/').next().unwrap_or(path)),
        None => String::new(),
    }
}

fn text(raw: &Raw, index: Option<&Index>, top: usize) -> String {
    let rounds = raw.samples.rounds;
    let mut out = format!(
        "{} (pid {}): {} threads, {rounds} look{}\n",
        raw.name,
        raw.pid,
        raw.samples.threads.len(),
        if rounds == 1 { "" } else { "s" }
    );
    // The threads that did the most first: running (on a processor or waiting for one), then with the most different stacks.
    let busy = |looks: &HashMap<Look, u64>| -> u64 {
        looks.iter().filter(|(l, _)| l.state.ends_with("running")).map(|(_, n)| n).sum()
    };
    let mut threads: Vec<_> = raw.samples.threads.iter().collect();
    threads.sort_by_key(|(tid, (_, looks))| (std::cmp::Reverse((busy(looks), looks.len())), **tid));
    for (tid, (name, looks)) in threads {
        let _ = write!(out, "\nthread {tid} {name}");
        if rounds > 1 {
            let _ = write!(out, ": running in {} of {} looks", busy(looks), looks.values().sum::<u64>());
        }
        out.push('\n');
        let mut looks: Vec<_> = looks.iter().collect();
        looks.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        for (look, count) in looks.iter().take(top) {
            let times = if rounds > 1 { format!("{count} x ") } else { String::new() };
            let _ = writeln!(out, "  {times}{}", look.state);
            for (i, &a) in look.frames.iter().enumerate() {
                let line = format!("    {i:2}  {a:#x}  {}", frame_name(index, &raw.files, a, i > 0));
                let _ = writeln!(out, "{}", line.trim_end());
            }
        }
        if looks.len() > top {
            let _ = writeln!(out, "  and {} other stacks (--top)", looks.len() - top);
        }
    }
    out
}

/// The word that names the process, single-quoted for root's shell. Guest names can have spaces.
fn quoted(target: &str) -> Result<String> {
    let ok = !target.is_empty()
        && !target.starts_with('-')
        && target.bytes().all(|b| b.is_ascii_alphanumeric() || b" ._+()".contains(&b));
    ensure!(ok, "\"{target}\" is not a process name this tool puts into a root shell");
    Ok(format!("'{target}'"))
}

fn command(tool: &str, opts: &Options) -> Result<String> {
    Ok(format!(
        "[ -x {tool} ] || {{ echo '@@REFUSED no {tool}: stage a OneiOS runtime, or give --phone-tool'; exit 3; }}\n\
         {tool} phone ikernel stacks {} --local --seconds {} --hz {} </dev/null\n",
        quoted(&opts.target)?,
        opts.seconds,
        opts.hz
    ))
}

/// The build given with --phone-tool, in a folder of its own for one run.
fn with_uploaded(adb: &Adb, file: &Path, opts: &Options) -> Result<crate::adb::Ran> {
    let bytes = fs::read(file).with_context(|| file.display().to_string())?;
    // little-endian ELF64 for AArch64
    ensure!(
        bytes.starts_with(b"\x7fELF\x02\x01") && bytes.get(18..20) == Some(&[0xb7, 0]),
        "{}: not an Android arm64 program",
        file.display()
    );
    let made = adb.shell(&format!("mktemp -d {UPLOAD}XXXXXXXX"))?;
    let dir = made.out.trim().to_owned();
    ensure!(
        made.ok()
            && dir.strip_prefix(UPLOAD).is_some_and(|v| v.len() == 8 && v.bytes().all(|b| b.is_ascii_alphanumeric())),
        "cannot make an upload folder on the phone"
    );
    let ran = (|| {
        adb.push(file.to_str().context("a path that is not UTF-8")?, &format!("{dir}/oneios-tool"))?;
        adb.root(&format!(
            "echo '{:x}  {dir}/oneios-tool' | sha256sum -c - >/dev/null || exit 1\nchmod 755 {dir}/oneios-tool\n{}",
            Sha256::digest(&bytes),
            command(&format!("{dir}/oneios-tool"), opts)?
        ))
    })();
    let cleaned = adb.shell(&format!("rm -f {dir}/oneios-tool && rmdir {dir}"));
    let ran = ran?;
    ensure!(cleaned?.ok(), "cannot remove {dir} from the phone");
    Ok(ran)
}

pub(super) fn run(adb: &Adb, opts: &Options) -> Result<()> {
    if let Some(main) = &opts.dyld_cache {
        ensure!(main.is_file(), "--dyld-cache requires a readable local main cache");
    }
    let ran = match &opts.phone_tool {
        Some(file) => with_uploaded(adb, file, opts)?,
        None => adb.root(&command(super::PHONE_TOOL, opts)?)?,
    };
    if let Some(why) = refused(&ran.out) {
        bail!("{why}");
    }
    if ran.err.contains("unrecognized subcommand") {
        bail!(
            "the staged runtime's oneios-tool does not have this command yet: give an Android build with --phone-tool"
        );
    }
    ensure!(ran.ok(), "sampling failed on the phone: {}", last_lines(&format!("{}{}", ran.out, ran.err), 3));
    let raw = read_raw(&ran.out)?;
    let index = match &opts.dyld_cache {
        Some(main) => {
            let dir = main.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            let locate = Locate { dsc: Some(dir.into()), ..Locate::from_env() };
            let index = oneios_sym::open_index(&locate, &mut std::io::stderr())?;
            let have = index::uuid_hex(&index.uuid);
            ensure!(
                raw.uuid.eq_ignore_ascii_case(&have),
                "the process runs on dyld cache {}, --dyld-cache is {have}: its names would be wrong",
                raw.uuid
            );
            Some(index)
        }
        None => None,
    };
    print!("{}", text(&raw, index.as_ref(), opts.top));
    if index.is_none() {
        println!("\nGive --dyld-cache for names (dyld cache {}).", raw.uuid);
    }
    Ok(())
}

#[cfg(test)]
#[path = "stacks/tests.rs"]
mod tests;
