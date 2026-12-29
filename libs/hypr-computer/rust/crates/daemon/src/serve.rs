//! Accepting connections and running one MCP session on each, until SIGTERM
//! or SIGINT.

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use adapters::profiles::ProfileStore;
use adapters::workflows::WorkflowStore;
use domain::EndReason;
use ports::{Clock, Desktop, Notifications, Screens, UserDesktop};
use rmcp::ServiceExt;
use rmcp::service::QuitReason;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tools::Registry;
use tracing::{info, warn};

use crate::control;
use crate::identity::{AgentNames, Caller};
use crate::limits::LimitsFile;
use crate::listen::Listening;
use crate::log::ActionLog;
use crate::mcp::{Catalog, SessionServer};
use crate::owner::{NOTICES_GRACE, Owner};

/// How long sessions get to wind down once the daemon is told to stop.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// How long a stopping daemon lets each session send the answers it has
/// ready before it drops the connection, so an agent that stopped reading
/// can't hold the daemon up.
const ANSWER_GRACE: Duration = Duration::from_millis(250);

/// What the daemon is wired to: its clock, its adapters for the world, the
/// action log, the user's limits and the socket of the browser's proxy.
pub struct Wiring {
    pub clock: Arc<dyn Clock>,
    pub screens: Arc<dyn Screens>,
    pub desktop: Arc<dyn Desktop>,
    pub log: Arc<ActionLog>,
    pub notifications: Arc<dyn Notifications>,
    pub limits: Arc<LimitsFile>,
    pub proxy: crate::proxy::Listener,
    /// The saved browser profiles; `None` without a home to keep them in.
    pub profiles: Option<ProfileStore>,
    /// The saved workflows, one store for every session; `None` without a
    /// home to keep them in.
    pub workflows: Option<Arc<WorkflowStore>>,
    /// FORK PATCH: #2: the user's real desktop; `None` where it can't be
    /// reached.
    pub user_desktop: Option<Arc<dyn UserDesktop>>,
    /// FORK PATCH: #2: whether the settings turn `desktop_input` on.
    pub desktop_input: bool,
    /// FORK PATCH: #5: whether actions end with a screenshot unless told not to.
    pub screenshot_after_actions: bool,
    /// FORK PATCH: #8: the user's names for their agents, if they gave any.
    pub agent_names: Option<Arc<AgentNames>>,
}

/// Runs until `stop` is cancelled, which `watch_signals` does on SIGTERM or
/// SIGINT.
pub async fn run(
    listening: Listening,
    stop: CancellationToken,
    wiring: Wiring,
) -> Result<(), String> {
    let Wiring {
        clock,
        screens,
        desktop,
        log,
        notifications,
        limits,
        proxy,
        profiles,
        workflows,
        user_desktop,
        desktop_input,
        screenshot_after_actions,
        agent_names,
    } = wiring;
    let Listening {
        listener,
        owned_path,
        control,
        control_path,
        ..
    } = listening;
    let listener = into_tokio(listener)?;
    let control = into_tokio(control)?;
    let proxy = crate::proxy::start(proxy, limits.clone())?;

    let (owner, owner_task) = Owner::spawn(
        clock,
        screens,
        desktop,
        notifications,
        limits,
        profiles,
        workflows,
    );
    // FORK PATCH: #2
    let owner = owner.with_user_desktop(user_desktop, desktop_input);
    // FORK PATCH: #5
    let owner = owner.with_screenshot_after_actions(screenshot_after_actions);
    let catalog = Arc::new(Catalog::new(Registry::builtin()));
    let sessions = TaskTracker::new();
    // Socket-activated daemons (owned_path is None) can exit cleanly after
    // their last session ends if an update replaced the binary on disk: the
    // next connection starts the updated daemon via systemd.
    let exe_watch = owned_path
        .is_none()
        .then(|| ExeWatch::current(stop.clone()))
        .flatten();
    let commands = tokio::spawn(control::serve(control, owner.clone(), log.clone()));

    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let sweeping = log.clone();
                    tokio::task::spawn_blocking(move || sweeping.sweep());
                    let exe_guard = exe_watch.as_ref().map(ExeWatch::enter);
                    // FORK PATCH: #8: looked up while the peer is surely there.
                    let caller = agent_names.as_ref().map_or(Caller::AsItSays, |names| {
                        names.caller(stream.peer_cred().ok().and_then(|peer| peer.pid()))
                    });
                    sessions.spawn(session(
                        stream,
                        caller,
                        owner.clone(),
                        catalog.clone(),
                        log.clone(),
                        stop.child_token(),
                        exe_guard,
                    ));
                }
                Err(e) => {
                    // Usually out of file descriptors; don't spin.
                    warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
        }
    }

    info!("stopping");
    drop(listener);
    commands.abort();
    proxy.abort();
    for path in owned_path.iter().chain([&control_path]) {
        if let Err(e) = std::fs::remove_file(path) {
            warn!("can't remove {}: {e}", path.display());
        }
    }
    sessions.close();
    if tokio::time::timeout(STOP_GRACE, sessions.wait())
        .await
        .is_err()
    {
        warn!(
            "sessions still running after {}s; stopping anyway",
            STOP_GRACE.as_secs()
        );
    }
    // The owner ends once every session's screen is torn down.
    owner.stop();
    drop(owner);
    // The owner tears the screens down, then replaces the notices.
    let grace = STOP_GRACE.saturating_add(NOTICES_GRACE);
    if tokio::time::timeout(grace, owner_task).await.is_err() {
        warn!(
            "screens or notices still being torn down after {}s; stopping anyway",
            grace.as_secs()
        );
    }
    info!("stopped");
    Ok(())
}

