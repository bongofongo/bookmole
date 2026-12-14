//! What a helper gives up before it reads a request. It opens no file: on Linux the program
//! hands it each one open. On Linux, three layers, each holding what it can where the kernel
//! lacks another:
//! - Landlock: no file is opened, nor anything else done to one by its path, none made, removed,
//!   renamed or run, nor truncated (ABI 3); no TCP port is bound or connected to (ABI 4), no
//!   device sent an ioctl (ABI 5), no signal sent to and no abstract socket reached of a process
//!   outside (ABI 6), no unix socket connected to (ABI 9), no UDP (ABI 10); and no process outside
//!   is traced or its `/proc` files read.
//! - A seccomp filter, on x86_64 and aarch64, lets through only what reading a file it holds open
//!   needs: reading it and the program's requests, what its descriptor tells of it, answering on
//!   its output, memory that is neither run nor shared, waiting, the time and its own clocks,
//!   random bytes, a signal to itself, and ending. Every other call is refused, those no one
//!   thought to list among them, and none it lets through takes a path.
//! - `RLIMIT_NPROC` at 0, on Unix: no process more, and on Linux no thread more. It does not bind
//!   a helper run as root or with `CAP_SYS_RESOURCE` or `CAP_SYS_ADMIN`.
//!
//! Without the filter, Landlock and the process limit leave UDP and unix sockets (before ABI 10
//! and 9); signals to other processes (before ABI 6), sent or asked for by `fcntl`; System V and
//! POSIX IPC; other processes' scheduling and priority; locks on the files it holds; changes to a
//! file's mode, owner, times and extended attributes; the user's keyrings; what a path tells
//! without opening it (whether something is there, its size and times, and on a FUSE mount the
//! name itself, sent to the mount's server); other processes' CPU clocks; raising its CPU limit
//! to the hard limit, a second above it; and whether it may be traced. Without Landlock, the
//! filter holds what Landlock does.

/// What [`enter`] gave up, for [`finish`] to report.
pub(crate) struct Entered {
    /// The Landlock ABI the helper is held to; `None` where it is held to none.
    #[cfg(target_os = "linux")]
    landlock: Option<landlock::ABI>,
    #[cfg(target_os = "linux")]
    privs: bool,
}

/// Gives up, before the helper starts a thread, what Landlock holds; every thread it starts then
/// holds to it too.
pub(crate) fn enter() -> Entered {
    #[cfg(target_os = "linux")]
    {
        // Landlock asks for it, and seccomp takes no filter from an unprivileged process without.
        let privs = nix::sys::prctl::set_no_new_privs().is_ok();
        Entered {
            landlock: landlock(),
            privs,
        }
    }
    #[cfg(not(target_os = "linux"))]
    Entered {}
}

/// Gives up the rest, once the helper's last thread has started: the filter, in every thread, and
/// any process or thread more. The parts of the sandbox the system could not hold it to.
pub(crate) fn finish(entered: Entered) -> Vec<&'static str> {
    no_more_processes();
    #[cfg(target_os = "linux")]
    {
        signals_end_it();
        let filtered = entered.privs && seccomp();
        let mut missing = match entered.landlock {
            None => vec!["landlock"],
            // The filter holds what each of these holds.
            Some(_) if filtered => Vec::new(),
            Some(abi) => FEATURES
                .iter()
                .filter(|(since, _)| abi < *since)
                .map(|(_, name)| *name)
                .collect(),
        };
        if !filtered {
            missing.push("seccomp");
        }
        missing
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = entered;
        vec!["a sandbox"]
    }
}

/// What a Landlock ABI after the first added that the helper gives up.
#[cfg(target_os = "linux")]
const FEATURES: &[(landlock::ABI, &str)] = &[
    (landlock::ABI::V3, "landlock's truncate rule"),
    (landlock::ABI::V4, "landlock's TCP rules"),
    (landlock::ABI::V5, "landlock's device rule"),
    (landlock::ABI::V6, "landlock's signal scope"),
    (landlock::ABI::V6, "landlock's abstract socket scope"),
    (landlock::ABI::V9, "landlock's unix socket rule"),
    (landlock::ABI::V10, "landlock's UDP rules"),
];

