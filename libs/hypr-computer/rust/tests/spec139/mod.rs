//! Helpers for the black-box tests of #139 ("the daemon is cut off from the
//! network", story 39 of #39), written from the issue by an independent test
//! agent, on top of #31's and #32's helpers (spec31/, spec32/).
//!
//! # The interface these tests assume
//!
//! **Who is walled off.** "The daemon and everything it runs": the daemon
//! process and every program of ours it starts, that is each agent's screen
//! (`hypr-computer-screen`) and any other `hypr-computer-*` helper. **Not**
//! the agent's apps: whatever else the daemon or a screen starts
//! (`launch_app` programs, the agent's browser, which the daemon starts
//! itself today) and everything under them keep their network, as #39
//! says ("apart from what the agent's apps need"; a per-agent wall is out
//! of scope). A proxy split out into a `hypr-computer-*` process of its own
//! counts as the daemon's, so these tests hold whether the proxy runs
//! inside the daemon or beside it.
//!
//! **What they may hold.** Across those processes, the only inet sockets
//! (TCP, UDP, raw or packet, IPv4 or IPv6) are the proxy's (#32):
//!
//! - its listener: one TCP socket listening on 127.0.0.1;
//! - connections accepted on it (their local port is the proxy's);
//! - connections it opens to a site a client of the proxy asked for.
//!
//! A screen holds none at all. Nothing else, whatever tools agents call and
//! whatever the user runs; `open_url` doesn't fetch, look up or connect to
//! the page's host itself (the browser does, through the proxy); and a
//! `tcp:` `DBUS_SESSION_BUS_ADDRESS` is never connected to (the agent goes
//! on working). It holds however the daemon is started, so these tests start
//! the binary directly, as every other black-box test does.
//!
//! # How they look
//!
//! Sockets are read from outside, from `/proc/<pid>/fd` (which sockets a
//! process holds) and `/proc/<pid>/net/*` (which of those are inet sockets,
//! and their addresses), sampled every few milliseconds while the agents
//! work. "The network" is a listener on one of this machine's own
//! non-loopback addresses (`ip -o addr show scope global`): reaching it
//! takes an inet connection to an address that isn't loopback, which is what
//! a wall must stop, and nothing leaves the machine.

// Each test file uses a different subset of these helpers.
#![allow(dead_code)]

#[path = "../spec32/mod.rs"]
pub mod spec32;

pub use spec32::*;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// TCP's LISTEN state, as `/proc/net/tcp` gives it.
pub const LISTEN: u8 = 0x0a;

/// One inet socket a process holds.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sock {
    /// `tcp`, `tcp6`, `udp`, `raw6`, `packet`, ...
    pub table: &'static str,
    pub local: SocketAddr,
    pub remote: SocketAddr,
    pub state: u8,
    pub inode: u64,
}

impl Sock {
    pub fn is_tcp(&self) -> bool {
        self.table == "tcp" || self.table == "tcp6"
    }

    pub fn is_listener(&self) -> bool {
        self.is_tcp() && self.state == LISTEN
    }
}

/// A process of the walled-off set, and the inet sockets it held.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Held {
    pub pid: u32,
    /// Its program's file name.
    pub program: String,
    pub sock: Sock,
}

const TABLES: [&str; 8] = [
    "tcp", "tcp6", "udp", "udp6", "raw", "raw6", "udplite", "udplite6",
];

fn ipv4(hex: &str) -> Option<IpAddr> {
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some(IpAddr::V4(Ipv4Addr::from(n.to_le_bytes())))
}

fn ipv6(hex: &str) -> Option<IpAddr> {
    if hex.len() != 32 {
        return None;
    }
    let mut bytes = [0u8; 16];
    for word in 0..4 {
        let n = u32::from_str_radix(&hex[word * 8..word * 8 + 8], 16).ok()?;
        bytes[word * 4..word * 4 + 4].copy_from_slice(&n.to_le_bytes());
    }
    Some(IpAddr::V6(Ipv6Addr::from(bytes)))
}

/// `0100007F:1F90` as /proc/net/tcp writes an address.
fn address(field: &str) -> Option<SocketAddr> {
    let (ip, port) = field.split_once(':')?;
    let ip = if ip.len() == 8 { ipv4(ip)? } else { ipv6(ip)? };
    Some(SocketAddr::new(ip, u16::from_str_radix(port, 16).ok()?))
}