fn into_tokio(
    listener: std::os::unix::net::UnixListener,
) -> Result<tokio::net::UnixListener, String> {
    listener
        .set_nonblocking(true)
        .and_then(|()| tokio::net::UnixListener::from_std(listener))
        .map_err(|e| format!("can't use the socket: {e}"))
}

/// Starts handling SIGTERM and SIGINT, which cancel the returned token. It
/// must run inside a tokio runtime, and before the daemon makes its socket
/// or says it listens: a signal sent any earlier than this would kill it
/// with the default action, leaving the socket behind and a non-zero exit.
/// A signal that comes after is held until the daemon starts serving.
pub fn watch_signals() -> Result<CancellationToken, String> {
    let stop = CancellationToken::new();
    let mut term =
        signal(SignalKind::terminate()).map_err(|e| format!("can't watch SIGTERM: {e}"))?;
    let mut int =
        signal(SignalKind::interrupt()).map_err(|e| format!("can't watch SIGINT: {e}"))?;
    let cancel = stop.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = term.recv() => info!("got SIGTERM"),
            _ = int.recv() => info!("got SIGINT"),
        }
        cancel.cancel();
    });
    Ok(stop)
}

/// One agent connection: its session ends when it closes, and the session
/// closes it when it ends first.
async fn session(
    stream: UnixStream,
    caller: Caller,
    owner: Owner,
    catalog: Arc<Catalog>,
    log: Arc<ActionLog>,
    stop: CancellationToken,
    _exe_guard: Option<ExeGuard>,
) {
    let connection = stop.child_token();
    // The session opens with the first tool call, not here. (FORK PATCH: #8 caller)
    let gate = Arc::new(owner.gate(connection.clone(), &log).called_by(caller));
    let ended = CancellationToken::new();
    let server = SessionServer::new(gate.clone(), catalog, ended.clone());
    let hung_up = CancellationToken::new();
    let stream = Hangup {
        stream,
        hung_up: hung_up.clone(),
    };
    let served = async {
        match server.serve_with_ct(stream, connection).await {
            Ok(running) => match running.waiting().await {
                Ok(QuitReason::Closed) => EndReason::Disconnected,
                // Otherwise the session ended first and closed it: the reason is moot.
                Ok(QuitReason::Cancelled) if stop.is_cancelled() => EndReason::DaemonStopping,
                Ok(other) => EndReason::Failed(format!("{other:?}")),
                Err(e) => EndReason::Failed(e.to_string()),
            },
            Err(_) if stop.is_cancelled() => EndReason::DaemonStopping,
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => {
                EndReason::Disconnected
            }
            Err(e) => EndReason::Failed(e.to_string()),
        }
    };
    let cut_off = async {
        stop.cancelled().await;
        tokio::time::sleep(ANSWER_GRACE).await;
    };
    // Stopping, a session still writing answers its agent doesn't read ends
    // anyway, its connection with it.
    let reason = tokio::select! {
        reason = served => reason,
        () = cut_off => EndReason::DaemonStopping,
        // The agent has gone, so no answer can reach it: the session ends
        // now, not once rmcp has waited for the calls still running.
        () = hung_up.cancelled() => EndReason::Disconnected,
    };
    // Its requests still queued or running stop with it.
    ended.cancel();
    gate.end(reason).await;
}

/// Identity of the daemon binary as it was when started.
struct ExeWatch {
    path: PathBuf,
    dev: u64,
    ino: u64,
    active: AtomicUsize,
    stop: CancellationToken,
}

impl ExeWatch {
    fn current(stop: CancellationToken) -> Option<Arc<Self>> {
        let path = std::env::current_exe().ok()?;
        let meta = std::fs::metadata(&path).ok()?;
        Some(Arc::new(Self {
            path,
            dev: meta.dev(),
            ino: meta.ino(),
            active: AtomicUsize::new(0),
            stop,
        }))
    }

    fn replaced(&self) -> bool {
        std::fs::metadata(&self.path)
            .is_ok_and(|meta| (meta.dev(), meta.ino()) != (self.dev, self.ino))
    }

    fn enter(self: &Arc<Self>) -> ExeGuard {
        self.active.fetch_add(1, Ordering::AcqRel);
        ExeGuard(Arc::clone(self))
    }
}

struct ExeGuard(Arc<ExeWatch>);

impl Drop for ExeGuard {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1
            && !self.0.stop.is_cancelled()
            && self.0.replaced()
        {
            info!(
                "daemon binary replaced on disk; exiting after last session so the next connection starts it"
            );
            self.0.stop.cancel();
        }
    }
}

/// An agent's connection, which cancels `hung_up` once the agent has closed
/// it or it broke: the shim exits as soon as its agent goes.
struct Hangup {
    stream: UnixStream,
    hung_up: CancellationToken,
}

impl AsyncRead for Hangup {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.stream).poll_read(cx, buf);
        match &read {
            Poll::Ready(Ok(())) if buf.filled().len() == before && buf.remaining() > 0 => {
                self.hung_up.cancel();
            }
            Poll::Ready(Err(_)) => self.hung_up.cancel(),
            _ => {}
        }
        read
    }
}

impl AsyncWrite for Hangup {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
