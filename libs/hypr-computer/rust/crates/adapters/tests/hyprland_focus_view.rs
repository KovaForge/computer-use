//! Hyprland 0.57 Lua `Desktop::focus_view` tests over a fake IPC socket.
#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

const SIGNATURE: &str = "s";
static SEQ: AtomicU64 = AtomicU64::new(0);

struct MockHypr {
    root: PathBuf,
    socket: PathBuf,
    stopped: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl MockHypr {
    fn start(clients_reply: &str) -> io::Result<Self> {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = PathBuf::from(format!("/tmp/hc-hf-{}-{seq}", std::process::id()));
        let instance = root.join("hypr").join(SIGNATURE);
        fs::create_dir_all(&instance)?;
        let socket = instance.join(".socket.sock");
        let listener = UnixListener::bind(&socket)?;
        let stopped = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let clients_reply = clients_reply.to_owned();
        let (s, r) = (stopped.clone(), requests.clone());
        thread::spawn(move || {
            for conn in listener.incoming() {
                if s.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = conn else { return };
                let mut req = String::new();
                if stream.read_to_string(&mut req).is_err() {
                    continue;
                }
                r.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(req.clone());
                let reply = if req == "j/clients" {
                    clients_reply.as_str()
                } else {
                    "ok"
                };
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Ok(Self {
            root,
            socket,
            stopped,
            requests,
        })
    }

    fn desktop(&self) -> Arc<dyn ports::Desktop> {
        adapters::desktop(
            Some(&self.root.join("wayland-1")),
            Some(OsStr::new(SIGNATURE)),
        )
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for MockHypr {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.socket);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn focus_view_switches_to_ws10_and_focuses_exact_live_view_window() {
    let clients = r#"[
        {
            "address": "0x5e1f0001",
            "mapped": true,
            "workspace": {"id": 10, "name": "10"},
            "class": "hypr-computer-view",
            "title": "alpha (session 1)"
        },
        {
            "address": "0x5e1f0002",
            "mapped": true,
            "workspace": {"id": 10, "name": "10"},
            "class": "other.app",
            "title": "beta (session 2)"
        },
        {
            "address": "0x5e1f0003",
            "mapped": false,
            "workspace": {"id": 10, "name": "10"},
            "class": "hypr-computer-view",
            "title": "beta (session 2)"
        },
        {
            "address": "0x5e1f0004",
            "mapped": true,
            "workspace": {"id": 10, "name": "10"},
            "class": "hypr-computer-view",
            "title": "beta (session 2)"
        }
    ]"#;
    let hypr = MockHypr::start(clients).unwrap();
    let place = hypr.desktop().focus_view("beta (session 2)").await.unwrap();
    assert_eq!(place, "workspace 10");
    assert_eq!(
        hypr.requests(),
        vec![
            "/dispatch hl.dsp.focus({workspace = 10})",
            "j/clients",
            "/dispatch hl.dsp.focus({window = \"address:0x5e1f0004\"})",
        ]
    );
}

#[tokio::test]
async fn focus_view_handles_escaped_json_titles_and_ignores_unsafe_addresses() {
    let clients = r#"[
        {
            "address": "0xdead\"})--inject",
            "mapped": true,
            "class": "hypr-computer-view",
            "title": "a \"quoted\" \\ \uD83D\uDE80 (session 1)"
        },
        {
            "address": "0xabCD99",
            "mapped": true,
            "workspace": {"id": 10, "title": "ignored nested"},
            "at": [0, 0],
            "class": "hypr-computer-view",
            "title": "a \"quoted\" \\ \uD83D\uDE80 (session 1)"
        }
    ]"#;
    let hypr = MockHypr::start(clients).unwrap();
    let place = hypr
        .desktop()
        .focus_view("a \"quoted\" \\ \u{1F680} (session 1)")
        .await
        .unwrap();
    assert_eq!(place, "workspace 10");
    assert_eq!(
        hypr.requests(),
        vec![
            "/dispatch hl.dsp.focus({workspace = 10})",
            "j/clients",
            "/dispatch hl.dsp.focus({window = \"address:0xabCD99\"})",
        ]
    );
}

#[tokio::test]
async fn focus_view_falls_back_cleanly_to_ws10_when_window_is_missing_or_unparseable() {
    for reply in ["[]", "error: unknown request"] {
        let hypr = MockHypr::start(reply).unwrap();
        let place = hypr
            .desktop()
            .focus_view("alpha (session 1)")
            .await
            .unwrap();
        assert_eq!(place, "workspace 10");
        assert_eq!(
            hypr.requests(),
            vec!["/dispatch hl.dsp.focus({workspace = 10})", "j/clients"]
        );
    }
}
