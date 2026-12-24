//! Chromium's DevTools protocol, over the pipe that `--remote-debugging-pipe`
//! opens: the browser reads commands on its fd 3 and writes replies and
//! events on its fd 4, each a JSON object ended by a NUL byte. A pipe, not
//! a port: nothing but the daemon can reach the browser this way.

use std::collections::HashMap;
use std::io::{PipeReader, PipeWriter};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ports::ScreenError;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::pipe;
use tokio::sync::{broadcast, oneshot};
use tokio::time::timeout;

/// How long the browser may take to answer a command.
const ANSWER_TIME: Duration = Duration::from_secs(15);
/// How many events are kept for a listener that is behind.
const EVENTS: usize = 4096;
/// The largest message read; a page's events are far smaller.
const MAX_MESSAGE: usize = 64 << 20;
/// Capacity above which a drained read buffer is shrunk back down so a single
/// large CDP response (such as `Accessibility.getFullAXTree`) does not
/// permanently pin a multi-MB allocation.
const BUFFER_SHRINK_THRESHOLD: usize = 64 << 10;

/// The event every listener gets once the browser has closed its end.
pub(crate) const CLOSED: &str = "hypr-computer.closed";

/// Something that happened in the browser, as it said.
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub method: String,
    pub params: Value,
    /// The page session it happened in, if any.
    pub session: Option<String>,
}

type Waiting = HashMap<u64, oneshot::Sender<Result<Value, String>>>;

/// The daemon's end of a browser's DevTools pipe.
pub(crate) struct DevTools {
    to: Arc<tokio::sync::Mutex<pipe::Sender>>,
    waiting: Arc<Mutex<Option<Waiting>>>,
    events: broadcast::Sender<Event>,
    next_id: AtomicU64,
}

/// The browser's ends of the pipe: it reads `commands` as its fd 3 and
/// writes `replies` as its fd 4.
pub(crate) struct BrowserEnds {
    pub commands: OwnedFd,
    pub replies: OwnedFd,
}

impl DevTools {
    /// A pipe each way, and a task that reads what the browser says.
    pub(crate) fn open() -> Result<(Self, BrowserEnds), ScreenError> {
        let cant = |e: std::io::Error| ScreenError(format!("can't make a pipe: {e}"));
        let (commands, to): (PipeReader, PipeWriter) = std::io::pipe().map_err(cant)?;
        let (from, replies): (PipeReader, PipeWriter) = std::io::pipe().map_err(cant)?;
        let to = pipe::Sender::from_owned_fd(OwnedFd::from(to)).map_err(cant)?;
        let from = pipe::Receiver::from_owned_fd(OwnedFd::from(from)).map_err(cant)?;
        let waiting = Arc::new(Mutex::new(Some(Waiting::new())));
        let (events, _) = broadcast::channel(EVENTS);
        tokio::spawn(read(from, waiting.clone(), events.clone()));
        Ok((
            DevTools {
                to: Arc::new(tokio::sync::Mutex::new(to)),
                waiting,
                events,
                next_id: AtomicU64::new(1),
            },
            BrowserEnds {
                commands: commands.into(),
                replies: replies.into(),
            },
        ))
    }

    /// Whether the browser has closed its end: it has exited.
    pub(crate) fn closed(&self) -> bool {
        self.waiting.lock().map(|w| w.is_none()).unwrap_or(true)
    }

    /// Events from now on.
    pub(crate) fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Sends a command, to the page `session` or to the browser, and waits
    /// for its result.
    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Value, ScreenError> {
        self.call_within(ANSWER_TIME, method, params, session)
            .await?
            .ok_or_else(|| {
                ScreenError(format!(
                    "the browser didn't answer {method} within {}s",
                    ANSWER_TIME.as_secs()
                ))
            })
    }

