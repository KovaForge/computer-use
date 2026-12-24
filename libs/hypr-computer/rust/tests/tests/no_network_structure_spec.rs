//! #139, reading (b): the daemon's only network sockets are the proxy's
//! (#32). A structure check beside the black-box `no_network_spec`: outside
//! `crates/daemon/src/proxy.rs` and `crates/daemon/src/proxy/`, no source in
//! `crates/*/src` names an inet socket type or a name lookup. Address types
//! (`SocketAddr`, `IpAddr`, ...) stay allowed: they open nothing.
#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

/// What opens an inet socket or resolves a name, in std, tokio, libc, nix or
/// socket2.
const INET: &[&str] = &[
    "TcpListener",
    "TcpStream",
    "TcpSocket",
    "UdpSocket",
    "lookup_host",
    "ToSocketAddrs",
    "AF_INET",
    "AF_PACKET",
    "SOCK_RAW",
    "AddressFamily::Inet",
    "socket2",
];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().is_some_and(|e| e == "rs") {
            files.push(path);
        }
    }
    files.sort();
    files
}

fn is_proxy(relative: &Path) -> bool {
    relative == Path::new("crates/daemon/src/proxy.rs")
        || relative.starts_with("crates/daemon/src/proxy")
}

#[test]
fn only_the_proxy_opens_inet_sockets() {
    let root = workspace();
    let mut problems = Vec::new();
    let mut checked = 0;
    for krate in fs::read_dir(root.join("crates")).unwrap() {
        let src = krate.unwrap().path().join("src");
        if !src.is_dir() {
            continue;
        }
        for file in rust_files(&src) {
            let relative = file.strip_prefix(&root).unwrap().to_path_buf();
            if is_proxy(&relative) {
                continue;
            }
            checked += 1;
            let text = fs::read_to_string(&file).unwrap();
            // Non-test code without comments (source files hold no tests).
            for (i, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                for name in INET {
                    if code.contains(name) {
                        problems.push(format!(
                            "{}:{} names `{name}`. The daemon's only network sockets are the \
                             proxy's (#139, reading (b)): open inet sockets and look up names \
                             only in crates/daemon/src/proxy.rs or proxy/, and hand other code \
                             a type of the proxy's.",
                            relative.display(),
                            i + 1
                        ));
                    }
                }
            }
        }
    }
    assert!(checked > 0, "found no sources under crates/*/src");
    assert!(problems.is_empty(), "\n\n{}\n", problems.join("\n\n"));
}
