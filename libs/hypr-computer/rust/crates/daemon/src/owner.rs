//! The one task that owns the sessions. It moves each through its lifecycle
//! (`domain::lifecycle`, specs/SessionLifecycle.tla): connections and screen
//! tasks send it what happened, `step` decides, and it does the effects.
//!
//! A connection holds a [`Ticket`] that ends its session when dropped, so a
//! session ends however its connection ends: closed, broken, or a panic.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
// For the `Gate`, which opens its session lazily.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use adapters::profiles::{ProfileLock, ProfileStore};
use adapters::workflows::WorkflowStore;
use domain::control::{Command, Reply};
use domain::lifecycle::{Effect, Event, SessionState};
use domain::limits::{Action, Refusal as LimitRefusal};
use domain::notice::Notices;
use domain::profiles::{ProfileName, Profiles};
use domain::stop::{self, Stops};
use domain::takeover::TakeOvers;
use domain::view::{self, Views};
use domain::{EndReason, SessionId, Sessions};
use ports::{
    BoxFuture, Clock, Desktop, Heard, Notifications, Screen, ScreenProcess, Screens,
    TakeOverOutcome, UserDesktop, UserInput, Workflows,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tools::{Admit, Call, Recording, Refusal};
use tracing::info;

use crate::identity::Caller;
use crate::limits::LimitsFile;
use crate::log::{ActionLog, SessionLog};

mod notices;
mod pass;
mod profiles;
mod status;
mod stop_one;
mod stops;
mod take;
mod takeover;
mod views;

enum Msg {
    Connect(CancellationToken, oneshot::Sender<SessionId>),
    /// The agent made its first request: its name, and the project it is
    /// testing if it has said one (FORK PATCH: #8).
    Introduce(SessionId, String, Option<String>, Vouched),
    /// FORK PATCH: #8: what the agent is testing, learnt later.
    Project(SessionId, String),
    Disconnect(SessionId, EndReason),
    ToolCall(SessionId, bool, oneshot::Sender<Admission>),
    /// Explicitly release session `id`'s Workspace 10 live-view slot.
    ReleaseScreen(SessionId, oneshot::Sender<Result<(), String>>),
    /// The agent asked the user to take over its screen and waits for handback,
    /// decline, stop, or timeout.
    RequestTakeOver {
        id: SessionId,
        reason: String,
        timeout: Duration,
        reply: oneshot::Sender<Result<TakeOverOutcome, String>>,
    },
    /// A daemon-initiated `close_view` finished on the screen process.
    ViewReleased {
        id: SessionId,
        /// `Some(activity_gen)` for automatic idle handoff; `None` for explicit `release_screen`.
        idle_gen: Option<u64>,
    },
    /// An `open_url` of the session, naming a saved profile or none.
    Browse(
        SessionId,
        Option<ProfileName>,
        oneshot::Sender<profiles::Browse>,
    ),
    /// An event of a tool call in progress (`domain::stop`), and where its
    /// effects go.
    Input(
        stop::Event<SessionId>,
        oneshot::Sender<Vec<stop::Effect<SessionId>>>,
    ),
    /// The pass of a session's call (its number) went away before the call
    /// ended.
    Dropped(SessionId, u64),
    Screen(SessionId, News),
    /// What the notification service did.
    Heard(Heard),
    /// The service didn't answer a session's notice in time.
    NoticeTimeout(SessionId),
    /// The service didn't answer a takeover-request notice in time.
    TakeOverNoticeTimeout(SessionId, u64),
    /// A `hypr-computer` CLI control command.
    Control(Command, oneshot::Sender<Reply>),
    /// The user gave an input in a session's live view.
    User(SessionId, UserInput),
    Stop,
    /// Stopping, the owner has waited long enough for the notification
    /// service's answers.
    GiveUp,
}

/// How long a stopping daemon waits for the notification service to answer
/// for sessions that have ended, to replace their notices.
const NOTICE_GRACE: Duration = Duration::from_secs(2);

/// How long a stopping daemon waits for its last notifications to be sent.
const FLUSH_GRACE: Duration = Duration::from_secs(1);

/// The longest a stopping owner spends on the notices once its sessions are
/// gone: its caller's time for it must leave room for this.
pub const NOTICES_GRACE: Duration = NOTICE_GRACE.saturating_add(FLUSH_GRACE);

/// How long after session connect a first tool call waits for cold screen
/// startup before falling back to the "still starting" refusal (#259).
const STARTUP_GRACE: Duration = Duration::from_millis(1500);

/// FORK PATCH: #8: what the daemon itself knows about a session, for what its
/// notice may say.
#[derive(Clone, Copy, Debug, Default)]
struct Vouched {
    /// The agent runs in a folder the user named in `[agent_names]`.
    known: bool,
    /// The desktop tools may give the user's desktop input.
    desktop_input: bool,
}

/// Default idle duration before a shown session automatically hands its
/// Workspace 10 live-view slot over to a waiting agent (#254).
const DEFAULT_IDLE_RELEASE: Duration = Duration::from_secs(120);

/// Optional override (in milliseconds) for automatic idle live-view handoff.
const IDLE_RELEASE_ENV: &str = "HYPR_COMPUTER_IDLE_RELEASE_MS";

/// Optional override (in milliseconds) for `request_takeover` timeout (tests).
const TAKEOVER_TIMEOUT_ENV: &str = "HYPR_COMPUTER_TAKEOVER_TIMEOUT_MS";

fn idle_release_duration() -> Duration {
    std::env::var(IDLE_RELEASE_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_IDLE_RELEASE)
}

fn takeover_timeout_override() -> Option<Duration> {
    std::env::var(TAKEOVER_TIMEOUT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&ms| ms > 0)
        .map(Duration::from_millis)
}

/// The answer to a tool call: the screen to run it on, or why not.
type Admission = Result<Arc<dyn Screen>, Refusal>;

/// A tool call waiting for cold startup, its turn, or a take-over to end.
struct PendingCall {
    needs_view: bool,
    reply: oneshot::Sender<Admission>,
}

/// An active `request_takeover` waiting for user takeover/handback, decline,
/// stop, or timeout.
struct TakeOverRequest {
    req_id: u64,
    reason: String,
    deadline: Instant,
    reply: oneshot::Sender<Result<TakeOverOutcome, String>>,
}

/// What a screen task saw.
enum News {
    Started,
    Ready,
    Failed(String),
    Exited,
    TornDown,
    /// The live view opened, or why it didn't.
    View(Result<(), String>),
    /// Reopening a previously closed live view failed; keep it marked closed
    /// so the next tool call can try again.
    ViewReopenFailed,
}

/// What the owner keeps for each session.
struct Live {
    /// Cancelling it closes the agent's connection.
    connection: CancellationToken,
    /// Set from `Effect::SpawnScreen` on, unless the spawn failed.
    screen: Option<Arc<dyn ScreenProcess>>,
    /// Why the session is being torn down; set when the teardown starts.
    ending: Option<EndReason>,
    /// The agent's name, once it has made its first request ("" if it gave
    /// none then).
    name: Option<String>,
    /// FORK PATCH: #8: what it is testing, if known.
    project: Option<String>,
    /// FORK PATCH: #8
    vouched: Vouched,
    /// Why its live view failed to open, if it did.
    view_failed: Option<String>,
    /// The live view was closed by the user or disconnected by the desktop;
    /// reopen it silently on the next tool call (#253).
    view_closed: bool,
    /// Tool calls waiting for cold screen startup within the grace window (#259).
    starting_waiters: VecDeque<PendingCall>,
    /// Tool calls waiting for the one in progress, oldest first.
    waiting: VecDeque<PendingCall>,
    /// How many of its tool calls were let through: the last one's number.
    calls: u64,
    /// Its tool call that waits while the user has its screen.
    held: Option<PendingCall>,
    /// The user took its screen over since its last call was let through.
    taken_over: bool,
    /// Cancelled when the user stops its call in progress, so the call stops
    /// waiting for the screen at once.
    call_stopped: CancellationToken,
    /// When this session connected, for the cold-start grace window.
    connected_at: Instant,
    /// When this session last had agent activity, for idle live-view handoff.
    last_activity: Instant,
    /// Incremented whenever a screen-using tool call starts, to detect activity
    /// racing with an automatic idle view release.
    activity_gen: u64,
    /// A daemon-initiated `close_view` is currently in flight for this session.
    releasing_view: bool,
    /// Callers awaiting `release_screen` completion for this session.
    release_waiters: Vec<oneshot::Sender<Result<(), String>>>,
    /// Active `request_takeover` waiting for user action, stop, or timeout.
    takeover_request: Option<TakeOverRequest>,
}

/// A handle to the owner. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Owner {
    tx: mpsc::UnboundedSender<Msg>,
    /// The user's limits, which every session's calls go by.
    limits: Arc<LimitsFile>,
    /// The saved workflows, which every session's calls share.
    workflows: Option<Arc<WorkflowStore>>,
    /// FORK PATCH: #2: the user's real desktop, and whether `desktop_input`
    /// is on.
    user_desktop: Option<Arc<dyn UserDesktop>>,
    desktop_input: bool,
    /// FORK PATCH: #5
    screenshot_after_actions: bool,
}

