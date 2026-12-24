//! The live views' slots and queue against the properties of specs/Views.tla, over random sequences of events
//! for several sessions, arriving in any order, including ones the spec doesn't allow in a state, and for
//! limits from 1 to `LIMIT`. The API is described at the top of tests/view.rs.
//!
//! The test plays the world the way a correct caller does: it keeps each session's lifecycle (starting,
//! ready, ending, gone) and whether its agent has said its name, from the events it sends, and checks what
//! `Views` says against them after every step.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;

use domain::view::{Effect, Event, LIMIT, ViewState, Views};
use proptest::prelude::*;

type Id = u32;

/// Session slots, as the spec's `Sessions`: two more than the largest limit, so the queue can hold two.
const SLOTS: usize = LIMIT + 2;

#[derive(Clone, Copy, Debug)]
enum Kind {
    Connect,
    Ready,
    Named,
    Ending,
    Gone,
    Opened,
    Failed,
}

const KINDS: [Kind; 7] = [
    Kind::Connect,
    Kind::Ready,
    Kind::Named,
    Kind::Ending,
    Kind::Gone,
    Kind::Opened,
    Kind::Failed,
];

/// The spec's `session`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Life {
    Starting,
    Ready,
    Ending,
}

/// One slot of the world.
#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    /// The session in this slot, its lifecycle, and whether its agent said its name; `None` when gone.
    open: Option<(Id, Life, bool)>,
    /// The last id this slot had, for late events from a session that is gone.
    last: Id,
}

fn names(effect: Effect<Id>) -> Id {
    match effect {
        Effect::Open(k) | Effect::Wait(k) => k,
    }
}

