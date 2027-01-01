use super::*;

/// Memory made of 8-byte words. A read of anything else fails, as one of unmapped memory does.
#[derive(Default)]
struct Words(std::cell::RefCell<HashMap<u64, u64>>, std::cell::Cell<u32>);

impl Words {
    fn put(&self, addr: u64, words: &[u64]) {
        for (i, w) in words.iter().enumerate() {
            self.0.borrow_mut().insert(addr + 8 * i as u64, *w);
        }
    }
}

impl Memory for Words {
    fn read(&self, addr: u64, out: &mut [u8]) -> bool {
        self.1.set(self.1.get() + 1);
        let words = self.0.borrow();
        out.chunks_mut(8).enumerate().all(|(i, part)| match words.get(&(addr + 8 * i as u64)) {
            Some(w) => {
                part.copy_from_slice(&w.to_le_bytes()[..part.len()]);
                true
            }
            None => false,
        })
    }
}

const HOST: u64 = 0x7a_1234_0000;
const PC: u64 = 0x1_8012_3458;
const FP: u64 = 0x1_6f00_1000;

/// A thread in guest call 515, three frames deep, its return addresses signed.
fn thread() -> Words {
    let mem = Words::default();
    let context = HOST + 592;
    mem.put(HOST, &[MAGIC]);
    mem.put(HOST + IN_CALL, &[context]);
    let mut raw = [0u64; 34];
    raw[1 + 16] = 515;
    raw[1 + 29] = FP;
    raw[1 + 30] = 0x12_0001_8020_0004;
    raw[32] = FP - 32;
    raw[33] = PC;
    mem.put(context + MCONTEXT, &raw);
    mem.put(FP, &[FP + 0x40, 0x5a00_0001_8030_0008]);
    mem.put(FP + 0x40, &[0, 0x1_0400_1000]);
    mem
}

#[test]
fn a_thread_in_a_call_gives_its_guest_stack() {
    let (mem, mut blocks) = (thread(), HashMap::new());
    let line = format!("98 0x1 0x80 0x0 0x0 0x0 0x0 {:#x} 0x7b00001234\n", HOST + 0x3f000);
    let frames = vec![PC, 0x1_8020_0004, 0x1_8030_0008, 0x1_0400_1000];
    let seen = look(&mem, 7, &line, &mut blocks);
    assert_eq!(seen, Look { state: "in call 515, host call 98".into(), frames: frames.clone() });
    // no stack pointer from the kernel now, but the block is known
    let seen = look(&mem, 7, "running\n", &mut blocks);
    assert_eq!(seen, Look { state: "in call 515, running".into(), frames });
    mem.put(HOST + IN_CALL, &[0]);
    assert_eq!(look(&mem, 7, "running\n", &mut blocks), Look::bare("guest code, running"));
    assert_eq!(look(&mem, 7, &line, &mut blocks), Look::bare("between calls, host call 98"));
    assert_eq!(look(&mem, 8, "running\n", &mut blocks), Look::bare("running"));
}

#[test]
fn a_return_address_that_is_lr_too_counts_once() {
    let mem = thread();
    mem.put(FP + 8, &[0x1_8020_0004]);
    let (_, frames) = guest_stack(&mem, HOST).unwrap();
    assert_eq!(frames, [PC, 0x1_8020_0004, 0x1_0400_1000]);
}

#[test]
fn other_threads_and_broken_memory_give_no_stack() {
    let (mem, mut blocks) = (thread(), HashMap::new());
    let own = "98 0x1 0x80 0x0 0x0 0x0 0x0 0x7a56780010 0x7b00001234";
    assert_eq!(look(&mem, 1, own, &mut blocks), Look::bare("a thread of iKernel's own"));
    let fault = look(&mem, 1, &format!("-1 {FP:#x} {PC:#x}"), &mut blocks);
    assert_eq!(fault.frames, [PC]);
    for bad in ["", "98", "98 zz qq"] {
        assert_eq!(look(&mem, 1, bad, &mut blocks), Look::bare("unreadable"), "{bad}");
    }
    assert!(blocks.is_empty());
    // a frame that points down or at itself ends the walk
    mem.put(FP + 0x40, &[FP, 0x1_0400_1000]);
    assert_eq!(guest_stack(&mem, HOST).unwrap().1.len(), 4);
    // a chain without an end is cut
    for i in 0..200 {
        mem.put(FP + 16 * i, &[FP + 16 * (i + 1), 0x1_8030_0008 + 4 * i]);
    }
    assert_eq!(guest_stack(&mem, HOST).unwrap().1.len(), MAX_FRAMES);
    // a pc outside the guest: the frame is not one
    mem.put(HOST + 592 + MCONTEXT + 33 * 8, &[0x7b_0000_0000]);
    assert_eq!(guest_stack(&mem, HOST), None);
}

/// The thread leaves its call while it is read: what was read is of two moments, and is thrown away.
#[test]
fn a_call_that_ends_meanwhile_gives_no_stack() {
    struct Moving(Words);
    impl Memory for Moving {
        fn read(&self, addr: u64, out: &mut [u8]) -> bool {
            if addr == FP {
                self.0.put(HOST + IN_CALL, &[0]);
            }
            self.0.read(addr, out)
        }
    }
    assert_eq!(guest_stack(&Moving(thread()), HOST), None);
}

