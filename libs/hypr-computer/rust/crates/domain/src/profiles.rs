//! Saved, named browser profiles, as specified in specs/Profiles.tla.
//!
//! `Profiles` holds what the daemon believes about profiles: the spec's `uses`, `acquiring` and `holder`. The
//! spec's `browser`, `orphan` and `exists` are the world: whether a profile's folder is on disk is the caller's to
//! look up, and it passes the answer in.
//!
//! What the caller must do, because `step` can't check it:
//! - **One `Profiles` per daemon, stepped one event at a time.** `Connect` a fresh id when a session is created
//!   and step `TeardownDone` once its teardown is done. Ids aren't reused.
//! - **Every `open_url` steps `Open`**, after looking whether the named profile's folder exists. On `Acquire` it
//!   takes the profile's OS lock, which the session holds and the browser it starts inherits, so that the kernel
//!   frees it only when both are gone. Then it steps `Acquired` or `Busy`.
//! - **`TeardownDone` is stepped after the session's browser is seen gone**, and after the answer to any
//!   `Acquire` in progress. On `Release` the caller drops the session's OS lock.
//! - **`hypr-computer profile delete`** steps `Delete` while the daemon runs. On `Delete(p)` the folder is
//!   deleted only if the OS lock can be taken.

use std::collections::BTreeMap;

plain_name!(ProfileName, BadName, "profile");

/// The profile a session's browser runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Fresh,
    Named(ProfileName),
}

/// A session's profile: the spec's `uses`, with `acquiring` as `Acquiring`.
/// `Unset`: no `open_url` has fixed it yet. `Acquiring(p)`: the table gives `p` to the session, and the caller is
/// taking its OS lock. `Named(p)`: the session has `p`, OS lock and all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Uses {
    Unset,
    Fresh,
    Acquiring(ProfileName),
    Named(ProfileName),
}

impl Uses {
    /// The profile the table gives the session, if any.
    fn holds(&self) -> Option<&ProfileName> {
        match self {
            Uses::Acquiring(p) | Uses::Named(p) => Some(p),
            Uses::Unset | Uses::Fresh => None,
        }
    }
}

/// Something that happened, or is asked for, in session `K`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event<K> {
    Connect(K),
    /// `open_url`. `profile`: the profile it names, if any. `on_disk`: whether that profile's folder exists now
    /// (ignored without a profile).
    Open {
        id: K,
        profile: Option<ProfileName>,
        on_disk: bool,
    },
    /// The OS lock asked for by `Effect::Acquire` is taken.
    Acquired(K),
    /// The OS lock asked for by `Effect::Acquire` is held by someone else: a browser of a daemon that died.
    Busy(K),
    Disconnect(K),
    /// The session's teardown is done: its browser is seen to be gone.
    TeardownDone(K),
    /// `hypr-computer profile delete <name>`, while the daemon runs.
    Delete(ProfileName),
}

/// Why an `open_url` naming a profile was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No profile has that name.
    Missing(ProfileName),
    /// Another session has it.
    InUse(ProfileName),
    /// The session's profile is already fixed, to another one or to a fresh one.
    Fixed { has: Choice, asked: ProfileName },
}

/// What the caller must do because of an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect<K> {
    /// Take the profile's OS lock, then step `Acquired(k)`, or `Busy(k)` if it is held.
    Acquire(K, ProfileName),
    /// Open the page in the session's browser, starting it on that profile if it isn't running.
    Browse(K, Choice),
    /// Refuse the `open_url`, and tell the agent why.
    Refuse(K, Refusal),
    /// Drop the session's OS lock on the profile.
    Release(K, ProfileName),
    /// No session has the profile: delete its folder, if its OS lock can be taken.
    Delete(ProfileName),
    /// A session has the profile: refuse the delete, and delete nothing.
    RefuseDelete(ProfileName),
}

/// One session's profile, and whether it is ending (disconnected, its teardown not done).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Session {
    uses: Uses,
    ending: bool,
}

/// Every session's profile. Which session holds a profile is read off them, so it can't disagree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Profiles<K> {
    sessions: BTreeMap<K, Session>,
}

impl<K: Copy + Ord> Profiles<K> {
    /// No session, no profile in use.
    pub fn new() -> Self {
        Self {
            sessions: BTreeMap::new(),
        }
    }

