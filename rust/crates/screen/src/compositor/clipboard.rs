//! The screen's clipboard, between the apps on it: copy in one, paste in
//! another. It is the screen's own: it is joined with the user's only while
//! the user has taken the screen over (`share.rs`).
//!
//! Agents may also read and set this isolated screen clipboard directly
//! (`GetClipboard` / `SetClipboard`). Agent-set selections use
//! [`ScreenSelection::Agent`] and never touch `share.rs` or the host desktop;
//! host selections use [`ScreenSelection::User`] and are never readable by
//! `GetClipboard`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use screen::protocol::Reply;
use smithay::delegate_data_device;
use smithay::input::Seat;
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{Interest, Mode, PostAction, RegistrationToken};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, SelectionRequestError,
    ServerDndGrabHandler, clear_data_device_selection, current_data_device_selection_userdata,
    request_data_device_client_selection, set_data_device_focus, set_data_device_selection,
};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};

use crate::state::State;

/// MIME types offered to Wayland clients when the agent sets the screen clipboard.
const AGENT_MIME_TYPES: &[&str] = &["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"];

/// Maximum UTF-8 bytes read from a client selection pipe (slightly over
/// `64_000 * 4` bytes so `read_clipboard`'s `max_chars` cap always sees accurate
/// truncation even for 4-byte Unicode characters).
const MAX_CLIPBOARD_READ_BYTES: usize = 256 * 1024 + 4;

/// Maximum time to wait for a client to finish sending or reading clipboard data.
const CLIPBOARD_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Who owns a compositor-backed selection on this screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenSelection {
    /// The user's desktop clipboard, joined only while the user has taken over (`share.rs`).
    User,
    /// UTF-8 text set by the agent (e.g. via `type(paste: true)`), strictly isolated to this screen.
    Agent(Arc<str>),
}

/// Immediate or asynchronous outcome of handling `Request::GetClipboard`.
pub enum ClipboardRead {
    /// JSON payload ready to write on stdout right now.
    Ready(Vec<u8>),
    /// Reading asynchronously from a client's `wl_data_source` pipe on the
    /// event loop; the reply will be written to stdout when it finishes.
    Pending,
    /// Immediate error reply.
    Error(String),
}

struct PendingRead {
    buf: Vec<u8>,
    truncated: bool,
    pipe_token: RegistrationToken,
    timer_token: RegistrationToken,
}

struct PendingWrite {
    write_token: RegistrationToken,
    timer_token: RegistrationToken,
}

/// Compositor-side state for isolated screen clipboard requests.
#[derive(Default)]
pub struct Clipboard {
    /// MIME types offered by the current client-owned selection, if any.
    client_mimes: Vec<String>,
    /// In-flight async read from a client's `wl_data_source` pipe.
    pending_read: Option<PendingRead>,
    /// In-flight non-blocking writes for large agent-set clipboard pastes.
    next_write_id: u64,
    writes: HashMap<u64, PendingWrite>,
}

impl Clipboard {
    pub fn clear_client_mimes(&mut self) {
        self.client_mimes.clear();
    }

    pub fn is_read_pending(&self) -> bool {
        self.pending_read.is_some()
    }
}

impl State {
    /// The app with the keyboard is the one that can paste.
    pub fn clipboard_to(&mut self, seat: &Seat<State>, focused: Option<&WlSurface>) {
        let app = focused.and_then(Resource::client);
        set_data_device_focus(&self.display, seat, app);
    }

    /// Whether an asynchronous client-clipboard read is currently awaiting EOF
    /// before replying on stdout.
    pub fn clipboard_read_pending(&self) -> bool {
        self.clipboard.is_read_pending()
    }

    /// Places UTF-8 text on this screen's isolated clipboard (or clears it when
    /// empty). Never bridges to the user's desktop clipboard (`share.rs`).
    pub fn set_agent_clipboard(&mut self, text: String) -> Result<(), String> {
        if self.user.has_screen {
            return Err("the user currently holds the screen".to_owned());
        }
        self.clipboard.clear_client_mimes();
        if text.is_empty() {
            clear_data_device_selection(&self.display, &self.seat);
        } else {
            let mimes = AGENT_MIME_TYPES.iter().map(|m| (*m).to_owned()).collect();
            set_data_device_selection(
                &self.display,
                &self.seat,
                mimes,
                ScreenSelection::Agent(Arc::from(text)),
            );
        }
        Ok(())
    }

