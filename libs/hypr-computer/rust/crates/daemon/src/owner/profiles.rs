//! Saved browser profiles (`domain::profiles`, specs/Profiles.tla): which
//! session's browser runs on which profile the user made. A session's first
//! `open_url` fixes its profile, named or fresh, until its teardown is done,
//! and no two sessions have the same one. Refusals name only the profile the
//! agent asked for, never the others.
//!
//! The table is backed by each profile's OS lock: the session takes it with
//! the profile, its browser inherits a copy, and the session drops its own
//! once its teardown is done, when the browser is gone. A browser of a
//! daemon that died still holds its copy, so the profile is in use until it
//! exits.

use std::os::fd::OwnedFd;
use std::sync::Arc;

use adapters::profiles::{ProfileLock, StoreError};
use domain::SessionId;
use domain::profiles::{Choice, Effect, Event, ProfileName, Refusal};
use tracing::info;

use super::State;

/// What the owner answers an `open_url`: the profile its browser starts on,
/// with a copy of its lock for the browser (`None`: fresh), or why the page
/// can't open, in words for the agent.
pub(super) type Browse = Result<Option<(ProfileName, Arc<OwnedFd>)>, String>;

impl State {
    pub(super) fn profile_connect(&mut self, id: SessionId) {
        self.profiles.step(Event::Connect(id));
    }

    /// Session `id` is ending: it keeps its profile until its teardown is
    /// done, as its browser may still be writing to it.
    pub(super) fn profile_ending(&mut self, id: SessionId) {
        self.profiles.step(Event::Disconnect(id));
    }

    /// Session `id`'s teardown is done: its browser is gone.
    pub(super) fn profile_torn_down(&mut self, id: SessionId) {
        self.profile_ending(id);
        for effect in self.profiles.step(Event::TeardownDone(id)) {
            if let Effect::Release(_, name) = effect {
                self.locks.remove(&id);
                info!("{id}: profile {name} is free");
            }
        }
    }

    /// An `open_url` of session `id`, naming `profile` or none.
    pub(super) fn browse(&mut self, id: SessionId, profile: Option<ProfileName>) -> Browse {
        let on_disk = match (&profile, &self.store) {
            (Some(name), Some(store)) => store.exists(name),
            _ => false,
        };
        let mut effects = self.profiles.step(Event::Open {
            id,
            profile,
            on_disk,
        });
        // Taking the lock doesn't wait, so nothing else steps meanwhile.
        if let [Effect::Acquire(_, name)] = effects.as_slice() {
            let locked = match &self.store {
                Some(store) => store.lock(name),
                None => Err(StoreError::Missing(name.clone())),
            };
            effects = match locked {
                Ok(lock) => {
                    info!("{id}: takes profile {name}");
                    self.locks.insert(id, lock);
                    self.profiles.step(Event::Acquired(id))
                }
                Err(e) => {
                    info!("{id}: can't take profile {name}: {e}");
                    self.profiles.step(Event::Busy(id))
                }
            };
        }
        match effects.into_iter().next() {
            Some(Effect::Browse(_, Choice::Fresh)) => Ok(None),
            Some(Effect::Browse(_, Choice::Named(name))) => {
                let lock = self
                    .locks
                    .get(&id)
                    .map(ProfileLock::share)
                    .transpose()
                    .map_err(|e| format!("Can't hand the browser profile {name}'s lock: {e}"))?
                    .ok_or_else(|| format!("Profile {name} isn't locked for your session."))?;
                Ok(Some((name, Arc::new(lock))))
            }
            Some(Effect::Refuse(_, refusal)) => Err(refused(&refusal)),
            _ => Err("Your session is ending, so it opens no more pages.".to_owned()),
        }
    }
}

/// Why an `open_url` naming a profile is refused, for the agent.
fn refused(refusal: &Refusal) -> String {
    match refusal {
        Refusal::Missing(name) => format!(
            "There is no profile {name}. Ask the user to make it with `hypr-computer profile \
             new {name}`, and to sign in to the sites you need in it; or open the page without \
             `profile`, in a fresh one."
        ),
        Refusal::InUse(name) => format!(
            "Profile {name} is in use by another agent's session. Ask again once that session \
             has ended, or open the page without `profile`, in a fresh one."
        ),
        Refusal::Fixed {
            has: Choice::Named(has),
            asked,
        } => format!(
            "Your session uses profile {has}, so it can't open profile {asked}: a session \
             uses one profile until it ends. Leave `profile` out, or name {has}."
        ),
        Refusal::Fixed {
            has: Choice::Fresh,
            asked,
        } => format!(
            "Your session's browser has a fresh profile, so it can't open profile {asked}: a \
             session uses one profile until it ends, fixed by its first page. Leave `profile` \
             out."
        ),
    }
}