impl Owner {
    /// Starts the owner. It runs until [`Owner::stop`] and then until every
    /// session is gone.
    pub fn spawn(
        clock: Arc<dyn Clock>,
        screens: Arc<dyn Screens>,
        desktop: Arc<dyn Desktop>,
        notifications: Arc<dyn Notifications>,
        limits: Arc<LimitsFile>,
        store: Option<ProfileStore>,
        workflows: Option<Arc<WorkflowStore>>,
    ) -> (Owner, JoinHandle<()>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let hearing = tokio::spawn(hear(notifications.clone(), tx.clone()));
        let state = State {
            sessions: Sessions::new(),
            clock,
            screens,
            limits: limits.clone(),
            desktop,
            tx: tx.clone(),
            stops: Stops::new(),
            stop_waiters: Vec::new(),
            takeovers: TakeOvers::new(),
            next_takeover_req: 0,
            notices: Notices::new(),
            labels: notices::Labels::new(),
            takeover_notices: Notices::new(),
            takeover_notice_info: BTreeMap::new(),
            takeover_timeout_override: takeover_timeout_override(),
            notifications: notifications.clone(),
            profiles: Profiles::new(),
            store,
            locks: BTreeMap::new(),
            views: Views::new(view::LIMIT),
            idle_release: idle_release_duration(),
        };
        let owner = tokio::spawn(async move {
            run(rx, state).await;
            hearing.abort();
            // "Done" for the sessions that just ended, before the daemon exits.
            let _ = tokio::time::timeout(FLUSH_GRACE, notifications.flush()).await;
        });
        (
            Owner {
                tx,
                limits,
                workflows,
                user_desktop: None,
                desktop_input: false,
                screenshot_after_actions: false,
            },
            owner,
        )
    }