    /// Reads the screen's isolated clipboard without blocking the compositor
    /// event loop. Never reads the user's desktop clipboard.
    pub fn begin_get_clipboard(&mut self) -> ClipboardRead {
        if self.user.has_screen {
            return ClipboardRead::Ready(clipboard_json(None));
        }
        let server = current_data_device_selection_userdata(&self.seat)
            .as_deref()
            .cloned();
        match server {
            Some(ScreenSelection::User) => return ClipboardRead::Ready(clipboard_json(None)),
            Some(ScreenSelection::Agent(text)) => {
                return ClipboardRead::Ready(clipboard_json(Some(&text)));
            }
            None => {}
        }
        let Some(mime) = pick_text_mime(&self.clipboard.client_mimes) else {
            return ClipboardRead::Ready(clipboard_json(None));
        };
        let (reader, writer) = match io::pipe() {
            Ok(pipe) => pipe,
            Err(e) => return ClipboardRead::Error(format!("can't create clipboard pipe: {e}")),
        };
        match request_data_device_client_selection(&self.seat, mime, writer.into()) {
            Ok(()) => {}
            Err(
                SelectionRequestError::NoSelection
                | SelectionRequestError::ServerSideSelection
                | SelectionRequestError::InvalidMimetype,
            ) => return ClipboardRead::Ready(clipboard_json(None)),
        }
        // Deliver wl_data_source.send to the owning client immediately.
        let _ = self.display.flush_clients();
        let reader_file = File::from(OwnedFd::from(reader));
        if let Err(e) = set_nonblocking(&reader_file) {
            return ClipboardRead::Error(format!("can't configure clipboard pipe: {e}"));
        }
        let pipe_token = match self.loop_handle.insert_source(
            Generic::new(reader_file, Interest::READ, Mode::Level),
            |_, reader, state| {
                let mut chunk = [0u8; 8192];
                let mut done = false;
                loop {
                    match (&**reader).read(&mut chunk) {
                        Ok(0) => {
                            done = true;
                            break;
                        }
                        Ok(n) => {
                            let Some(pending) = state.clipboard.pending_read.as_mut() else {
                                return Ok(PostAction::Remove);
                            };
                            let limit = MAX_CLIPBOARD_READ_BYTES + 1;
                            let room = limit.saturating_sub(pending.buf.len());
                            let take = n.min(room);
                            pending.buf.extend_from_slice(&chunk[..take]);
                            if pending.buf.len() >= limit {
                                pending.buf.truncate(MAX_CLIPBOARD_READ_BYTES);
                                pending.truncated = true;
                                done = true;
                                break;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            done = true;
                            break;
                        }
                    }
                }
                if done {
                    state.finish_clipboard_read();
                    return Ok(PostAction::Remove);
                }
                Ok(PostAction::Continue)
            },
        ) {
            Ok(token) => token,
            Err(e) => return ClipboardRead::Error(format!("can't watch clipboard pipe: {e}")),
        };
        let timer_token = match self.loop_handle.insert_source(
            Timer::from_duration(CLIPBOARD_IO_TIMEOUT),
            |_, _, state| {
                state.timeout_clipboard_read();
                TimeoutAction::Drop
            },
        ) {
            Ok(token) => token,
            Err(e) => {
                self.loop_handle.remove(pipe_token);
                return ClipboardRead::Error(format!("can't schedule clipboard timeout: {e}"));
            }
        };
        self.clipboard.pending_read = Some(PendingRead {
            buf: Vec::new(),
            truncated: false,
            pipe_token,
            timer_token,
        });
        ClipboardRead::Pending
    }

    /// Cancels any in-flight clipboard read (for example when parting clipboards
    /// on handback), replying empty so stdout stays synchronized.
    pub fn cancel_clipboard_read(&mut self) {
        if let Some(pending) = self.clipboard.pending_read.take() {
            self.loop_handle.remove(pending.pipe_token);
            self.loop_handle.remove(pending.timer_token);
            self.write_reply_json(&clipboard_json(None));
        }
    }

    fn finish_clipboard_read(&mut self) {
        if let Some(pending) = self.clipboard.pending_read.take() {
            self.loop_handle.remove(pending.timer_token);
            let text = decode_utf8(pending.buf, pending.truncated);
            let json = if text.is_empty() && !pending.truncated {
                clipboard_json(None)
            } else {
                clipboard_json(Some(&text))
            };
            self.write_reply_json(&json);
            self.answer_deferred();
        }
    }

    fn timeout_clipboard_read(&mut self) {
        if let Some(pending) = self.clipboard.pending_read.take() {
            self.loop_handle.remove(pending.pipe_token);
            if pending.buf.is_empty() {
                self.write_reply_error("timed out reading clipboard from the app");
            } else {
                let text = decode_utf8(pending.buf, true);
                self.write_reply_json(&clipboard_json(Some(&text)));
            }
            self.answer_deferred();
        }
    }

    fn write_reply_json(&self, json: &[u8]) {
        let mut out = io::stdout().lock();
        if out
            .write_all(Reply::Json(json.len()).line().as_bytes())
            .is_err()
            || out.write_all(json).is_err()
            || out.flush().is_err()
        {
            self.stop();
        }
    }

    fn write_reply_error(&self, why: &str) {
        let mut out = io::stdout().lock();
        if out
            .write_all(Reply::Error(why.to_owned()).line().as_bytes())
            .is_err()
            || out.flush().is_err()
        {
            self.stop();
        }
    }

    /// Streams agent-set clipboard text to a pasting client without blocking
    /// the compositor event loop.
    fn send_agent_clipboard(&mut self, text: Arc<str>, fd: OwnedFd) {
        let mut file = File::from(fd);
        let _ = set_nonblocking(&file);
        let bytes = text.as_bytes();
        let mut offset = 0;
        while offset < bytes.len() {
            match file.write(&bytes[offset..]) {
                Ok(0) => return,
                Ok(n) => offset += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return,
            }
        }
        if offset >= bytes.len() {
            return;
        }
        let id = self.clipboard.next_write_id;
        self.clipboard.next_write_id = self.clipboard.next_write_id.wrapping_add(1);
        let write_token = match self.loop_handle.insert_source(
            Generic::new(file, Interest::WRITE, Mode::Level),
            move |_, file, state| {
                let bytes = text.as_bytes();
                while offset < bytes.len() {
                    match (&**file).write(&bytes[offset..]) {
                        Ok(0) => {
                            state.finish_clipboard_write(id);
                            return Ok(PostAction::Remove);
                        }
                        Ok(n) => offset += n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            return Ok(PostAction::Continue);
                        }
                        Err(_) => {
                            state.finish_clipboard_write(id);
                            return Ok(PostAction::Remove);
                        }
                    }
                }
                state.finish_clipboard_write(id);
                Ok(PostAction::Remove)
            },
        ) {
            Ok(token) => token,
            Err(_) => return,
        };
        let timer_token = match self.loop_handle.insert_source(
            Timer::from_duration(CLIPBOARD_IO_TIMEOUT),
            move |_, _, state| {
                state.timeout_clipboard_write(id);
                TimeoutAction::Drop
            },
        ) {
            Ok(token) => token,
            Err(_) => {
                self.loop_handle.remove(write_token);
                return;
            }
        };
        self.clipboard.writes.insert(
            id,
            PendingWrite {
                write_token,
                timer_token,
            },
        );
    }

