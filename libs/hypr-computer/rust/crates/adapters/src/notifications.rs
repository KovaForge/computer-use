//! The desktop's notification service: `org.freedesktop.Notifications` on
//! the D-Bus session bus (the Desktop Notifications Specification, 1.2).
//!
//! One task owns the bus connection. It sends each request as it comes and
//! reads everything the bus sends back from one stream, so what it hears
//! (answers to its calls, and the user's buttons) comes out in the order the
//! service sent it. Callers never wait for the service. Only the service's
//! own signals count, and when it goes away, so do its notifications.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::num::NonZeroU32;
use std::os::unix::ffi::OsStrExt;
use std::sync::Arc;
use std::time::Duration;

use domain::SessionId;
use futures_util::StreamExt;
use ports::{BoxFuture, Heard, Notification, Notifications};
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::warn;
use zbus::Variant;
use zbus::message::{Flags, Type};
use zbus::{Connection, MatchRule, Message, MessageStream};

const NAME: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";
const BUS: &str = "org.freedesktop.DBus";
const APP_NAME: &str = "hypr-computer";
const ICON: &str = "input-mouse";

/// How long connecting to the bus may take.
const CONNECT_TIME: Duration = Duration::from_secs(5);

/// The session bus's address: `$DBUS_SESSION_BUS_ADDRESS`, or else
/// `$XDG_RUNTIME_DIR/bus`, where systemd puts it. Or why there is none to
/// use: the daemon is cut off from the network (#139), so an address with
/// any transport but `unix:` (`tcp:`, `nonce-tcp:`, ...) is refused.
pub fn session_bus(address: Option<&OsStr>, runtime_dir: Option<&OsStr>) -> Result<String, String> {
    if let Some(address) = address.filter(|a| !a.is_empty()) {
        let address = address.to_string_lossy().into_owned();
        let local = address
            .split(';')
            .filter(|entry| !entry.is_empty())
            .all(|entry| entry.starts_with("unix:"));
        return if local {
            Ok(address)
        } else {
            Err(format!(
                "DBUS_SESSION_BUS_ADDRESS={address} isn't a unix: socket, and the \
                 daemon doesn't use the network"
            ))
        };
    }
    let Some(dir) = runtime_dir.filter(|d| !d.is_empty()) else {
        return Err(
            "there is no session bus: neither DBUS_SESSION_BUS_ADDRESS nor \
                    XDG_RUNTIME_DIR is set"
                .to_owned(),
        );
    };
    let mut path = dir.as_bytes().to_vec();
    path.extend_from_slice(b"/bus");
    Ok(format!("unix:path={}", escape(&path)))
}

/// A D-Bus address value: bytes other than `[-0-9A-Za-z_/.\*]` as `%xx`.
fn escape(value: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(value.len());
    for &b in value {
        if matches!(b, b'-' | b'_' | b'/' | b'.' | b'\\' | b'*') || b.is_ascii_alphanumeric() {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02x}");
        }
    }
    out
}

/// The notification service on the bus at `bus`; with no bus to use, every
/// notification fails.
pub fn notifications(bus: Result<String, String>) -> Arc<dyn Notifications> {
    let (requests, rx) = mpsc::unbounded_channel();
    let (heard_tx, heard) = mpsc::unbounded_channel();
    tokio::spawn(serve(bus, rx, heard_tx));
    Arc::new(DBusNotifications {
        requests,
        heard: Mutex::new(heard),
    })
}

enum Request {
    Show(SessionId, Notification),
    ShowTakeOver(SessionId, u64, Notification),
    Send(Notification),
    /// Answered once every request before it is sent.
    Flush(oneshot::Sender<()>),
}

#[derive(Clone, Copy)]
enum Waiting {
    Session(SessionId),
    TakeOver(SessionId, u64),
}

impl Waiting {
    fn shown(self, id: u32) -> Heard {
        match self {
            Waiting::Session(session) => Heard::Shown(session, id),
            Waiting::TakeOver(session, request) => Heard::TakeOverShown(session, request, id),
        }
    }

    fn failed(self, why: String) -> Heard {
        match self {
            Waiting::Session(session) => Heard::Failed(session, why),
            Waiting::TakeOver(session, request) => Heard::TakeOverFailed(session, request, why),
        }
    }
}

struct DBusNotifications {
    requests: mpsc::UnboundedSender<Request>,
    heard: Mutex<mpsc::UnboundedReceiver<Heard>>,
}

