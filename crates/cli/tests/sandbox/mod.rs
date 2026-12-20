//! The only way a test in this crate starts the binary.
//!
//! Run without `--data-dir` and with the real `HOME`, the binary opens the
//! user's own library and config. Every child made here gets `HOME`, the XDG
//! directories, `APPDATA` and `BOOKMOLE_DATA_DIR` inside `root` instead, so a
//! test can drop `BOOKMOLE_DATA_DIR` to exercise the default location and still
//! land in the sandbox. `tests/spawns.rs` fails if a binary is started anywhere
//! else.

use std::path::Path;
use std::process::{Command, Stdio};

pub const BIN: &str = env!("CARGO_BIN_EXE_bookmole");

/// `bookmole` under `root`: `root/home` is `HOME`, `root/config` is
/// `XDG_CONFIG_HOME`, `root/data` is `BOOKMOLE_DATA_DIR`, and `root` is the cwd.
pub fn command(root: &Path) -> Command {
    command_of(Path::new(BIN), root)
}

/// [`command`] for another build of `bookmole`, as a test of two builds against one library
/// names it.
pub fn command_of(bin: &Path, root: &Path) -> Command {
    sandboxed(root, Command::new(bin))
}

/// `bookmole` under `root` as [`command`] has it, started by `loader`, the system's dynamic
/// loader, given the binary's file.
#[allow(dead_code)]
pub fn command_through(root: &Path, loader: &Path) -> Command {
    let mut cmd = Command::new(loader);
    cmd.arg(BIN);
    sandboxed(root, cmd)
}

/// `sh -c script`, under `root` as [`command`] has it, for a test whose script starts `bookmole`;
/// what it is given after the script is `$@`.
#[allow(dead_code)]
pub fn command_of_script(root: &Path, script: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", script, "sh"]);
    sandboxed(root, cmd)
}

/// `bookmole` under `root` as [`command`] has it, started holding `file` open as its descriptor
/// 7, not to be closed on exec, as a launcher may leave a program holding one.
#[allow(dead_code)]
pub fn command_holding(root: &Path, file: &Path) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg("exec 7<\"$1\"; shift; exec \"$0\" \"$@\"")
        .arg(BIN)
        .arg(file);
    sandboxed(root, cmd)
}

/// `bookmole` under `root` as [`command`] has it, started with `SIGXCPU` ignored, as a parent
/// that ignores it leaves a program.
#[allow(dead_code)]
pub fn command_ignoring_cpu_signal(root: &Path) -> Command {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg("trap '' XCPU; exec \"$0\" \"$@\"")
        .arg(BIN);
    sandboxed(root, cmd)
}

fn sandboxed(root: &Path, mut cmd: Command) -> Command {
    let home = root.join("home");
    for dir in [&home, &root.join("config"), &root.join("data")] {
        std::fs::create_dir_all(dir).expect("sandbox dirs");
    }
    cmd.current_dir(root)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("APPDATA", home.join("AppData/Roaming"))
        .env("BOOKMOLE_DATA_DIR", root.join("data"))
        // clap reads the key from the environment, and a key would let `search`
        // reach the network.
        .env_remove("GOOGLE_BOOKS_API_KEY")
        .env_remove("RUST_LOG")
        // A sync secret goes to the identity file in the sandbox, never the reader's keychain.
        .env("BOOKMOLE_KEYCHAIN", "off")
        // An editor that cannot read its terminal would hang the suite.
        .env("EDITOR", "true")
        .env("VISUAL", "true")
        .stdin(Stdio::null());
    cmd
}

/// Sends a child started here the signal Ctrl-C sends; `kill` opens no library.
#[cfg(unix)]
#[allow(dead_code)]
pub fn interrupt(child: &std::process::Child) {
    let sent = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("kill runs");
    assert!(sent.success(), "kill -INT {}", child.id());
}