    /// The session's profile; `None` before its `Connect` and after its `TeardownDone`.
    pub fn uses(&self, id: K) -> Option<Uses> {
        self.sessions.get(&id).map(|s| s.uses.clone())
    }

    /// The session the table gives the profile to, if any.
    pub fn holder(&self, name: &ProfileName) -> Option<K> {
        self.sessions
            .iter()
            .find_map(|(&k, s)| (s.uses.holds() == Some(name)).then_some(k))
    }

    /// Applies one event, and says what to do about it. Pure: no I/O, no clock.
    pub fn step(&mut self, event: Event<K>) -> Vec<Effect<K>> {
        match event {
            Event::Connect(k) => {
                self.sessions.entry(k).or_insert(Session {
                    uses: Uses::Unset,
                    ending: false,
                });
                vec![]
            }
            Event::Open {
                id,
                profile,
                on_disk,
            } => self.open(id, profile, on_disk).into_iter().collect(),
            Event::Acquired(k) => self.answered(k, true).into_iter().collect(),
            Event::Busy(k) => self.answered(k, false).into_iter().collect(),
            Event::Disconnect(k) => {
                if let Some(s) = self.sessions.get_mut(&k) {
                    s.ending = true;
                }
                vec![]
            }
            Event::TeardownDone(k) => {
                let Some(s) = self.sessions.get(&k).filter(|s| s.ending) else {
                    return vec![];
                };
                let released = s.uses.holds().cloned();
                self.sessions.remove(&k);
                released
                    .map(|p| Effect::Release(k, p))
                    .into_iter()
                    .collect()
            }
            Event::Delete(p) => match self.holder(&p) {
                Some(_) => vec![Effect::RefuseDelete(p)],
                None => vec![Effect::Delete(p)],
            },
        }
    }

    fn open(&mut self, k: K, profile: Option<ProfileName>, on_disk: bool) -> Option<Effect<K>> {
        let held_by_another = profile
            .as_ref()
            .and_then(|p| self.holder(p))
            .is_some_and(|h| h != k);
        let s = self.sessions.get_mut(&k).filter(|s| !s.ending)?;
        let (next, effect) = match (&s.uses, profile) {
            (Uses::Acquiring(_), _) => return None,
            (Uses::Unset, None) => (Uses::Fresh, Effect::Browse(k, Choice::Fresh)),
            (Uses::Fresh, None) => return Some(Effect::Browse(k, Choice::Fresh)),
            (Uses::Named(p), None) => return Some(Effect::Browse(k, Choice::Named(p.clone()))),
            (Uses::Named(p), Some(q)) if *p == q => {
                return Some(Effect::Browse(k, Choice::Named(q)));
            }
            (Uses::Named(p), Some(q)) => {
                let has = Choice::Named(p.clone());
                return Some(Effect::Refuse(k, Refusal::Fixed { has, asked: q }));
            }
            (Uses::Fresh, Some(q)) => {
                let has = Choice::Fresh;
                return Some(Effect::Refuse(k, Refusal::Fixed { has, asked: q }));
            }
            (Uses::Unset, Some(p)) if !on_disk => {
                return Some(Effect::Refuse(k, Refusal::Missing(p)));
            }
            (Uses::Unset, Some(p)) if held_by_another => {
                return Some(Effect::Refuse(k, Refusal::InUse(p)));
            }
            (Uses::Unset, Some(p)) => (Uses::Acquiring(p.clone()), Effect::Acquire(k, p)),
        };
        s.uses = next;
        Some(effect)
    }

    /// The answer to the session's `Acquire`: `taken`, or held by someone else.
    fn answered(&mut self, k: K, taken: bool) -> Option<Effect<K>> {
        let s = self.sessions.get_mut(&k)?;
        let Uses::Acquiring(p) = &s.uses else {
            return None;
        };
        let p = p.clone();
        if taken {
            s.uses = Uses::Named(p.clone());
            (!s.ending).then_some(Effect::Browse(k, Choice::Named(p)))
        } else {
            s.uses = Uses::Unset;
            Some(Effect::Refuse(k, Refusal::InUse(p)))
        }
    }
}