    /// FORK PATCH: #2: gives every session's calls the user's real desktop.
    pub fn with_user_desktop(mut self, desktop: Option<Arc<dyn UserDesktop>>, input: bool) -> Self {
        self.user_desktop = desktop;
        self.desktop_input = input;
        self
    }

    /// FORK PATCH: #5: makes every session's actions end with a screenshot
    /// unless the call says otherwise.
    pub fn with_screenshot_after_actions(mut self, on: bool) -> Self {
        self.screenshot_after_actions = on;
        self
    }

    /// Opens a session for a new connection, which `connection` closes;
    /// `None` only if the owner has stopped.
    pub async fn open(&self, connection: CancellationToken) -> Option<Ticket> {
        let (reply, answer) = oneshot::channel();
        self.tx.send(Msg::Connect(connection, reply)).ok()?;
        let id = answer.await.ok()?;
        Some(Ticket {
            id,
            reason: EndReason::Disconnected,
            tx: self.tx.clone(),
        })
    }

    /// The gate of a new connection's tool calls. The session
    /// isn't opened here but by the connection's first tool call, so an agent
    /// that only connects, initialises and lists tools gets no screen, notice
    /// or live view.
    pub fn gate(&self, connection: CancellationToken, log: &Arc<ActionLog>) -> Gate {
        Gate {
            owner: self.clone(),
            connection,
            action_log: log.clone(),
            opening: tokio::sync::Mutex::new(()),
            closed: AtomicBool::new(false),
            ticket: Mutex::new(None),
            opened: OnceLock::new(),
            naming: Mutex::new(Naming::default()),
            caller: Caller::AsItSays,
            limits: self.limits.clone(),
            recording: Recording::new(),
            workflows: self.workflows.clone(),
            user_desktop: self.user_desktop.clone(),
            desktop_input: self.desktop_input,
            screenshot_after_actions: self.screenshot_after_actions,
        }
    }

    /// Runs a `hypr-computer` control command on the owner; `None` if stopped.
    pub async fn control(&self, command: Command) -> Option<Reply> {
        let (reply, answer) = oneshot::channel();
        self.tx.send(Msg::Control(command, reply)).ok()?;
        answer.await.ok()
    }

    /// No more sessions will open: the owner ends once the last one is gone.
    pub fn stop(&self) {
        let _ = self.tx.send(Msg::Stop);
    }
}

/// One open session. Dropping it ends the session. The
/// `Gate` opens it, with the first tool call, and keeps the limits and
/// workflows itself.
#[derive(Debug)]
pub struct Ticket {
    id: SessionId,
    reason: EndReason,
    tx: mpsc::UnboundedSender<Msg>,
}

