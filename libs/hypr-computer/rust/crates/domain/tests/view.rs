//! The live views' slots and waiting queue, tested at their seam: `domain::view::Views`, against
//! specs/Views.tla.
//!
//! # The API these tests fix
//!
//! In `rust/crates/domain/src/view.rs`, beside `LIMIT`, `APP_ID` and `title`. It holds what the daemon
//! believes about the views: the spec's `view` and `queue`, and as much of `session` and `named` as it needs.
//! The daemon's `owner/views.rs` steps it and does its effects; the reason a view failed stays the daemon's.
//!
//! ```ignore
//! /// Where a session's view is. The spec's `view`.
//! #[derive(Clone, Copy, Debug, PartialEq, Eq)]
//! pub enum ViewState {
//!     /// Not asked for: the screen isn't ready, or the agent hasn't said its name, or it left the queue.
//!     NotAsked,
//!     /// Given a slot: the desktop is placing it and the screen opening it. Counts towards the limit.
//!     Opening,
//!     /// On the user's desktop. Counts towards the limit.
//!     Open,
//!     /// Asked for while the limit was reached: in the queue.
//!     Waiting,
//!     /// It couldn't open. It isn't tried again, and doesn't count.
//!     Failed,
//! }
//!
//! /// Something that happened to session `K` (the daemon uses `SessionId`).
//! #[derive(Clone, Copy, Debug, PartialEq, Eq)]
//! pub enum Event<K> {
//!     /// A session is created; its screen starts.
//!     Connect(K),
//!     /// Its screen is ready (the lifecycle's `ScreenReady`; it may be reported more than once).
//!     Ready(K),
//!     /// Its agent made its first request, which names it.
//!     Named(K),
//!     /// It starts ending: the lifecycle's `Teardown` effect, whatever the reason.
//!     Ending(K),
//!     /// It is gone: its teardown is done, its screen and view with it.
//!     Gone(K),
//!     /// The desktop placed its view and the screen opened it; or one of them failed.
//!     Opened(K), Failed(K),
//! }
//!
//! /// What the caller must do because of an event.
//! #[derive(Clone, Copy, Debug, PartialEq, Eq)]
//! pub enum Effect<K> {
//!     /// Open `K`'s view now: have the desktop place the views, then the screen open it, and report
//!     /// `Opened(K)` or `Failed(K)`.
//!     Open(K),
//!     /// `K`'s view isn't shown: the limit is reached. It gets the next slot that frees, in turn.
//!     Wait(K),
//! }
//!
//! /// The views of every session. One per daemon.
//! #[derive(Clone, Debug)]          // PartialEq, Eq and Default are welcome, not required
//! pub struct Views<K> { /* private */ }
//!
//! impl<K: Copy + Ord> Views<K> {
//!     /// No session; at most `limit` views shown at once (the daemon passes `LIMIT`). `limit` is at least 1.
//!     pub fn new(limit: usize) -> Self;
//!     /// Applies one event, and says what to do about it. Pure: no I/O, no clock.
//!     pub fn step(&mut self, event: Event<K>) -> Vec<Effect<K>>;
//!     /// The session's view; `None` before its `Connect` and after its `Gone`.
//!     pub fn get(&self, id: K) -> Option<ViewState>;
//!     /// The sessions whose view is `Opening` or `Open`, in ascending order of `K`.
//!     pub fn shown(&self) -> Vec<K>;
//!     /// The sessions whose view is `Waiting`, the one that has waited longest first.
//!     pub fn waiting(&self) -> Vec<K>;
//! }
//! ```
//!
//! `step`, for a known session `k`. Every case not listed changes nothing and returns no effect: an event for
//! an unknown `k`, a `Connect` of a known one, `Ready` unless `k` is starting, `Named` twice, `Ending` of a
//! session already ending, `Gone` of one that isn't ending, `Opened` or `Failed` unless `Opening`.
//!
//! | Event | When | Then | Effects |
//! | --- | --- | --- | --- |
//! | `Connect(k)` | `k` unknown | `k` starting, not named, `NotAsked` | none |
//! | `Ready(k)` | starting | ready; if named, asks for its view (below) | `Open(k)` or `Wait(k)` if named |
//! | `Named(k)` | not named | named; if ready, asks for its view (below) | `Open(k)` or `Wait(k)` if ready |
//! | asks | fewer than `limit` shown | `Opening` | `Open(k)` |
//! | asks | `limit` shown | `Waiting`, at the end of the queue | `Wait(k)` |
//! | `Opened(k)` | `Opening` | `Open` | none |
//! | `Failed(k)` | `Opening` | `Failed`; its slot goes to the head of the queue, which becomes `Opening` | `Open(j)` for that `j` |
//! | `Ending(k)` | starting or ready | ending; a `Waiting` view leaves the queue and is `NotAsked`; a shown view keeps its slot | none |
//! | `Gone(k)` | ending | `k` forgotten; its slot, if it had one, goes to the head of the queue | `Open(j)` for that `j` |
//!
//! A session asks once in its life: a `Failed` view is never asked for again, and an ending one never asks.
//! So never more than `limit` views are shown, no session waits while a slot is free, and the slot that frees
//! goes to the session that has waited longest: the order the sessions asked in, not their ids.
//!
//! What the caller must do, because `step` can't check it:
//! - **One `Views` per daemon, owned by one task, stepped one event at a time.** `Connect` a fresh id when a
//!   session is created, `Ending` it when its teardown starts and `Gone` it when it is gone. Ids aren't reused.
//! - **On `Open(k)`, open `k`'s view,** placing it first, and report how that went with `Opened(k)` or
//!   `Failed(k)`. **On `Wait(k)`, log that `k` isn't shown** because of the limit.
//! - **Report `Ready(k)` and `Named(k)` whenever they happen;** the order doesn't matter.
#![forbid(unsafe_code)]

