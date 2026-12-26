//! The notice that tells the user an agent is at work (`domain::notice`,
//! specs/Notice.tla): one desktop notification per session, once its agent
//! has said its name, naming it as its live view does. OK on it lets the
//! agent go on; Stop stops that agent, as `hypr-computer stop <agent>` does.
//! When the session ends, a short-lived "done" takes its place: closing it
//! wouldn't do, as Omarchy's shell keeps a notification its sender closed on
//! screen.

use std::collections::BTreeMap;
use std::time::Duration;

use domain::SessionId;
use domain::notice::{Answer, Effect, Event, Notice};
use domain::stop;
use domain::view::{agent_name, title};
use ports::{Heard, Notification};
use tracing::{info, warn};

use super::{Msg, State, Vouched};

/// How long the notification service has to show a notice before the host
/// desktop shows its own. The service may still answer after.
const ANSWER_TIME: Duration = Duration::from_secs(3);

/// How long "done" stays on screen.
const DONE_MS: u32 = 4000;

/// The agents of the sessions `Notices` still knows, as their notices name
/// them: a session's name is still needed once it has gone.
pub(super) type Labels = BTreeMap<SessionId, Label>;

/// A session as its notices name it.
#[derive(Default)]
pub(super) struct Label {
    /// "alpha (session 1)", as everywhere else.
    identity: String,
    /// FORK PATCH: #8: "alpha is testing openbot (session 1)".
    summary: String,
    /// FORK PATCH: #8
    project: Option<String>,
    /// FORK PATCH: #8
    vouched: Vouched,
    /// FORK PATCH: #8: the notice asked for doesn't name the project yet.
    stale: bool,
}

impl Label {
    fn new(name: &str, id: SessionId, project: Option<String>, vouched: Vouched) -> Self {
        let testing = project
            .as_deref()
            .map_or_else(String::new, |p| format!(" {p}"));
        Self {
            identity: title(name, id),
            summary: format!(
                "{} is testing{testing} (session {})",
                agent_name(name),
                id.get()
            ),
            project,
            vouched,
            stale: false,
        }
    }
}

impl State {
    /// Session `id`'s agent has said its name: its notice is asked for.
    pub(super) fn notice_connect(&mut self, id: SessionId) {
        let Some(name) = self
            .sessions
            .data_mut(id)
            .and_then(|live| live.name.clone())
        else {
            return;
        };
        let (project, vouched) = self
            .sessions
            .data_mut(id)
            .map(|live| (live.project.clone(), live.vouched))
            .unwrap_or_default();
        self.labels
            .entry(id)
            .or_insert_with(|| Label::new(&name, id, project, vouched));
        self.notice_step(Event::Connect(id));
    }

    /// FORK PATCH: #8: what session `id`'s agent is testing is now known: its
    /// notice says so, in place. One the user has answered stays gone.
    pub(super) fn notice_project(&mut self, id: SessionId) {
        let Some((name, Some(project), vouched)) = self
            .sessions
            .data_mut(id)
            .and_then(|live| Some((live.name.clone()?, live.project.clone(), live.vouched)))
        else {
            return;
        };
        let Some(label) = self.labels.get_mut(&id) else {
            return;
        };
        *label = Label::new(&name, id, Some(project), vouched);
        label.stale = true;
        self.refresh_notice(id);
    }

    /// FORK PATCH: #8: replaces a notice on screen that is out of date.
    fn refresh_notice(&mut self, id: SessionId) {
        let Some(Notice::Shown(note)) = self.notices.get(id) else {
            return;
        };
        if let Some(label) = self.labels.get_mut(&id)
            && label.stale
        {
            label.stale = false;
            let mut update = notice(label);
            update.replaces = Some(note);
            self.notifications.send(update);
        }
    }

    /// Session `id` is gone: its notice gives way to "done".
    pub(super) fn notice_disconnect(&mut self, id: SessionId) {
        self.notice_step(Event::Disconnect(id));
    }

