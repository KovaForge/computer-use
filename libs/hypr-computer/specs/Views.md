## Views

`Views.tla` models the live views' slots and their waiting queue. Each session's screen shows as a window on the user's desktop, at most `Limit` at a time (`domain::view::LIMIT`, 4). A session asks for its view once its screen is ready and its agent has said its name, in either order. With room, the view opens: the desktop places it, the screen opens it, and the answer is that it opened or that it failed. A view that failed isn't tried again. With `Limit` views shown, the session waits in a queue and gets the next slot that frees, the one that has waited longest first. A slot frees when a view fails to open, or when a shown session is gone. A session that starts ending keeps its view until it is gone, since its window is still on the desktop, and leaves the queue.

The danger is in handing slots on: every way a slot frees must give it to the next ready session at once, and never to one that can't use it.

The session lifecycle is `SessionLifecycle`'s, cut down to what views care about: `"Starting"` (no ready screen yet), `"Ready"`, `"Ending"` (its teardown has started, its screen is still up) and `"Absent"`. The configs use `Limit = 2` with 4 sessions, which reaches every case the real limit of 4 does (a full set of views, and two sessions in the queue) and keeps TLC to seconds. `Limit = 4` with 6 sessions also passes: 3 million distinct states, about 13 minutes with 4 workers, too slow for CI.

### Properties

| Property | In plain words |
| --- | --- |
| `NeverMoreThanTheLimit` | Never more than `Limit` views are shown, ones still opening included |
| `NoViewForAGoneSession` | A session that is gone has no view and isn't waiting for one |
| `OnlyReadyNamedSessionsHaveViews` | Only a session whose screen was ready and whose agent said its name ever has a view or waits for one |
| `TheQueueIsTheWaiting` | The queue holds exactly the waiting sessions, each once |
| `NoWaitWhileASlotIsFree` | No ready session waits while a slot is free: a freed slot is handed on in the step that frees it |
| `FreedSlotGoesToTheNextWaiting` | A waiting session gets a slot only when it has waited longest |
| `AFailedViewStaysFailed` | A view that failed isn't tried again while its session lasts |
| `NeverWaitsForeverWhileASlotIsFree` | A session waiting while a slot is free is shown, or ends |
| `EveryViewIsAnswered` | A view being opened opens or fails, or its session goes |

The last two hold under the assumptions in `Fairness`: the desktop answers, and a session that is ending is gone in the end. Nothing is assumed about agents: they connect, say their name and end at any moment, or never. A shown agent may keep its view for ever, and then the ones waiting wait for ever; that is the limit, not a bug.

### The bugs it catches

| Config | The real bug | Property it violates |
| --- | --- | --- |
| `FailedOpenKeepsSlot.cfg` | A view that failed to open stopped counting, but nothing gave its slot on: the waiting agents got it only when some session ended, which may be never. Found in review of the live-view stack (#27), fixed in 503f881. | `NoWaitWhileASlotIsFree` |
| `EndingTakesSlot.cfg` | A waiting session that was ending stayed in the queue, and a freed slot could go to it. It didn't open, being no longer ready, so the slot stayed free while a ready agent behind it waited. Fixed in the same commit. | `NoWaitWhileASlotIsFree` |

TLC's counterexample for `FailedOpenKeepsSlot`: two sessions connect and ask, filling both slots; a third asks and waits; the first view fails (`ViewFailed`): one view is shown, a slot is free, and the third still waits. For `EndingTakesSlot`: with both slots taken, a third session waits, then starts ending (`End`) and stays at the head of the queue; a fourth waits behind it; a view fails, its slot goes to the ending session, which opens nothing, and the fourth waits with a slot free.

Each property was checked to catch a change that breaks it: counting `<=` against the limit, keeping a gone session's view, opening before the name, waiting outside the queue, handing the slot to the last waiter, retrying a failed view, and dropping the fairness on the desktop's answers each make TLC fail on that property. `NeverWaitsForeverWhileASlotIsFree` fails on `FailedOpenKeepsSlot` once `NoWaitWhileASlotIsFree` is left out.

### Rust names

The Rust state machine is `domain::view::Views<K>`, keyed by session id, with one pure `step(&mut self, Event<K>) -> Vec<Effect<K>>`; the top of `rust/crates/domain/tests/view.rs` documents it in full. It holds `view` (`ViewState`), `queue` (`waiting()`), and as much of `session` and `named` as it needs. The daemon steps it from `rust/crates/daemon/src/owner/views.rs` and keeps why a view failed.

| Action in the spec | Rust event | Effect |
| --- | --- | --- |
| `Connect` | `Event::Connect`, when the session is created | none |
| `ScreenReady` | `Event::Ready`, from the lifecycle's `ScreenReady` | `Effect::Open`, or `Effect::Wait` with `Limit` shown, if the agent is named |
| `Introduce` | `Event::Named`, at the agent's first request | `Effect::Open` or `Effect::Wait`, if the screen is ready |
| `ViewOpened`, `ViewFailed` | `Event::Opened`, `Event::Failed`: how placing and opening the view went | `Effect::Open` for the session that waited longest, on `Failed` |
| `End` | `Event::Ending`, at the lifecycle's `Teardown` effect | none |
| `Gone` | `Event::Gone`, when the teardown is done | `Effect::Open` for the session that waited longest, if a slot freed |

`ViewState` is the spec's `view`: `NotAsked` is `"None"`. Events the spec doesn't allow in a state, and events for a session that is gone, change nothing and emit no effect. `rust/crates/domain/tests/view_spec.rs` property-tests `step` against every property above, for limits from 1 to 4 with two more sessions than the limit; it fails on each of the two bugs when it is put back into `step`.

### Left out

- **The lifecycle.** Starting screens, readiness and teardown are `SessionLifecycle`'s; a session here is starting, ready, ending or gone.
- **A view the desktop lost.** When Hyprland restarts or the user closes a view's window, the view still holds its slot; `hypr-computer watch` opens it again. The model has no step for it: the slot doesn't change hands.
- **Which desktop.** Finding Hyprland, and finding it again after it restarts, is the `Desktop` port's; here the desktop only answers.
- **Time.** The desktop may take as long as it likes to answer, as long as it does.
