------------------------------- MODULE Views -------------------------------
(***************************************************************************)
(* The live views: each session's screen shown as a window on the user's   *)
(* desktop, at most Limit at a time.                                       *)
(*                                                                         *)
(* A session asks for its view once its screen is ready and its agent has  *)
(* said its name, in either order.  With fewer than Limit views shown, it  *)
(* opens: the desktop places it, the screen opens it, and the desktop      *)
(* answers that it opened or that it failed.  A view that failed isn't     *)
(* tried again.  With Limit shown, the session waits in a queue, and gets  *)
(* the next slot that frees, the one that waited longest first.  A slot    *)
(* frees when a view fails, or when a shown session is gone; a session     *)
(* that is ending keeps its view until it is gone, and leaves the queue.   *)
(*                                                                         *)
(* The session lifecycle is SessionLifecycle's, cut down to what views     *)
(* care about: "Starting" (no ready screen yet), "Ready", "Ending" (torn   *)
(* down, its screen still up) and "Absent" (gone).                         *)
(*                                                                         *)
(* Each action is one event of the Rust state machine, or one step of the  *)
(* world.  Views.md maps every name here to its Rust name.                 *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Sessions,               \* session slots: how many agents the model lets connect at once
    Limit,                  \* how many views are shown at once, at most (domain::view::LIMIT)
    FailedOpenKeepsSlot,    \* bug switch, see ViewFailed.   FALSE in the correct design
    EndingTakesSlot         \* bug switch, see End.          FALSE in the correct design

ASSUME Limit \in Nat \ {0}
ASSUME \A b \in {FailedOpenKeepsSlot, EndingTakesSlot} : b \in BOOLEAN

VARIABLES
    session,    \* lifecycle: "Absent", "Starting", "Ready" or "Ending"
    named,      \* daemon: the agent has said its name (its first request)
    view,       \* daemon: "None", "Opening", "Open", "Waiting" or "Failed"
    queue       \* daemon: the waiting sessions, the one that waited longest first

vars == <<session, named, view, queue>>

\* "None":    not asked for: the screen isn't ready or the agent hasn't said its name, or it left the queue.
\* "Opening": given a slot; the desktop is placing it and the screen opening it.  It counts towards Limit.
\* "Open":    on the user's desktop.  It counts towards Limit.
\* "Waiting": asked for while Limit were shown; it is in the queue.
\* "Failed":  it couldn't open.  It isn't tried again and doesn't count.
ViewStates == {"None", "Opening", "Open", "Waiting", "Failed"}

Shown(v) == {s \in Sessions : v[s] \in {"Opening", "Open"}}

Room(v) == Cardinality(Shown(v)) < Limit

InQueue(s) == \E i \in 1..Len(queue) : queue[i] = s

Without(q, s) == SelectSeq(q, LAMBDA x : x # s)

TypeOK ==
    /\ session \in [Sessions -> {"Absent", "Starting", "Ready", "Ending"}]
    /\ named   \in [Sessions -> BOOLEAN]
    /\ view    \in [Sessions -> ViewStates]
    /\ queue   \in Seq(Sessions)

Init ==
    /\ session = [s \in Sessions |-> "Absent"]
    /\ named   = [s \in Sessions |-> FALSE]
    /\ view    = [s \in Sessions |-> "None"]
    /\ queue   = <<>>

-----------------------------------------------------------------------------
\* Session s asks for its view, if, after this step, its screen is ready, its agent has said its name and it has
\* none yet: it opens if there is room, or else it waits at the end of the queue.  `st` and `nm` are s's session
\* and named after this step.
Ask(s, st, nm) ==
    IF st = "Ready" /\ nm /\ view[s] = "None"
    THEN IF Room(view)
         THEN /\ view'  = [view EXCEPT ![s] = "Opening"]
              /\ queue' = queue
         ELSE /\ view'  = [view EXCEPT ![s] = "Waiting"]
              /\ queue' = Append(queue, s)
    ELSE UNCHANGED <<view, queue>>

\* A slot may have freed in this step: the session that waited longest gets it, in the same step.  `v` and `q`
\* are the view and the queue after the rest of the step.  The head of the queue is always ready in the correct
\* design; a head that isn't (see EndingTakesSlot) is dropped from the queue and opens nothing.
HandOn(v, q) ==
    IF q # <<>> /\ Room(v)
    THEN /\ view'  = [v EXCEPT ![Head(q)] = IF session'[Head(q)] = "Ready" THEN "Opening" ELSE "None"]
         /\ queue' = Tail(q)
    ELSE /\ view'  = v
         /\ queue' = q

\* An agent connects; its screen starts.
Connect(s) ==
    /\ session[s] = "Absent"
    /\ session' = [session EXCEPT ![s] = "Starting"]
    /\ named'   = [named EXCEPT ![s] = FALSE]
    /\ UNCHANGED <<view, queue>>

\* Its screen is ready (SessionLifecycle's ScreenReady).
ScreenReady(s) ==
    /\ session[s] = "Starting"
    /\ session' = [session EXCEPT ![s] = "Ready"]
    /\ Ask(s, "Ready", named[s])
    /\ UNCHANGED named

\* Its agent makes its first request, which names it.
Introduce(s) ==
    /\ session[s] \in {"Starting", "Ready", "Ending"}
    /\ ~named[s]
    /\ named' = [named EXCEPT ![s] = TRUE]
    /\ Ask(s, session[s], TRUE)
    /\ UNCHANGED session

\* The desktop placed the view and the screen opened it.
ViewOpened(s) ==
    /\ view[s] = "Opening"
    /\ view' = [view EXCEPT ![s] = "Open"]
    /\ UNCHANGED <<session, named, queue>>

\* BUG SWITCH FailedOpenKeepsSlot.
\* Correct: a view that fails to open hands its slot to the session that waited longest, at once.
\* Bug:     the failed view no longer counted, but nothing gave its slot on: the waiting agents got it only when
\*          some session ended, which may be never.  Fixed in 503f881 ("a view that fails or a session that ends
\*          hands its room on"), found in review of the live-view stack (#27).
\*
\* The desktop couldn't place the view, or the screen couldn't open it.  Its session goes on without one.
ViewFailed(s) ==
    /\ view[s] = "Opening"
    /\ UNCHANGED <<session, named>>
    /\ IF FailedOpenKeepsSlot
       THEN /\ view'  = [view EXCEPT ![s] = "Failed"]
            /\ queue' = queue
       ELSE HandOn([view EXCEPT ![s] = "Failed"], queue)

\* BUG SWITCH EndingTakesSlot.
\* Correct: a session that starts ending leaves the queue: it will never be shown.
\* Bug:     it stayed in the queue, and a slot that freed could go to it.  It didn't open, being no longer ready,
\*          and the slot stayed free while a ready agent behind it waited.  Fixed in 503f881, with the other.
\*
\* The session starts ending: its agent disconnected, its screen failed or crashed.  A view shown keeps its slot
\* until the session is gone: its window is still on the desktop.
End(s) ==
    /\ session[s] \in {"Starting", "Ready"}
    /\ session' = [session EXCEPT ![s] = "Ending"]
    /\ IF EndingTakesSlot
       THEN UNCHANGED <<view, queue>>
       ELSE /\ view'  = [view EXCEPT ![s] = IF @ = "Waiting" THEN "None" ELSE @]
            /\ queue' = Without(queue, s)
    /\ UNCHANGED named

\* The session is gone, its screen and view with it (SessionLifecycle's TeardownDone).  Its slot, if it had one,
\* goes to the session that waited longest.
Gone(s) ==
    /\ session[s] = "Ending"
    /\ session' = [session EXCEPT ![s] = "Absent"]
    /\ named'   = [named EXCEPT ![s] = FALSE]
    /\ HandOn([view EXCEPT ![s] = "None"], Without(queue, s))

SessionNext(s) ==
    \/ Connect(s)
    \/ ScreenReady(s)
    \/ Introduce(s)
    \/ ViewOpened(s)
    \/ ViewFailed(s)
    \/ End(s)
    \/ Gone(s)

Next == \E s \in Sessions : SessionNext(s)

-----------------------------------------------------------------------------
(***************************************************************************)
(* Fairness: what is guaranteed to happen, sooner or later.                *)
(*                                                                         *)
(*  - The desktop answers: a view being opened opens or fails.             *)
(*  - A session that is ending is gone (its teardown is bounded).          *)
(*                                                                         *)
(* Nothing is assumed about agents: Connect, Introduce and End happen at   *)
(* any allowed moment, or never.  In particular a shown agent may keep its *)
(* view for ever, and then the ones waiting wait for ever: that is the     *)
(* limit, not a bug.                                                       *)
(***************************************************************************)
Fairness ==
    \A s \in Sessions :
        /\ WF_vars(ViewOpened(s) \/ ViewFailed(s))
        /\ WF_vars(Gone(s))

Spec == Init /\ [][Next]_vars /\ Fairness

-----------------------------------------------------------------------------
\* Safety: what must never happen.

\* Never more than Limit views are shown, opening ones included.
NeverMoreThanTheLimit ==
    Cardinality(Shown(view)) <= Limit

\* A session that is gone has no view, and isn't waiting for one.
NoViewForAGoneSession ==
    \A s \in Sessions : session[s] = "Absent" => view[s] = "None" /\ ~InQueue(s)

\* A view is asked for only by a session whose screen was ready and whose agent said its name; one that ended
\* before that never gets one.
OnlyReadyNamedSessionsHaveViews ==
    \A s \in Sessions : view[s] # "None" => named[s] /\ session[s] \in {"Ready", "Ending"}

\* The queue is exactly the waiting sessions, each once.
TheQueueIsTheWaiting ==
    /\ \A i, j \in 1..Len(queue) : queue[i] = queue[j] => i = j
    /\ \A s \in Sessions : InQueue(s) <=> view[s] = "Waiting"

\* A freed slot goes to a waiting session at once: no ready session waits while a slot is free.
NoWaitWhileASlotIsFree ==
    Room(view) => ~\E s \in Sessions : view[s] = "Waiting" /\ session[s] = "Ready"

\* ... and to the next one: a waiting session is given a slot only when it has waited longest.
FreedSlotGoesToTheNextWaiting ==
    [][\A s \in Sessions : view[s] = "Waiting" /\ view'[s] = "Opening" => queue # <<>> /\ s = Head(queue)]_vars

\* A view that failed isn't tried again while its session lasts.
AFailedViewStaysFailed ==
    [][\A s \in Sessions : view[s] = "Failed" /\ session'[s] # "Absent" => view'[s] = "Failed"]_vars

-----------------------------------------------------------------------------
\* Liveness: what must happen in the end, given Fairness.

\* A session never waits for ever while a slot is free: it is shown, or it ends.
NeverWaitsForeverWhileASlotIsFree ==
    \A s \in Sessions :
        (view[s] = "Waiting" /\ session[s] = "Ready" /\ Room(view)) ~> (view[s] # "Waiting" \/ session[s] # "Ready")

\* A view being opened opens or fails, or its session goes.
EveryViewIsAnswered ==
    \A s \in Sessions : view[s] = "Opening" ~> view[s] # "Opening"

=============================================================================
