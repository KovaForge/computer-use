//! Live views: each session's screen as a window on the user's desktop, at
//! most [`LIMIT`] at a time, the others waiting in a queue for a slot to free.
//! [`Views`] is specs/Views.tla's state machine.

use std::collections::{BTreeMap, VecDeque};

use crate::SessionId;

/// The app id of every view's window, so the desktop can place them.
pub const APP_ID: &str = "hypr-computer-view";

/// How many views are shown at once, at most.
pub const LIMIT: usize = 4;

/// The longest agent name a view's title shows.
const MAX_NAME: usize = 64;

/// FORK PATCH: #8: the longest project or client name a notice shows.
pub const MAX_LABEL: usize = 40;

/// FORK PATCH: #8: text an agent gave, made safe to show the user: one line,
/// no control, invisible or markup characters, at most [`MAX_LABEL`] of
/// them. `None` if that leaves nothing.
pub fn label(text: &str) -> Option<String> {
    let shown = |c: char| {
        !(c.is_control()
            || matches!(c, '<' | '>' | '&')
            || matches!(c,
                '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}'))
    };
    let spaced: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| shown(c))
        .collect();
    let words: Vec<&str> = spaced.split(' ').filter(|w| !w.is_empty()).collect();
    let short: String = words.join(" ").chars().take(MAX_LABEL).collect();
    let short = short.trim_end();
    (!short.is_empty()).then(|| short.to_owned())
}

/// A view's title: the agent's name, as its MCP client gave it, and the
/// session's number, so two agents of the same kind can be told apart.
pub fn title(agent: &str, session: SessionId) -> String {
    format!("{} (session {})", agent_name(agent), session.get())
}

/// An agent's name as its view shows it: no control characters, at most
/// `MAX_NAME` characters, trimmed, and "agent" if that leaves nothing.
pub fn agent_name(agent: &str) -> String {
    let name: String = agent
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    let name = name.trim();
    if name.is_empty() {
        "agent".to_owned()
    } else {
        name.to_owned()
    }
}

/// Where a session's view is. The spec's `view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewState {
    /// Not asked for: the screen isn't ready, or the agent hasn't said its
    /// name, or it left the queue.
    NotAsked,
    /// Given a slot: the desktop is placing it and the screen opening it.
    /// Counts towards the limit.
    Opening,
    /// On the user's desktop. Counts towards the limit.
    Open,
    /// Asked for while the limit was reached: in the queue.
    Waiting,
    /// It couldn't open. It isn't tried again, and doesn't count.
    Failed,
}

impl ViewState {
    fn shown(self) -> bool {
        matches!(self, ViewState::Opening | ViewState::Open)
    }
}

/// Something that happened to session `K`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<K> {
    /// A session is created; its screen starts.
    Connect(K),
    /// Its screen is ready (it may be reported more than once).
    Ready(K),
    /// Its agent made its first request, which names it.
    Named(K),
    /// It starts ending: the lifecycle's `Teardown` effect, whatever the reason.
    Ending(K),
    /// It is gone: its teardown is done, its screen and view with it.
    Gone(K),
    /// The desktop placed its view and the screen opened it.
    Opened(K),
    /// Placing or opening its view failed.
    Failed(K),
    /// The session released its live-view slot (explicitly or due to idleness);
    /// its session stays alive and its slot goes to the longest-waiting session.
    Release(K),
    /// A ready, named session whose slot was released needs a live view again
    /// for a new task.
    Need(K),
}

impl<K: Copy> Event<K> {
    fn session(self) -> K {
        match self {
            Event::Connect(k)
            | Event::Ready(k)
            | Event::Named(k)
            | Event::Ending(k)
            | Event::Gone(k)
            | Event::Opened(k)
            | Event::Failed(k)
            | Event::Release(k)
            | Event::Need(k) => k,
        }
    }
}

/// What the caller must do because of an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect<K> {
    /// Open `K`'s view now, placing it first, and report `Opened(K)` or
    /// `Failed(K)`.
    Open(K),
    /// `K`'s view isn't shown: the limit is reached. It gets the next slot
    /// that frees, in turn.
    Wait(K),
}

