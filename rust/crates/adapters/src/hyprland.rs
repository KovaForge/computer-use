//! The user's desktop when it is Hyprland, reached through its IPC socket as
//! `hyprctl` does: one request per connection, answered with `ok`.
//!
//! Each Hyprland instance has its dir, `hypr/<signature>/` beside its
//! Wayland socket, holding its IPC socket `.socket.sock` and `hyprland.lock`
//! (its pid, then its Wayland socket's name). A Hyprland that restarts is a
//! new instance on the same Wayland socket, so when the instance the daemon
//! knows doesn't take a request, it is sent to the one that does.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use domain::view::APP_ID;
use ports::{BoxFuture, Desktop, DesktopError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::time::timeout;

/// How long Hyprland's own notice stays, in milliseconds.
const NOTICE_MS: u32 = 8000;

/// How long Hyprland may take to answer.
const ANSWER_TIME: Duration = Duration::from_secs(5);

/// The workspace the views open on: Super+0 in Hyprland's example config
/// and in Omarchy.
const WORKSPACE: u32 = 10;

/// The name of the window rule that places the views. Declaring a rule again
/// by its name merges what it gives into the rule, `match` included, so a
/// key once matched on can't be taken out. This name is used for nothing
/// else (the Python server's view rule is `hypr-computer-view`, matching
/// another class and a title), and its `match` must only ever be the class:
/// to change that, use a new name.
const RULE: &str = "hypr-computer-live-views";

#[derive(Debug)]
pub struct Hyprland {
    /// Where every instance has its dir: `hypr/`, beside the Wayland socket.
    instances: PathBuf,
    /// The Wayland socket's name, which a restarted instance keeps.
    wayland: OsString,
    /// The instance asked last.
    signature: Mutex<OsString>,
}

impl Hyprland {
    /// The Hyprland instance `signature` whose Wayland socket is
    /// `wayland_socket`. Its IPC socket is next to it, in the runtime dir
    /// Hyprland itself uses, which may not be the daemon's.
    pub fn new(wayland_socket: &Path, signature: &OsStr) -> Option<Self> {
        Some(Hyprland {
            instances: wayland_socket.parent()?.join("hypr"),
            wayland: wayland_socket.file_name()?.to_owned(),
            signature: Mutex::new(signature.to_owned()),
        })
    }

    fn socket(&self, signature: &OsStr) -> PathBuf {
        self.instances.join(signature).join(".socket.sock")
    }

    /// A connection to the instance asked last, or else to the first other
    /// instance on the same Wayland socket that takes one: Hyprland restarted.
    /// The IPC socket it is on, and the connection, or why the instance asked
    /// last didn't take one.
    async fn connect(&self) -> (PathBuf, io::Result<UnixStream>) {
        let known = self.known();
        let socket = self.socket(&known);
        let refused = match UnixStream::connect(&socket).await {
            Ok(stream) => return (socket, Ok(stream)),
            Err(e) => e,
        };
        for signature in self.restarted(&known) {
            let restarted = self.socket(&signature);
            if let Ok(stream) = UnixStream::connect(&restarted).await {
                *self.signature.lock().unwrap_or_else(|e| e.into_inner()) = signature;
                return (restarted, Ok(stream));
            }
        }
        (socket, Err(refused))
    }

    fn known(&self) -> OsString {
        self.signature
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The other instances whose lock names the same Wayland socket. A few
    /// small files, read only when the instance asked last is gone.
    fn restarted(&self, known: &OsStr) -> Vec<OsString> {
        let Ok(dirs) = std::fs::read_dir(&self.instances) else {
            return Vec::new();
        };
        dirs.flatten()
            .filter(|dir| dir.file_name() != known)
            .filter(|dir| {
                std::fs::read_to_string(dir.path().join("hyprland.lock")).is_ok_and(|lock| {
                    lock.lines().nth(1).map(OsStr::new) == Some(self.wayland.as_os_str())
                })
            })
            .map(|dir| dir.file_name())
            .collect()
    }

    async fn ask(&self, request: String) -> Result<(), DesktopError> {
        match self.reply(&request).await?.trim() {
            "ok" => Ok(()),
            refused => Err(DesktopError(format!(
                "Hyprland refused {request:?}: {refused}"
            ))),
        }
    }

    /// FORK PATCH: #2: what Hyprland answers `request` with.
    pub(crate) async fn reply(&self, request: &str) -> Result<String, DesktopError> {
        let asked = async {
            let (socket, stream) = self.connect().await;
            let answer = async {
                let mut stream = stream?;
                stream.write_all(request.as_bytes()).await?;
                stream.shutdown().await?;
                let mut reply = String::new();
                stream.read_to_string(&mut reply).await?;
                Ok::<_, io::Error>(reply)
            };
            (socket, answer.await)
        };
        match timeout(ANSWER_TIME, asked).await {
            Ok((_, Ok(reply))) => Ok(reply),
            Ok((socket, Err(e))) => Err(unanswered(&socket, &e)),
            Err(e) => Err(unanswered(&self.socket(&self.known()), &e)),
        }
    }

    /// FORK PATCH: #2: a request that is answered `ok`, for the user desktop.
    pub(crate) async fn done(&self, request: String) -> Result<(), DesktopError> {
        self.ask(request).await
    }
}

fn unanswered(socket: &Path, e: &dyn std::fmt::Display) -> DesktopError {
    DesktopError(format!(
        "Hyprland at {} didn't answer: {e}",
        socket.display()
    ))
}

impl Desktop for Hyprland {
    fn place_views(&self) -> BoxFuture<'_, Result<(), DesktopError>> {
        // Declaring the rule again updates it (checked on Hyprland 0.57.2),
        // so this can be repeated: it puts the rule back after a config
        // reload drops it, and turns it back on if someone turned it off.
        let rule = format!(
            "/eval hl.window_rule({{name = \"{RULE}\", match = {{class = \"^{APP_ID}$\"}}, \
             workspace = \"{WORKSPACE} silent\", no_initial_focus = true, \
             focus_on_activate = false, enabled = true}})"
        );
        Box::pin(self.ask(rule))
    }

    fn show_views(&self) -> BoxFuture<'_, Result<String, DesktopError>> {
        Box::pin(async {
            self.ask(format!(
                "/dispatch hl.dsp.focus({{workspace = {WORKSPACE}}})"
            ))
            .await?;
            Ok(format!("workspace {WORKSPACE}"))
        })
    }

    fn notify(&self, message: String) -> BoxFuture<'_, Result<(), DesktopError>> {
        // Icon 1 (info), the theme's colour; the rest of the line is the text.
        let message = message.replace('\n', " ");
        Box::pin(self.ask(format!("/notify 1 {NOTICE_MS} 0 {message}")))
    }
}
