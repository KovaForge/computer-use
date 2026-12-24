//! systemd's part, played by the test from the installed unit files, so no
//! real systemd is needed: listening as `hypr-computer.socket` says, and
//! starting `hypr-computer.service` with that socket as fd 3 (`LISTEN_FDS`),
//! as systemd does on the first connection and again after a crash.

use std::cell::Cell;
use std::fs;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use command_fds::{CommandFdExt, FdMapping};

use super::World;
use super::units::{Unit, expand};
use crate::support::{Daemon, TIMEOUT};

/// The socket unit, started: its socket listens, and no daemon runs yet.
pub struct Systemd<'a> {
    world: &'a World,
    listener: UnixListener,
    /// Where it listens, specifiers expanded.
    pub path: PathBuf,
    starts: Cell<u32>,
}

impl<'a> Systemd<'a> {
    /// `systemctl --user start hypr-computer.socket`: makes the socket's dir
    /// with `DirectoryMode=` and binds it with `SocketMode=`, both with
    /// systemd's defaults when unset (0755 and 0666).
    #[track_caller]
    pub fn listen(world: &'a World) -> Self {
        let (socket, _) = world.units();
        let streams = socket.values("Socket", "ListenStream");
        assert_eq!(
            streams.len(),
            1,
            "{} must listen on exactly one stream socket, the daemon's; it has {streams:?}",
            socket.name()
        );
        let path = PathBuf::from(expand(&streams[0], &world.home(), &world.env.runtime_dir()));
        assert!(
            path.is_absolute(),
            "ListenStream={} isn't a path: the daemon takes a unix socket",
            streams[0]
        );
        let dir_mode = mode(&socket, "DirectoryMode", 0o755);
        let socket_mode = mode(&socket, "SocketMode", 0o666);
        let parent = path.parent().unwrap();
        if !parent.exists() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(dir_mode)
                .create(parent)
                .unwrap();
            fs::set_permissions(parent, fs::Permissions::from_mode(dir_mode)).unwrap();
        }
        let listener = UnixListener::bind(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(socket_mode)).unwrap();
        Systemd {
            world,
            listener,
            path,
            starts: Cell::new(0),
        }
    }

    /// Starts the socket's service as systemd does when a connection comes
    /// in (or when `Restart=` restarts it): its `ExecStart=`, with the
    /// user manager's environment and `Environment=`, the socket as fd 3,
    /// `LISTEN_FDS=1` and `LISTEN_PID` its own pid. Waits until it listens.
    #[track_caller]
    pub fn start_service(&self) -> Daemon {
        let (socket, service) = self.world.units();
        let activates = socket
            .value("Socket", "Service")
            .unwrap_or_else(|| socket.name().replace(".socket", ".service"));
        assert_eq!(
            activates,
            service.name(),
            "{} starts {activates}, not the installed {}",
            socket.name(),
            service.name()
        );
        let exec = service.values("Service", "ExecStart");
        assert_eq!(
            exec.len(),
            1,
            "{} must have one ExecStart=, the daemon; it has {exec:?}",
            service.name()
        );
        let words: Vec<String> = exec[0]
            .trim_start_matches(['@', '-', ':', '+', '!'])
            .split_whitespace()
            .map(|w| expand(w, &self.world.home(), &self.world.env.runtime_dir()))
            .collect();
        let mut cmd = Command::new("/bin/sh");
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.world.home())
            .env("XDG_RUNTIME_DIR", self.world.env.runtime_dir());
        for assignment in service.values("Service", "Environment") {
            for pair in assignment.split_whitespace() {
                let pair = pair.trim_matches('"');
                if let Some((k, v)) = pair.split_once('=') {
                    cmd.env(k, v);
                }
            }
        }
        // `sh` learns its pid, exports it, then `exec`s the daemon in its place.
        cmd.args([
            "-c",
            "export LISTEN_PID=$$ LISTEN_FDS=1 LISTEN_FDNAMES=hypr-computer.socket; exec \"$0\" \"$@\"",
        ])
        .args(&words);
        let fd: OwnedFd = self.listener.try_clone().unwrap().into();
        cmd.fd_mappings(vec![FdMapping {
            parent_fd: fd,
            child_fd: 3,
        }])
        .unwrap();
        let n = self.starts.get() + 1;
        self.starts.set(n);
        Daemon::spawn(&self.world.env, cmd, &format!("daemon-{n}.log"))
    }
}

#[track_caller]
fn mode(unit: &Unit, key: &str, default: u32) -> u32 {
    match unit.value("Socket", key) {
        None => default,
        Some(v) => u32::from_str_radix(&v, 8)
            .unwrap_or_else(|_| panic!("{key}={v} in {} isn't an octal mode", unit.name())),
    }
}

/// Waits until process `pid` has a unix socket connected to a listener
/// (accepted or not), read from /proc as Linux shows it.
#[track_caller]
pub fn wait_until_connected(pid: u32) {
    let end = Instant::now() + TIMEOUT;
    loop {
        let inodes = socket_inodes(pid);
        let table = fs::read_to_string("/proc/net/unix").unwrap();
        // Num RefCount Protocol Flags Type St Inode [Path]; St 03 is connected.
        let connected = table.lines().skip(1).any(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            cols.len() >= 7 && cols[5] == "03" && inodes.iter().any(|i| i == cols[6])
        });
        if connected {
            return;
        }
        assert!(
            Instant::now() < end,
            "process {pid} never connected to the daemon's socket"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn socket_inodes(pid: u32) -> Vec<String> {
    let fds = Path::new("/proc").join(pid.to_string()).join("fd");
    let Ok(entries) = fs::read_dir(fds) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| fs::read_link(e.ok()?.path()).ok())
        .filter_map(|target| {
            let t = target.to_string_lossy();
            Some(t.strip_prefix("socket:[")?.strip_suffix(']')?.to_owned())
        })
        .collect()
}