    /// What the notification service did.
    pub(super) fn heard(&mut self, heard: Heard) {
        let event = match heard {
            Heard::Shown(id, note) => {
                info!("{id}: notice shown");
                Event::Shown(id, note)
            }
            Heard::Failed(id, why) => {
                warn!("{id}: no notice: {why}");
                Event::Failed(id)
            }
            Heard::Action(note, key) => match key.as_str() {
                "ok" => Event::Answer(note, Answer::Ok),
                "stop" => Event::Answer(note, Answer::Stop),
                _ => return,
            },
            Heard::Closed(note) => Event::Answer(note, Answer::Closed),
            Heard::Gone => {
                // Its notices went with it, and a new one reuses their ids:
                // they must never be taken for its own.
                warn!("the notification service went away, and the agents' notices with it");
                let shown: Vec<u32> = self
                    .labels
                    .keys()
                    .filter_map(|&id| match self.notices.get(id) {
                        Some(Notice::Shown(note)) => Some(note),
                        _ => None,
                    })
                    .collect();
                for note in shown {
                    self.notice_step(Event::Answer(note, Answer::Closed));
                }
                return;
            }
        };
        let shown = match event {
            Event::Shown(id, _) => Some(id),
            _ => None,
        };
        self.notice_step(event);
        if let Some(id) = shown {
            self.refresh_notice(id);
        }
    }

    /// The notification service didn't answer session `id`'s notice in time.
    pub(super) fn notice_timeout(&mut self, id: SessionId) {
        self.notice_step(Event::Timeout(id));
    }

    /// Whether a notice waits for the service's answer although its session
    /// has ended: it must be replaced when the answer comes.
    pub(super) fn notices_pending(&self) -> bool {
        self.labels
            .keys()
            .any(|&id| self.notices.get(id) == Some(Notice::Ending))
    }

    fn notice_step(&mut self, event: Event<SessionId, u32>) {
        for effect in self.notices.step(event) {
            match effect {
                Effect::Show(id) => {
                    let notice = notice(self.label(id));
                    self.notifications.show(id, notice);
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(ANSWER_TIME).await;
                        let _ = tx.send(Msg::NoticeTimeout(id));
                    });
                }
                Effect::Done(id, note) => {
                    info!("{id}: notice replaced by \"done\"");
                    let done = done(self.label(id), note);
                    self.notifications.send(done);
                }
                Effect::Stop(id) => {
                    // As `hypr-computer stop <agent>` does.
                    info!("Stopped {} from its notice.", self.identity(id));
                    self.stops.step(stop::Event::Stop(id));
                    self.release_stopped_buttons(&[id]);
                    self.after_stop_step();
                }
                Effect::Host(id) => {
                    let (desktop, message) =
                        (self.desktop.clone(), host_notice(self.label(id), id));
                    tokio::spawn(async move {
                        match desktop.notify(message).await {
                            Ok(()) => info!("{id}: the desktop showed its notice"),
                            Err(e) => warn!(
                                "{id}: the user isn't told: the notification service didn't show \
                                 the notice, and the desktop can't show its own: {e}"
                            ),
                        }
                    });
                }
            }
        }
        let notices = &self.notices;
        self.labels.retain(|&id, _| notices.get(id).is_some());
    }

    fn label(&mut self, id: SessionId) -> &Label {
        self.labels.entry(id).or_default()
    }

    fn identity(&mut self, id: SessionId) -> &str {
        &self.label(id).identity
    }
}

/// What a notice says under its title: only what the daemon knows to be so.
/// FORK PATCH: #8.
fn body(vouched: Vouched) -> String {
    let mut said = Vec::new();
    if vouched.known {
        said.push("OpenBot agent.");
    }
    // The desktop cuts a body off after about 80 characters, so the key to watch comes first.
    said.push("Watch with Super+0.");
    said.push(if vouched.desktop_input {
        "May also use your mouse and keyboard."
    } else {
        "Your mouse and keyboard are not used."
    });
    said.join(" ")
}

/// The notice: it stays until the user presses OK or Stop.
fn notice(label: &Label) -> Notification {
    Notification {
        summary: label.summary.clone(),
        body: body(label.vouched),
        actions: vec![
            ("ok".to_owned(), "OK".to_owned()),
            ("stop".to_owned(), "Stop agent".to_owned()),
        ],
        expires_ms: None,
        replaces: None,
    }
}

/// The host desktop's notice, for when the service can't show one: it has no
/// buttons, so it says how to stop the agent.
fn host_notice(label: &Label, id: SessionId) -> String {
    format!(
        "{}. {} To stop it: hypr-computer stop {}",
        label.summary,
        body(label.vouched),
        id.get()
    )
}

/// "Done", in place of notice `note`: it goes away by itself.
fn done(label: &Label, note: u32) -> Notification {
    Notification {
        summary: format!("AI agent done: {}", label.identity),
        body: label.project.as_deref().map_or_else(
            || "It's no longer working.".to_owned(),
            |project| format!("It's no longer testing {project}."),
        ),
        actions: Vec::new(),
        expires_ms: Some(DONE_MS),
        replaces: Some(note),
    }
}