/// `RLIMIT_NPROC` counts every process of the user's, and on Linux every thread, so at 0 none more
/// starts.
fn no_more_processes() {
    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        use nix::sys::resource::{Resource, setrlimit};
        let _ = setrlimit(Resource::RLIMIT_NPROC, 0, 0);
    }
    // nix omits `RLIMIT_NPROC` for Apple targets, which have it; there it bounds processes only.
    #[cfg(target_vendor = "apple")]
    {
        use nix::libc;
        let none = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `none` is a valid `rlimit` that outlives the call, which only reads it.
        let _ = unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &none) };
    }
}

/// A fault, or its CPU limit, ends the helper. The standard library's handler for a fault off a
/// stack's guard puts the default back by a call the filter refuses, and returns to the fault,
/// again and again; `SIGXCPU` ignored by whoever started the program stays ignored in it.
#[cfg(target_os = "linux")]
fn signals_end_it() {
    use nix::libc;
    for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGXCPU] {
        // SAFETY: puts back the system's own handling of a signal; no handler of this process's
        // runs.
        unsafe { libc::signal(signal, libc::SIG_DFL) };
    }
}

/// No file is opened, nor anything else done to one; no port is bound or connected to; no signal
/// reaches a process outside, nor a socket of one. The ABI the kernel held to.
#[cfg(target_os = "linux")]
fn landlock() -> Option<landlock::ABI> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, LandlockStatus, Ruleset, RulesetAttr, RulesetStatus,
        Scope,
    };
    // Every right this crate knows, so each the kernel adds is given up as it arrives.
    let abi = ABI::V10;
    let restricted = Ruleset::default()
        .handle_access(AccessFs::from_all(abi))
        .and_then(|r| r.handle_access(AccessNet::from_all(abi)))
        .and_then(|r| r.scope(Scope::from_all(abi)))
        .and_then(|r| r.create())
        .and_then(|r| r.restrict_self());
    match restricted {
        Ok(s) if s.ruleset != RulesetStatus::NotEnforced => match s.landlock {
            LandlockStatus::Available { effective_abi, .. } => Some(effective_abi),
            _ => None,
        },
        _ => None,
    }
}