impl Ticket {
    /// Ends the session, saying why.
    pub fn end(mut self, reason: EndReason) {
        self.reason = reason;
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let reason = std::mem::replace(&mut self.reason, EndReason::Disconnected);
        // Fails only if the owner is gone, and then there is nothing to end.
        let _ = self.tx.send(Msg::Disconnect(self.id, reason));
    }
}

/// The agent's name, from its first request, and whether the session it
/// opens has been told.
#[derive(Default)]
struct Naming {
    name: Option<String>,
    /// FORK PATCH: #8
    project: Option<String>,
    told: bool,
}

/// What a session has once its connection's first tool call has opened it.
struct Opened {
    id: SessionId,
    tx: mpsc::UnboundedSender<Msg>,
    log: SessionLog,
}

/// Lets one session's tool calls through, as its lifecycle and the user's
/// limits allow, and logs them. The session behind it starts
/// with the first call that needs a screen, not with the connection.
pub struct Gate {
    owner: Owner,
    connection: CancellationToken,
    action_log: Arc<ActionLog>,
    /// Held while the session opens, so that two first calls open one.
    opening: tokio::sync::Mutex<()>,
    /// The connection has ended: no session opens any more.
    closed: AtomicBool,
    /// Ends the session, once there is one.
    ticket: Mutex<Option<Ticket>>,
    opened: OnceLock<Opened>,
    /// The agent's name and whether its session has been told it; one lock
    /// for both, so that the name reaches the session whichever of the two
    /// comes second.
    naming: Mutex<Naming>,
    /// FORK PATCH: #8: who the connection is.
    caller: Caller,
    limits: Arc<LimitsFile>,
    /// The session's steps, in memory only: they go with the gate.
    recording: Recording,
    /// The daemon's saved workflows.
    workflows: Option<Arc<WorkflowStore>>,
    /// FORK PATCH: #2
    user_desktop: Option<Arc<dyn UserDesktop>>,
    desktop_input: bool,
    /// FORK PATCH: #5
    screenshot_after_actions: bool,
}

impl Gate {
    /// The agent made its first request, saying its name, or "" if it gave
    /// none. It is told to the session when the session opens.
    pub fn introduce(&self, name: String) {
        let mut naming = self.naming.lock().unwrap_or_else(PoisonError::into_inner);
        naming.name = Some(self.caller.name(&name));
        self.tell(&mut naming);
    }

    /// FORK PATCH: #8: names the connection's session after `caller`.
    pub fn called_by(mut self, caller: Caller) -> Self {
        self.caller = caller;
        self
    }

    /// FORK PATCH: #8: what the agent is testing. The first one known stays.
    pub fn testing(&self, project: String) {
        let mut naming = self.naming.lock().unwrap_or_else(PoisonError::into_inner);
        if naming.project.is_some() {
            return;
        }
        naming.project = Some(project.clone());
        if naming.told
            && let Some(opened) = self.opened.get()
        {
            let _ = opened.tx.send(Msg::Project(opened.id, project));
        }
    }


    /// Tells the session the agent's name, once there are both, and only once.
    fn tell(&self, naming: &mut Naming) {
        let (Some(opened), Some(name)) = (self.opened.get(), naming.name.as_ref()) else {
            return;
        };
        if !naming.told {
            naming.told = true;
            opened.log.named(name);
            let _ = opened.tx.send(Msg::Introduce(
                opened.id,
                name.clone(),
                naming.project.clone(),
                Vouched {
                    known: matches!(self.caller, Caller::Known(_)),
                    desktop_input: self.desktop_input,
                },
            ));
        }
    }

    /// The connection ends, for `reason`: its session, if it ever opened,
    /// ends with it.
    pub async fn end(&self, reason: EndReason) {
        let _opening = self.opening.lock().await;
        self.closed.store(true, Ordering::SeqCst);
        let ticket = self
            .ticket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(ticket) = ticket {
            ticket.end(reason);
        }
    }

    /// The session, opened by this call if it isn't yet.
    async fn session(&self) -> Result<&Opened, Refusal> {
        if let Some(opened) = self.opened.get() {
            return Ok(opened);
        }
        let _opening = self.opening.lock().await;
        if let Some(opened) = self.opened.get() {
            return Ok(opened);
        }
        let stopping = || refused("hypr-computer's daemon is stopping.");
        if self.closed.load(Ordering::SeqCst) || self.connection.is_cancelled() {
            return Err(stopping());
        }
        let ticket = self
            .owner
            .open(self.connection.clone())
            .await
            .ok_or_else(stopping)?;
        let opened = Opened {
            id: ticket.id,
            tx: ticket.tx.clone(),
            log: self.action_log.session(ticket.id),
        };
        *self.ticket.lock().unwrap_or_else(PoisonError::into_inner) = Some(ticket);
        let mut naming = self.naming.lock().unwrap_or_else(PoisonError::into_inner);
        let opened = self.opened.get_or_init(|| opened);
        self.tell(&mut naming);
        Ok(opened)
    }
}

