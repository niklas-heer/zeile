//! Where running editors publish their sockets, and how clients find them.

use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::LiveInstance;

/// The user this process acts as.
pub(super) fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// The private directory that holds the sockets, created on first use.
///
/// Fails when someone else owns it or could write to it.
pub fn live_runtime_dir() -> io::Result<PathBuf> {
    let dir = runtime_base(own_uid());
    private_dir(&dir)?;
    Ok(dir)
}

#[cfg(not(target_os = "macos"))]
fn runtime_base(uid: u32) -> PathBuf {
    let ours = |dir: &PathBuf| fs::metadata(dir).is_ok_and(|m| m.is_dir() && m.uid() == uid);
    // Agents often start tools with a trimmed environment. Without the second guess such a
    // client would look in another place than the editor.
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .into_iter()
        .chain(cfg!(target_os = "linux").then(|| PathBuf::from(format!("/run/user/{uid}"))))
        .find(ours);
    runtime.map_or_else(
        || std::env::temp_dir().join(format!("zeile-live-{uid}")),
        |dir| dir.join("zeile").join("live"),
    )
}

/// The folder macOS keeps for this user's temporary files. Asks the system instead of
/// `TMPDIR` or `XDG_RUNTIME_DIR`: an editor started from the Finder has neither from the
/// shell, and agents and `nix develop` set a `TMPDIR` of their own. The client would then
/// look in another place than the editor.
#[cfg(target_os = "macos")]
fn runtime_base(uid: u32) -> PathBuf {
    let asked = std::process::Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|text| PathBuf::from(text.trim_end()))
        .filter(|dir| dir.is_absolute());
    asked
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("zeile-live-{uid}"))
}

/// Creates `dir` for this user only, or checks that it already is.
pub(super) fn private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // Not `metadata`: a link planted in a shared temp directory must not count.
    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() || meta.uid() != own_uid() {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            format!("{} belongs to someone else", dir.display()),
        ));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub(super) fn socket_path(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{pid}.sock"))
}

pub(super) fn sidecar_path(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("{pid}.json"))
}

/// Writes the sidecar in one step, readable by this user only.
pub(super) fn write_sidecar(dir: &Path, instance: &LiveInstance) -> io::Result<()> {
    let draft = dir.join(format!("{}.json.new", instance.pid));
    let _ = fs::remove_file(&draft);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&draft)?;
    file.write_all(&serde_json::to_vec(instance)?)?;
    fs::rename(&draft, sidecar_path(dir, instance.pid))
}

/// Whether `path` is a socket this user owns.
pub(super) fn is_own_socket(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket() && m.uid() == own_uid())
}

/// How long a running editor may refuse clients because others are waiting in line.
const BUSY: Duration = Duration::from_millis(500);

/// Connects to the editor behind `socket`.
///
/// A socket only gets its name once it accepts connections, so a refusal normally means that
/// its editor is gone. But macOS also refuses once 128 clients are waiting in line. While the
/// process is there, this tries again for a moment.
pub(super) fn connect(socket: &Path) -> io::Result<UnixStream> {
    let started = Instant::now();
    loop {
        match UnixStream::connect(socket) {
            Err(e)
                if e.kind() == ErrorKind::ConnectionRefused
                    && started.elapsed() < BUSY
                    && pid_of(socket).is_some_and(is_running) =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            done => return done,
        }
    }
}

/// The process id in the name of an editor's socket.
fn pid_of(socket: &Path) -> Option<u32> {
    socket
        .file_name()?
        .to_str()?
        .strip_suffix(".sock")?
        .parse()
        .ok()
}

/// Whether a process has the id `pid`, also when it belongs to someone else.
fn is_running(pid: u32) -> bool {
    use rustix::process::{Pid, test_kill_process};
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|pid| test_kill_process(pid) != Err(rustix::io::Errno::SRCH))
}

/// The editors in `dir` that accept connections, by process id. Removes what crashed
/// editors left behind.
pub fn live_instances(dir: &Path) -> Vec<LiveInstance> {
    scan(dir, None)
}

/// [`live_instances`] without `skip`. An editor clears up around itself this way: asking
/// its own socket would take one of the places for clients.
pub(super) fn scan(dir: &Path, skip: Option<u32>) -> Vec<LiveInstance> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = pid_of(&entry.path()).filter(|pid| Some(*pid) != skip) else {
            continue;
        };
        let socket = socket_path(dir, pid);
        if let Err(e) = connect(&socket)
            && matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound)
        {
            // Something else may have the process id by now, or the editor hangs. Neither
            // can answer, but only what is certainly dead may go.
            if !is_running(pid) {
                let _ = fs::remove_file(&socket);
                let _ = fs::remove_file(sidecar_path(dir, pid));
            }
            continue;
        }
        let instance = fs::read(sidecar_path(dir, pid))
            .ok()
            .and_then(|text| serde_json::from_slice::<LiveInstance>(&text).ok());
        if let Some(mut instance) = instance
            && instance.pid == pid
        {
            instance.socket = socket;
            found.push(instance);
        }
    }
    found.sort_by_key(|i| i.pid);
    found
}

/// A random token for an agent this editor starts: 32 bytes as hex.
pub fn live_secret() -> io::Result<String> {
    let mut bytes = [0u8; 32];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The process at the other end of a connection.
#[derive(Debug, Clone, Copy)]
pub(super) struct Peer {
    pub uid: u32,
    /// Unknown outside Linux.
    pub pid: Option<u32>,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn peer(stream: &UnixStream) -> io::Result<Peer> {
    let cred = rustix::net::sockopt::socket_peercred(stream)?;
    Ok(Peer {
        uid: cred.uid.as_raw(),
        pid: u32::try_from(cred.pid.as_raw_nonzero().get()).ok(),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn peer(stream: &UnixStream) -> io::Result<Peer> {
    let (uid, _) = nix::unistd::getpeereid(stream)?;
    Ok(Peer {
        uid: uid.as_raw(),
        pid: None,
    })
}

/// `set_read_timeout` rejects zero.
pub(super) fn at_least_a_moment(left: Duration) -> Duration {
    left.max(Duration::from_millis(1))
}
