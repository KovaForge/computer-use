//! Feature #8: Interactive Human-in-the-Loop Handoff (`request_takeover`).
//!
//! End-to-end black-box tests through the real daemon, shim, screen, fake
//! Hyprland desktop (`view_support`), private D-Bus notification service
//! (`spec29`), and `hypr-computer` CLI, plus pure `domain` state-machine tests.
#![forbid(unsafe_code)]

#[path = "../spec29/mod.rs"]
mod spec29;
#[path = "../spec30/mod.rs"]
mod spec30;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::thread;
use std::time::{Duration, Instant};

use domain::notice::{
    Answer as NoticeAnswer, Effect as NoticeEffect, Event as NoticeEvent, Notice, Notices,
};
use domain::takeover::{
    Control, Effect as TakeOverEffect, Event as TakeOverEvent, Key, Request, TakeOvers,
};
use serde_json::{Value, json};
use spec29::{Bus, Mode, Notifications, Notify};
use spec30::TIMEOUT;
use support::{Daemon, Env, Shim};
use view_support::{Desktop, USER_WORKSPACE, VIEWS_WORKSPACE};

#[cfg(test)]
mod lab {
    use super::*;

    /// A real daemon connected to BOTH the fake Hyprland/Wayland desktop AND a
    /// private D-Bus notification service so takeover notifications, action
    /// buttons, workspace switches, live views, and CLI commands all work together.
    pub(super) struct Lab {
        // Dropped in order: daemon first, then notification service & bus, then desktop.
        pub(super) daemon: Daemon,
        pub(super) notifications: Notifications,
        _bus: Bus,
        pub(super) desk: Desktop,
        connected: u64,
    }

    impl Lab {
        pub(super) fn start(extra_env: &[(&str, &str)]) -> Self {
            let desk = Desktop::new();
            let bus = Bus::start(&desk.env.path("bus"));
            let notifications = Notifications::start(&bus.address, Mode::Up);
            let mut cmd = desk.command(&support::daemon_bin());
            cmd.env("DBUS_SESSION_BUS_ADDRESS", &bus.address);
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            let daemon = Daemon::spawn(&desk.env, cmd, "daemon.log");
            Self {
                daemon,
                notifications,
                _bus: bus,
                desk,
                connected: 0,
            }
        }

        pub(super) fn agent(&mut self, name: &str) -> LabAgent {
            self.connected += 1;
            let session = self.connected;
            let mut child = self
                .desk
                .command(&support::shim_bin())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let (tx, lines) = std::sync::mpsc::channel();
            thread::spawn(move || {
                use std::io::{BufRead, BufReader};
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
            let mut agent = LabAgent {
                stdin: child.stdin.take(),
                child,
                lines,
                next_id: 0,
                early: std::collections::HashMap::new(),
                session,
            };
            let init_id = agent.begin_request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": name, "version": "1.0.0"}
                }),
            );
            let init = agent.answer(init_id, TIMEOUT);
            assert!(init.get("error").is_none(), "initialize failed: {init}");
            agent.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
            // Open session + screen + live view via first screenshot.
            let shot_id = agent.begin("screenshot", json!({}));
            let shot = agent.finish(shot_id, TIMEOUT);
            assert!(!shot.is_error(), "initial screenshot failed: {}", shot.raw);
            self.wait_view(session);
            agent
        }

        pub(super) fn wait_view(&self, session: u64) -> String {
            let suffix = format!("(session {session})");
            let mut found = None;
            let ok = spec30::wait_until(TIMEOUT, || {
                found = self
                    .desk
                    .mapped_views()
                    .into_iter()
                    .find(|w| w.title.ends_with(&suffix))
                    .and_then(|w| w.address);
                found.is_some()
            });
            assert!(
                ok,
                "session {session} has no live view\n{}",
                self.desk.report(&self.daemon)
            );
            found.unwrap()
        }