/// The socket inodes process `pid` holds.
fn socket_inodes(pid: u32) -> HashSet<u64> {
    let Ok(dir) = fs::read_dir(format!("/proc/{pid}/fd")) else {
        return HashSet::new();
    };
    dir.filter_map(Result::ok)
        .filter_map(|e| fs::read_link(e.path()).ok())
        .filter_map(|link| {
            let link = link.to_string_lossy().into_owned();
            link.strip_prefix("socket:[")?
                .strip_suffix(']')?
                .parse()
                .ok()
        })
        .collect()
}

/// Every inet socket process `pid` holds, as its own network namespace's
/// tables show them.
pub fn inet_sockets(pid: u32) -> Vec<Sock> {
    let inodes = socket_inodes(pid);
    if inodes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for table in TABLES {
        let Ok(text) = fs::read_to_string(format!("/proc/{pid}/net/{table}")) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 10 {
                continue;
            }
            let Ok(inode) = f[9].parse::<u64>() else {
                continue;
            };
            if !inodes.contains(&inode) {
                continue;
            }
            let (Some(local), Some(remote)) = (address(f[1]), address(f[2])) else {
                continue;
            };
            let state = u8::from_str_radix(f[3], 16).unwrap_or(0);
            out.push(Sock {
                table,
                local,
                remote,
                state,
                inode,
            });
        }
    }
    // AF_PACKET: "sk RefCnt Type Proto Iface R Rmem User Inode".
    if let Ok(text) = fs::read_to_string(format!("/proc/{pid}/net/packet")) {
        for line in text.lines().skip(1) {
            let Some(inode) = line
                .split_whitespace()
                .last()
                .and_then(|i| i.parse::<u64>().ok())
            else {
                continue;
            };
            if inodes.contains(&inode) {
                let none = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
                out.push(Sock {
                    table: "packet",
                    local: none,
                    remote: none,
                    state: 0,
                    inode,
                });
            }
        }
    }
    out
}

fn program_of(pid: u32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{pid}/exe")).ok()
}

fn ppid_of(pid: u32) -> Option<u32> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // "pid (comm) S ppid ...": comm may hold spaces and parentheses.
    stat.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

fn all_pids() -> Vec<u32> {
    fs::read_dir("/proc")
        .map(|d| {
            d.filter_map(Result::ok)
                .filter_map(|e| e.file_name().to_string_lossy().parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The pid of `env`'s daemon: the `hypr-computer-daemon` whose runtime dir
/// is `env`'s (other tests' daemons may run beside it).
pub fn daemon_pid(env: &Env) -> u32 {
    let daemon = bin("hypr-computer-daemon");
    let needle = format!("XDG_RUNTIME_DIR={}", env.runtime_dir().display());
    let mut found = None;
    let ok = wait_until(TIMEOUT, || {
        found = all_pids().into_iter().find(|&pid| {
            program_of(pid).is_some_and(|p| same_file(&p, &daemon))
                && fs::read(format!("/proc/{pid}/environ"))
                    .unwrap_or_default()
                    .split(|b| *b == 0)
                    .any(|kv| kv == needle.as_bytes())
        });
        found.is_some()
    });
    assert!(
        ok,
        "can't find the daemon of {}",
        env.runtime_dir().display()
    );
    found.unwrap()
}

/// Whether `pid` is an agent's screen.
pub fn is_screen(pid: u32) -> bool {
    program_of(pid).is_some_and(|p| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("hypr-computer-screen"))
    })
}

/// Whether `pid` runs one of our programs (`hypr-computer-*`).
pub fn is_ours(pid: u32) -> bool {
    program_of(pid).is_some_and(|p| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("hypr-computer"))
    })
}

/// The walled-off processes: the daemon and the processes of ours under it
/// (screens, helpers), but none of the agent's apps (any other program, and
/// what runs under it). Each with its program's file name.
pub fn walled(daemon: u32) -> Vec<(u32, String)> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for pid in all_pids() {
        if let Some(ppid) = ppid_of(pid) {
            children.entry(ppid).or_default().push(pid);
        }
    }
    let mut out = Vec::new();
    let mut todo = vec![daemon];
    while let Some(pid) = todo.pop() {
        let name = program_of(pid)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "?".to_owned());
        if pid != daemon && !is_ours(pid) {
            continue;
        }
        out.push((pid, name));
        todo.extend(children.get(&pid).into_iter().flatten().copied());
    }
    out
}

/// The screens among the walled-off processes.
pub fn screens(daemon: u32) -> Vec<u32> {
    walled(daemon)
        .into_iter()
        .map(|(pid, _)| pid)
        .filter(|&pid| is_screen(pid))
        .collect()
}

/// Every inet socket the walled-off processes hold now.
pub fn held(daemon: u32) -> Vec<Held> {
    walled(daemon)
        .into_iter()
        .flat_map(|(pid, program)| {
            inet_sockets(pid).into_iter().map(move |sock| Held {
                pid,
                program: program.clone(),
                sock,
            })
        })
        .collect()
}

