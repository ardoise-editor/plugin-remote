//! The connections: one for each machine, opened once (with its questions,
//! see [`crate::askpass`]) and shared by all that is asked of the machine,
//! the way `ControlMaster` of `ssh` does.

use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::machines::Machine;
use crate::ssh::Fail;

/// What `ssh` is run as (`ARDOISE_SSH` says another program, for tests).
pub fn program() -> String {
    #[cfg(test)]
    if let Some(program) = tests::PROGRAM.with(|p| p.borrow().clone()) {
        return program;
    }
    std::env::var("ARDOISE_SSH").unwrap_or_else(|_| "ssh".to_string())
}

/// Something under way: how far it is, and whether it is wanted still.
pub struct Job {
    stop: tokio::sync::watch::Sender<bool>,
    /// The bytes that went one way or the other.
    pub bytes: AtomicU64,
}

impl Default for Job {
    fn default() -> Job {
        Job {
            stop: tokio::sync::watch::channel(false).0,
            bytes: AtomicU64::new(0),
        }
    }
}

impl Job {
    pub fn stop(&self) {
        self.stop.send_replace(true);
    }

    pub fn stopped(&self) -> bool {
        *self.stop.borrow()
    }

    /// Returns once it is not wanted any more.
    pub async fn until_stopped(&self) {
        // The sender is here: waiting cannot fail.
        let _ = self.stop.subscribe().wait_for(|stopped| *stopped).await;
    }

    pub fn moved(&self, bytes: usize) {
        self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

/// The folder of the sockets: the user's only, its path short (a socket has
/// 104 characters at most), one for each time the plugin runs.
pub fn sockets_dir() -> std::io::Result<PathBuf> {
    // SAFETY: it only reads the number of the user.
    let me = unsafe { libc::getuid() };
    let base = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if dir.len() < 40 => PathBuf::from(dir).join("ardoise-ssh"),
        _ => PathBuf::from(format!("/tmp/ardoise-ssh-{me}")),
    };
    sockets_in(&base, me)
}

fn sockets_in(base: &Path, me: u32) -> std::io::Result<PathBuf> {
    let private = |dir: &Path| std::fs::DirBuilder::new().mode(0o700).create(dir);
    if let Err(e) = private(base) {
        // Someone may have made it first, in a folder open to all.
        let meta = std::fs::symlink_metadata(base)?;
        if !meta.is_dir() || meta.uid() != me || meta.mode() & 0o077 != 0 {
            return Err(e);
        }
    }
    for old in std::fs::read_dir(base)?.flatten() {
        let name = old.file_name().to_string_lossy().into_owned();
        let pid = name.split('-').next().and_then(|p| p.parse::<i32>().ok());
        // SAFETY: signal 0 only asks whether the process is there.
        if pid.is_some_and(|pid| unsafe { libc::kill(pid, 0) } != 0) {
            end_left(&old.path());
        }
    }
    let mut n = 0;
    loop {
        let dir = base.join(format!("{}-{n}", std::process::id()));
        match private(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

/// Ends the connections of a plugin that was killed.
fn end_left(dir: &Path) {
    for socket in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if socket.file_name() != "ask" {
            let _ = Command::new(program())
                .args(["-O", "exit", "-S"])
                .arg(socket.path())
                .arg("none")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// What every `ssh` of the plugin is told: nothing of the configuration that
/// is meant for a person at a terminal.
const ALWAYS: [&str; 4] = ["-o", "RemoteCommand=none", "-o", "ClearAllForwardings=yes"];

/// The connection to a machine; it ends with it.
pub struct Conn {
    pub machine: Machine,
    socket: PathBuf,
    master: Mutex<Child>,
    /// Whether the user has a shell there (see [`crate::files`]).
    pub shell: OnceLock<bool>,
}

impl Conn {
    /// Connects; the questions go to the socket `ask` of `dir`.
    pub fn open(machine: &Machine, dir: &Path, job: &Job) -> Result<Arc<Conn>, Fail> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if !machine.valid() {
            return Err(Fail::BadHost);
        }
        let socket = dir.join(NEXT.fetch_add(1, Ordering::Relaxed).to_string());
        let said = |e: std::io::Error| Fail::Said(format!("ssh: {e}"));
        let mut master = Command::new(program())
            .args(["-M", "-N", "-S"])
            .arg(&socket)
            .args(ALWAYS)
            .args(["-o", "ControlPersist=no"])
            .args(["-o", "ServerAliveInterval=15"])
            .args(["-o", "ServerAliveCountMax=3"])
            .arg("-o")
            .arg(format!("ConnectTimeout={}", crate::settings::value(1)))
            .args(machine.args())
            .envs(crate::askpass::variables(&dir.join("ask"), &machine.id))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(said)?;
        // Read to the end: a connection that has much to say is not held up.
        let words = Arc::new(Mutex::new(Vec::new()));
        let reader = master.stderr.take().map(|mut stderr| {
            let words = words.clone();
            std::thread::spawn(move || {
                let mut chunk = [0; 4096];
                while let Ok(n @ 1..) = stderr.read(&mut chunk) {
                    let mut words = words.lock().unwrap_or_else(|e| e.into_inner());
                    if words.len() < 64 * 1024 {
                        words.extend_from_slice(&chunk[..n]);
                    }
                }
            })
        });
        let conn = Arc::new(Conn {
            machine: machine.clone(),
            socket,
            master: Mutex::new(master),
            shell: OnceLock::new(),
        });
        // The socket is there once the machine let us in.
        while !conn.socket.exists() {
            if job.stopped() {
                return Err(Fail::Stopped);
            }
            if !conn.alive() {
                if let Some(reader) = reader {
                    let _ = reader.join();
                }
                let words = words.lock().unwrap_or_else(|e| e.into_inner());
                return Err(Fail::of_ssh(&String::from_utf8_lossy(&words)));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(conn)
    }

    pub fn alive(&self) -> bool {
        let mut master = self.master.lock().unwrap_or_else(|e| e.into_inner());
        matches!(master.try_wait(), Ok(None))
    }

    /// The arguments of an `ssh` that goes through this connection, up to
    /// the address. It asks nothing: it is in already.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec!["-S".to_string(), self.socket.to_string_lossy().into_owned()];
        args.extend(ALWAYS.map(str::to_string));
        for option in ["ControlMaster=no", "BatchMode=yes"] {
            args.extend(["-o".to_string(), option.to_string()]);
        }
        args
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        let mut master = self.master.lock().unwrap_or_else(|e| e.into_inner());
        let _ = master.kill();
        let _ = master.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    thread_local! {
        /// The `ssh` of a test.
        pub static PROGRAM: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    }

    pub fn with_program(path: &Path) {
        PROGRAM.with(|p| *p.borrow_mut() = Some(path.to_string_lossy().into_owned()));
    }

    #[test]
    fn the_sockets_are_in_a_folder_only_the_user_can_enter() {
        use std::os::unix::fs::PermissionsExt;
        let top = tempfile::tempdir().unwrap();
        let base = top.path().join("ssh");
        let me = std::fs::metadata(top.path()).unwrap().uid();
        let first = sockets_in(&base, me).unwrap();
        let second = sockets_in(&base, me).unwrap();
        assert_ne!(first, second);
        for dir in [&base, &first] {
            assert_eq!(std::fs::metadata(dir).unwrap().mode() & 0o777, 0o700);
        }
        // Made by someone else, or open to others: not used.
        assert!(sockets_in(&base, me + 1).is_err());
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(sockets_in(&base, me).is_err());
    }
}