/// What the views must look like after every step, whatever happened before.
fn check(views: &Views<Id>, world: &[Slot], limit: usize) -> Result<(), TestCaseError> {
    let shown = views.shown();
    let waiting = views.waiting();
    // NeverMoreThanTheLimit.
    prop_assert!(
        shown.len() <= limit,
        "NeverMoreThanTheLimit: {} shown, limit {}",
        shown.len(),
        limit
    );
    prop_assert!(
        shown.windows(2).all(|w| w[0] < w[1]),
        "shown() isn't in ascending order: {:?}",
        shown
    );
    // TheQueueIsTheWaiting: no session twice.
    let distinct: BTreeSet<Id> = waiting.iter().copied().collect();
    prop_assert_eq!(
        distinct.len(),
        waiting.len(),
        "TheQueueIsTheWaiting: a session waits twice: {:?}",
        waiting
    );

    for slot in world {
        // NoViewForAGoneSession.
        if slot.open.is_none() && slot.last != 0 {
            prop_assert_eq!(
                views.get(slot.last),
                None,
                "NoViewForAGoneSession: session {} is gone",
                slot.last
            );
            prop_assert!(
                !shown.contains(&slot.last),
                "NoViewForAGoneSession: {} shown",
                slot.last
            );
            prop_assert!(
                !waiting.contains(&slot.last),
                "NoViewForAGoneSession: {} waits",
                slot.last
            );
        }
        let Some((id, life, named)) = slot.open else {
            continue;
        };
        let view = views.get(id);
        prop_assert!(
            view.is_some(),
            "session {} is open, but Views doesn't know it",
            id
        );
        let view = view.unwrap_or(ViewState::NotAsked);
        // OnlyReadyNamedSessionsHaveViews.
        if view != ViewState::NotAsked {
            prop_assert!(
                named && life != Life::Starting,
                "OnlyReadyNamedSessionsHaveViews: session {} is {:?}, named {}, with a view {:?}",
                id,
                life,
                named,
                view
            );
        }
        // TheQueueIsTheWaiting, and shown() is the shown ones.
        prop_assert_eq!(
            view == ViewState::Waiting,
            waiting.contains(&id),
            "TheQueueIsTheWaiting: session {} is {:?}; waiting() is {:?}",
            id,
            view,
            waiting
        );
        prop_assert_eq!(
            matches!(view, ViewState::Opening | ViewState::Open),
            shown.contains(&id),
            "session {} is {:?}; shown() is {:?}",
            id,
            view,
            shown
        );
        // Only a ready session waits: one that ends leaves the queue.
        if view == ViewState::Waiting {
            prop_assert_eq!(life, Life::Ready, "session {} waits while {:?}", id, life);
        }
        // A session that is ready and named has asked: it is never left NotAsked.
        if life == Life::Ready && named {
            prop_assert_ne!(
                view,
                ViewState::NotAsked,
                "session {} is ready and named but never asked",
                id
            );
        }
    }
    // NoWaitWhileASlotIsFree.
    if shown.len() < limit {
        prop_assert!(
            waiting.is_empty(),
            "NoWaitWhileASlotIsFree: {} shown of {}, yet {:?} wait",
            shown.len(),
            limit,
            waiting
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4096))]

    #[test]
    fn every_order_of_events_keeps_the_specs_properties(
        limit in 1..=LIMIT,
        picks in proptest::collection::vec((0..KINDS.len(), 0..SLOTS), 0..120)
    ) {
        let mut views: Views<Id> = Views::new(limit);
        let mut world = [Slot::default(); SLOTS];
        let mut next_id: Id = 1;
        // The queue as the test sees it: the sessions told to wait, in the order they were told.
        let mut told: Vec<Id> = Vec::new();

        for (kind, slot) in picks {
            let target = world[slot].open.map_or(world[slot].last, |(id, ..)| id);
            let before = target;
            let was = views.get(target);
            let queue = views.waiting();
            let shown_before = views.shown();
            let states: Vec<(Id, Option<ViewState>)> =
                world.iter().filter_map(|s| s.open).map(|(id, ..)| (id, views.get(id))).collect();

            let event = match KINDS[kind] {
                Kind::Connect => {
                    if world[slot].open.is_none() {
                        let id = next_id;
                        next_id += 1;
                        world[slot] = Slot { open: Some((id, Life::Starting, false)), last: id };
                        Event::Connect(id)
                    } else {
                        Event::Connect(target)
                    }
                }
                Kind::Ready => {
                    if let Some((id, Life::Starting, named)) = world[slot].open {
                        world[slot].open = Some((id, Life::Ready, named));
                    }
                    Event::Ready(target)
                }
                Kind::Named => {
                    if let Some((id, life, _)) = world[slot].open {
                        world[slot].open = Some((id, life, true));
                    }
                    Event::Named(target)
                }
                Kind::Ending => {
                    if let Some((id, Life::Starting | Life::Ready, named)) = world[slot].open {
                        world[slot].open = Some((id, Life::Ending, named));
                    }
                    Event::Ending(target)
                }
                Kind::Gone => {
                    if let Some((_, Life::Ending, _)) = world[slot].open {
                        world[slot].open = None;
                    }
                    Event::Gone(target)
                }
                Kind::Opened => Event::Opened(target),
                Kind::Failed => Event::Failed(target),
            };
            let effects = views.step(event);

            // Effects name known sessions, and say what became of them.
            for &effect in &effects {
                let k = names(effect);
                let now = views.get(k);
                match effect {
                    Effect::Open(_) => prop_assert_eq!(now, Some(ViewState::Opening), "{:?} after {:?}", effect, event),
                    Effect::Wait(_) => prop_assert_eq!(now, Some(ViewState::Waiting), "{:?} after {:?}", effect, event),
                }
                let ready = world.iter().any(|s| s.open.is_some_and(|(id, life, named)| id == k && life == Life::Ready && named));
                prop_assert!(ready, "{:?} for a session that isn't ready and named, after {:?}", effect, event);
            }
            let distinct: BTreeSet<Id> = effects.iter().map(|&e| names(e)).collect();
            prop_assert_eq!(distinct.len(), effects.len(), "two effects for one session: {:?}", effects);

            // Every change of a view comes with its effect, or from the event's own session.
            for &(id, then) in &states {
                let now = views.get(id);
                if now == then || id == before {
                    continue;
                }
                // FreedSlotGoesToTheNextWaiting: another session changes only by being handed a slot.
                prop_assert_eq!(then, Some(ViewState::Waiting), "{:?} changed session {}: {:?} -> {:?}", event, id, then, now);
                prop_assert_eq!(now, Some(ViewState::Opening), "{:?} changed session {}: {:?} -> {:?}", event, id, then, now);
                prop_assert_eq!(effects.clone(), vec![Effect::Open(id)], "{:?} handed {} a slot", event, id);
                prop_assert_eq!(
                    queue.first().copied(),
                    Some(id),
                    "FreedSlotGoesToTheNextWaiting: the slot went to {} but {:?} were waiting, in that order",
                    id,
                    queue
                );
                prop_assert!(
                    shown_before.len() == limit && matches!(event, Event::Failed(_) | Event::Gone(_)),
                    "a slot was handed on by {:?}, with {:?} shown",
                    event,
                    shown_before
                );
            }

            // FreedSlotGoesToTheNextWaiting, in full: the queue is the order the sessions were told to wait in.
            for &effect in &effects {
                match effect {
                    Effect::Wait(k) => told.push(k),
                    Effect::Open(k) => told.retain(|&j| j != k),
                }
            }
            told.retain(|&j| views.get(j) == Some(ViewState::Waiting));
            prop_assert_eq!(
                views.waiting(),
                told.clone(),
                "FreedSlotGoesToTheNextWaiting: waiting() isn't the order the sessions were told to wait in, after {:?}",
                event
            );

            // AFailedViewStaysFailed.
            if was == Some(ViewState::Failed) {
                let now = views.get(target);
                prop_assert!(
                    now == Some(ViewState::Failed) || (now.is_none() && matches!(event, Event::Gone(_))),
                    "AFailedViewStaysFailed: {:?} made it {:?}",
                    event,
                    now
                );
            }
            // EveryViewIsAnswered: the desktop's answer ends Opening.
            if was == Some(ViewState::Opening) {
                match event {
                    Event::Opened(_) => prop_assert_eq!(views.get(target), Some(ViewState::Open)),
                    Event::Failed(_) => prop_assert_eq!(views.get(target), Some(ViewState::Failed)),
                    _ => {}
                }
            }

            check(&views, &world, limit)?;
        }
    }
}