impl Notifications for DBusNotifications {
    fn show(&self, session: SessionId, notification: Notification) {
        // Fails only once the runtime is shutting down.
        let _ = self.requests.send(Request::Show(session, notification));
    }

    fn show_takeover(&self, session: SessionId, request: u64, notification: Notification) {
        let _ = self
            .requests
            .send(Request::ShowTakeOver(session, request, notification));
    }

    fn send(&self, notification: Notification) {
        let _ = self.requests.send(Request::Send(notification));
    }

    fn flush(&self) -> BoxFuture<'_, ()> {
        let (done, flushed) = oneshot::channel();
        let _ = self.requests.send(Request::Flush(done));
        Box::pin(async {
            let _ = flushed.await;
        })
    }

    fn heard(&self) -> BoxFuture<'_, Heard> {
        Box::pin(async {
            match self.heard.lock().await.recv().await {
                Some(heard) => heard,
                // The task is gone: nothing more will be heard.
                None => std::future::pending().await,
            }
        })
    }
}

async fn serve(
    bus: Result<String, String>,
    mut requests: mpsc::UnboundedReceiver<Request>,
    heard: mpsc::UnboundedSender<Heard>,
) {
    let connected = match bus {
        Err(why) => Err(why),
        Ok(address) => connect(&address).await,
    };
    let (connection, mut stream, service) = match connected {
        Ok(connected) => connected,
        Err(why) => {
            warn!("no desktop notifications: {why}");
            return refuse(requests, heard, why).await;
        }
    };
    let mut hearing = Hearing {
        waiting: HashMap::new(),
        service,
    };
    loop {
        tokio::select! {
            request = requests.recv() => match request {
                None => return,
                Some(Request::Show(session, notification)) => {
                    match send(&connection, &notification, true).await {
                        Ok(serial) => {
                            hearing.waiting.insert(serial, Waiting::Session(session));
                        }
                        Err(why) => {
                            let _ = heard.send(Heard::Failed(session, why));
                        }
                    }
                }
                Some(Request::ShowTakeOver(session, req, notification)) => {
                    match send(&connection, &notification, true).await {
                        Ok(serial) => {
                            hearing
                                .waiting
                                .insert(serial, Waiting::TakeOver(session, req));
                        }
                        Err(why) => {
                            let _ = heard.send(Heard::TakeOverFailed(session, req, why));
                        }
                    }
                }
                Some(Request::Send(notification)) => {
                    if let Err(why) = send(&connection, &notification, false).await {
                        warn!("a notification wasn't shown: {why}");
                    }
                }
                Some(Request::Flush(done)) => {
                    let _ = done.send(());
                }
            },
            message = stream.next() => match message {
                Some(Ok(message)) => {
                    if let Some(news) = hearing.hear(&message) {
                        let _ = heard.send(news);
                    }
                }
                Some(Err(_)) => {}
                None => {
                    let why = "the session bus closed the connection".to_owned();
                    warn!("no more desktop notifications: {why}");
                    for (_, waiting) in hearing.waiting.drain() {
                        let _ = heard.send(waiting.failed(why.clone()));
                    }
                    return refuse(requests, heard, why).await;
                }
            },
        }
    }
}

