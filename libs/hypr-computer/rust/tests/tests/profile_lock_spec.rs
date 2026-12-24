//! #33, part 3: two sessions can't use the same profile at once. The second
//! is told plainly that it is in use, and the first goes on unaffected. The
//! profile is free again once the first session has ended, however it
//! ended: its agent left, was killed, or its daemon was. The user can't
//! delete a profile in use. Written from the spec (specs/Profiles.tla); the
//! interface is at the top of spec33/mod.rs.
//!
//! Every test here needs a browser; each passes with a SKIPPED note where no
//! Chromium-family browser is installed (or `HC_BROWSER=none`); on CI
//! (`CI=true`) they fail instead, unless `HC_BROWSER=none` is set.
#![forbid(unsafe_code)]

#[path = "../spec33/mod.rs"]
mod spec33;

use std::fs::{File, TryLockError};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use spec33::{
    BLUE, COOKIE, Env, GREEN, Reply, Shim, TIMEOUT, World, YELLOW, hypr_computer, listed,
    new_profile, wait_until,
};

/// Sends `signal` (`STOP`, `KILL`, ...) to every process of the test's
/// browser running now; returns how many there were.
fn signal_browser(w: &World, signal: &str) -> usize {
    let procs = w.browser_procs();
    for p in &procs {
        let _ = Command::new("kill")
            .args([&format!("-{signal}"), &p.pid.to_string()])
            .stderr(Stdio::null())
            .status();
    }
    procs.len()
}

/// `(state, process group)` of process `pid`, from /proc/<pid>/stat.
fn state_and_group(pid: u32) -> Option<(char, i32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some((
        fields.first()?.chars().next()?,
        fields.get(2)?.parse().ok()?,
    ))
}

/// A process of the test's in another process's group. While it runs, that
/// group isn't orphaned when the daemon dies, so the kernel doesn't wake
/// (SIGCONT) and hang up (SIGHUP) the stopped processes in it.
struct GroupHolder(Child);

impl GroupHolder {
    fn join(group: i32) -> Self {
        let child = Command::new("sleep")
            .arg("600")
            .process_group(group)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        GroupHolder(child)
    }
}

impl Drop for GroupHolder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Whether someone holds the OS lock on the profile folder `dir`: the test
/// tries to take it itself, as another daemon would, and lets go at once.
fn locked(dir: &Path) -> bool {
    let folder = File::open(dir).unwrap();
    match folder.try_lock() {
        Ok(()) => false,
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(e)) => panic!("can't try the lock on {}: {e}", dir.display()),
    }
}

/// Whether `reply` refuses the profile `name` as in use.
fn in_use(reply: &Reply, name: &str) -> bool {
    let text = reply.text().to_lowercase();
    reply.is_error() && text.contains(name) && text.contains("in use")
}

/// The acceptance criterion: two sessions can't use the same profile at
/// once, with a clear error; and the first is unaffected.
#[test]
fn a_second_session_is_told_the_profile_is_in_use_and_the_first_goes_on() {
    let w = World::start();
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let mut first = w.agent();
    w.sign_in(&mut first, "work");
    let launches = w.browser.launches().len();

    let mut second = w.agent();
    let refused = second.open_in(&w.web.url("/other"), "work");
    assert!(
        in_use(&refused, "work"),
        "a second session's open_url in profile work should be refused, saying it is in use: {}",
        refused.raw
    );
    assert_eq!(
        w.browser.launches().len(),
        launches,
        "the refused call started a browser"
    );
    assert!(
        w.web.requests_for("/other").is_empty(),
        "the refused page was loaded anyway (in the first session's browser?)"
    );

    // The first session is unaffected: its page is still on its screen, and
    // it goes on in its profile.
    assert!(
        first.screenshot().shows(BLUE),
        "the first session's screen changed"
    );
    first.open_in_ok(&w.web.url("/again"), "work");
    assert!(first.screenshot().shows(GREEN));
    assert!(w.last_cookie("/again").contains(COOKIE));

    // The refused session goes on too; a fresh page has no login.
    second.open(&w.web.url("/other"));
    assert!(second.screenshot().shows(YELLOW));
    assert!(!w.last_cookie("/other").contains("hc33"));
}

/// The refused session may ask again, and gets the profile, logins and all,
/// once the first one has left.
#[test]
fn the_profile_is_free_again_when_its_session_ends() {
    let w = World::start();
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let mut first = w.agent();
    w.sign_in(&mut first, "work");
    let mut second = w.agent();
    assert!(in_use(
        &second.open_in(&w.web.url("/again"), "work"),
        "work"
    ));

    first.close_stdin();
    let mut reply = None;
    let got = wait_until(TIMEOUT, || {
        let r = second.open_in(&w.web.url("/again"), "work");
        let ok = !r.is_error();
        reply = Some(r);
        ok
    });
    assert!(
        got,
        "the profile wasn't free after its session ended: {:?}",
        reply.map(|r| r.raw)
    );
    assert!(second.screenshot().shows(GREEN));
    assert!(
        w.last_cookie("/again").contains(COOKIE),
        "the next session lost the login: {:?}",
        w.last_cookie("/again")
    );
}

