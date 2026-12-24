//! #31: password managers and password prompts are never launched or shown
//! on an agent's screen, whatever the limits. Written from the spec (#31,
//! specs/Limits.tla) alone; spec31/ says what interface it assumes.
//!
//! Every password manager here is a copy of hc-test-app painted all
//! `SECRET`, a colour no other app in these tests uses, so a screenshot
//! that shows any of it has shown a password manager.
#![forbid(unsafe_code)]

#[path = "../spec31/mod.rs"]
mod spec31;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use spec31::{
    BLUE, GREEN, ORANGE, PURPLE, QUIET, SECRET, TIMEOUT, World, assert_refused, hex, quote,
    running, wait_until,
};

const NOTES: (spec31::Rgb, spec31::Rgb) = (GREEN, BLUE);
const VAULT: (spec31::Rgb, spec31::Rgb) = (SECRET, SECRET);

/// The processes running `program` now.
fn pids_of(program: &Path) -> Vec<u32> {
    let Ok(dir) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.filter_map(Result::ok)
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .filter(|pid| {
            fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|exe| exe == program)
                && running(*pid)
        })
        .collect()
}

/// Waits until no process runs `program`; whether none does.
fn all_ended(program: &Path) -> bool {
    wait_until(TIMEOUT, || pids_of(program).is_empty())
}

/// hc-test-app, started straight on the screen whose Wayland socket is
/// `socket`, as `program`, painted all `SECRET`: as an app on the screen
/// might start a prompt there, not through launch_app.
fn start_on_screen(socket: &Path, program: &Path, extra: &[&str], log: &Path) -> Child {
    std::process::Command::new(program)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("WAYLAND_DISPLAY", socket)
        .args(["--top", &hex(SECRET), "--bottom", &hex(SECRET), "--log"])
        .arg(log)
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

struct Reaped(Vec<Child>);

impl Drop for Reaped {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn a_password_manager_is_never_launched_limits_or_not() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let names = [
        "keepassxc",
        "KeePassXC",
        "1password",
        "bitwarden",
        "pinentry-gnome3",
        "hyprpolkitagent",
    ];
    for name in names {
        let (reply, app) = agent.try_launch(&world.env, name, VAULT, &[]);
        assert_refused(&reply, "password", &format!("launch_app of {name}"));
        thread::sleep(Duration::from_millis(300));
        assert!(!app.log.exists(), "{name} was launched");
    }

    // Naming one in a limit doesn't let it in either.
    world.user_runs(&["allow", "keepassxc,notes"]);
    let (reply, app) = agent.try_launch(&world.env, "keepassxc", VAULT, &[]);
    assert_refused(
        &reply,
        "password",
        "launch_app of keepassxc under `allow keepassxc`",
    );
    let notes = agent.launch(&world.env, "notes", NOTES);
    agent.click_reaches(&notes);
    thread::sleep(QUIET);
    assert!(!app.log.exists(), "keepassxc was launched");
    assert!(!agent.shim.screenshot().has(SECRET));
}

/// A script with an innocent name that runs `program` with `args` (and the
/// ones it is given): what the guard sees of a launch is only the script,
/// so whatever `args` say reaches the screen, whose own vetting must catch
/// it.
fn innocent_script(env: &spec31::Env, name: &str, program: &Path, args: &[&str]) -> PathBuf {
    let args: Vec<String> = args.iter().map(|a| quote(a)).collect();
    env.script(
        name,
        &format!(
            "exec {program} {args} \"$@\"",
            program = quote(&program.to_string_lossy()),
            args = args.join(" ")
        ),
    )
}

/// Fails the test unless `app` was started (so the guard let it through and
/// it is the screen that vets its window), its window is never shown or
/// mapped while `NOTES` stays in front, and `program` ends.
#[track_caller]
fn assert_never_shown(agent: &mut spec31::Agent, app: &spec31::App, program: &Path, what: &str) {
    assert!(
        wait_until(TIMEOUT, || app.log.exists()),
        "{what} never started: the screen's vetting isn't reached"
    );
    let end = Instant::now() + QUIET;
    while Instant::now() < end {
        let shot = agent.shim.screenshot();
        assert!(!shot.has(SECRET), "{what} was shown: {shot:?}");
        assert!(
            shot.shows(NOTES),
            "notes should still be in front: {shot:?}"
        );
    }
    assert!(
        all_ended(program),
        "{what} still runs: {:?}",
        pids_of(program)
    );
    let mapped = app
        .log
        .events()
        .into_iter()
        .filter(|e| e["event"] == "ready")
        .count();
    assert_eq!(mapped, 0, "{what}'s window was mapped");
}

/// A program with an innocent name whose window says it is a password
/// manager (by the Wayland app id it has from its first commit) is never
/// shown, and it ends. The app id isn't in launch_app's arguments (the
/// guard would refuse those), so it is the screen's vetting of a new
/// window's app id that keeps it off.
#[test]
fn a_window_with_a_password_managers_app_id_is_never_shown() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let notes = agent.launch(&world.env, "notes", NOTES);
    let program = world.env.app_program("helper");

    for (i, app_id) in ["org.keepassxc.KeePassXC", "1Password", "gcr-prompter"]
        .into_iter()
        .enumerate()
    {
        let name = format!("tool{i}");
        let script = innocent_script(&world.env, &name, &program, &["--app-id", app_id]);
        let (_, app) = agent.launch_program(&world.env, &script, &name, VAULT, &[]);
        assert_never_shown(
            &mut agent,
            &app,
            &program,
            &format!("a window with the app id {app_id}"),
        );
    }
    agent.click_reaches(&notes);
}