    fn finish_clipboard_write(&mut self, id: u64) {
        if let Some(pending) = self.clipboard.writes.remove(&id) {
            self.loop_handle.remove(pending.timer_token);
        }
    }

    fn timeout_clipboard_write(&mut self, id: u64) {
        if let Some(pending) = self.clipboard.writes.remove(&id) {
            self.loop_handle.remove(pending.write_token);
        }
    }
}

fn set_nonblocking(fd: &impl AsFd) -> io::Result<()> {
    let flags = fcntl_getfl(fd).map_err(io::Error::from)?;
    fcntl_setfl(fd, flags | OFlags::NONBLOCK).map_err(io::Error::from)?;
    Ok(())
}

fn clipboard_json(text: Option<&str>) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "text": text }))
        .unwrap_or_else(|_| b"{\"text\":null}".to_vec())
}

fn pick_text_mime(mimes: &[String]) -> Option<String> {
    for wanted in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
        if let Some(found) = mimes.iter().find(|m| m.eq_ignore_ascii_case(wanted)) {
            return Some(found.clone());
        }
    }
    if let Some(found) = mimes.iter().find(|m| {
        let lower = m.to_ascii_lowercase();
        lower.starts_with("text/plain;") && (lower.contains("utf-8") || lower.contains("utf8"))
    }) {
        return Some(found.clone());
    }
    for fallback in ["STRING", "TEXT"] {
        if let Some(found) = mimes.iter().find(|m| m.eq_ignore_ascii_case(fallback)) {
            return Some(found.clone());
        }
    }
    None
}

fn decode_utf8(bytes: Vec<u8>, truncated: bool) -> String {
    match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(err) => {
            let utf8_err = err.utf8_error();
            if truncated && utf8_err.error_len().is_none() {
                let valid_up_to = utf8_err.valid_up_to();
                let mut bytes = err.into_bytes();
                bytes.truncate(valid_up_to);
                String::from_utf8(bytes).unwrap_or_default()
            } else {
                let bytes = err.into_bytes();
                String::from_utf8_lossy(&bytes).into_owned()
            }
        }
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ScreenSelection;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _: Seat<Self>,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        match source {
            Some(source) => {
                let mimes = source.mime_types();
                self.clipboard.client_mimes = mimes.clone();
                self.copied_on_screen(mimes);
            }
            None => {
                self.clipboard.clear_client_mimes();
            }
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _: Seat<Self>,
        user_data: &ScreenSelection,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        match user_data {
            ScreenSelection::User => self.paste_from_user(mime_type, fd),
            ScreenSelection::Agent(text) => self.send_agent_clipboard(Arc::clone(text), fd),
        }
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}

delegate_data_device!(State);
