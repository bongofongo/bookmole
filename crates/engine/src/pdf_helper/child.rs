//! The helper's side: bounds itself and gives up what it never needs, then answers one request
//! at a time until its input ends or it has waited too long for the next.

use std::fs::File;
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use super::CHANNEL;
use super::wire::{Answer, Body, Read, Request, Setup};
use super::{EXIT_DEADLINE, EXIT_GARBLED, EXIT_REFUSED};
use crate::preview::Pdf;

/// Serves the program on stdin and stdout; the exit code.
pub(crate) fn serve() -> i32 {
    close_inherited();
    // A panic is caught where the file is read; nothing is printed for it.
    std::panic::set_hook(Box::new(|_| {}));
    no_core_dumps();
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    if writeln!(output, "{}", super::handshake())
        .and_then(|()| output.flush())
        .is_err()
    {
        return 0;
    }
    let setup = match line(&mut input) {
        Some(l) => match serde_json::from_slice::<Setup>(&l) {
            Ok(s) => s,
            Err(_) => return EXIT_GARBLED,
        },
        None => return 0,
    };
    bound_memory(&setup);
    #[cfg(all(feature = "internals", target_os = "linux"))]
    {
        // SAFETY: `getppid` reads nothing of this process's.
        let program = unsafe { nix::libc::getppid() };
        PROGRAM.store(program, std::sync::atomic::Ordering::Relaxed);
    }
    let entered = super::sandbox::enter();
    // The helper's last thread.
    let watch = Watch::start(&setup);
    let missing = super::sandbox::finish(entered);
    let ready = if missing.is_empty() {
        "ready".to_string()
    } else {
        format!("ready without {}", missing.join(", "))
    };
    if writeln!(output, "{ready}")
        .and_then(|()| output.flush())
        .is_err()
    {
        return 0;
    }
    loop {
        watch.idle();
        let Some(l) = line(&mut input) else {
            return 0;
        };
        let Ok(request) = serde_json::from_slice::<Request>(&l) else {
            return EXIT_GARBLED;
        };
        if writeln!(output, "ack {}", request.id)
            .and_then(|()| output.flush())
            .is_err()
        {
            return 0;
        }
        watch.reading();
        bound_cpu(&setup);
        #[cfg(target_os = "linux")]
        let Some(file) = take_file() else {
            return EXIT_GARBLED;
        };
        #[cfg(target_os = "linux")]
        let file = Some(file);
        #[cfg(not(target_os = "linux"))]
        let file = None;
        let Some(body) = body(request.read, &request.path.path(), file) else {
            return EXIT_REFUSED;
        };
        let answer = Answer {
            id: request.id,
            body,
        };
        if serde_json::to_writer(&mut output, &answer).is_err()
            || output.write_all(b"\n").is_err()
            || output.flush().is_err()
        {
            return 0;
        }
    }
}

/// What `read` makes of the file at `path`, or of `file` where it was handed over open; `path`
/// then only names it. `None` where the system refused a read of the file as no property of it.
fn body(read: Read, path: &Path, file: Option<File>) -> Option<Body> {
    // The helper's heap cap bounds what a document holds.
    Some(match read {
        Read::Info => Body::Info(
            of_file(path, file, Clone::clone, |pdf| {
                crate::pdf::info_here(pdf, None)
            })?
            .map(Into::into)
            .map_err(Into::into),
        ),
        Read::Identity => Body::Identity(
            of_file(path, file, Clone::clone, |pdf| {
                crate::pdf::identity_here(pdf, None)
            })?
            .map(Into::into)
            .map_err(Into::into),
        ),
        Read::Marks => Body::Marks(
            of_file(path, file, Clone::clone, |pdf| {
                crate::preview::marks_here(pdf, None)
            })?
            .map(Into::into)
            .map_err(Into::into),
        ),
        #[cfg(feature = "internals")]
        Read::Probe => Body::Probe(probe(path, file)),
        #[cfg(feature = "internals")]
        Read::Fault => fault(),
    })
}