/// Answers every request with `why`, for as long as requests come.
async fn refuse(
    mut requests: mpsc::UnboundedReceiver<Request>,
    heard: mpsc::UnboundedSender<Heard>,
    why: String,
) {
    while let Some(request) = requests.recv().await {
        match request {
            Request::Show(session, _) => {
                let _ = heard.send(Heard::Failed(session, why.clone()));
            }
            Request::ShowTakeOver(session, req, _) => {
                let _ = heard.send(Heard::TakeOverFailed(session, req, why.clone()));
            }
            Request::Send(_) => {}
            Request::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

/// The connection, a stream of everything it gets, and the unique name of
/// the service, if one is running.
type Connected = (Connection, MessageStream, Option<String>);

async fn connect(address: &str) -> Result<Connected, String> {
    let connecting = async {
        let connection = zbus::connection::Builder::address(address).build().await?;
        // Made before the first call: it gets every message from now on.
        let stream = MessageStream::from(&connection);
        // The service's signals: the user's buttons, and closed notices.
        let signals = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(NAME)
            .interface(INTERFACE)
            .path(PATH)
            .build()?;
        // Which connection is the service, now and from now on.
        let owners = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(BUS)
            .interface(BUS)
            .member("NameOwnerChanged")
            .arg(0, NAME)
            .build()?;
        let bus = zbus::fdo::DBusProxy::new(&connection).await?;
        bus.add_match_rule(signals).await?;
        bus.add_match_rule(owners).await?;
        let service = match bus.get_name_owner(NAME.try_into()?).await {
            Ok(owner) => Some(owner.to_string()),
            // No service yet: one may start later.
            Err(_) => None,
        };
        Ok::<_, zbus::Error>((connection, stream, service))
    };
    match tokio::time::timeout(CONNECT_TIME, connecting).await {
        Ok(Ok(connected)) => Ok(connected),
        Ok(Err(e)) => Err(format!("can't reach the session bus at {address}: {e}")),
        Err(_) => Err(format!(
            "the session bus at {address} didn't answer in {}s",
            CONNECT_TIME.as_secs()
        )),
    }
}

/// Sends a `Notify` call, and returns its serial. Without `answer`, the
/// service is told not to answer it.
async fn send(
    connection: &Connection,
    n: &Notification,
    answer: bool,
) -> Result<NonZeroU32, String> {
    let actions: Vec<&str> = n
        .actions
        .iter()
        .flat_map(|(key, label)| [key.as_str(), label.as_str()])
        .collect();
    // Critical, as the Python server's: some services let a normal one
    // expire whatever it asks.
    let urgency: u8 = if n.expires_ms.is_none() { 2 } else { 1 };
    let hints = HashMap::from([("urgency", Variant::from(urgency))]);
    let expire = n
        .expires_ms
        .map_or(0, |ms| i32::try_from(ms).unwrap_or(i32::MAX));
    let body = (
        APP_NAME,
        n.replaces.unwrap_or(0),
        ICON,
        n.summary.as_str(),
        n.body.as_str(),
        actions,
        hints,
        expire,
    );
    let flags = if answer {
        Flags::empty()
    } else {
        Flags::NO_REPLY_EXPECTED
    };
    let message = Message::method_call(PATH, "Notify")
        .with_flags(flags)
        .destination(NAME)
        .interface(INTERFACE)
        .build(&body)
        .map_err(|e| format!("can't make the Notify call: {e}"))?;
    let serial = message.primary_header().serial_num();
    connection
        .send(&message)
        .await
        .map_err(|e| format!("can't send the Notify call: {e}"))?;
    Ok(serial)
}

/// What the task knows to make sense of what it hears.
struct Hearing {
    /// The calls waiting for their answer, by serial.
    waiting: HashMap<NonZeroU32, Waiting>,
    /// The service's unique name: only its signals are the user's answers.
    service: Option<String>,
}

impl Hearing {
    /// What `message` says, if it is news.
    fn hear(&mut self, message: &Message) -> Option<Heard> {
        let header = message.header();
        let sender = header.sender().map(|s| s.as_str());
        match message.message_type() {
            Type::Signal if header.interface().is_some_and(|i| i.as_str() == BUS) => {
                if sender != Some(BUS) || header.member()?.as_str() != "NameOwnerChanged" {
                    return None;
                }
                let (name, old, new) = message
                    .body()
                    .deserialize::<(String, String, String)>()
                    .ok()?;
                if name != NAME {
                    return None;
                }
                self.service = Some(new).filter(|n| !n.is_empty());
                (!old.is_empty()).then_some(Heard::Gone)
            }
            Type::Signal if self.service.is_none() || sender != self.service.as_deref() => None,
            Type::Signal if header.interface().is_some_and(|i| i.as_str() == INTERFACE) => {
                let body = message.body();
                match header.member()?.as_str() {
                    "ActionInvoked" => {
                        let (id, key) = body.deserialize::<(u32, String)>().ok()?;
                        Some(Heard::Action(id, key))
                    }
                    "NotificationClosed" => {
                        let (id, _reason) = body.deserialize::<(u32, u32)>().ok()?;
                        Some(Heard::Closed(id))
                    }
                    _ => None,
                }
            }
            Type::MethodReturn => {
                let waiting = self.waiting.remove(&header.reply_serial()?)?;
                Some(match message.body().deserialize::<u32>() {
                    Ok(id) => waiting.shown(id),
                    Err(e) => waiting.failed(format!("the service's answer is wrong: {e}")),
                })
            }
            Type::Error => {
                let waiting = self.waiting.remove(&header.reply_serial()?)?;
                let name = header
                    .error_name()
                    .map_or_else(String::new, |e| e.to_string());
                let detail = message.body().deserialize::<String>().unwrap_or_default();
                Some(waiting.failed(format!("{name}: {detail}")))
            }
            _ => None,
        }
    }
}