impl Admit for Gate {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        Box::pin(async move { self.admit_call().await.map_err(|refused| refused.why) })
    }

    // Opens the session on the first call; its screen's start is waited for in `State::tool_call`.
    fn admit_call(&self) -> BoxFuture<'_, Admission> {
        self.admit_call_for(true)
    }

    fn admit_call_for(&self, needs_view: bool) -> BoxFuture<'_, Admission> {
        Box::pin(async move {
            let stopping = || refused("hypr-computer's daemon is stopping.");
            let opened = self.session().await?;
            let (reply, answer) = oneshot::channel();
            opened
                .tx
                .send(Msg::ToolCall(opened.id, needs_view, reply))
                .map_err(|_| stopping())?;
            answer.await.map_err(|_| stopping())?
        })
    }

    fn has_session(&self) -> bool {
        self.opened.get().is_some()
    }

    fn release_screen(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let Some(opened) = self.opened.get() else {
                return Ok(());
            };
            let (reply, answer) = oneshot::channel();
            let stopping = || "hypr-computer's daemon is stopping.".to_owned();
            opened
                .tx
                .send(Msg::ReleaseScreen(opened.id, reply))
                .map_err(|_| stopping())?;
            answer.await.map_err(|_| stopping())?
        })
    }

    fn request_takeover(
        &self,
        reason: String,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<TakeOverOutcome, String>> {
        Box::pin(async move {
            let stopping = || "hypr-computer's daemon is stopping.".to_owned();
            let Some(opened) = self.opened.get() else {
                return Err(stopping());
            };
            let (reply, answer) = oneshot::channel();
            opened
                .tx
                .send(Msg::RequestTakeOver {
                    id: opened.id,
                    reason,
                    timeout,
                    reply,
                })
                .map_err(|_| stopping())?;
            answer.await.map_err(|_| stopping())?
        })
    }

    // A call that never reached a session isn't logged.
    fn log(&self, call: &Call<'_>) {
        // A call that never reached a session did nothing on a screen.
        if let Some(opened) = self.opened.get() {
            opened.log.record(call);
        }
    }

    fn allows(&self, action: Action<'_>) -> Result<(), LimitRefusal> {
        self.limits.check(action)
    }

    fn recording(&self) -> Option<&Recording> {
        Some(&self.recording)
    }

    fn workflows(&self) -> Option<&dyn Workflows> {
        self.workflows
            .as_deref()
            .map(|store| store as &dyn Workflows)
    }

    // FORK PATCH: #2
    fn user_desktop(&self) -> Option<&dyn UserDesktop> {
        self.user_desktop.as_deref()
    }

    fn desktop_input(&self) -> bool {
        self.desktop_input
    }

    // FORK PATCH: #5
    fn screenshot_after_actions(&self) -> bool {
        self.screenshot_after_actions
    }
}

struct State {
    sessions: Sessions<Live>,
    clock: Arc<dyn Clock>,
    screens: Arc<dyn Screens>,
    limits: Arc<LimitsFile>,
    desktop: Arc<dyn Desktop>,
    /// For the screen tasks to report back on.
    tx: mpsc::UnboundedSender<Msg>,
    /// Which sessions are stopped, and their calls in progress.
    stops: Stops<SessionId>,
    /// `hypr-computer stop`s waiting for inputs in progress to be released.
    stop_waiters: Vec<stops::Waiter>,
    /// Which screen the user has taken over, and the calls that wait for it.
    takeovers: TakeOvers<SessionId>,
    /// Monotonic id for takeover-request notifications so keys are never reused.
    next_takeover_req: u64,
    /// Each session's notice.
    notices: Notices<SessionId, u32>,
    labels: notices::Labels,
    /// Takeover-request notifications ("Agent needs your help: ...").
    takeover_notices: Notices<(SessionId, u64), u32>,
    takeover_notice_info: BTreeMap<(SessionId, u64), notices::TakeOverNoticeInfo>,
    /// Optional timeout override for `request_takeover` (tests).
    takeover_timeout_override: Option<Duration>,
    notifications: Arc<dyn Notifications>,
    /// Which session's browser runs on which saved profile.
    profiles: Profiles<SessionId>,
    /// The saved profiles on disk; `None` without a home to keep them in.
    store: Option<ProfileStore>,
    /// The lock of each session's saved profile, from when it takes it until
    /// its teardown is done.
    locks: BTreeMap<SessionId, ProfileLock>,
    /// Which sessions' live views are shown, and which wait for a slot.
    views: Views<SessionId>,
    /// How long a shown session may sit idle while another agent waits before
    /// automatically handing off its Workspace 10 live-view slot.
    idle_release: Duration,
}