/// The proxy's port, from `host:port`.
pub fn port_of(proxy: &str) -> u16 {
    proxy
        .rsplit_once(':')
        .and_then(|(_, p)| p.trim_end_matches('/').parse().ok())
        .unwrap_or_else(|| panic!("no port in the proxy's address {proxy}"))
}

/// The proxy's listener: a TCP socket listening on 127.0.0.1 at `port`.
pub fn is_proxy_listener(sock: &Sock, port: u16) -> bool {
    sock.is_listener() && sock.local == SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)
}

/// Watches the walled-off processes' sockets from a thread, every few
/// milliseconds, and keeps each one `allowed` says no to.
pub struct Watch {
    stop: Arc<AtomicBool>,
    bad: Arc<Mutex<BTreeSet<Held>>>,
    samples: Arc<Mutex<u64>>,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    pub fn start(daemon: u32, allowed: impl Fn(&Held) -> bool + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let bad = Arc::new(Mutex::new(BTreeSet::new()));
        let samples = Arc::new(Mutex::new(0));
        let thread = {
            let (stop, bad, samples) = (stop.clone(), bad.clone(), samples.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    for h in held(daemon) {
                        if !allowed(&h) {
                            bad.lock().unwrap().insert(h);
                        }
                    }
                    *samples.lock().unwrap() += 1;
                    thread::sleep(Duration::from_millis(2));
                }
            })
        };
        Watch {
            stop,
            bad,
            samples,
            thread: Some(thread),
        }
    }

    /// Stops watching; returns every socket that wasn't allowed.
    pub fn finish(mut self) -> Vec<Held> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
        assert!(
            *self.samples.lock().unwrap() > 0,
            "the sockets were never sampled"
        );
        self.bad.lock().unwrap().iter().cloned().collect()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// One of this machine's own addresses that isn't loopback: "the network",
/// as far as these tests go.
pub fn network_ip() -> IpAddr {
    for family in ["-4", "-6"] {
        let out = Command::new("ip")
            .args([family, "-o", "addr", "show", "scope", "global"])
            .output();
        let Ok(out) = out else { continue };
        let text = String::from_utf8_lossy(&out.stdout);
        // "2: wlan0    inet 192.168.1.10/24 brd ... scope global ..."
        for line in text.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            let ip = words
                .iter()
                .position(|w| *w == "inet" || *w == "inet6")
                .and_then(|i| words.get(i + 1))
                .and_then(|a| a.split('/').next())
                .and_then(|a| a.parse::<IpAddr>().ok());
            if let Some(ip) = ip.filter(|ip| !ip.is_loopback()) {
                return ip;
            }
        }
    }
    panic!(
        "these tests need an address on this machine that isn't loopback \
         (`ip -o addr show scope global` found none)"
    )
}

/// A listener on [`network_ip`] that notes every connection made to it from
/// this machine (a connection from elsewhere on the network is not ours, so
/// it isn't counted), and what it was sent first.
/// Each connection's peer, and the bytes it sent first.
type Connections = Arc<Mutex<Vec<(SocketAddr, Vec<u8>)>>>;

pub struct Outside {
    pub addr: SocketAddr,
    got: Connections,
}

impl Outside {
    pub fn start() -> Self {
        let ip = network_ip();
        let listener =
            TcpListener::bind((ip, 0)).unwrap_or_else(|e| panic!("can't listen on {ip}: {e}"));
        let addr = listener.local_addr().unwrap();
        let got: Connections = Arc::new(Mutex::new(Vec::new()));
        let shared = got.clone();
        thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { continue };
                let Ok(peer) = conn.peer_addr() else { continue };
                if peer.ip() != ip {
                    continue;
                }
                let shared = shared.clone();
                let i = {
                    let mut all = shared.lock().unwrap();
                    all.push((peer, Vec::new()));
                    all.len() - 1
                };
                thread::spawn(move || {
                    let _ = conn.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = [0u8; 256];
                    if let Ok(n) = conn.read(&mut buf) {
                        shared.lock().unwrap()[i].1.extend_from_slice(&buf[..n]);
                    }
                    thread::sleep(Duration::from_secs(5));
                });
            }
        });
        Outside { addr, got }
    }

    /// Each connection's peer, and what it sent first.
    pub fn connections(&self) -> Vec<(SocketAddr, String)> {
        self.got
            .lock()
            .unwrap()
            .iter()
            .map(|(peer, bytes)| (*peer, String::from_utf8_lossy(bytes).into_owned()))
            .collect()
    }
}