        pub(super) fn status(&self) -> String {
            let out = self.desk.hypr_computer(&["status"]);
            assert!(
                out.status.success(),
                "status failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        pub(super) fn wait_status_contains(&self, needle: &str) -> String {
            let mut last = String::new();
            let ok = spec30::wait_until(TIMEOUT, || {
                last = self.status();
                last.contains(needle)
            });
            assert!(
                ok,
                "status never contained {needle:?}; last status:\n{last}\ndaemon log:\n{}",
                self.daemon.log()
            );
            last
        }

        pub(super) fn wait_takeover_notice(&self, needle: &str) -> (u32, Notify) {
            let is_takeover = |n: &Notify| {
                n.replaces_id == 0
                    && n.action_keys().contains(&"take_over")
                    && n.action_keys().contains(&"cancel")
                    && n.text().contains(needle)
                    && n.id.is_some()
            };
            let all = self.notifications.wait_for(
                &format!("a takeover notice containing {needle:?}"),
                |list| list.iter().any(is_takeover),
            );
            let found = all.into_iter().find(is_takeover).unwrap();
            (found.id.unwrap(), found)
        }

        pub(super) fn wait_replacement_of(&self, id: u32) -> Notify {
            let all = self
                .notifications
                .wait_for(&format!("a replacement for notice {id}"), |list| {
                    list.iter().any(|n| n.replaces_id == id)
                });
            all.into_iter().find(|n| n.replaces_id == id).unwrap()
        }

        pub(super) fn run_cli(&self, args: &[&str]) -> String {
            let out = self.desk.hypr_computer(args);
            assert!(
                out.status.success(),
                "`hypr-computer {}` failed: {}{}",
                args.join(" "),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        }
    }

    pub(super) struct LabAgent {
        child: std::process::Child,
        stdin: Option<std::process::ChildStdin>,
        lines: std::sync::mpsc::Receiver<String>,
        next_id: u64,
        early: std::collections::HashMap<u64, Value>,
        pub(super) session: u64,
    }

    impl LabAgent {
        pub(super) fn send(&mut self, msg: &Value) {
            use std::io::Write;
            let stdin = self.stdin.as_mut().unwrap();
            writeln!(stdin, "{msg}").unwrap();
            stdin.flush().unwrap();
        }

        pub(super) fn begin_request(&mut self, method: &str, params: Value) -> u64 {
            self.next_id += 1;
            let id = self.next_id;
            self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
            id
        }

        pub(super) fn answer(&mut self, id: u64, timeout: Duration) -> Value {
            if let Some(msg) = self.early.remove(&id) {
                return msg;
            }
            let end = Instant::now() + timeout;
            loop {
                let left = end.saturating_duration_since(Instant::now());
                let line = self.lines.recv_timeout(left).unwrap_or_else(|e| {
                    panic!("no answer to request {id} within {timeout:?}: {e}")
                });
                let msg: Value = serde_json::from_str(&line).unwrap();
                match msg["id"].as_u64() {
                    Some(got) if got == id => return msg,
                    Some(other) => {
                        self.early.insert(other, msg);
                    }
                    None => {}
                }
            }
        }

        pub(super) fn begin(&mut self, tool: &str, arguments: Value) -> u64 {
            self.begin_request("tools/call", json!({"name": tool, "arguments": arguments}))
        }

        pub(super) fn finish(&mut self, id: u64, timeout: Duration) -> spec30::Reply {
            spec30::Reply {
                raw: self.answer(id, timeout),
            }
        }
    }

    impl Drop for LabAgent {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

use lab::Lab;

// ---------------------------------------------------------------------------
// Pure domain state-machine tests (no I/O, no desktop)
// ---------------------------------------------------------------------------

#[test]
fn domain_takeover_request_lifecycle_matches_tla_spec() {
    let mut t: TakeOvers<u32> = TakeOvers::new();
    t.step(TakeOverEvent::Connect(1));
    t.step(TakeOverEvent::Connect(2));
    assert_eq!(t.request(1), Some(Request::None));

    // Request takeover -> Pending; control stays Agent (OnlyTheUserTakesOver).
    assert_eq!(t.step(TakeOverEvent::RequestTakeOver(1)), vec![]);
    assert_eq!(t.request(1), Some(Request::Pending));
    assert_eq!(t.get(1).unwrap().control, Control::Agent);

    // No tool call can run while request is pending (NoInputDuringRequest).
    assert_eq!(t.step(TakeOverEvent::ToolCall(1)), vec![]);

    // User takes over -> Active + TakenOver.
    assert_eq!(
        t.step(TakeOverEvent::Take(1)),
        vec![TakeOverEffect::TakenOver(1)]
    );
    assert_eq!(t.request(1), Some(Request::Active));
    assert_eq!(t.get(1).unwrap().control, Control::User);

    // Cancel and Timeout are ignored once Active (cannot interrupt human takeover).
    assert_eq!(t.step(TakeOverEvent::CancelRequest(1)), vec![]);
    assert_eq!(t.step(TakeOverEvent::TimeoutRequest(1)), vec![]);
    assert_eq!(t.request(1), Some(Request::Active));

    // Double Escape hands back -> Given BEFORE RequestDone!
    assert_eq!(
        t.step(TakeOverEvent::Key(1, Key::Escape)),
        vec![TakeOverEffect::Forward(1)]
    );
    assert_eq!(
        t.step(TakeOverEvent::Key(1, Key::Escape)),
        vec![TakeOverEffect::Given(1), TakeOverEffect::RequestDone(1)]
    );
    assert_eq!(t.request(1), Some(Request::None));
    assert_eq!(t.get(1).unwrap().control, Control::Agent);

    // Stop while Active aborts the request immediately WITHOUT taking control from user!
    t.step(TakeOverEvent::RequestTakeOver(1));
    t.step(TakeOverEvent::Take(1));
    assert_eq!(
        t.step(TakeOverEvent::StopRequest(1)),
        vec![TakeOverEffect::RequestStopped(1)]
    );
    assert_eq!(t.request(1), Some(Request::None));
    assert_eq!(
        t.get(1).unwrap().control,
        Control::User,
        "user keeps screen after stop"
    );
    // Giving back after stop emits Given only, not a second RequestDone.
    assert_eq!(t.step(TakeOverEvent::Give), vec![TakeOverEffect::Given(1)]);

    // Taking session 2 while session 1 has an Active request hands back session 1 first.
    t.step(TakeOverEvent::RequestTakeOver(1));
    t.step(TakeOverEvent::Take(1));
    let effects = t.step(TakeOverEvent::Take(2));
    assert_eq!(
        effects,
        vec![
            TakeOverEffect::Given(1),
            TakeOverEffect::RequestDone(1),
            TakeOverEffect::TakenOver(2),
        ]
    );
    assert_eq!(t.taken(), Some(2));
    assert_eq!(t.request(1), Some(Request::None));
}

#[test]
fn domain_notice_takeover_and_cancel_actions_are_scoped_and_cleaned_up() {
    let mut n: Notices<(u32, u64), u32> = Notices::new();
    let k1 = (1, 1);
    let k2 = (2, 1);
    assert_eq!(
        n.step(NoticeEvent::Connect(k1)),
        vec![NoticeEffect::Show(k1)]
    );
    assert_eq!(
        n.step(NoticeEvent::Connect(k2)),
        vec![NoticeEffect::Show(k2)]
    );
    n.step(NoticeEvent::Shown(k1, 10));
    n.step(NoticeEvent::Shown(k2, 20));

    // Cancel on k1 cancels ONLY k1.
    assert_eq!(
        n.step(NoticeEvent::Answer(10, NoticeAnswer::Cancel)),
        vec![NoticeEffect::Cancel(k1)]
    );
    assert_eq!(n.get(k1), Some(Notice::Answered));
    assert_eq!(n.get(k2), Some(Notice::Shown(20)));

    // TakeOver on k2 takes over ONLY k2.
    assert_eq!(
        n.step(NoticeEvent::Answer(20, NoticeAnswer::TakeOver)),
        vec![NoticeEffect::TakeOver(k2)]
    );
    assert_eq!(n.get(k2), Some(Notice::Answered));

    // Late answer after Disconnect is replaced immediately (NoNoticeOutlivesItsSession).
    let k3 = (1, 2);
    assert_eq!(
        n.step(NoticeEvent::Connect(k3)),
        vec![NoticeEffect::Show(k3)]
    );
    assert_eq!(n.step(NoticeEvent::Disconnect(k3)), vec![]);
    assert_eq!(n.get(k3), Some(Notice::Ending));
    assert_eq!(
        n.step(NoticeEvent::Shown(k3, 30)),
        vec![NoticeEffect::Done(k3, 30)]
    );
    assert_eq!(n.get(k3), None);
}

// ---------------------------------------------------------------------------
// End-to-end daemon + Hyprland + D-Bus notification + CLI tests
// ---------------------------------------------------------------------------

#[test]
fn notification_take_over_button_shows_views_takes_over_and_returns_screenshot() {
    let mut lab = Lab::start(&[]);
    assert_eq!(lab.desk.hypr.world().shown_workspace, USER_WORKSPACE);
    let mut agent = lab.agent("alpha");

    let call = agent.begin(
        "request_takeover",
        json!({"reason": "Enter 2FA\ncode\x1b\x07now"}),
    );

    // Notification arrives with sanitized single-line reason and both action buttons.
    let (note_id, notify) = lab.wait_takeover_notice("Agent needs your help: Enter 2FA code now");
    assert!(
        !notify.summary.contains('\n') && !notify.summary.contains('\x1b'),
        "notification summary must be sanitized single line: {notify:#?}"
    );
    assert_eq!(
        notify.actions,
        vec![
            "take_over".to_owned(),
            "Take over".to_owned(),
            "cancel".to_owned(),
            "Cancel".to_owned(),
        ]
    );
    assert_eq!(notify.expire_timeout, 0);

    // `hypr-computer status` clearly shows waiting for takeover + sanitized reason.
    let status = lab.wait_status_contains("waiting for takeover");
    assert!(
        status.contains("alpha (session 1): waiting for takeover"),
        "{status}"
    );
    assert!(status.contains("Enter 2FA code now"), "{status}");

    // Clicking "Take over" switches to WS10 (`show_views`) and takes over session 1.
    lab.notifications.press(note_id, "take_over");
    assert!(
        spec30::wait_until(TIMEOUT, || {
            lab.desk.hypr.world().shown_workspace == VIEWS_WORKSPACE
        }),
        "clicking Take over must switch to workspace {VIEWS_WORKSPACE}; got {}",
        lab.desk.hypr.world().shown_workspace
    );
    lab.wait_status_contains("alpha (session 1): taken over");

    // Handing back via double Escape in the view completes the tool call with a fresh screenshot.
    // Click once first so the fake host compositor gives the view keyboard focus.
    let view_addr = lab.wait_view(agent.session);
    lab.desk
        .host
        .click(&view_addr, (100.0, 100.0), view_support::host::BTN_LEFT)
        .unwrap();
    lab.desk
        .host
        .keys(&view_addr, &["Escape", "Escape"])
        .unwrap();

    let reply = agent.finish(call, TIMEOUT);
    assert!(!reply.is_error(), "expected handback ok: {}", reply.raw);
    assert!(
        reply.says_taken_over(),
        "reply must confirm takeover handback: {}",
        reply.raw
    );
    let shot = reply.image();
    assert_eq!((shot.width, shot.height), (1280, 800));
    lab.wait_status_contains("alpha (session 1): working");
}

#[test]
fn notification_take_over_from_another_workspace_switches_to_ws10_and_focuses_requesting_agent() {
    let mut lab = Lab::start(&[]);
    let _alpha = lab.agent("alpha");
    let mut beta = lab.agent("beta");
    let alpha_view = lab.wait_view(1);
    let beta_view = lab.wait_view(beta.session);

    // User looks at alpha on WS10, then switches away to workspace 2.
    lab.desk.hypr.user_shows_workspace(VIEWS_WORKSPACE);
    assert!(lab.desk.hypr.world().user_clicks(&alpha_view));
    lab.desk.hypr.user_shows_workspace("2");
    assert_eq!(lab.desk.hypr.world().shown_workspace, "2");

    // Beta requests takeover while the user is on workspace 2.
    let call = beta.begin("request_takeover", json!({"reason": "Approve login"}));
    let (note_id, _) = lab.wait_takeover_notice("Agent needs your help: Approve login");

    // Clicking "Take over" switches from workspace 2 to WS10 AND focuses beta's view (not alpha).
    lab.notifications.press(note_id, "take_over");
    assert!(
        spec30::wait_until(TIMEOUT, || {
            let w = lab.desk.hypr.world();
            w.shown_workspace == VIEWS_WORKSPACE && w.focused.as_deref() == Some(beta_view.as_str())
        }),
        "Take over must switch from workspace 2 to {VIEWS_WORKSPACE} and focus beta ({beta_view}); \
         state: {}",
        lab.desk.hypr.report()
    );
    assert!(
        lab.desk.hypr.world().not_understood.is_empty(),
        "Hyprland must understand every Lua dispatch: {:?}",
        lab.desk.hypr.world().not_understood
    );
    lab.wait_status_contains("beta (session 2): taken over");

    // Handing back via double Escape on beta's view completes the call.
    lab.desk
        .host
        .click(&beta_view, (100.0, 100.0), view_support::host::BTN_LEFT)
        .unwrap();
    lab.desk
        .host
        .keys(&beta_view, &["Escape", "Escape"])
        .unwrap();

    let reply = beta.finish(call, TIMEOUT);
    assert!(!reply.is_error(), "expected handback ok: {}", reply.raw);
    assert!(reply.says_taken_over(), "{}", reply.raw);
    let shot = reply.image();
    assert_eq!((shot.width, shot.height), (1280, 800));
}

#[test]
fn notification_cancel_button_declines_immediately_without_screenshot() {
    let mut lab = Lab::start(&[]);
    let mut agent = lab.agent("alpha");

    let call = agent.begin("request_takeover", json!({"reason": "Solve CAPTCHA"}));
    let (note_id, _) = lab.wait_takeover_notice("Agent needs your help: Solve CAPTCHA");

    lab.notifications.press(note_id, "cancel");

    let reply = agent.finish(call, TIMEOUT);
    assert!(
        reply.is_error(),
        "declined takeover must be tool error: {}",
        reply.raw
    );
    assert!(
        reply.raw.get("error").is_none(),
        "declined takeover must be tool error, not protocol error: {}",
        reply.raw
    );
    assert!(
        reply.text().contains("User declined takeover."),
        "expected decline message: {}",
        reply.raw
    );
    let has_image = reply.raw["result"]["content"]
        .as_array()
        .is_some_and(|c| c.iter().any(|b| b["type"] == "image"));
    assert!(
        !has_image,
        "declined takeover must not include screenshot: {}",
        reply.raw
    );
    lab.wait_status_contains("alpha (session 1): working");
}

#[test]
fn cli_take_and_give_fulfills_request_without_clicking_notification() {
    let mut lab = Lab::start(&[]);
    let mut agent = lab.agent("alpha");

    let call = agent.begin(
        "request_takeover",
        json!({"reason": "Sign in to bank", "screenshot": true}),
    );
    let (note_id, _) = lab.wait_takeover_notice("Agent needs your help: Sign in to bank");
    lab.wait_status_contains("alpha (session 1): waiting for takeover");

    // User fulfills via CLI without clicking the notification.
    lab.run_cli(&["take", "alpha"]);
    lab.wait_status_contains("alpha (session 1): taken over");

    // The pending takeover notification is replaced with a short-lived notice so it doesn't linger.
    let replacement = lab.wait_replacement_of(note_id);
    assert!(
        replacement.expire_timeout > 0,
        "replacement notice must expire: {replacement:#?}"
    );
    assert!(
        replacement.actions.is_empty(),
        "replacement notice must have no buttons: {replacement:#?}"
    );

    lab.run_cli(&["give"]);
    let reply = agent.finish(call, TIMEOUT);
    assert!(!reply.is_error(), "{}", reply.raw);
    assert!(reply.says_taken_over(), "{}", reply.raw);
    let shot = reply.image();
    assert_eq!((shot.width, shot.height), (1280, 800));

    // Also verify `screenshot: false` omits the image.
    let call2 = agent.begin(
        "request_takeover",
        json!({"reason": "Confirm payment", "screenshot": false}),
    );
    lab.wait_status_contains("alpha (session 1): waiting for takeover");
    lab.run_cli(&["take", "alpha"]);
    lab.run_cli(&["give"]);
    let reply2 = agent.finish(call2, TIMEOUT);
    assert!(!reply2.is_error(), "{}", reply2.raw);
    let has_image = reply2.raw["result"]["content"]
        .as_array()
        .is_some_and(|c| c.iter().any(|b| b["type"] == "image"));
    assert!(
        !has_image,
        "screenshot: false must omit image: {}",
        reply2.raw
    );
}

#[test]
fn stop_aborts_pending_and_active_takeover_requests_immediately() {
    let mut lab = Lab::start(&[]);
    let mut agent = lab.agent("alpha");

    // 1. Stop while waiting (Pending) aborts immediately and cleans up notice.
    let call1 = agent.begin("request_takeover", json!({"reason": "Pending help"}));
    let (note1, _) = lab.wait_takeover_notice("Agent needs your help: Pending help");
    lab.wait_status_contains("alpha (session 1): waiting for takeover");

    let start = Instant::now();
    lab.run_cli(&["stop"]);
    let reply1 = agent.finish(call1, Duration::from_secs(5));
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "stop must abort request_takeover immediately"
    );
    assert!(reply1.is_error(), "{}", reply1.raw);
    assert!(
        reply1.text().contains("Stopped by the user"),
        "expected stopped message: {}",
        reply1.raw
    );
    let repl1 = lab.wait_replacement_of(note1);
    assert!(repl1.expire_timeout > 0, "{repl1:#?}");

    lab.run_cli(&["resume"]);

    // 2. Stop while user has ALREADY taken over (Active) aborts agent immediately
    //    WITHOUT taking control away from the user!
    let call2 = agent.begin("request_takeover", json!({"reason": "Active help"}));
    lab.wait_status_contains("alpha (session 1): waiting for takeover");
    lab.run_cli(&["take", "alpha"]);
    lab.wait_status_contains("alpha (session 1): taken over");

    lab.run_cli(&["stop"]);
    let reply2 = agent.finish(call2, Duration::from_secs(5));
    assert!(reply2.is_error(), "{}", reply2.raw);
    assert!(
        reply2.text().contains("Stopped by the user"),
        "{}",
        reply2.raw
    );

    // User still holds the screen, so `hypr-computer give` succeeds afterwards.
    let gave = lab.run_cli(&["give"]);
    assert!(gave.contains("alpha (session 1)"), "{gave}");
}

#[test]
fn timeout_cleans_up_notice_and_returns_timeout_error() {
    let mut lab = Lab::start(&[("HYPR_COMPUTER_TAKEOVER_TIMEOUT_MS", "800")]);
    let mut agent = lab.agent("alpha");

    let call = agent.begin(
        "request_takeover",
        json!({"reason": "Waiting to expire", "timeout_s": 30}),
    );
    let (note_id, _) = lab.wait_takeover_notice("Agent needs your help: Waiting to expire");

    let reply = agent.finish(call, Duration::from_secs(10));
    assert!(
        reply.is_error(),
        "timeout must be tool error: {}",
        reply.raw
    );
    assert!(
        reply.text().to_lowercase().contains("timed out"),
        "expected timeout message: {}",
        reply.raw
    );
    let has_image = reply.raw["result"]["content"]
        .as_array()
        .is_some_and(|c| c.iter().any(|b| b["type"] == "image"));
    assert!(
        !has_image,
        "timed out must not include image: {}",
        reply.raw
    );

    let replacement = lab.wait_replacement_of(note_id);
    assert!(
        replacement.expire_timeout > 0 && replacement.actions.is_empty(),
        "timed-out notice must be replaced by expiring notice: {replacement:#?}"
    );
    lab.wait_status_contains("alpha (session 1): working");
}

#[test]
fn headless_session_without_live_view_returns_immediate_error() {
    let env = Env::new();
    let _daemon = Daemon::start(&env);
    let mut shim = Shim::start(&env);
    shim.initialize_as("headless-agent");
    shim.screenshot();

    let result = shim.call("request_takeover", json!({"reason": "Need help"}));
    assert_eq!(result["isError"], json!(true), "{result}");
    let text = support::text(&result).to_lowercase();
    assert!(
        text.contains("live view"),
        "headless refusal must explain no live view: {result}"
    );
}