/// Passes on what the notification service does, in order.
async fn hear(notifications: Arc<dyn Notifications>, tx: mpsc::UnboundedSender<Msg>) {
    loop {
        let heard = notifications.heard().await;
        if tx.send(Msg::Heard(heard)).is_err() {
            return;
        }
    }
}

async fn run(mut rx: mpsc::UnboundedReceiver<Msg>, mut state: State) {
    let mut stopping = false;
    let mut giving_up = false;
    loop {
        let msg = match state.next_timer() {
            Some(wait) => tokio::select! {
                biased;
                msg = rx.recv() => msg,
                () = tokio::time::sleep(wait) => {
                    state.on_timer();
                    continue;
                }
            },
            None => rx.recv().await,
        };
        let Some(msg) = msg else { break };
        match msg {
            Msg::Connect(connection, reply) => state.connect(connection, reply),
            Msg::Introduce(id, name, project, vouched) => {
                if let Some(live) = state.sessions.data_mut(id) {
                    live.project = project;
                    live.vouched = vouched;
                }
                state.introduce(id, name);
                state.notice_connect(id);
            }
            Msg::Project(id, project) => {
                if let Some(live) = state.sessions.data_mut(id) {
                    live.project = Some(project);
                }
                state.notice_project(id);
            }
            Msg::Disconnect(id, reason) => state.event(id, Event::Disconnect, Some(reason)),
            Msg::ToolCall(id, needs_view, reply) => state.tool_call(id, needs_view, reply),
            Msg::ReleaseScreen(id, reply) => state.release_view(id, Some(reply)),
            Msg::RequestTakeOver {
                id,
                reason,
                timeout,
                reply,
            } => state.request_takeover(id, reason, timeout, reply),
            Msg::ViewReleased { id, idle_gen } => state.finish_release_view(id, idle_gen),
            Msg::Browse(id, profile, reply) => {
                let _ = reply.send(state.browse(id, profile));
            }
            Msg::Input(event, reply) => {
                let _ = reply.send(state.input(event));
            }
            Msg::Dropped(id, call) => state.dropped(id, call),
            Msg::Screen(id, news) => state.news(id, news),
            Msg::Heard(heard) => state.heard(heard),
            Msg::NoticeTimeout(id) => state.notice_timeout(id),
            Msg::TakeOverNoticeTimeout(id, req_id) => state.takeover_notice_timeout(id, req_id),
            Msg::Control(cmd, reply) => match cmd {
                Command::Watch => state.watch(reply),
                Command::Stop => state.stop_all(reply),
                Command::Resume => state.resume_all(reply),
                Command::Status => {
                    let _ = reply.send(state.status());
                }
                Command::StopOne(agent) => state.stop_one(&agent, reply),
                Command::ResumeOne(agent) => state.resume_one(&agent, reply),
                Command::Give => state.give(reply),
                Command::Take(agent) => state.take(&agent, reply),
                Command::Log(_) => {}
            },
            Msg::User(id, input) => state.user_input(id, input),
            Msg::Stop => stopping = true,
            Msg::GiveUp => return,
        }
        if stopping && state.sessions.open_count() == 0 {
            if !state.notices_pending() {
                return;
            }
            if !giving_up {
                giving_up = true;
                let tx = state.tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(NOTICE_GRACE).await;
                    let _ = tx.send(Msg::GiveUp);
                });
            }
        }
    }
}

impl State {
    fn connect(&mut self, connection: CancellationToken, reply: oneshot::Sender<SessionId>) {
        let now = self.clock.now();
        let live = Live {
            connection,
            screen: None,
            ending: None,
            name: None,
            project: None,
            vouched: Vouched::default(),
            view_failed: None,
            view_closed: false,
            starting_waiters: VecDeque::new(),
            waiting: VecDeque::new(),
            calls: 0,
            held: None,
            taken_over: false,
            call_stopped: CancellationToken::new(),
            connected_at: now,
            last_activity: now,
            activity_gen: 0,
            releasing_view: false,
            release_waiters: Vec::new(),
            takeover_request: None,
        };
        let (id, effect) = self.sessions.connect(now, live);
        info!("{id} started; {} open", self.sessions.open_count());
        self.stop_connect(id);
        self.takeover_connect(id);
        self.profile_connect(id);
        self.step_view(view::Event::Connect(id));
        let left = reply.send(id).is_err();
        self.act(id, effect);
        if left {
            // The connection went away while waiting: end it at once.
            self.event(id, Event::Disconnect, Some(EndReason::Disconnected));
        }
    }