#[test]
fn the_phones_answer_is_read_back_and_printed() {
    let busy = Look { state: "in call -31, running".into(), frames: vec![PC, 0x1_0400_1004] };
    let idle = Look { state: "in call -31, host call 98".into(), frames: vec![PC] };
    let mut samples = Samples { rounds: 10, ..Default::default() };
    samples.threads.insert(20, ("SpringBoard".into(), HashMap::from([(idle.clone(), 10)])));
    samples.threads.insert(21, ("a name".into(), HashMap::from([(idle, 3), (busy, 7)])));
    let maps = "104000000-104008000 r-xp 00004000 fe:30 99                    /data/root/System/Spring Board\n\
                180000000-190000000 r-xp 00000000 fe:30 98 /data/dyld_shared_cache_arm64e.01\n\
                7a00000000-7a00001000 rw-p 00000000 00:00 0 [anon:x]\n";
    let answer = write_raw(20, "SpringBoard", Some("ab"), &samples, maps);
    let raw = read_raw(&answer).unwrap();
    assert_eq!(raw.samples, samples);
    assert_eq!((raw.pid, raw.name.as_str(), raw.uuid.as_str()), (20, "SpringBoard", "ab"));
    assert_eq!(raw.files, HashMap::from([(0x1_0400_1004, (0x5004, "/data/root/System/Spring Board".into()))]));
    let said = text(&raw, None, 1);
    assert!(
        said.starts_with("SpringBoard (pid 20): 2 threads, 10 looks\n\nthread 21 a name: running in 7 of 10 looks\n")
    );
    assert!(said.contains(
        "  7 x in call -31, running\n     0  0x180123458\n     1  0x104001004  Spring Board  file offset 0x5004\n"
    ));
    assert!(said.contains("  and 1 other stacks (--top)\n"), "{said}");
    assert!(read_raw(answer.trim_end().trim_end_matches("@@end")).is_err());
}

#[test]
fn the_name_cannot_leave_its_quotes() {
    assert_eq!(quoted("Apple Music").unwrap(), "'Apple Music'");
    for bad in ["", "a'b", "a;b", "$(x)", "a\nb", "--local", "a\\"] {
        assert!(quoted(bad).is_err(), "{bad}");
    }
}

/// A real thread whose stack is a 256 KiB block as iKernel's are, read through /proc by the sampler itself.
#[cfg(target_os = "linux")]
#[test]
fn samples_a_live_thread_through_proc() {
    use std::sync::atomic::{AtomicU32, Ordering};
    if !Path::new("/proc/self/syscall").exists() {
        eprintln!("this kernel has no /proc/PID/syscall: skipped");
        return;
    }
    static TID: AtomicU32 = AtomicU32::new(0);
    extern "C" fn wait(_: *mut libc::c_void) -> *mut libc::c_void {
        // SAFETY: plain system calls.
        TID.store(unsafe { libc::syscall(libc::SYS_gettid) } as u32, Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(3));
        std::ptr::null_mut()
    }
    // SAFETY: both mappings are new and kept; the thread's stack is the block above its header.
    unsafe {
        let map = |hint: u64, len: u64| {
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            let p = libc::mmap(hint as *mut _, len as usize, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
            assert_ne!(p, libc::MAP_FAILED);
            p as u64
        };
        let base = (map(0, 2 * BLOCK) + BLOCK - 1) & !(BLOCK - 1);
        let guest = map(0x2_4000_0000, 0x1000);
        assert!(GUEST.contains(&guest), "{guest:#x}");
        let put = |at: u64, word: u64| (at as *mut u64).write(word);
        let context = base + 592;
        put(base, MAGIC);
        put(base + IN_CALL, context);
        put(context + MCONTEXT + 8 * 17, 301);
        put(context + MCONTEXT + 8 * 30, guest);
        put(context + MCONTEXT + 8 * 31, 0x1_8000_1000);
        put(context + MCONTEXT + 8 * 33, 0x1_8000_2000);
        put(guest, 0);
        put(guest + 8, 0x1_8000_3000);
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        let mut thread: libc::pthread_t = std::mem::zeroed();
        libc::pthread_attr_init(&mut attr);
        assert_eq!(libc::pthread_attr_setstack(&mut attr, (base + 0x2000) as *mut _, (BLOCK - 0x2000) as usize), 0);
        assert_eq!(libc::pthread_create(&mut thread, &attr, wait, std::ptr::null_mut()), 0);
        std::thread::sleep(Duration::from_millis(500));
        let (samples, _) = sample(Path::new("/proc"), std::process::id(), 1, 10).unwrap();
        assert_eq!(samples.rounds, 10);
        let (_, looks) = &samples.threads[&TID.load(Ordering::SeqCst)];
        assert_eq!(looks.values().sum::<u64>(), 10);
        for look in looks.keys() {
            assert!(look.state.starts_with("in call 301, host call "), "{look:?}");
            assert_eq!(look.frames, [0x1_8000_2000, 0x1_8000_1000, 0x1_8000_3000]);
        }
        libc::pthread_join(thread, std::ptr::null_mut());
    }
}