/// The spec's `session`, while a session isn't gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Life {
    Starting,
    Ready,
    Ending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Session {
    life: Life,
    named: bool,
    view: ViewState,
}

/// The views of every session. One per daemon, stepped one event at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Views<K> {
    limit: usize,
    sessions: BTreeMap<K, Session>,
    /// The waiting sessions, the one that has waited longest first.
    queue: VecDeque<K>,
}

impl<K: Copy + Ord> Views<K> {
    /// No session; at most `limit` views shown at once.
    pub fn new(limit: usize) -> Self {
        Views {
            limit,
            sessions: BTreeMap::new(),
            queue: VecDeque::new(),
        }
    }

    /// Applies one event, and says what to do about it. An event the spec
    /// doesn't allow in the session's state changes nothing.
    pub fn step(&mut self, event: Event<K>) -> Vec<Effect<K>> {
        let k = event.session();
        if let Event::Connect(_) = event {
            self.sessions.entry(k).or_insert(Session {
                life: Life::Starting,
                named: false,
                view: ViewState::NotAsked,
            });
            return Vec::new();
        }
        let Some(session) = self.sessions.get_mut(&k) else {
            return Vec::new();
        };
        match (event, session.life, session.view) {
            (Event::Ready(_), Life::Starting, _) => {
                session.life = Life::Ready;
                if session.named {
                    return self.ask(k);
                }
            }
            (Event::Named(_), _, _) if !session.named => {
                session.named = true;
                if session.life == Life::Ready {
                    return self.ask(k);
                }
            }
            (Event::Opened(_), _, ViewState::Opening) => session.view = ViewState::Open,
            (Event::Failed(_), _, ViewState::Opening) => {
                session.view = ViewState::Failed;
                return self.hand_on();
            }
            (Event::Ending(_), Life::Starting | Life::Ready, view) => {
                session.life = Life::Ending;
                if view == ViewState::Waiting {
                    session.view = ViewState::NotAsked;
                    self.queue.retain(|&j| j != k);
                }
            }
            (Event::Gone(_), Life::Ending, view) => {
                self.sessions.remove(&k);
                if view.shown() {
                    return self.hand_on();
                }
            }
            (Event::Release(_), Life::Ready, view) => {
                if view.shown() {
                    session.view = ViewState::NotAsked;
                    return self.hand_on();
                } else if view == ViewState::Waiting {
                    session.view = ViewState::NotAsked;
                    self.queue.retain(|&j| j != k);
                }
            }
            (Event::Need(_), Life::Ready, ViewState::NotAsked) if session.named => {
                return self.ask(k);
            }
            _ => {}
        }
        Vec::new()
    }

    /// The session's view; `None` before its `Connect` and after its `Gone`.
    pub fn get(&self, id: K) -> Option<ViewState> {
        self.sessions.get(&id).map(|session| session.view)
    }

    /// The sessions whose view is `Opening` or `Open`, in ascending order.
    pub fn shown(&self) -> Vec<K> {
        self.sessions
            .iter()
            .filter(|(_, session)| session.view.shown())
            .map(|(&k, _)| k)
            .collect()
    }

    /// The sessions whose view is `Waiting`, the one that has waited longest
    /// first.
    pub fn waiting(&self) -> Vec<K> {
        self.queue.iter().copied().collect()
    }

    /// Ready and named session `k` asks for its view, once in its life.
    fn ask(&mut self, k: K) -> Vec<Effect<K>> {
        let room = self.sessions.values().filter(|s| s.view.shown()).count() < self.limit;
        let Some(session) = self.sessions.get_mut(&k) else {
            return Vec::new();
        };
        if session.view != ViewState::NotAsked {
            return Vec::new();
        }
        if room {
            session.view = ViewState::Opening;
            vec![Effect::Open(k)]
        } else {
            session.view = ViewState::Waiting;
            self.queue.push_back(k);
            vec![Effect::Wait(k)]
        }
    }

    /// A slot freed: it goes to the session that has waited longest.
    fn hand_on(&mut self) -> Vec<Effect<K>> {
        while let Some(j) = self.queue.pop_front() {
            if let Some(session) = self.sessions.get_mut(&j) {
                session.view = ViewState::Opening;
                return vec![Effect::Open(j)];
            }
        }
        Vec::new()
    }
}