use domain::view::{Effect, Event, LIMIT, ViewState, Views};

type Id = u32;

/// Sessions `ids`, each connected, ready and named: asking for its view.
fn asking(views: &mut Views<Id>, ids: &[Id]) -> Vec<Effect<Id>> {
    let mut effects = Vec::new();
    for &id in ids {
        assert_eq!(views.step(Event::Connect(id)), vec![]);
        assert_eq!(views.step(Event::Ready(id)), vec![]);
        effects.extend(views.step(Event::Named(id)));
    }
    effects
}

/// `limit` views, sessions `1..=limit`, all open.
fn full(limit: usize) -> Views<Id> {
    let mut views = Views::new(limit);
    let ids: Vec<Id> = (1..=limit as Id).collect();
    asking(&mut views, &ids);
    for id in ids {
        assert_eq!(views.step(Event::Opened(id)), vec![]);
    }
    views
}

#[test]
fn the_daemon_shows_four_views_at_most() {
    assert_eq!(LIMIT, 4);
}

#[test]
fn a_view_opens_once_the_screen_is_ready_and_the_agent_has_said_its_name() {
    let mut views = Views::new(LIMIT);
    assert_eq!(views.get(1), None);
    assert_eq!(views.step(Event::Connect(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::NotAsked));
    assert_eq!(views.step(Event::Ready(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::NotAsked));
    assert_eq!(views.step(Event::Named(1)), vec![Effect::Open(1)]);
    assert_eq!(views.get(1), Some(ViewState::Opening));
    assert_eq!(views.shown(), vec![1]);
    assert_eq!(views.step(Event::Opened(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Open));
    assert_eq!(views.shown(), vec![1]);
}

#[test]
fn the_agent_may_say_its_name_before_its_screen_is_ready() {
    let mut views = Views::new(LIMIT);
    views.step(Event::Connect(1));
    assert_eq!(views.step(Event::Named(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::NotAsked));
    assert_eq!(views.step(Event::Ready(1)), vec![Effect::Open(1)]);
    assert_eq!(views.get(1), Some(ViewState::Opening));
}

#[test]
fn a_screen_reported_ready_again_opens_nothing_more() {
    let mut views = Views::new(LIMIT);
    asking(&mut views, &[1]);
    assert_eq!(views.step(Event::Ready(1)), vec![]);
    assert_eq!(views.step(Event::Named(1)), vec![]);
    views.step(Event::Opened(1));
    assert_eq!(views.step(Event::Ready(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Open));
}

#[test]
fn the_fifth_agent_waits_while_four_views_are_shown() {
    let mut views = full(LIMIT);
    assert_eq!(asking(&mut views, &[5]), vec![Effect::Wait(5)]);
    assert_eq!(views.get(5), Some(ViewState::Waiting));
    assert_eq!(views.shown(), vec![1, 2, 3, 4]);
    assert_eq!(views.waiting(), vec![5]);
}

#[test]
fn views_still_opening_count_towards_the_limit() {
    let mut views = Views::new(2);
    assert_eq!(
        asking(&mut views, &[1, 2, 3]),
        vec![Effect::Open(1), Effect::Open(2), Effect::Wait(3)]
    );
    assert_eq!(views.get(1), Some(ViewState::Opening));
    assert_eq!(views.waiting(), vec![3]);
}

#[test]
fn when_a_shown_session_is_gone_its_slot_goes_to_the_one_that_waited_longest() {
    let mut views = full(LIMIT);
    asking(&mut views, &[5, 6]);
    assert_eq!(views.step(Event::Ending(2)), vec![]);
    // Ending, its window is still on the desktop: it keeps its slot.
    assert_eq!(views.get(2), Some(ViewState::Open));
    assert_eq!(views.waiting(), vec![5, 6]);
    assert_eq!(views.step(Event::Gone(2)), vec![Effect::Open(5)]);
    assert_eq!(views.get(2), None);
    assert_eq!(views.get(5), Some(ViewState::Opening));
    assert_eq!(views.shown(), vec![1, 3, 4, 5]);
    assert_eq!(views.waiting(), vec![6]);
}

#[test]
fn a_view_that_fails_hands_its_slot_on_at_once() {
    // FailedOpenKeepsSlot (503f881): the failed view's slot went to no one until some session ended.
    let mut views = Views::new(LIMIT);
    asking(&mut views, &[1, 2, 3, 4]);
    asking(&mut views, &[5]);
    assert_eq!(views.step(Event::Failed(3)), vec![Effect::Open(5)]);
    assert_eq!(views.get(3), Some(ViewState::Failed));
    assert_eq!(views.get(5), Some(ViewState::Opening));
    assert_eq!(views.shown(), vec![1, 2, 4, 5]);
    assert_eq!(views.waiting(), vec![]);
}

#[test]
fn a_failed_view_is_not_tried_again() {
    let mut views = Views::new(LIMIT);
    asking(&mut views, &[1]);
    assert_eq!(views.step(Event::Failed(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Failed));
    assert_eq!(views.shown(), vec![]);
    for event in [
        Event::Ready(1),
        Event::Named(1),
        Event::Opened(1),
        Event::Failed(1),
    ] {
        assert_eq!(views.step(event), vec![], "{event:?} after the view failed");
    }
    assert_eq!(views.get(1), Some(ViewState::Failed));
    // A slot freeing doesn't bring it back either.
    asking(&mut views, &[2]);
    assert_eq!(views.step(Event::Failed(2)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Failed));
}

#[test]
fn a_waiting_session_that_ends_leaves_the_queue() {
    // EndingTakesSlot (503f881): the slot could go to a waiting session that was itself ending, which didn't
    // open, while a ready one behind it waited.
    let mut views = full(LIMIT);
    asking(&mut views, &[5, 6]);
    assert_eq!(views.step(Event::Ending(5)), vec![]);
    assert_eq!(views.get(5), Some(ViewState::NotAsked));
    assert_eq!(views.waiting(), vec![6]);
    views.step(Event::Ending(1));
    assert_eq!(views.step(Event::Gone(1)), vec![Effect::Open(6)]);
    assert_eq!(views.get(6), Some(ViewState::Opening));
    assert_eq!(views.get(5), Some(ViewState::NotAsked));
    assert_eq!(views.step(Event::Gone(5)), vec![]);
    assert_eq!(views.get(5), None);
}

#[test]
fn a_failure_while_a_waiting_session_is_ending_goes_to_the_next_ready_one() {
    let mut views = Views::new(LIMIT);
    asking(&mut views, &[1, 2, 3, 4]);
    asking(&mut views, &[5, 6]);
    views.step(Event::Ending(5));
    assert_eq!(views.step(Event::Failed(1)), vec![Effect::Open(6)]);
    assert_eq!(views.waiting(), vec![]);
}

#[test]
fn the_queue_is_in_the_order_the_sessions_asked_not_their_ids() {
    let mut views = full(2);
    // 3 connects before 4, but 4's screen is ready first: 4 has waited longest.
    views.step(Event::Connect(3));
    views.step(Event::Connect(4));
    views.step(Event::Named(3));
    views.step(Event::Named(4));
    assert_eq!(views.step(Event::Ready(4)), vec![Effect::Wait(4)]);
    assert_eq!(views.step(Event::Ready(3)), vec![Effect::Wait(3)]);
    assert_eq!(views.waiting(), vec![4, 3]);
    assert_eq!(views.step(Event::Ending(1)), vec![]);
    assert_eq!(views.step(Event::Gone(1)), vec![Effect::Open(4)]);
    assert_eq!(views.waiting(), vec![3]);
}

#[test]
fn a_session_that_ends_before_asking_never_gets_a_view() {
    let mut views = Views::new(LIMIT);
    views.step(Event::Connect(1));
    views.step(Event::Ready(1));
    assert_eq!(views.step(Event::Ending(1)), vec![]);
    assert_eq!(views.step(Event::Named(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::NotAsked));

    views.step(Event::Connect(2));
    assert_eq!(views.step(Event::Ending(2)), vec![]);
    assert_eq!(views.step(Event::Ready(2)), vec![]);
    assert_eq!(views.step(Event::Named(2)), vec![]);
    assert_eq!(views.get(2), Some(ViewState::NotAsked));
    assert_eq!(views.shown(), vec![]);
}

#[test]
fn an_opening_view_of_an_ending_session_may_still_open_and_keeps_its_slot_until_gone() {
    let mut views = Views::new(1);
    asking(&mut views, &[1, 2]);
    views.step(Event::Ending(1));
    assert_eq!(views.step(Event::Opened(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Open));
    assert_eq!(views.waiting(), vec![2]);
    assert_eq!(views.step(Event::Gone(1)), vec![Effect::Open(2)]);
}

#[test]
fn a_failed_view_of_an_ending_session_hands_its_slot_on() {
    let mut views = Views::new(1);
    asking(&mut views, &[1, 2]);
    views.step(Event::Ending(1));
    assert_eq!(views.step(Event::Failed(1)), vec![Effect::Open(2)]);
    assert_eq!(views.step(Event::Gone(1)), vec![]);
}

#[test]
fn a_gone_session_hands_on_at_most_one_slot_and_a_waiting_one_none() {
    let mut views = full(2);
    asking(&mut views, &[3, 4]);
    views.step(Event::Ending(3));
    assert_eq!(views.step(Event::Gone(3)), vec![]);
    assert_eq!(views.waiting(), vec![4]);
    views.step(Event::Ending(1));
    assert_eq!(views.step(Event::Gone(1)), vec![Effect::Open(4)]);
    assert_eq!(views.shown(), vec![2, 4]);
}

#[test]
fn events_the_spec_doesnt_allow_change_nothing() {
    let mut views = Views::new(LIMIT);
    for event in [
        Event::Ready(9),
        Event::Named(9),
        Event::Ending(9),
        Event::Gone(9),
        Event::Opened(9),
        Event::Failed(9),
    ] {
        assert_eq!(views.step(event), vec![], "{event:?} of an unknown session");
        assert_eq!(views.get(9), None);
    }
    asking(&mut views, &[1]);
    assert_eq!(views.step(Event::Connect(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Opening));
    // Gone before its teardown started.
    assert_eq!(views.step(Event::Gone(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Opening));
    views.step(Event::Opened(1));
    assert_eq!(views.step(Event::Opened(1)), vec![]);
    assert_eq!(views.step(Event::Failed(1)), vec![]);
    assert_eq!(views.get(1), Some(ViewState::Open));
    views.step(Event::Ending(1));
    assert_eq!(views.step(Event::Ending(1)), vec![]);
    assert_eq!(views.step(Event::Gone(1)), vec![]);
    assert_eq!(views.get(1), None);
    assert_eq!(views.step(Event::Gone(1)), vec![]);
}

#[test]
fn a_waiting_session_gets_no_answer_to_opened_or_failed() {
    let mut views = full(1);
    asking(&mut views, &[2]);
    assert_eq!(views.step(Event::Opened(2)), vec![]);
    assert_eq!(views.step(Event::Failed(2)), vec![]);
    assert_eq!(views.get(2), Some(ViewState::Waiting));
}
