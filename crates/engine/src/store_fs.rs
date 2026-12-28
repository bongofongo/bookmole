//! File operations inside the book store, made relative to folders held open.
//!
//! The store's folder is the reader's and may be shared or synced, so another program can swap a
//! folder in it for a symbolic link at any moment. On Unix every create, rename and delete here
//! goes through a handle on its folder, each folder below the store's own is opened without
//! following a link, and a delete names a file only after checking it is the regular file that
//! was listed. What remains possible is that a folder already held open is moved elsewhere on the
//! same disk by a program that can write to both places; work then lands in it where it now is.
//! Elsewhere the same calls work on paths and check for links first, which leaves the window
//! between check and use.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The file system's name for a file: device and inode.
pub(crate) type FileId = (u64, u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Dir,
    Link,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stat {
    pub id: FileId,
    pub kind: Kind,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// A folder held open.
#[derive(Debug)]
pub(crate) struct Dir {
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
    path: PathBuf,
}

fn not_a_folder(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotADirectory,
        format!("{} is not a folder", path.display()),
    )
}

#[cfg(unix)]
mod imp {
    use super::*;
    use nix::errno::Errno;
    use nix::fcntl::{AtFlags, OFlag, openat, renameat};
    use nix::sys::stat::{FileStat, Mode, SFlag, fstatat, mkdirat};
    use nix::unistd::{UnlinkatFlags, fsync, linkat, unlinkat};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[allow(clippy::unnecessary_cast)]
    fn stat_of(st: &FileStat) -> Stat {
        let fmt = SFlag::from_bits_truncate(st.st_mode as _) & SFlag::S_IFMT;
        let kind = if fmt == SFlag::S_IFREG {
            Kind::File
        } else if fmt == SFlag::S_IFDIR {
            Kind::Dir
        } else if fmt == SFlag::S_IFLNK {
            Kind::Link
        } else {
            Kind::Other
        };
        let modified = (st.st_mtime as i64 >= 0).then(|| {
            SystemTime::UNIX_EPOCH
                + std::time::Duration::new(st.st_mtime as u64, st.st_mtime_nsec as u32)
        });
        Stat {
            id: (st.st_dev as u64, st.st_ino as u64),
            kind,
            len: st.st_size as u64,
            modified,
        }
    }

    fn dir_flags() -> OFlag {
        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC
    }

    impl Dir {
        /// The store's own folder. It may itself be a link, since the reader chose it.
        pub(crate) fn open_root(path: &Path) -> io::Result<Dir> {
            let file = File::open(path)?;
            if !file.metadata()?.is_dir() {
                return Err(not_a_folder(path));
            }
            Ok(Dir {
                fd: OwnedFd::from(file),
                path: path.to_path_buf(),
            })
        }

        pub(crate) fn id(&self) -> io::Result<FileId> {
            let m = File::from(self.fd.try_clone()?).metadata()?;
            Ok((m.dev(), m.ino()))
        }

        /// The folder `name` inside this one, never through a link; made first when `create`.
        pub(crate) fn sub(&self, name: &str, create: bool) -> io::Result<Dir> {
            if create {
                match mkdirat(&self.fd, name, Mode::from_bits_truncate(0o777)) {
                    Ok(()) => fsync(&self.fd).map_err(io::Error::from)?,
                    Err(Errno::EEXIST) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let fd = openat(&self.fd, name, dir_flags(), Mode::empty())?;
            Ok(Dir {
                fd,
                path: self.path.join(name),
            })
        }

        /// A new file `name`, refused if anything at all is there already, a link included.
        pub(crate) fn create_new(&self, name: &str) -> io::Result<File> {
            self.create_with(name, Mode::from_bits_truncate(0o644))
        }

        /// [`Dir::create_new`], for this user alone to read.
        pub(crate) fn create_private(&self, name: &str) -> io::Result<File> {
            self.create_with(name, Mode::from_bits_truncate(0o600))
        }

        fn create_with(&self, name: &str, mode: Mode) -> io::Result<File> {
            let flags = OFlag::O_WRONLY
                | OFlag::O_CREAT
                | OFlag::O_EXCL
                | OFlag::O_NOFOLLOW
                | OFlag::O_CLOEXEC;
            let fd = openat(&self.fd, name, flags, mode)?;
            Ok(File::from(fd))
        }

        pub(crate) fn open_read(&self, name: &str) -> io::Result<File> {
            let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
            Ok(File::from(openat(&self.fd, name, flags, Mode::empty())?))
        }

        /// The regular file `name`, to read and write, made empty if nothing is there; never
        /// through a link.
        pub(crate) fn open_rw(&self, name: &str) -> io::Result<File> {
            let flags = OFlag::O_RDWR
                | OFlag::O_CREAT
                | OFlag::O_NOFOLLOW
                | OFlag::O_NONBLOCK
                | OFlag::O_CLOEXEC;
            let fd = openat(&self.fd, name, flags, Mode::from_bits_truncate(0o644))?;
            let file = File::from(fd);
            if !file.metadata()?.is_file() {
                return Err(io::Error::other(format!("{name} is not a regular file")));
            }
            Ok(file)
        }

        /// What `name` is, without following a link; `None` when nothing is there.
        pub(crate) fn stat(&self, name: &str) -> io::Result<Option<Stat>> {
            match fstatat(&self.fd, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(st) => Ok(Some(stat_of(&st))),
                Err(Errno::ENOENT) => Ok(None),
                Err(e) => Err(e.into()),
            }
        }

        /// Gives `made`, a private file, the permissions of the file `name`: what stands for a
        /// file the reader made private is private too. With no file at `name`, `made` stays
        /// private. `name` is not opened, so one this user cannot read is no error; this user can
        /// always read `made`.
        #[allow(clippy::unnecessary_cast)]
        pub(crate) fn copy_permissions(&self, name: &str, made: &File) -> io::Result<()> {
            let mode = match fstatat(&self.fd, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
                Ok(st) if stat_of(&st).kind == Kind::File => st.st_mode as u32 & 0o777 | 0o400,
                Ok(_) | Err(Errno::ENOENT) => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            if made.metadata()?.mode() & 0o777 == mode {
                return Ok(());
            }
            made.set_permissions(std::fs::Permissions::from_mode(mode))
        }

        pub(crate) fn rename(&self, name: &str, to: &Dir, to_name: &str) -> io::Result<()> {
            renameat(&self.fd, name, &to.fd, to_name)?;
            Ok(())
        }

        pub(crate) fn unlink(&self, name: &str) -> io::Result<()> {
            unlinkat(&self.fd, name, UnlinkatFlags::NoRemoveDir)?;
            Ok(())
        }

        /// Gives the file `name` the further name `to_name` in `to`, never replacing what is
        /// there: `Ok(false)` when that name is taken, a link or folder included. A disk that
        /// keeps one name per file is given a rename instead, after a check that leaves the
        /// window between check and use.
        pub(crate) fn link_new(&self, name: &str, to: &Dir, to_name: &str) -> io::Result<bool> {
            match linkat(&self.fd, name, &to.fd, to_name, AtFlags::empty()) {
                Ok(()) => Ok(true),
                Err(Errno::EEXIST) => Ok(false),
                Err(Errno::EPERM | Errno::ENOTSUP | Errno::EMLINK | Errno::ENOSYS) => {
                    self.rename_new(name, to, to_name)
                }
                Err(e) => Err(e.into()),
            }
        }

        pub(crate) fn remove_dir(&self, name: &str) -> io::Result<()> {
            unlinkat(&self.fd, name, UnlinkatFlags::RemoveDir)?;
            Ok(())
        }

        pub(crate) fn names(&self) -> io::Result<Vec<String>> {
            let mut dir = nix::dir::Dir::from_fd(self.fd.try_clone()?)?;
            let mut out = Vec::new();
            for entry in dir.iter() {
                let entry = entry?;
                if let Ok(name) = entry.file_name().to_str()
                    && name != "."
                    && name != ".."
                {
                    out.push(name.to_string());
                }
            }
            Ok(out)
        }

        pub(crate) fn sync(&self) -> io::Result<()> {
            fsync(&self.fd)?;
            Ok(())
        }

        /// `name`'s bytes when it is a regular file of at most `max` bytes; `None` for anything
        /// else, a link, a folder or a pipe included. Never blocks on a pipe.
        pub(crate) fn read_small(&self, name: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
            use std::io::Read;
            let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
            let fd = match openat(&self.fd, name, flags, Mode::empty()) {
                Ok(fd) => fd,
                Err(_) => return Ok(None),
            };
            let file = File::from(fd);
            let meta = file.metadata()?;
            if !meta.is_file() || meta.len() > max as u64 {
                return Ok(None);
            }
            let mut out = Vec::new();
            file.take(max as u64 + 1).read_to_end(&mut out)?;
            Ok((out.len() <= max).then_some(out))
        }
    }

    /// Locks `file` unless another process holds it while writing a copy (see [`hold`]): `Err`
    /// when it is held, `Ok(None)` when the disk cannot lock at all.
    fn lock_if_free(file: File) -> std::result::Result<Option<nix::fcntl::Flock<File>>, ()> {
        use nix::fcntl::{Flock, FlockArg};
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => Ok(Some(lock)),
            Err((_, Errno::EWOULDBLOCK)) => Err(()),
            Err(_) => Ok(None),
        }
    }

    /// Marks a temp file as being written, for as long as the returned value lives. A disk that
    /// cannot lock leaves it unmarked, and age alone then protects it.
    pub(crate) fn hold(file: File) -> Held {
        use nix::fcntl::{Flock, FlockArg};
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => Held::Locked(lock),
            Err((file, _)) => Held::Plain(file),
        }
    }

    pub(crate) enum Held {
        Locked(nix::fcntl::Flock<File>),
        Plain(File),
    }

    impl Held {
        pub(crate) fn file(&mut self) -> &mut File {
            match self {
                Held::Locked(f) => f,
                Held::Plain(f) => f,
            }
        }
    }

    pub(crate) fn writable(path: &Path) -> bool {
        nix::unistd::access(path, nix::unistd::AccessFlags::W_OK).is_ok()
    }

    /// Whether a file may be made in the folder at `path`: what creating and renaming one needs.
    pub(crate) fn can_create_in(path: &Path) -> bool {
        use nix::unistd::AccessFlags;
        nix::unistd::access(path, AccessFlags::W_OK | AccessFlags::X_OK).is_ok()
    }

    pub(crate) fn remove_listed(dir: &Dir, name: &str, listed: FileId) -> io::Result<bool> {
        let Some(st) = dir.stat(name)? else {
            return Ok(false);
        };
        if st.kind != Kind::File || st.id != listed {
            return Ok(false);
        }
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC;
        let Ok(fd) = openat(&dir.fd, name, flags, Mode::empty()) else {
            return Ok(false);
        };
        let file = File::from(fd);
        let m = file.metadata()?;
        if !m.is_file() || (m.dev(), m.ino()) != listed {
            return Ok(false);
        }
        let Ok(_lock) = lock_if_free(file) else {
            return Ok(false);
        };
        if dir.stat(name)?.map(|s| s.id) != Some(listed) {
            return Ok(false);
        }
        dir.unlink(name)?;
        Ok(true)
    }
}

#[cfg(not(unix))]
mod imp {
    use super::*;

    fn stat_of(m: &std::fs::Metadata) -> Stat {
        let t = m.file_type();
        let kind = if t.is_symlink() {
            Kind::Link
        } else if t.is_dir() {
            Kind::Dir
        } else if t.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        Stat {
            id: (0, 0),
            kind,
            len: m.len(),
            modified: m.modified().ok(),
        }
    }

    fn refuse_link(path: &Path) -> io::Result<()> {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is a link", path.display()),
            )),
            _ => Ok(()),
        }
    }

    impl Dir {
        pub(crate) fn open_root(path: &Path) -> io::Result<Dir> {
            if !std::fs::metadata(path)?.is_dir() {
                return Err(not_a_folder(path));
            }
            Ok(Dir {
                path: path.to_path_buf(),
            })
        }

        pub(crate) fn id(&self) -> io::Result<FileId> {
            Ok((0, 0))
        }

        pub(crate) fn sub(&self, name: &str, create: bool) -> io::Result<Dir> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            if create {
                match std::fs::create_dir(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            refuse_link(&path)?;
            if !std::fs::metadata(&path)?.is_dir() {
                return Err(not_a_folder(&path));
            }
            Ok(Dir { path })
        }

        pub(crate) fn create_new(&self, name: &str) -> io::Result<File> {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.path.join(name))
        }

        pub(crate) fn create_private(&self, name: &str) -> io::Result<File> {
            self.create_new(name)
        }

        pub(crate) fn open_read(&self, name: &str) -> io::Result<File> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            File::open(path)
        }

        pub(crate) fn open_rw(&self, name: &str) -> io::Result<File> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::other(format!("{name} is not a regular file")));
            }
            Ok(file)
        }

        pub(crate) fn stat(&self, name: &str) -> io::Result<Option<Stat>> {
            match std::fs::symlink_metadata(self.path.join(name)) {
                Ok(m) => Ok(Some(stat_of(&m))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        }

        pub(crate) fn copy_permissions(&self, _name: &str, _made: &File) -> io::Result<()> {
            Ok(())
        }

        pub(crate) fn rename(&self, name: &str, to: &Dir, to_name: &str) -> io::Result<()> {
            std::fs::rename(self.path.join(name), to.path.join(to_name))
        }

        pub(crate) fn remove_dir(&self, name: &str) -> io::Result<()> {
            std::fs::remove_dir(self.path.join(name))
        }

        pub(crate) fn unlink(&self, name: &str) -> io::Result<()> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            std::fs::remove_file(path)
        }

        pub(crate) fn link_new(&self, name: &str, to: &Dir, to_name: &str) -> io::Result<bool> {
            match std::fs::hard_link(self.path.join(name), to.path.join(to_name)) {
                Ok(()) => Ok(true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
                Err(e) => Err(e),
            }
        }

        pub(crate) fn names(&self) -> io::Result<Vec<String>> {
            Ok(std::fs::read_dir(&self.path)?
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect())
        }

        pub(crate) fn sync(&self) -> io::Result<()> {
            Ok(())
        }

        pub(crate) fn read_small(&self, name: &str, max: usize) -> io::Result<Option<Vec<u8>>> {
            use std::io::Read;
            let path = self.path.join(name);
            match std::fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() && m.len() <= max as u64 => {}
                _ => return Ok(None),
            }
            let mut out = Vec::new();
            File::open(path)?
                .take(max as u64 + 1)
                .read_to_end(&mut out)?;
            Ok((out.len() <= max).then_some(out))
        }
    }

    pub(crate) fn hold(file: File) -> Held {
        Held::Plain(file)
    }

    pub(crate) enum Held {
        Plain(File),
    }

    impl Held {
        pub(crate) fn file(&mut self) -> &mut File {
            match self {
                Held::Plain(f) => f,
            }
        }
    }

    pub(crate) fn writable(path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| !m.permissions().readonly())
    }

    pub(crate) fn can_create_in(path: &Path) -> bool {
        writable(path)
    }

    pub(crate) fn remove_listed(dir: &Dir, name: &str, _listed: FileId) -> io::Result<bool> {
        let path = dir.path.join(name);
        match dir.stat(name)? {
            Some(s) if s.kind == Kind::File => {
                std::fs::remove_file(path)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

pub(crate) use imp::{Held, can_create_in, hold, remove_listed, writable};

impl Dir {
    /// [`Dir::link_new`] on a disk that keeps one name per file: a rename after a check that
    /// nothing is at `to_name`, which leaves the window between check and use.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn rename_new(&self, name: &str, to: &Dir, to_name: &str) -> io::Result<bool> {
        if to.stat(to_name)?.is_some() {
            return Ok(false);
        }
        self.rename(name, to, to_name)?;
        Ok(true)
    }

    /// The folder at `rel_dir` (plain names joined with `/`, or empty for this one).
    pub(crate) fn walk(&self, rel_dir: &str, create: bool) -> io::Result<Dir> {
        let mut parts = rel_dir.split('/').filter(|p| !p.is_empty());
        let Some(first) = parts.next() else {
            return self.sub(".", false);
        };
        let mut dir = self.sub(first, create)?;
        for part in parts {
            dir = dir.sub(part, create)?;
        }
        Ok(dir)
    }

    /// Hashes `name` and gives its length, read through this folder's handle.
    pub(crate) fn hash(&self, name: &str) -> io::Result<(String, i64)> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut file = self.open_read(name)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut len: i64 = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            len += n as i64;
        }
        let digest = hasher.finalize();
        let hex = digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok((hex, len))
    }
}