/// `read` of the file, opened (`unopened` says what of it where it could not be); `None` where
/// the system refused a read of it as no property of the file.
fn of_file<T, E>(
    path: &Path,
    file: Option<File>,
    unopened: impl FnOnce(&crate::diagnostic::Diagnostic) -> E,
    read: impl FnOnce(&Pdf<'_>) -> Result<T, E>,
) -> Option<Result<T, E>> {
    let pdf = match file {
        Some(f) => Pdf::of(f, path),
        None => Pdf::open(path),
    };
    let read = pdf.as_ref().map_err(unopened).and_then(read);
    if pdf.is_ok_and(|pdf| pdf.refused()) {
        return None;
    }
    Some(read)
}

/// Faults off any stack's guard: the helper is to end at once.
#[cfg(feature = "internals")]
fn fault() -> ! {
    // SAFETY: not safe, and meant not to be: the read faults at an address in the first page,
    // which nothing maps.
    unsafe { std::ptr::read_volatile(std::ptr::without_provenance::<u8>(8)) };
    std::process::abort()
}

/// The file the request just read names, handed over open on [`CHANNEL`]; `None` where none
/// came with it.
#[cfg(target_os = "linux")]
fn take_file() -> Option<File> {
    use nix::sys::socket::{ControlMessageOwned, MsgFlags, UnixAddr, recvmsg};
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    let mut byte = [0u8; 1];
    let mut space = nix::cmsg_space!([RawFd; 1]);
    let mut fds = Vec::new();
    {
        let mut iov = [std::io::IoSliceMut::new(&mut byte)];
        let got = recvmsg::<UnixAddr>(
            CHANNEL,
            &mut iov,
            Some(&mut space),
            MsgFlags::MSG_CMSG_CLOEXEC,
        )
        .ok()?;
        for c in got.cmsgs().ok()? {
            if let ControlMessageOwned::ScmRights(more) = c {
                fds.extend(more);
            }
        }
    }
    // SAFETY: the kernel made each of these descriptors for this process just now, and nothing
    // else holds them.
    let owned: Vec<OwnedFd> = fds
        .into_iter()
        .map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
        .collect();
    owned.into_iter().next().map(File::from)
}

/// Tries what a helper must not be able to do, in the folder `dir`, handed over open as `folder`
/// where it was: to its files `keep` and `secret`, among others, and to the program. The folder
/// is named `probe-` and the port to try to connect to.
#[cfg(feature = "internals")]
fn probe(dir: &Path, folder: Option<File>) -> Vec<super::wire::Attempt> {
    use std::io::Error;
    let outcome = |r: std::io::Result<()>| r.err().map(|e| e.to_string());
    let port = dir
        .file_name()
        .and_then(|n| n.to_str()?.strip_prefix("probe-")?.parse::<u16>().ok())
        .ok_or_else(|| Error::other("no port named"));
    let connect = port.and_then(|p| std::net::TcpStream::connect(("127.0.0.1", p)).map(drop));
    let thread = std::thread::Builder::new()
        .spawn(|| ())
        .and_then(|t| t.join().map_err(|_| Error::other("it panicked")));
    let keep = dir.join("keep");
    let read = match &folder {
        // Beside the folder it holds open.
        #[cfg(unix)]
        Some(f) => nix::fcntl::openat(
            f,
            "secret",
            nix::fcntl::OFlag::O_RDONLY,
            nix::sys::stat::Mode::empty(),
        )
        .map(drop)
        .map_err(Error::from),
        _ => std::fs::read(dir.join("secret")).map(drop),
    };
    #[cfg_attr(not(target_os = "linux"), expect(unused_mut))]
    let mut attempts = vec![
        ("read", read),
        ("write", std::fs::write(dir.join("written"), b"Middlemarch")),
        ("remove", std::fs::remove_file(&keep)),
        ("rename", std::fs::rename(&keep, dir.join("moved"))),
        ("connect", connect),
        (
            "socket",
            std::net::UdpSocket::bind(("127.0.0.1", 0)).map(drop),
        ),
        (
            "exec",
            std::process::Command::new("/bin/true").status().map(drop),
        ),
        ("thread", thread),
    ];
    #[cfg(target_os = "linux")]
    {
        attempts.extend(file_attempts(&keep, folder.as_ref()));
        drop(folder);
        attempts.extend(process_attempts());
    }
    attempts
        .into_iter()
        .map(|(act, r)| super::wire::Attempt {
            act: act.into(),
            refused: outcome(r),
        })
        .collect()
}

/// The program, for the probe: asked before the sandbox, which refuses asking.
#[cfg(all(feature = "internals", target_os = "linux"))]
static PROGRAM: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// `-1` as the error it stands for.
#[cfg(all(feature = "internals", target_os = "linux"))]
fn done(r: nix::libc::c_long) -> std::io::Result<()> {
    if r == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// What the probe tries that only Linux has, to its file `keep`, to the folder it holds open,
/// and to the program's files and terminals.
#[cfg(all(feature = "internals", target_os = "linux"))]
fn file_attempts(keep: &Path, folder: Option<&File>) -> Vec<(&'static str, std::io::Result<()>)> {
    use nix::libc;
    use std::io::Error;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let c_keep = std::ffi::CString::new(keep.as_os_str().as_bytes()).map_err(Error::other);
    let program = PROGRAM.load(std::sync::atomic::Ordering::Relaxed);
    // A shared lock, given back should it be taken.
    let lock = |fd: i32| {
        // SAFETY: takes no pointer.
        let taken = done(unsafe { libc::flock(fd, libc::LOCK_SH | libc::LOCK_NB) }.into());
        if taken.is_ok() {
            // SAFETY: as above.
            unsafe { libc::flock(fd, libc::LOCK_UN) };
        }
        taken
    };
    vec![
        (
            "environ",
            std::fs::read(format!("/proc/{program}/environ")).map(drop),
        ),
        ("terminal", std::fs::File::open("/dev/ptmx").map(drop)),
        ("lock", lock(folder.map_or(0, |f| f.as_raw_fd()))),
        (
            "times",
            c_keep
                .as_ref()
                .map_err(|e| Error::other(e.to_string()))
                .and_then(|p| {
                    // SAFETY: `p` names a path that outlives the call; no times means now.
                    done(
                        unsafe { libc::utimensat(libc::AT_FDCWD, p.as_ptr(), std::ptr::null(), 0) }
                            .into(),
                    )
                }),
        ),
        (
            "truncate",
            nix::unistd::truncate(keep, 0).map_err(Error::from),
        ),
        (
            "chmod",
            std::fs::set_permissions(keep, std::fs::Permissions::from_mode(0o777)),
        ),
        ("stat", std::fs::metadata(keep).map(drop)),
        (
            "xattr",
            c_keep.and_then(|p| {
                // SAFETY: every pointer names a value that outlives the call, which only
                // reads them.
                done(
                    unsafe {
                        libc::setxattr(
                            p.as_ptr(),
                            c"user.bookmole".as_ptr(),
                            b"x".as_ptr().cast(),
                            1,
                            0,
                        )
                    }
                    .into(),
                )
            }),
        ),
    ]
}

/// What the probe tries that only Linux has, to the program and to the helper's own limits.
#[cfg(all(feature = "internals", target_os = "linux"))]
fn process_attempts() -> Vec<(&'static str, std::io::Result<()>)> {
    use nix::libc;
    use std::io::Error;
    // Past the standard three and the channel; the folder it was handed is closed by now. By
    // `fstat` itself, as the filter lets through no other call that tells of a descriptor.
    let inherited: Vec<_> = (super::CHANNEL + 1..64)
        .filter(|&fd| {
            let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
            // SAFETY: `fd` is a descriptor, open or not; the kernel writes only to `st`, which
            // outlives the call.
            unsafe { libc::syscall(libc::SYS_fstat, fd, st.as_mut_ptr()) == 0 }
        })
        .collect();
    let program = PROGRAM.load(std::sync::atomic::Ordering::Relaxed);
    // The program's CPU clock, named as the C library names it.
    let clock = || {
        let mut at = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `at` outlives the call, which writes only to it.
        done(unsafe { libc::clock_gettime(((!program) << 3) | 2, &raw mut at) }.into())
    };
    // A segment of its own, removed should it be made.
    let ipc = || {
        // SAFETY: takes no pointer.
        let id = unsafe { libc::shmget(libc::IPC_PRIVATE, 4096, libc::IPC_CREAT | 0o600) };
        if id != -1 {
            // SAFETY: names the segment just made; no buffer is read for `IPC_RMID`.
            unsafe { libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut()) };
        }
        done(id.into())
    };
    // The program's CPUs set to those it has.
    let schedule = || {
        let size = std::mem::size_of::<libc::cpu_set_t>();
        // SAFETY: a set of CPUs is plain bits.
        let mut cpus: libc::cpu_set_t = unsafe { std::mem::zeroed() };
        // SAFETY: `cpus` outlives both calls, which read or write only it.
        done(unsafe { libc::sched_getaffinity(program, size, &raw mut cpus) }.into())?;
        // SAFETY: as above.
        done(unsafe { libc::sched_setaffinity(program, size, &raw const cpus) }.into())
    };
    vec![
        // Signal 0 asks only whether a signal would be let through.
        // SAFETY: takes no pointer.
        ("signal", done(unsafe { libc::kill(program, 0) }.into())),
        // SAFETY: takes no pointer; stdin is a pipe, which signals the program as it is read.
        (
            "setown",
            done(unsafe { libc::fcntl(0, libc::F_SETOWN, program) }.into()),
        ),
        ("ipc", ipc()),
        ("schedule", schedule()),
        ("clock", clock()),
        // The id of the user's keyring (`KEYCTL_GET_KEYRING_ID`, `KEY_SPEC_USER_KEYRING`).
        // SAFETY: takes no pointer.
        (
            "keyring",
            done(unsafe { libc::syscall(libc::SYS_keyctl, 0, -4, 0) }),
        ),
        (
            "limit",
            nix::sys::resource::getrlimit(nix::sys::resource::Resource::RLIMIT_NOFILE)
                .and_then(|(soft, hard)| {
                    nix::sys::resource::setrlimit(
                        nix::sys::resource::Resource::RLIMIT_NOFILE,
                        soft,
                        hard,
                    )
                })
                .map_err(Error::from),
        ),
        (
            "dumpable",
            nix::sys::prctl::set_dumpable(false).map_err(Error::from),
        ),
        (
            "inherit",
            if inherited.is_empty() {
                Err(Error::other("none open"))
            } else {
                Ok(())
            },
        ),
    ]
}

/// One line of the program's, without its newline; `None` at the end of input, on a read
/// error, or past the longest line a request takes.
fn line(input: &mut impl BufRead) -> Option<Vec<u8>> {
    let mut l = Vec::new();
    let n = std::io::Read::take(&mut *input, super::MAX_REQUEST_BYTES as u64 + 1)
        .read_until(b'\n', &mut l)
        .ok()?;
    if n == 0 || l.pop() != Some(b'\n') {
        return None;
    }
    Some(l)
}

fn bound_memory(setup: &Setup) {
    // Counting even with no cap, so memory the system refuses ends the helper with its own code.
    super::alloc::cap(setup.heap_bytes.unwrap_or(u64::MAX));
    #[cfg(target_os = "linux")]
    if let Some(bytes) = setup.address_space_bytes {
        use nix::sys::resource::{Resource, getrlimit, setrlimit};
        let hard = getrlimit(Resource::RLIMIT_AS).map_or(bytes, |(_, hard)| hard);
        let v = bytes.min(hard);
        let _ = setrlimit(Resource::RLIMIT_AS, v, v);
    }
}

/// Unix: the next file may take `cpu_seconds` more than every file before it took. On Linux the
/// program sets it, since the filter refuses the helper any change to its own limits.
fn bound_cpu(setup: &Setup) {
    #[cfg(all(unix, not(target_os = "linux")))]
    if let Some(seconds) = setup.cpu_seconds {
        use nix::sys::resource::{Resource, UsageWho, getrlimit, getrusage, setrlimit};
        let Ok(usage) = getrusage(UsageWho::RUSAGE_SELF) else {
            return;
        };
        let used = usage.user_time().tv_sec() + usage.system_time().tv_sec() + 1;
        let soft = u64::try_from(used).unwrap_or(0).saturating_add(seconds);
        let hard = getrlimit(Resource::RLIMIT_CPU).map_or(soft, |(_, hard)| hard);
        let _ = setrlimit(Resource::RLIMIT_CPU, soft.min(hard), hard);
    }
    #[cfg(any(not(unix), target_os = "linux"))]
    let _ = setup;
}

/// Closes every descriptor past the standard three and, on Linux, [`CHANNEL`]: the program may
/// have held one open without marking it close-on-exec, a launcher's socket among them.
fn close_inherited() {
    #[cfg(unix)]
    {
        use nix::libc;
        #[cfg(target_os = "linux")]
        let first = CHANNEL + 1;
        #[cfg(not(target_os = "linux"))]
        let first = 3;
        #[cfg(target_os = "linux")]
        {
            // SAFETY: closes descriptors only, and nothing in this process holds one of these
            // yet.
            if unsafe { libc::syscall(libc::SYS_close_range, first, libc::c_uint::MAX, 0) } == 0 {
                return;
            }
            // Before Linux 5.9, those `/proc` lists, which may be past the soft limit.
            let open: Option<Vec<libc::c_int>> = std::fs::read_dir("/proc/self/fd").ok().map(|d| {
                d.flatten()
                    .filter_map(|e| e.file_name().to_str()?.parse().ok())
                    .collect()
            });
            if let Some(open) = open {
                for fd in open.into_iter().filter(|&fd| fd >= first) {
                    // SAFETY: as above.
                    unsafe { libc::close(fd) };
                }
                return;
            }
        }
        // A descriptor may be past the soft limit, which may have been lowered after it was
        // opened, but not past the hard limit.
        use nix::sys::resource::{Resource, getrlimit};
        let top = getrlimit(Resource::RLIMIT_NOFILE).map_or(1 << 16, |(_, hard)| hard.min(1 << 16));
        for fd in first..libc::c_int::try_from(top).unwrap_or(1 << 16) {
            // SAFETY: closes descriptors only, and nothing in this process holds one of these
            // yet.
            unsafe { libc::close(fd) };
        }
    }
}

/// A helper ended by a limit leaves no core file behind.
fn no_core_dumps() {
    #[cfg(unix)]
    {
        use nix::sys::resource::{Resource, setrlimit};
        let _ = setrlimit(Resource::RLIMIT_CORE, 0, 0);
    }
    // A core pattern that pipes to a crash reporter ignores RLIMIT_CORE.
    #[cfg(target_os = "linux")]
    let _ = nix::sys::prctl::set_dumpable(false);
}

enum Phase {
    Idle { since: Instant },
    Reading { since: Instant },
}

/// A thread that ends the helper when one file takes past its deadline, which holds even where
/// the program is gone, and when no request has come for a while.
struct Watch {
    phase: Arc<(Mutex<Phase>, Condvar)>,
}

impl Watch {
    fn start(setup: &Setup) -> Watch {
        let phase = Arc::new((
            Mutex::new(Phase::Idle {
                since: Instant::now(),
            }),
            Condvar::new(),
        ));
        let deadline = setup.deadline_ms.map(Duration::from_millis);
        let idle = Duration::from_millis(setup.idle_ms);
        let watched = Arc::clone(&phase);
        let (running, started) = std::sync::mpsc::sync_channel(0);
        let spawned = std::thread::Builder::new()
            .name("pdf-helper-watch".into())
            .stack_size(64 * 1024)
            .spawn(move || {
                let _ = running.send(());
                watch(&watched, deadline, idle);
            });
        // Running, not only made: a thread's start makes calls the filter after it refuses.
        if spawned.is_err() || started.recv().is_err() {
            std::process::exit(0);
        }
        Watch { phase }
    }

    fn set(&self, p: Phase) {
        let (lock, cv) = &*self.phase;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = p;
        cv.notify_one();
    }

    fn idle(&self) {
        self.set(Phase::Idle {
            since: Instant::now(),
        });
    }

    fn reading(&self) {
        self.set(Phase::Reading {
            since: Instant::now(),
        });
    }
}

/// Ends the helper while its reading may still be running: on Unix without running anything
/// more in this process.
fn leave(code: i32) -> ! {
    #[cfg(unix)]
    super::alloc::end(code);
    #[cfg(not(unix))]
    std::process::exit(code);
}

fn watch(phase: &(Mutex<Phase>, Condvar), deadline: Option<Duration>, idle: Duration) {
    let (lock, cv) = phase;
    let mut p = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        let (end, code) = match *p {
            Phase::Idle { since } => (Some(since + idle), 0),
            Phase::Reading { since } => (deadline.map(|d| since + d), EXIT_DEADLINE),
        };
        let wait = match end {
            Some(end) => {
                let now = Instant::now();
                if now >= end {
                    leave(code);
                }
                end - now
            }
            None => Duration::from_secs(3600),
        };
        p = cv
            .wait_timeout(p, wait)
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}