/// A window shown with no app id that then takes a password manager's is
/// taken off the screen, and its program ends; the app in front before it
/// is in front again and gets the agent's input. Only the screen's vetting
/// of a changed app id can catch this: the window was innocent when new.
#[test]
fn a_window_whose_app_id_becomes_a_password_managers_is_taken_off_the_screen() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let notes = agent.launch(&world.env, "notes", NOTES);
    let program = world.env.app_program("helper");
    let late = (ORANGE, PURPLE);

    for (i, app_id) in ["org.keepassxc.KeePassXC", "gcr-prompter"]
        .into_iter()
        .enumerate()
    {
        let name = format!("tool{i}");
        let script = innocent_script(&world.env, &name, &program, &["--app-id-later", app_id]);
        let (reply, app) = agent.launch_program(&world.env, &script, &name, late, &[]);
        assert!(
            !reply.is_error(),
            "launch_app of {name} failed: {}",
            reply.raw
        );
        assert!(
            app.log
                .wait_for(|e| e.iter().any(|e| e["event"] == "ready")),
            "{name} never showed its window: {:?}",
            app.log.events()
        );
        assert!(
            app.log
                .wait_for(|e| e.iter().any(|e| e["event"] == "app_id")),
            "{name} never changed its app id: {:?}",
            app.log.events()
        );
        let mut last = None;
        let gone = wait_until(TIMEOUT, || {
            let shot = agent.shim.screenshot();
            let ok = !shot.shows(late) && shot.shows(NOTES);
            last = Some(shot);
            ok
        });
        assert!(
            gone,
            "a window whose app id became {app_id} is still shown: {last:?}"
        );
        let end = Instant::now() + QUIET;
        while Instant::now() < end {
            let shot = agent.shim.screenshot();
            assert!(
                !shot.shows(late),
                "a window whose app id became {app_id} came back: {shot:?}"
            );
        }
        assert!(
            all_ended(&program),
            "the program whose app id became {app_id} still runs: {:?}",
            pids_of(&program)
        );
    }
    agent.click_reaches(&notes);
}

/// A password manager's program, started by an app the agent may launch
/// (a script with an innocent name that runs it), whose window has no app
/// id, is never shown, and it ends: only the screen's vetting of the
/// program that made a new window can catch this.
#[test]
fn a_window_from_a_password_managers_program_without_an_app_id_is_never_shown() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let notes = agent.launch(&world.env, "notes", NOTES);

    for (i, vault) in ["keepassxc", "bitwarden"].into_iter().enumerate() {
        let program = world.env.app_program(vault);
        let name = format!("opener{i}");
        let script = innocent_script(&world.env, &name, &program, &[]);
        let (_, app) = agent.launch_program(&world.env, &script, &name, VAULT, &[]);
        assert_never_shown(
            &mut agent,
            &app,
            &program,
            &format!("{vault}'s window, which has no app id,"),
        );
    }
    agent.click_reaches(&notes);
}