    /// The screen a tool call of session `id` may use, as its lifecycle
    /// allows, or why not. When `needs_view` is `true`, updates activity and
    /// silently ensures the session has (or is queued for) a live view.
    fn serve(
        &mut self,
        id: SessionId,
        needs_view: bool,
    ) -> Result<Arc<dyn ScreenProcess>, Refusal> {
        let state = self.sessions.state(id);
        let effect = self
            .sessions
            .step(id, Event::ToolCall, self.clock.now())
            .and_then(|stepped| stepped.effect);
        let screen = self
            .sessions
            .data_mut(id)
            .and_then(|live| live.screen.clone());
        match (effect, screen) {
            (Some(Effect::ServeToolCall), Some(screen)) => {
                if needs_view {
                    if let Some(live) = self.sessions.data_mut(id) {
                        live.last_activity = self.clock.now();
                        live.activity_gen = live.activity_gen.wrapping_add(1);
                    }
                    self.ensure_view(id);
                }
                Ok(screen)
            }
            _ => Err(refusal(state)),
        }
    }

    /// How long until the next startup grace deadline or idle live-view handoff,
    /// or `None` when no timer wakeup is needed.
    fn next_timer(&self) -> Option<Duration> {
        let now = self.clock.now();
        let mut soonest: Option<Duration> = None;
        let mut consider = |wait: Duration| {
            soonest = Some(match soonest {
                Some(cur) => cur.min(wait),
                None => wait,
            });
        };
        for (id, live) in self.sessions.iter() {
            if !live.starting_waiters.is_empty() {
                let deadline = live.connected_at + STARTUP_GRACE;
                consider(deadline.saturating_duration_since(now));
            }
            if let Some(req) = &live.takeover_request
                && self.takeovers.request(id) == Some(domain::takeover::Request::Pending)
            {
                consider(req.deadline.saturating_duration_since(now));
            }
        }
        if let Some(wait) = self.next_idle_release(now) {
            consider(wait);
        }
        soonest
    }

    fn on_timer(&mut self) {
        self.expire_starting_waiters();
        self.expire_takeover_requests();
        self.release_idle_views();
    }

    fn wake_starting_waiters(&mut self, id: SessionId) {
        let now = self.clock.now();
        let Some(live) = self.sessions.data_mut(id) else {
            return;
        };
        if live.starting_waiters.is_empty() {
            return;
        }
        let waiters = std::mem::take(&mut live.starting_waiters);
        let any_needs_view = waiters.iter().any(|call| call.needs_view);
        live.waiting.extend(waiters);
        if any_needs_view {
            live.last_activity = now;
            live.activity_gen = live.activity_gen.wrapping_add(1);
        }
        self.admit_waiting();
    }

