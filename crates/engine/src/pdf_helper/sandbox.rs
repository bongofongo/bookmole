//! What a helper gives up before it reads a request, on Linux: writing any file, the network,
//! starting a program or another process, and tracing one. Landlock leaves it reading files and
//! nothing more; a seccomp filter refuses the system calls that make sockets, start programs and
//! processes, and trace. Each holds alone where the kernel lacks the other.

/// Gives up what a helper never needs; the parts of that the system could not hold to.
pub(crate) fn enter() -> Vec<&'static str> {
    #[cfg(target_os = "linux")]
    {
        let mut missing = Vec::new();
        // Landlock asks for it, and seccomp takes no filter from an unprivileged process without.
        let privs = nix::sys::prctl::set_no_new_privs().is_ok();
        missing.extend(landlock());
        if !privs || !seccomp() {
            missing.push("seccomp");
        }
        missing
    }
    #[cfg(not(target_os = "linux"))]
    vec!["a sandbox"]
}

/// Files may be read, anywhere, and nothing else done to them; no TCP port is bound or connected
/// to; no signal reaches a process outside. As much of that as the kernel holds to; what it
/// cannot.
#[cfg(target_os = "linux")]
fn landlock() -> Option<&'static str> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, LandlockStatus, Ruleset, RulesetAttr, RulesetCreatedAttr,
        Scope, path_beneath_rules,
    };
    // Every right this crate knows, so each the kernel adds is given up as it arrives.
    let abi = ABI::V10;
    let read = AccessFs::ReadFile | AccessFs::ReadDir;
    let restricted = Ruleset::default()
        .handle_access(AccessFs::from_all(abi))
        .and_then(|r| r.handle_access(AccessNet::from_all(abi)))
        .and_then(|r| r.scope(Scope::from_all(abi)))
        .and_then(|r| r.create())
        .and_then(|r| r.add_rules(path_beneath_rules(["/"], read)))
        .and_then(|r| r.restrict_self());
    match restricted.map(|s| s.landlock) {
        // Network rules came with ABI 4.
        Ok(LandlockStatus::Available { effective_abi, .. }) if effective_abi >= ABI::V4 => None,
        Ok(LandlockStatus::Available { .. }) => Some("landlock's network rules"),
        _ => Some("landlock"),
    }
}

/// Whether the filter holds from now on, in this thread and every one it starts.
#[cfg(target_os = "linux")]
fn seccomp() -> bool {
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    return bpf::install(&bpf::assemble(&bpf::filter()));
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    false
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod bpf {
    use nix::libc;

    /// Where in `struct seccomp_data` a filter reads.
    const NR: u32 = 0;
    const ARCH: u32 = 4;
    /// The low half of the first argument, on the little-endian machines filtered here.
    const ARG0: u32 = 16;

    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xC000_00B7;

    /// Refused outright.
    const REFUSED: &[libc::c_long] = &[
        libc::SYS_socket,
        libc::SYS_connect,
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_ptrace,
        // Its operations pass no seccomp filter.
        libc::SYS_io_uring_setup,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_fork,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_vfork,
    ];

    /// Where a step goes when its test holds.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum End {
        Allow,
        Refuse,
        /// As though the kernel had no such call, so the C library falls back to one a filter
        /// can read.
        Absent,
        Kill,
    }

    pub(super) enum Step {
        /// Reads the word at this offset of `struct seccomp_data`.
        Load(u32),
        If(Test, u32, End),
        Unless(Test, u32, End),
        Return(End),
    }

    pub(super) enum Test {
        Equal,
        AtLeast,
        AnyBit,
    }

    /// The filter, step by step: a call made as another architecture ends the helper; a new
    /// thread is allowed, a new process is not.
    pub(super) fn filter() -> Vec<Step> {
        use End::*;
        use Step::*;
        use Test::*;
        let mut steps = vec![Load(ARCH), Unless(Equal, AUDIT_ARCH, Kill), Load(NR)];
        // x32 calls carry this bit under the same architecture, and would pass every test below.
        #[cfg(target_arch = "x86_64")]
        steps.push(If(AtLeast, 0x4000_0000, Refuse));
        // Its flags are behind a pointer no filter reads; threads come by `clone` instead.
        steps.push(If(Equal, libc::SYS_clone3 as u32, Absent));
        steps.extend(REFUSED.iter().map(|&nr| If(Equal, nr as u32, Refuse)));
        steps.extend([
            Unless(Equal, libc::SYS_clone as u32, Allow),
            Load(ARG0),
            If(AnyBit, libc::CLONE_THREAD as u32, Allow),
            Return(Refuse),
        ]);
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
                Step::If(t, k, end) => op(jmp(t), *k, jump(i, *end), 0),
                Step::Unless(t, k, end) => op(jmp(t), *k, 0, jump(i, *end)),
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
        // only reads them; it changes nothing but this thread's filter.
        let set = unsafe {
            libc::prctl(
                libc::PR_SET_SECCOMP,
                libc::SECCOMP_MODE_FILTER as libc::c_ulong,
                &raw const prog,
            )
        };
        set == 0
    }

    #[test]
    fn every_jump_lands_on_the_return_of_its_end() {
        let steps = filter();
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
                _ => continue,
            };
            assert_eq!(taken, steps.len() + end as usize, "step {i}");
        }
    }
}