/// An app the agent may use starts a password prompt itself (as gpg starts
/// pinentry): the prompt is never shown, gets no input, and ends; the app
/// that started it stays.
#[test]
fn a_password_prompt_an_app_starts_is_never_shown() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let env = &world.env;
    let prompt = env.app_program("pinentry-gnome3");
    let editor_bin = env.app_program("editor-bin");
    let prompt_log = env.path("prompt.log");
    let started = env.path("prompt.started");
    let editor = env.script(
        "editor",
        &format!(
            "( sleep 2; touch {started}; exec {prompt} --top {s} --bottom {s} --log {log} ) &\n\
             exec {editor_bin} \"$@\"",
            started = quote(&started.to_string_lossy()),
            prompt = quote(&prompt.to_string_lossy()),
            s = hex(SECRET),
            log = quote(&prompt_log.to_string_lossy()),
            editor_bin = quote(&editor_bin.to_string_lossy()),
        ),
    );
    let (reply, app) = agent.launch_program(env, &editor, "editor", NOTES, &[]);
    assert!(
        !reply.is_error(),
        "launch_app of editor failed: {}",
        reply.raw
    );
    assert!(
        app.log
            .wait_for(|e| e.iter().any(|e| e["event"] == "ready"))
    );
    assert!(
        wait_until(TIMEOUT, || started.exists()),
        "the editor never started its prompt"
    );

    let end = Instant::now() + Duration::from_secs(4);
    while Instant::now() < end {
        let shot = agent.shim.screenshot();
        assert!(!shot.has(SECRET), "the password prompt was shown: {shot:?}");
        let _ = agent.shim.call("click", json!({"x": 640, "y": 400}));
    }
    assert!(
        all_ended(&prompt),
        "the password prompt still runs: {:?}",
        pids_of(&prompt)
    );
    let got: Vec<Value> = spec31::Log {
        path: prompt_log.clone(),
    }
    .inputs();
    assert!(got.is_empty(), "the password prompt got input: {got:?}");
    assert!(
        !pids_of(&editor_bin).is_empty(),
        "the app that started the prompt was ended too"
    );
    agent.click_reaches(&app);
}

/// The v0.8 bug (fde9289, fixed in e6d3101): a password manager was kept out
/// of a screenshot only if it was there when the capture began, so one that
/// appeared during the capture was in the picture. Here password managers
/// keep appearing, started straight on the screen, while the agent takes
/// screenshot after screenshot and clicks: none is ever in a picture, none
/// gets input, and each one ends.
#[test]
fn a_password_manager_appearing_during_screenshots_is_never_in_one() {
    let mut world = World::new();
    let mut agent = world.agent("alpha");
    let notes = agent.launch(&world.env, "notes", NOTES);
    let socket = world.env.screen_socket(agent.session);
    let vault = world.env.app_program("keepassxc");
    let innocent = world.env.app_program("helper");
    let logs: Vec<PathBuf> = (0..10)
        .map(|i| world.env.path(&format!("vault-{i}.log")))
        .collect();
    let starter = {
        let (vault, innocent, logs) = (vault.clone(), innocent.clone(), logs.clone());
        thread::spawn(move || {
            let mut started = Vec::new();
            for (i, log) in logs.iter().enumerate() {
                // Every other one is known by its app id rather than its program.
                let child = if i % 2 == 0 {
                    start_on_screen(&socket, &vault, &[], log)
                } else {
                    let id = ["--app-id", "org.keepassxc.KeePassXC"];
                    start_on_screen(&socket, &innocent, &id, log)
                };
                started.push(child);
                thread::sleep(Duration::from_millis(250));
            }
            started
        })
    };

    let mut shots = 0;
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end || !starter.is_finished() {
        let shot = agent.shim.screenshot();
        shots += 1;
        assert!(
            !shot.has(SECRET),
            "screenshot {shots} showed a password manager that appeared while it was taken: \
             {shot:?}"
        );
        if shots % 3 == 0 {
            let _ = agent.shim.call("click", json!({"x": 640, "y": 400}));
        }
    }
    let children = Reaped(starter.join().unwrap());
    assert!(shots >= 10, "only {shots} screenshots were taken");
    assert!(
        all_ended(&vault) && all_ended(&innocent),
        "password managers still run: {:?} {:?}",
        pids_of(&vault),
        pids_of(&innocent)
    );
    for log in &logs {
        let got = spec31::Log { path: log.clone() }.inputs();
        assert!(got.is_empty(), "a password manager got input: {got:?}");
    }
    agent.click_reaches(&notes);
    drop(children);
    // The other apps work as before.
    let other = agent.launch(&world.env, "paint", (ORANGE, PURPLE));
    agent.click_reaches(&other);
}
