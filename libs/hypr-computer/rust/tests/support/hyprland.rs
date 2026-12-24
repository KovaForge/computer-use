//! A fake Hyprland: its IPC socket, which records every request and answers
//! `ok`, or whatever a test tells it to.
//!
//! Like a real Hyprland instance, it lives in `<dir>/hypr/<signature>/`, where
//! `<dir>` holds the desktop's Wayland socket: `.socket.sock`, its IPC socket,
//! and `hyprland.lock`, which holds its pid and then its Wayland socket's
//! name, one per line. A Hyprland that restarts is a new instance, under a new
//! signature ([`Hyprland::stop`], then [`Hyprland::start_as`]).

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::TIMEOUT;

/// What the fake Hyprland's instance is called.
pub const SIGNATURE: &str = "fake-hyprland";

/// What Hyprland is told before each view opens: put it on workspace 10
/// without switching there, and never give it the user's focus.
pub const PLACE_VIEWS: &str = "/eval hl.window_rule({name = \"hypr-computer-live-views\", \
    match = {class = \"^hypr-computer-view$\"}, workspace = \"10 silent\", \
    no_initial_focus = true, focus_on_activate = false, enabled = true})";

/// What Hyprland is told to take the user to the views.
pub const SHOW_VIEWS: &str = "/dispatch hl.dsp.focus({workspace = 10})";

/// How a Hyprland instance ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// It exits: its instance dir goes with it.
    Exit,
    /// It crashes: its instance dir stays, with its socket file, on which
    /// nothing listens, and its lock naming a pid that is gone.
    Crash,
}

pub struct Hyprland {
    /// Its instance dir, `<dir>/hypr/<signature>`.
    instance: PathBuf,
    stopped: Arc<AtomicBool>,
    requests: Arc<Mutex<Vec<String>>>,
    /// What it answers, and whether it holds its answers back for now.
    answer: Arc<(Mutex<(String, bool)>, Condvar)>,
}

impl Hyprland {
    /// A Hyprland whose Wayland socket would be in `dir`: its IPC socket is
    /// next to it, as a real one's is.
    pub fn start(dir: &Path) -> Hyprland {
        Hyprland::start_as(dir, SIGNATURE, "wayland-0")
    }

    /// A Hyprland instance called `signature`, whose Wayland socket is
    /// `dir/<wayland>`.
    pub fn start_as(dir: &Path, signature: &str, wayland: &str) -> Hyprland {
        let ipc = dir.join("hypr").join(signature);
        std::fs::create_dir_all(&ipc).unwrap();
        std::fs::write(
            ipc.join("hyprland.lock"),
            format!("{}\n{wayland}\n", std::process::id()),
        )
        .unwrap();
        let listener = UnixListener::bind(ipc.join(".socket.sock")).unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let answer = Arc::new((Mutex::new(("ok".to_owned(), false)), Condvar::new()));
        let (recorded, answering, stopping) = (requests.clone(), answer.clone(), stopped.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                // Stopped: dropping the listener closes the socket.
                if stopping.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut stream) = stream else { return };
                let mut request = String::new();
                if stream.read_to_string(&mut request).is_err() {
                    continue;
                }
                // Holding is meant for the view requests; the notice fallback (#29) is answered at once.
                let notice = request.starts_with("/notify ");
                recorded.lock().unwrap().push(request);
                let (lock, released) = &*answering;
                let answer = released
                    .wait_while(lock.lock().unwrap(), |a| a.1 && !notice)
                    .unwrap();
                let _ = stream.write_all(answer.0.as_bytes());
            }
        });
        Hyprland {
            instance: ipc,
            stopped,
            requests,
            answer,
        }
    }

    /// Ends this instance, as Hyprland does when it exits or crashes. It
    /// takes no more requests; what it got stays in [`Hyprland::requests`].
    pub fn stop(&self, end: End) {
        self.stopped.store(true, Ordering::SeqCst);
        let socket = self.instance.join(".socket.sock");
        // Wakes the listener, which sees it is stopped and closes.
        let _ = UnixStream::connect(&socket);
        let end_by = Instant::now() + TIMEOUT;
        while UnixStream::connect(&socket).is_ok() {
            assert!(Instant::now() < end_by, "the fake Hyprland didn't stop");
            thread::sleep(Duration::from_millis(5));
        }
        match end {
            End::Exit => std::fs::remove_dir_all(&self.instance).unwrap(),
            End::Crash => {
                // A pid that is gone: a process that has exited and been reaped.
                let mut gone = Command::new("true").spawn().unwrap();
                gone.wait().unwrap();
                let lock = self.instance.join("hyprland.lock");
                let wayland = std::fs::read_to_string(&lock).unwrap();
                let wayland = wayland.lines().nth(1).unwrap_or_default().to_owned();
                std::fs::write(lock, format!("{}\n{wayland}\n", gone.id())).unwrap();
            }
        }
    }

    /// Its instance dir, `<dir>/hypr/<signature>`.
    pub fn instance_dir(&self) -> &Path {
        &self.instance
    }

    /// Makes it take requests without answering them, until [`Hyprland::release`].
    pub fn hold(&self) {
        self.answer.0.lock().unwrap().1 = true;
    }

    pub fn release(&self) {
        self.answer.0.lock().unwrap().1 = false;
        self.answer.1.notify_all();
    }

    /// Makes it answer `text` from now on.
    pub fn answer_with(&self, text: &str) {
        self.answer.0.lock().unwrap().0 = text.to_owned();
    }

    /// Every request it got, oldest first.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    // The daemon's notice fallback (#29) also talks to Hyprland, with `/notify` requests.
    /// Every request it got except the `/notify` ones, oldest first.
    pub fn view_requests(&self) -> Vec<String> {
        let mut requests = self.requests();
        requests.retain(|request| !request.starts_with("/notify "));
        requests
    }

    /// Waits until it has had `n` requests other than `/notify` ones, and returns them all.
    pub fn wait_for_view_requests(&self, n: usize) -> Vec<String> {
        let end = Instant::now() + TIMEOUT;
        loop {
            let requests = self.view_requests();
            if requests.len() >= n {
                return requests;
            }
            assert!(
                Instant::now() < end,
                "wanted {n} view requests to Hyprland, got {requests:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until it has had `n` requests, and returns them all.
    pub fn wait_for_requests(&self, n: usize) -> Vec<String> {
        let end = Instant::now() + TIMEOUT;
        loop {
            let requests = self.requests();
            if requests.len() >= n {
                return requests;
            }
            assert!(
                Instant::now() < end,
                "wanted {n} requests to Hyprland, got {requests:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}
