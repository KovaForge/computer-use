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

    /// What Hyprland answers `request` with (also used by FORK PATCH #2).
    pub(crate) async fn reply(&self, request: &str) -> Result<String, DesktopError> {
        self.query(request).await
    }

    async fn query(&self, request: &str) -> Result<String, DesktopError> {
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

    async fn ask(&self, request: String) -> Result<(), DesktopError> {
        let reply = self.query(&request).await?;
        match reply.trim() {
            "ok" => Ok(()),
            refused => Err(DesktopError(format!(
                "Hyprland refused {request:?}: {refused}"
            ))),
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

    fn focus_view(&self, title: &str) -> BoxFuture<'_, Result<String, DesktopError>> {
        let title = title.to_owned();
        Box::pin(async move {
            let place = self.show_views().await?;
            if let Ok(clients) = self.query("j/clients").await
                && let Some(address) = find_view_address(&clients, &title)
            {
                let _ = self
                    .ask(format!(
                        "/dispatch hl.dsp.focus({{window = \"address:{address}\"}})"
                    ))
                    .await;
            }
            Ok(place)
        })
    }

    fn notify(&self, message: String) -> BoxFuture<'_, Result<(), DesktopError>> {
        // Icon 1 (info), the theme's colour; the rest of the line is the text.
        let message = message.replace('\n', " ");
        Box::pin(self.ask(format!("/notify 1 {NOTICE_MS} 0 {message}")))
    }
}

/// Maximum nesting depth accepted while scanning `j/clients` JSON.
const MAX_JSON_DEPTH: usize = 32;

/// Finds the Hyprland window address (`0x...`) of a mapped live view window
/// (`class == APP_ID`, `title == expected_title`) in the `j/clients` JSON array.
fn find_view_address(clients_json: &str, expected_title: &str) -> Option<String> {
    let mut cur = JsonCursor::new(clients_json);
    cur.skip_ws();
    cur.eat_byte(b'[')?;
    cur.skip_ws();
    if cur.peek() == Some(b']') {
        return None;
    }
    loop {
        cur.skip_ws();
        if cur.peek() == Some(b'{') {
            if let Some(addr) = cur.scan_client_object(expected_title)? {
                return Some(addr);
            }
        } else {
            cur.skip_value(0)?;
        }
        cur.skip_ws();
        match cur.next_byte()? {
            b',' => continue,
            b']' => return None,
            _ => return None,
        }
    }
}

fn is_valid_hex_address(addr: &str) -> bool {
    addr.strip_prefix("0x")
        .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn eat_byte(&mut self, expected: u8) -> Option<()> {
        if self.peek() == Some(expected) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    /// Scans one client JSON object; returns `Some(Some(addr))` if it matches
    /// the live view, `Some(None)` if it doesn't, or `None` on malformed JSON.
    fn scan_client_object(&mut self, expected_title: &str) -> Option<Option<String>> {
        self.eat_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Some(None);
        }
        let mut address: Option<String> = None;
        let mut class: Option<String> = None;
        let mut title: Option<String> = None;
        let mut mapped: Option<bool> = None;
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.eat_byte(b':')?;
            self.skip_ws();
            match key.as_str() {
                "address" if self.peek() == Some(b'"') => address = Some(self.parse_string()?),
                "class" if self.peek() == Some(b'"') => class = Some(self.parse_string()?),
                "title" if self.peek() == Some(b'"') => title = Some(self.parse_string()?),
                "mapped" if matches!(self.peek(), Some(b't' | b'f')) => {
                    mapped = Some(self.parse_bool()?);
                }
                _ => self.skip_value(1)?,
            }
            self.skip_ws();
            match self.next_byte()? {
                b',' => continue,
                b'}' => break,
                _ => return None,
            }
        }
        let matched = class.as_deref() == Some(APP_ID)
            && title.as_deref() == Some(expected_title)
            && mapped != Some(false);
        if matched
            && let Some(addr) = address
            && is_valid_hex_address(&addr)
        {
            return Some(Some(addr));
        }
        Some(None)
    }

    fn parse_bool(&mut self) -> Option<bool> {
        let rest = self.bytes.get(self.pos..)?;
        if rest.starts_with(b"true") {
            self.pos += 4;
            Some(true)
        } else if rest.starts_with(b"false") {
            self.pos += 5;
            Some(false)
        } else {
            None
        }
    }

    fn parse_string(&mut self) -> Option<String> {
        self.eat_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.next_byte() {
            match b {
                b'"' => return Some(out),
                b'\\' => {
                    let esc = self.next_byte()?;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                self.eat_byte(b'\\')?;
                                self.eat_byte(b'u')?;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return None;
                                }
                                let scalar = 0x10000
                                    + ((u32::from(code) - 0xD800) << 10)
                                    + (u32::from(low) - 0xDC00);
                                out.push(char::from_u32(scalar)?);
                            } else {
                                out.push(char::from_u32(u32::from(code))?);
                            }
                        }
                        _ => return None,
                    }
                }
                b if b < 0x20 => return None,
                b if b < 0x80 => out.push(b as char),
                _ => {
                    let start = self.pos - 1;
                    let tail = self.bytes.get(start..)?;
                    let rest = std::str::from_utf8(tail).ok()?;
                    let ch = rest.chars().next()?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        None
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let mut val: u16 = 0;
        for _ in 0..4 {
            let b = self.next_byte()?;
            let digit = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => return None,
            };
            val = (val << 4) | digit;
        }
        Some(val)
    }

    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_JSON_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    self.eat_byte(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.next_byte()? {
                        b',' => continue,
                        b'}' => return Some(()),
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.next_byte()? {
                        b',' => continue,
                        b']' => return Some(()),
                        _ => return None,
                    }
                }
            }
            b't' => {
                let _ = self.parse_bool()?;
                Some(())
            }
            b'f' => {
                let _ = self.parse_bool()?;
                Some(())
            }
            b'n' => {
                if self.bytes.get(self.pos..)?.starts_with(b"null") {
                    self.pos += 4;
                    Some(())
                } else {
                    None
                }
            }
            b'-' | b'0'..=b'9' => {
                while matches!(
                    self.peek(),
                    Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                ) {
                    self.pos += 1;
                }
                Some(())
            }
            _ => None,
        }
    }
}