/// An agent killed with kill -9 never says goodbye. Its session still ends,
/// the profile is free again, and what it signed in to is kept: the daemon
/// shuts its browser down, not the agent.
#[test]
fn the_profile_is_free_again_and_kept_when_its_agent_is_killed() {
    let w = World::start();
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let mut first = w.agent();
    w.sign_in(&mut first, "work");
    first.kill_9();
    w.wait_browsers_gone("the killed agent's session ended");

    let mut next = w.agent();
    next.open_in_ok(&w.web.url("/again"), "work");
    assert!(next.screenshot().shows(GREEN));
    assert!(
        w.last_cookie("/again").contains(COOKIE),
        "the login made before the agent was killed was lost: {:?}",
        w.last_cookie("/again")
    );
}

/// Of two sessions that ask for a profile at the same moment, exactly one
/// gets it.
#[test]
fn of_two_sessions_asking_at_once_exactly_one_gets_the_profile() {
    let w = World::start();
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let a = w.agent();
    let b = w.agent();
    let ask = |mut shim: Shim, url: String| {
        thread::spawn(move || {
            let reply = shim.open_in(&url, "work");
            (shim, reply)
        })
    };
    let ta = ask(a, w.web.url("/check"));
    let tb = ask(b, w.web.url("/again"));
    let (mut a, ra) = ta.join().unwrap();
    let (mut b, rb) = tb.join().unwrap();

    let won: Vec<bool> = [&ra, &rb].iter().map(|r| !r.is_error()).collect();
    assert_eq!(
        won.iter().filter(|w| **w).count(),
        1,
        "exactly one of two sessions asking at once should get the profile: {} / {}",
        ra.raw,
        rb.raw
    );
    let (winner, loser, colour, lost) = if won[0] {
        (&mut a, &rb, BLUE, "/again")
    } else {
        (&mut b, &ra, GREEN, "/check")
    };
    assert!(
        in_use(loser, "work"),
        "the loser should be told the profile is in use: {}",
        loser.raw
    );
    assert!(
        winner.screenshot().shows(colour),
        "the winner's page isn't shown"
    );
    assert!(
        w.web.requests_for(lost).is_empty(),
        "the loser's page was loaded anyway (in the winner's browser?)"
    );
    assert_eq!(w.browser.launches().len(), 1, "two browsers were started");
}

/// The user can't delete a profile an agent is using; once it is free, they
/// can.
#[test]
fn a_profile_in_use_cant_be_deleted() {
    let w = World::start();
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let mut a = w.agent();
    w.sign_in(&mut a, "work");

    let ran = hypr_computer(&w.env, &["profile", "delete", "work"]);
    assert_eq!(
        ran.code,
        Some(1),
        "deleting a profile in use should fail: {ran:?}"
    );
    assert!(
        ran.said().contains("work") && ran.said().contains("in use"),
        "the error should say profile work is in use: {ran:?}"
    );
    assert!(w.env.profile("work").is_dir(), "the profile was deleted");
    assert_eq!(listed(&w.env), ["work"]);
    // The agent's browser goes on with its login.
    a.open_in_ok(&w.web.url("/again"), "work");
    assert!(w.last_cookie("/again").contains(COOKIE));

    a.close_stdin();
    w.wait_browsers_gone("the session ended");
    let deleted = wait_until(TIMEOUT, || {
        hypr_computer(&w.env, &["profile", "delete", "work"]).code == Some(0)
    });
    assert!(
        deleted,
        "the profile couldn't be deleted after its session ended"
    );
    assert!(!w.env.profile("work").exists());
    assert_eq!(listed(&w.env), Vec::<String>::new());
}

/// A daemon killed with kill -9 holds nothing afterwards: the profile its
/// session had is free for the next daemon's sessions once that session's
/// browser is gone, and never used by two browsers meanwhile.
#[test]
fn the_profile_is_free_again_after_its_daemon_is_killed() {
    let mut w = World::start();
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let mut first = w.agent();
    w.sign_in(&mut first, "work");
    w.daemon().kill_9();
    drop(first);
    w.restart_daemon();

    let mut next = w.agent();
    let mut last = None;
    let got = wait_until(TIMEOUT, || {
        let r = next.open_in(&w.web.url("/again"), "work");
        let ok = !r.is_error();
        if !ok {
            assert!(
                in_use(&r, "work"),
                "while the old browser runs, the profile is in use; open_url said: {}",
                r.raw
            );
        }
        last = Some(r);
        ok
    });
    assert!(
        got,
        "after the daemon was killed the profile never became free: {:?}",
        last.map(|r| r.raw)
    );
    assert!(
        next.screenshot().shows(GREEN),
        "the page didn't open on the new session's screen"
    );
    // Exactly one browser runs now: the new session's.
    let launches = w.browser.launches();
    let running: Vec<u32> = launches
        .iter()
        .copied()
        .filter(|pid| std::path::Path::new(&format!("/proc/{pid}")).exists())
        .collect();
    assert!(
        running.len() <= 1,
        "two browsers run on the profile: {running:?}"
    );
}