    fn expire_starting_waiters(&mut self) {
        let now = self.clock.now();
        let expired: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, live)| {
                !live.starting_waiters.is_empty() && now >= live.connected_at + STARTUP_GRACE
            })
            .map(|(id, _)| id)
            .collect();
        for id in expired {
            let state = self.sessions.state(id);
            if let Some(live) = self.sessions.data_mut(id) {
                for call in live.starting_waiters.drain(..) {
                    let _ = call.reply.send(Err(refusal(state)));
                }
            }
        }
    }

    fn news(&mut self, id: SessionId, news: News) {
        match news {
            News::Started => self.event(id, Event::ScreenStarted, None),
            News::Ready => {
                let first = self.sessions.state(id) == Some(SessionState::Verifying);
                if first {
                    info!("{id}: screen ready");
                }
                self.event(id, Event::ScreenReady, None);
                if first {
                    self.watch_user(id);
                }
                self.step_view(view::Event::Ready(id));
                self.wake_starting_waiters(id);
            }
            News::Failed(why) => {
                self.event(id, Event::ScreenFailed, Some(EndReason::ScreenFailed(why)))
            }
            News::Exited => self.event(id, Event::ScreenCrashed, Some(EndReason::ScreenExited)),
            News::TornDown => self.event(id, Event::TeardownDone, None),
            News::View(opened) => self.view_opened(id, opened),
            News::ViewReopenFailed => {
                if let Some(live) = self.sessions.data_mut(id) {
                    live.view_closed = true;
                }
            }
        }
    }

    /// Steps session `id` with `event` and does what that says. `why` is why
    /// the session ends, if this event starts its teardown.
    fn event(&mut self, id: SessionId, event: Event, why: Option<EndReason>) {
        // An event for a session that is gone is ignored.
        let Some(stepped) = self.sessions.step(id, event, self.clock.now()) else {
            return;
        };
        if let Some(gone) = stepped.gone {
            // Effect::CloseConnection: harmless if the agent already disconnected.
            gone.data.connection.cancel();
            let reason = gone.data.ending.unwrap_or(EndReason::Disconnected);
            for call in gone
                .data
                .waiting
                .into_iter()
                .chain(gone.data.held)
                .chain(gone.data.starting_waiters)
            {
                let _ = call.reply.send(Err(refusal(None)));
            }
            info!(
                "{id} ended ({reason}) after {:.2}s; {} open",
                gone.lasted.as_secs_f64(),
                self.sessions.open_count()
            );
            if let Some(req) = gone.data.takeover_request {
                self.takeover_notice_end(id, req.req_id, "Takeover ended");
            }
            self.stop_disconnect(id);
            self.takeover_disconnect(id);
            self.notice_disconnect(id);
            self.profile_torn_down(id);
            // The views ignore `Gone` for a session that isn't ending; this
            // `Ending` is a no-op for one that already is.
            self.step_view(view::Event::Ending(id));
            self.step_view(view::Event::Gone(id));
            return;
        }
        if stepped.effect == Some(Effect::Teardown) {
            self.profile_ending(id);
            self.step_view(view::Event::Ending(id));
            if let Some(live) = self.sessions.data_mut(id) {
                live.ending = why;
                for call in live.starting_waiters.drain(..) {
                    let _ = call.reply.send(Err(refusal(None)));
                }
            }
        }
        self.act(id, stepped.effect);
    }

    fn act(&mut self, id: SessionId, effect: Option<Effect>) {
        let screen = self
            .sessions
            .data_mut(id)
            .and_then(|live| live.screen.clone());
        match (effect, screen) {
            (Some(Effect::SpawnScreen), _) => match self.screens.spawn(id) {
                Ok(screen) => {
                    info!("{id}: starting its screen (pid {})", screen.pid());
                    if let Some(live) = self.sessions.data_mut(id) {
                        live.screen = Some(screen.clone());
                    }
                    let started = screen.clone();
                    self.report(id, async move {
                        match started.started().await {
                            Ok(()) => News::Started,
                            Err(e) => News::Failed(e.to_string()),
                        }
                    });
                    self.report(id, async move {
                        screen.exited().await;
                        News::Exited
                    });
                }
                Err(e) => self.event(
                    id,
                    Event::ScreenFailed,
                    Some(EndReason::ScreenFailed(e.to_string())),
                ),
            },
            (Some(Effect::VerifyScreen), Some(screen)) => self.report(id, async move {
                match screen.verify().await {
                    Ok(()) => News::Ready,
                    Err(e) => News::Failed(e.to_string()),
                }
            }),
            (Some(Effect::VerifyScreen), None) => self.event(
                id,
                Event::ScreenFailed,
                Some(EndReason::ScreenFailed("it has no process".to_owned())),
            ),
            (Some(Effect::Teardown), screen) => {
                if let Some(why) = self
                    .sessions
                    .data_mut(id)
                    .and_then(|live| live.ending.as_ref())
                {
                    info!("{id}: tearing down: {why}");
                }
                self.report(id, async move {
                    if let Some(screen) = screen {
                        screen.teardown().await;
                    }
                    News::TornDown
                });
            }
            // Tool calls are answered in `tool_call`, and the connection is
            // closed when the session is gone, in `event`.
            _ => {}
        }
    }

    fn screen(&mut self, id: SessionId) -> Option<Arc<dyn ScreenProcess>> {
        self.sessions
            .data_mut(id)
            .and_then(|live| live.screen.clone())
    }

    /// Runs `task` and sends the owner what it saw. If the owner has
    /// stopped, every session is gone and the news no longer matters.
    fn report(&self, id: SessionId, task: impl Future<Output = News> + Send + 'static) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(Msg::Screen(id, task.await));
        });
    }
}

/// Why a tool call isn't served, for the agent.
fn refusal(state: Option<SessionState>) -> Refusal {
    refused(match state {
        Some(SessionState::Starting | SessionState::Verifying) => {
            "Your screen is still starting. Call the tool again in a moment."
        }
        _ => {
            "Your session is ending and its screen is gone. Restart the hypr-computer MCP \
             server to get a new one."
        }
    })
}

/// A refusal that isn't the user's stop.
fn refused(why: &str) -> Refusal {
    Refusal {
        why: why.to_owned(),
        stopped: false,
    }
}