/// Whether the filter holds from now on, in every thread of the helper's.
#[cfg(target_os = "linux")]
fn seccomp() -> bool {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    return bpf::install(&bpf::assemble(&bpf::filter(std::process::id())));
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    false
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod bpf {
    use nix::libc::{self, c_long};

    /// Where in `struct seccomp_data` a filter reads.
    const NR: u32 = 0;
    const ARCH: u32 = 4;

    /// The low half of argument `n`, on the little-endian machines filtered here.
    const fn arg(n: u32) -> u32 {
        16 + 8 * n
    }

    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xC000_00B7;

    /// Let through, whatever their arguments: reading what the helper holds open, its memory,
    /// waiting, random bytes, and ending. Found by tracing reads of real and hostile files;
    /// numbered by the C library for each machine, with no call missing on either. Only `fstat`
    /// tells of a file, by its descriptor: `newfstatat` and `statx` take a path, and the C
    /// library builds its `fstat` on one, so the helper makes the call itself.
    const ALLOWED: &[c_long] = &[
        libc::SYS_read,
        libc::SYS_pread64,
        libc::SYS_lseek,
        libc::SYS_close,
        libc::SYS_fstat,
        libc::SYS_brk,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_sched_yield,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_sigaltstack,
        libc::SYS_restart_syscall,
        libc::SYS_nanosleep,
        libc::SYS_getrandom,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ];

    /// The `futex` operations a lock and a wait make, flags aside: none that lends a priority.
    const FUTEX_OPS: [i32; 7] = [
        libc::FUTEX_WAIT,
        libc::FUTEX_WAKE,
        libc::FUTEX_REQUEUE,
        libc::FUTEX_CMP_REQUEUE,
        libc::FUTEX_WAKE_OP,
        libc::FUTEX_WAIT_BITSET,
        libc::FUTEX_WAKE_BITSET,
    ];

    /// Answered as though the kernel had none, so the C library falls back to the older call,
    /// which is refused, rather than failing on a refusal it does not expect.
    const ABSENT: &[c_long] = &[libc::SYS_clone3, libc::SYS_openat2];

    /// Where a step goes when its test holds.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum End {
        Allow,
        Refuse,
        /// Refused as a call the kernel does not have.
        Absent,
        Kill,
    }

    pub(super) enum Step {
        /// Reads the word at this offset of `struct seccomp_data`.
        Load(u32),
        /// Keeps only these bits of the word read.
        And(u32),
        If(Test, u32, End),
        Unless(Test, u32, End),
        /// Unless the call is this one, skips the steps that follow for it, which end in a
        /// [`Step::Return`].
        Call(u32, u8),
        Return(End),
    }

    pub(super) enum Test {
        Equal,
        AtLeast,
        AnyBit,
    }

    /// The steps for one call: those after the test of its number, each ending in a return.
    fn call(nr: c_long, steps: Vec<Step>) -> Vec<Step> {
        let n = u8::try_from(steps.len()).expect("a short call");
        let mut all = vec![Step::Call(nr as u32, n)];
        all.extend(steps);
        all
    }

    /// The filter, step by step: a call made as another architecture ends the helper; what a
    /// read needs is let through, and nothing else. A signal may go to the helper, `pid`, and no
    /// other process.
    pub(super) fn filter(pid: u32) -> Vec<Step> {
        use End::*;
        use Step::*;
        use Test::*;
        let mut steps = vec![Load(ARCH), Unless(Equal, AUDIT_ARCH, Kill), Load(NR)];
        // x32 calls carry this bit under the same architecture.
        #[cfg(target_arch = "x86_64")]
        steps.push(If(AtLeast, 0x4000_0000, Refuse));
        steps.extend(ALLOWED.iter().map(|&nr| If(Equal, nr as u32, Allow)));
        steps.extend(ABSENT.iter().map(|&nr| If(Equal, nr as u32, Absent)));
        // Its answers, and a panic's words, which go nowhere.
        steps.extend(call(
            libc::SYS_write,
            vec![
                Load(arg(0)),
                If(Equal, 1, Allow),
                If(Equal, 2, Allow),
                Return(Refuse),
            ],
        ));
        steps.extend(call(
            libc::SYS_recvmsg,
            vec![
                Load(arg(0)),
                If(Equal, super::super::CHANNEL as u32, Allow),
                Return(Refuse),
            ],
        ));
        // Memory, never run nor shared.
        steps.extend(call(
            libc::SYS_mmap,
            vec![
                Load(arg(2)),
                If(AnyBit, libc::PROT_EXEC as u32, Refuse),
                Load(arg(3)),
                If(AnyBit, libc::MAP_SHARED as u32, Refuse),
                Return(Allow),
            ],
        ));
        steps.extend(call(
            libc::SYS_mprotect,
            vec![
                Load(arg(2)),
                If(AnyBit, libc::PROT_EXEC as u32, Refuse),
                Return(Allow),
            ],
        ));
        // The time, and its own CPU clocks. A negative id names a process's or a thread's CPU
        // clock, `!id << 3` above the clock's three bits, where 0 is the caller's own. A thread
        // is named only where its id is the helper's, its first thread; the watch thread's clock
        // by its id is refused.
        let own = (!pid) << 3;
        for nr in [
            libc::SYS_clock_gettime,
            libc::SYS_clock_getres,
            libc::SYS_clock_nanosleep,
        ] {
            steps.extend(call(
                nr,
                vec![
                    Load(arg(0)),
                    Unless(AtLeast, 0x8000_0000, Allow),
                    And(!7),
                    If(Equal, own, Allow),
                    If(Equal, !7, Allow),
                    Return(Refuse),
                ],
            ));
        }
        let mut futex = vec![
            Load(arg(1)),
            And(!(libc::FUTEX_PRIVATE_FLAG | libc::FUTEX_CLOCK_REALTIME) as u32),
        ];
        futex.extend(FUTEX_OPS.map(|op| If(Equal, op as u32, Allow)));
        futex.push(Return(Refuse));
        steps.extend(call(libc::SYS_futex, futex));
        // An abort signals the helper itself, as the C library makes one.
        for nr in [libc::SYS_kill, libc::SYS_tgkill, libc::SYS_tkill] {
            steps.extend(call(
                nr,
                vec![Load(arg(0)), If(Equal, pid, Allow), Return(Refuse)],
            ));
        }
        steps.push(Return(Refuse));
        steps
    }

    const ENDS: [End; 4] = [End::Allow, End::Refuse, End::Absent, End::Kill];

    /// `steps` as BPF, then one return for each end, in the order of [`End`].
    pub(super) fn assemble(steps: &[Step]) -> Vec<libc::sock_filter> {
        let jump = |i: usize, end: End| {
            u8::try_from(steps.len() + end as usize - i - 1).expect("a short filter")
        };
        let op = |code: u32, k: u32, jt: u8, jf: u8| libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        };
        let jmp = |t: &Test| {
            libc::BPF_JMP
                | libc::BPF_K
                | match t {
                    Test::Equal => libc::BPF_JEQ,
                    Test::AtLeast => libc::BPF_JGE,
                    Test::AnyBit => libc::BPF_JSET,
                }
        };
        let ret = |end: End| {
            let action = match end {
                End::Allow => libc::SECCOMP_RET_ALLOW,
                End::Refuse => libc::SECCOMP_RET_ERRNO | libc::EPERM as u32,
                End::Absent => libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32,
                End::Kill => libc::SECCOMP_RET_KILL_PROCESS,
            };
            op(libc::BPF_RET | libc::BPF_K, action, 0, 0)
        };
        let mut program: Vec<_> = steps
            .iter()
            .enumerate()
            .map(|(i, step)| match step {
                Step::Load(at) => op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, *at, 0, 0),
                Step::And(k) => op(libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, *k, 0, 0),
                Step::If(t, k, end) => op(jmp(t), *k, jump(i, *end), 0),
                Step::Unless(t, k, end) => op(jmp(t), *k, 0, jump(i, *end)),
                Step::Call(nr, n) => op(jmp(&Test::Equal), *nr, 0, *n),
                Step::Return(end) => ret(*end),
            })
            .collect();
        program.extend(ENDS.map(ret));
        program
    }

    pub(super) fn install(program: &[libc::sock_filter]) -> bool {
        let Ok(len) = u16::try_from(program.len()) else {
            return false;
        };
        let prog = libc::sock_fprog {
            len,
            filter: program.as_ptr().cast_mut(),
        };
        // SAFETY: `prog` names `len` instructions that outlive the call, which copies them and
        // only reads them; it changes nothing but the filters of this process's threads.
        let set = unsafe {
            libc::syscall(
                libc::SYS_seccomp,
                libc::SECCOMP_SET_MODE_FILTER,
                libc::SECCOMP_FILTER_FLAG_TSYNC,
                &raw const prog,
            )
        };
        set == 0
    }

    #[test]
    fn every_jump_lands_on_the_return_of_its_end_or_past_its_call() {
        let steps = filter(1);
        let program = assemble(&steps);
        assert_eq!(program.len(), steps.len() + ENDS.len());
        for (i, end) in ENDS.iter().enumerate() {
            assert_eq!(*end as usize, i);
        }
        for (i, step) in steps.iter().enumerate() {
            let (jt, jf) = (usize::from(program[i].jt), usize::from(program[i].jf));
            let (taken, end) = match step {
                Step::If(_, _, end) => (i + 1 + jt, *end),
                Step::Unless(_, _, end) => (i + 1 + jf, *end),
                Step::Call(_, n) => {
                    let last = i + usize::from(*n);
                    assert!(matches!(steps[last], Step::Return(_)), "step {i}");
                    assert!(
                        !steps[i + 1..last]
                            .iter()
                            .any(|s| matches!(s, Step::Call(..))),
                        "step {i}"
                    );
                    assert_eq!(i + 1 + jf, last + 1, "step {i}");
                    continue;
                }
                _ => continue,
            };
            assert_eq!(taken, steps.len() + end as usize, "step {i}");
        }
        assert!(matches!(steps.last(), Some(Step::Return(End::Refuse))));
    }

    /// What `program` answers a call of `nr` with `args`, made as `arch`, as the kernel runs it.
    #[cfg(test)]
    fn run(program: &[libc::sock_filter], arch: u32, nr: u32, args: [u64; 6]) -> u32 {
        let mut data = [0u8; 64];
        data[0..4].copy_from_slice(&nr.to_le_bytes());
        data[4..8].copy_from_slice(&arch.to_le_bytes());
        for (n, a) in args.iter().enumerate() {
            data[16 + 8 * n..24 + 8 * n].copy_from_slice(&a.to_le_bytes());
        }
        let (mut at, mut word) = (0, 0u32);
        loop {
            let i = program[at];
            let code = u32::from(i.code);
            if code == libc::BPF_RET | libc::BPF_K {
                return i.k;
            }
            if code == libc::BPF_LD | libc::BPF_W | libc::BPF_ABS {
                let k = i.k as usize;
                word = u32::from_le_bytes(data[k..k + 4].try_into().unwrap());
                at += 1;
                continue;
            }
            if code == libc::BPF_ALU | libc::BPF_AND | libc::BPF_K {
                word &= i.k;
                at += 1;
                continue;
            }
            let holds = match code & !(libc::BPF_JMP | libc::BPF_K) {
                libc::BPF_JEQ => word == i.k,
                libc::BPF_JGE => word >= i.k,
                libc::BPF_JSET => word & i.k != 0,
                other => panic!("no such jump: {other:#x}"),
            };
            at += 1 + usize::from(if holds { i.jt } else { i.jf });
        }
    }

    #[test]
    fn the_filter_lets_through_what_a_read_needs_and_nothing_else() {
        let pid = 4242;
        let program = assemble(&filter(pid));
        let allow = libc::SECCOMP_RET_ALLOW;
        let refuse = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;
        let absent = libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32;
        let call = |nr: c_long, args: [u64; 6]| run(&program, AUDIT_ARCH, nr as u32, args);
        let checked = [
            libc::SYS_write,
            libc::SYS_recvmsg,
            libc::SYS_mmap,
            libc::SYS_mprotect,
            libc::SYS_kill,
            libc::SYS_tgkill,
            libc::SYS_tkill,
            libc::SYS_clock_gettime,
            libc::SYS_clock_getres,
            libc::SYS_clock_nanosleep,
            libc::SYS_futex,
        ];
        for nr in 0..1024 {
            let expected = if ALLOWED.contains(&nr) {
                allow
            } else if ABSENT.contains(&nr) {
                absent
            } else if checked.contains(&nr) {
                continue;
            } else {
                refuse
            };
            assert_eq!(call(nr, [0; 6]), expected, "call {nr}");
        }
        let channel = super::super::CHANNEL as u64;
        for (nr, args, expected) in [
            (libc::SYS_write, [1, 0, 0, 0, 0, 0], allow),
            (libc::SYS_write, [2, 0, 0, 0, 0, 0], allow),
            (libc::SYS_write, [0, 0, 0, 0, 0, 0], refuse),
            (libc::SYS_write, [channel, 0, 0, 0, 0, 0], refuse),
            (libc::SYS_recvmsg, [channel, 0, 0, 0, 0, 0], allow),
            (libc::SYS_recvmsg, [0, 0, 0, 0, 0, 0], refuse),
            (libc::SYS_mmap, [0, 4096, 3, 0x22, u64::MAX, 0], allow),
            (libc::SYS_mmap, [0, 4096, 7, 0x22, u64::MAX, 0], refuse),
            (libc::SYS_mmap, [0, 4096, 1, 0x01, 5, 0], refuse),
            (libc::SYS_mmap, [0, 4096, 1, 0x03, 5, 0], refuse),
            (libc::SYS_mprotect, [0, 4096, 3, 0, 0, 0], allow),
            (libc::SYS_mprotect, [0, 4096, 5, 0, 0, 0], refuse),
            (libc::SYS_kill, [4242, 6, 0, 0, 0, 0], allow),
            (libc::SYS_kill, [1, 9, 0, 0, 0, 0], refuse),
            (libc::SYS_kill, [u64::from(u32::MAX), 9, 0, 0, 0, 0], refuse),
            (libc::SYS_tgkill, [4242, 4243, 6, 0, 0, 0], allow),
            (libc::SYS_tgkill, [4243, 4243, 6, 0, 0, 0], refuse),
            (libc::SYS_tkill, [4242, 6, 0, 0, 0, 0], allow),
            (libc::SYS_tkill, [4243, 6, 0, 0, 0, 0], refuse),
            (libc::SYS_clock_gettime, [1, 0, 0, 0, 0, 0], allow),
            (libc::SYS_clock_gettime, [2, 0, 0, 0, 0, 0], allow),
            // Pid 1's CPU clock: `!1 << 3 | 2`, as the C library makes it.
            (
                libc::SYS_clock_gettime,
                [0xFFFF_FFF2, 0, 0, 0, 0, 0],
                refuse,
            ),
            (libc::SYS_clock_nanosleep, [1, 0, 0, 0, 0, 0], allow),
            (
                libc::SYS_clock_nanosleep,
                [0xFFFF_FFF2, 0, 0, 0, 0, 0],
                refuse,
            ),
            (libc::SYS_clock_getres, [1, 0, 0, 0, 0, 0], allow),
            (libc::SYS_clock_getres, [0xFFFF_FFF2, 0, 0, 0, 0, 0], refuse),
            // Its own CPU clock and its first thread's, by its id, and the caller's by 0.
            (
                libc::SYS_clock_gettime,
                [u64::from((!4242u32) << 3 | 2), 0, 0, 0, 0, 0],
                allow,
            ),
            (
                libc::SYS_clock_gettime,
                [u64::from((!4242u32) << 3 | 6), 0, 0, 0, 0, 0],
                allow,
            ),
            (
                libc::SYS_clock_getres,
                [u64::from((!4242u32) << 3 | 2), 0, 0, 0, 0, 0],
                allow,
            ),
            (libc::SYS_clock_gettime, [0xFFFF_FFFA, 0, 0, 0, 0, 0], allow),
            (libc::SYS_clock_gettime, [0xFFFF_FFFE, 0, 0, 0, 0, 0], allow),
            // Another thread's, by its id.
            (
                libc::SYS_clock_gettime,
                [u64::from((!4243u32) << 3 | 6), 0, 0, 0, 0, 0],
                refuse,
            ),
            // Waits and wakes, private or shared, by either clock.
            (libc::SYS_futex, [0, 0, 0, 0, 0, 0], allow),
            (libc::SYS_futex, [0, 128 | 9, 0, 0, 0, 0], allow),
            (libc::SYS_futex, [0, 256 | 9, 0, 0, 0, 0], allow),
            (libc::SYS_futex, [0, 128 | 1, 0, 0, 0, 0], allow),
            (libc::SYS_futex, [0, 128 | 5, 0, 0, 0, 0], allow),
            // Priority inheritance, and what is no operation.
            (libc::SYS_futex, [0, 128 | 6, 0, 0, 0, 0], refuse),
            (libc::SYS_futex, [0, 7, 0, 0, 0, 0], refuse),
            (libc::SYS_futex, [0, 128 | 13, 0, 0, 0, 0], refuse),
            (libc::SYS_futex, [0, 0x200 | 9, 0, 0, 0, 0], refuse),
        ] {
            assert_eq!(call(nr, args), expected, "call {nr} {args:?}");
        }
        assert_eq!(
            run(&program, 0x4000_0003, libc::SYS_read as u32, [0; 6]),
            libc::SECCOMP_RET_KILL_PROCESS
        );
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            run(&program, AUDIT_ARCH, 0x4000_0000, [0; 6]),
            refuse,
            "an x32 read"
        );
    }

    #[test]
    fn its_own_cpu_clocks_are_let_through_as_the_c_library_names_them() {
        let clock_of = |named: &dyn Fn(&mut libc::clockid_t) -> libc::c_int| {
            let mut clock = 0;
            assert_eq!(named(&mut clock), 0);
            u64::from(clock as u32)
        };
        // SAFETY: each writes only to `clock`, which outlives the call.
        let process = clock_of(&|c| unsafe { libc::clock_getcpuclockid(0, c) });
        let pid = std::process::id();
        let by_pid = clock_of(&|c| unsafe { libc::clock_getcpuclockid(pid as libc::pid_t, c) });
        // SAFETY: as above; `pthread_self` is this thread, which outlives the call.
        let thread = clock_of(&|c| unsafe { libc::pthread_getcpuclockid(libc::pthread_self(), c) });
        // As the helper's first thread, whose id is its pid.
        // SAFETY: `gettid` reads nothing of this process's.
        let tid = unsafe { libc::gettid() } as u32;
        for (helper, clock) in [(pid, process), (pid, by_pid), (tid, thread)] {
            let program = assemble(&filter(helper));
            for nr in [libc::SYS_clock_gettime, libc::SYS_clock_getres] {
                assert_eq!(
                    run(&program, AUDIT_ARCH, nr as u32, [clock, 0, 0, 0, 0, 0]),
                    libc::SECCOMP_RET_ALLOW,
                    "call {nr} clock {clock:#x}"
                );
            }
        }
    }
}