/// A browser can outlive its daemon: here it is stopped (and its process
/// group held by the test, so the kernel doesn't wake it when the daemon
/// dies), so it neither notices its daemon's kill -9 nor exits with it. The profile stays in use
/// as long as that browser runs, for the next daemon's sessions too, as the
/// browser still holds the profile's lock; once it exits, the profile is
/// free.
#[test]
fn a_browser_that_outlives_its_daemon_keeps_the_profile_in_use_until_it_exits() {
    let mut w = World::start();
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let mut first = w.agent();
    w.sign_in(&mut first, "work");
    let main = *w
        .browser
        .launches()
        .first()
        .expect("no browser was started");
    let (_, group) = state_and_group(main).expect("the browser isn't running");
    let _holder = GroupHolder::join(group);
    assert!(
        signal_browser(&w, "STOP") > 0,
        "the first session's browser isn't running"
    );
    w.daemon().kill_9();
    drop(first);
    w.restart_daemon();
    assert!(
        !w.browser_procs().is_empty(),
        "the stopped browser went with its daemon; this test needs it to outlive it"
    );

    // While the old browser runs, the profile is in use, however often the
    // next daemon's sessions ask.
    let mut next = w.agent();
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        assert_eq!(
            state_and_group(main).map(|(state, _)| state),
            Some('T'),
            "the old browser should still run, stopped"
        );
        let r = next.open_in(&w.web.url("/again"), "work");
        assert!(
            in_use(&r, "work"),
            "while the old daemon's browser runs on profile work, it is in use; open_url \
             said: {}",
            r.raw
        );
        thread::sleep(Duration::from_millis(250));
    }
    assert!(
        w.web.requests_for("/again").is_empty(),
        "a page opened in the profile while the old browser ran"
    );

    // Once it exits, the profile is free, logins and all.
    signal_browser(&w, "KILL");
    w.wait_browsers_gone("the old browser was killed");
    let mut last = None;
    let got = wait_until(TIMEOUT, || {
        let r = next.open_in(&w.web.url("/again"), "work");
        let ok = !r.is_error();
        last = Some(r);
        ok
    });
    assert!(
        got,
        "the profile never became free after the old browser exited: {:?}",
        last.map(|r| r.raw)
    );
    assert!(next.screenshot().shows(GREEN));
}

/// A session keeps its profile's lock until its teardown is done, not just
/// until its agent goes: its browser may still be writing to the profile.
/// The browser here starts through a launcher that closes the copy of the
/// lock it was handed, so only the session's own copy is left; and it is
/// stopped, so the teardown waits for it to close (and then kills it).
/// Between the agent going and that, the profile stays locked; after, it is
/// free.
#[test]
fn a_session_holds_its_profiles_lock_until_its_teardown_is_done() {
    let w = World::start_with_prelude(Env::new(), "exec 5<&-");
    if !w.has_browser() {
        return;
    }
    new_profile(&w.env, "work");
    let dir = w.env.profile("work");
    let mut first = w.agent();
    w.sign_in(&mut first, "work");
    assert!(
        locked(&dir),
        "profile work isn't locked while its session uses it"
    );
    assert!(
        signal_browser(&w, "STOP") > 0,
        "the session's browser isn't running"
    );

    first.close_stdin();
    let left = Instant::now();
    thread::sleep(Duration::from_millis(500));
    // The teardown waits several seconds for the stopped browser to close.
    while left.elapsed() < Duration::from_secs(3) {
        assert!(
            !w.browser_procs().is_empty(),
            "the browser was gone already; this test needs the teardown to wait for it"
        );
        assert!(
            locked(&dir),
            "profile work was unlocked {:.1}s after its agent went, while its session's \
             browser still ran",
            left.elapsed().as_secs_f64()
        );
        thread::sleep(Duration::from_millis(100));
    }

    // The teardown ends the browser, and then lets the profile go.
    w.wait_browsers_gone("the session's teardown");
    assert!(
        wait_until(TIMEOUT, || !locked(&dir)),
        "profile work is still locked after its session's teardown"
    );
}