    /// As [`Self::call`], waiting at most `limit` for the answer: `None` if
    /// it didn't come by then.
    pub(crate) async fn call_within(
        &self,
        limit: Duration,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Option<Value>, ScreenError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({"id": id, "method": method, "params": params});
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        let (answer, answered) = oneshot::channel();
        match self.waiting.lock().as_deref_mut() {
            Ok(Some(waiting)) => waiting.insert(id, answer),
            _ => return Err(gone()),
        };
        // However this call ends, even dropped by its caller, nothing waits
        // for the answer any more.
        let _unwait = Unwait {
            waiting: self.waiting.clone(),
            id,
        };
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        // Written whole on a task of its own, even if this call is dropped:
        // half a message would garble every one after it.
        let to = self.to.clone();
        let sent = tokio::spawn(async move {
            let mut to = to.lock().await;
            to.write_all(&bytes).await?;
            to.flush().await
        });
        if !matches!(sent.await, Ok(Ok(()))) {
            return Err(gone());
        }
        match timeout(limit, answered).await {
            Ok(Ok(Ok(result))) => Ok(Some(result)),
            Ok(Ok(Err(why))) => Err(ScreenError(format!("the browser refused {method}: {why}"))),
            Ok(Err(_)) => Err(gone()),
            Err(_) => Ok(None),
        }
    }
}

/// Stops waiting for the answer to call `id`.
struct Unwait {
    waiting: Arc<Mutex<Option<Waiting>>>,
    id: u64,
}

impl Drop for Unwait {
    fn drop(&mut self) {
        if let Ok(Some(waiting)) = self.waiting.lock().as_deref_mut() {
            waiting.remove(&self.id);
        }
    }
}

fn gone() -> ScreenError {
    ScreenError("the browser has exited".to_owned())
}

/// Drains `pos` consumed bytes from `buffer` and shrinks any oversized
/// capacity once the remaining unread prefix fits within the steady-state
/// threshold.
fn drain_and_shrink(buffer: &mut Vec<u8>, pos: usize) {
    if pos == 0 {
        return;
    }
    buffer.drain(..pos);
    if buffer.len() <= BUFFER_SHRINK_THRESHOLD && buffer.capacity() > BUFFER_SHRINK_THRESHOLD {
        buffer.shrink_to(BUFFER_SHRINK_THRESHOLD);
    }
}

/// Reads the browser's messages until it closes its end: answers go to who
/// is waiting for them, events to every listener. Then nothing is waited
/// for any more.
async fn read(
    mut from: pipe::Receiver,
    waiting: Arc<Mutex<Option<Waiting>>>,
    events: broadcast::Sender<Event>,
) {
    let mut buffer = Vec::new();
    let mut chunk = vec![0; 64 << 10];
    while let Ok(n @ 1..) = from.read(&mut chunk).await {
        let old_len = buffer.len();
        buffer.extend_from_slice(&chunk[..n]);
        let mut pos = 0;
        let mut scan = old_len;
        while let Some(rel) = buffer[scan..].iter().position(|b| *b == 0) {
            let end = scan + rel;
            if let Ok(message) = serde_json::from_slice::<Value>(&buffer[pos..end]) {
                deliver(message, &waiting, &events);
            }
            pos = end + 1;
            scan = pos;
        }
        drain_and_shrink(&mut buffer, pos);
        if buffer.len() > MAX_MESSAGE {
            break;
        }
    }
    if let Ok(mut waiting) = waiting.lock() {
        *waiting = None;
    }
    let _ = events.send(Event {
        method: CLOSED.to_owned(),
        params: Value::Null,
        session: None,
    });
}

fn deliver(
    mut message: Value,
    waiting: &Mutex<Option<Waiting>>,
    events: &broadcast::Sender<Event>,
) {
    let Some(obj) = message.as_object_mut() else {
        return;
    };
    if let Some(id) = obj.get("id").and_then(Value::as_u64) {
        let answer = waiting
            .lock()
            .ok()
            .and_then(|mut w| w.as_mut().and_then(|w| w.remove(&id)));
        if let Some(answer) = answer {
            let result = match obj.remove("error") {
                Some(Value::Object(mut error)) => match error.remove("message") {
                    Some(Value::String(msg)) => Err(msg),
                    _ => Err(String::new()),
                },
                Some(_) => Err(String::new()),
                None => Ok(obj.remove("result").unwrap_or(Value::Null)),
            };
            let _ = answer.send(result);
        }
    } else if let Some(Value::String(method)) = obj.remove("method") {
        let params = obj.remove("params").unwrap_or(Value::Null);
        let session = match obj.remove("sessionId") {
            Some(Value::String(session)) => Some(session),
            _ => None,
        };
        let _ = events.send(Event {
            method,
            params,
            session,
        });
    }
}
