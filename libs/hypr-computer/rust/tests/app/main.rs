//! hc-test-app: a tiny Wayland app for the black-box tests to put on an
//! agent's screen. It opens one window, paints its top half one colour and its
//! bottom half another, so a screenshot shows whose app it is and which way
//! up, and writes what happens to it to the file given with `--log`, one JSON
//! object per line.
//!
//! `hc-test-app [--top RRGGBB] [--bottom RRGGBB] [--log PATH] [--dnd] [--app-id ID]
//! [--app-id-later ID] [--bad-region] [--dmabuf NODE]`
//!
//! `--app-id` gives the window that Wayland app id (by default it sets none).
//! `--app-id-later` changes its app id to that one a second after its window
//! is shown (logging `app_id` as it does), as an app that names itself late does.
//! `--bad-region` gives the window, before its first picture, an opaque region
//! made of a -1x-1 rectangle, added and subtracted, as mpv does (#70).
//! `--dmabuf` draws the window in GPU buffers made on the render node NODE
//! and shared over linux-dmabuf, as GPU-accelerated apps do (see `dmabuf.rs`).
//! It logs `{"event": "dmabuf", "advertised": false}` and exits with a failure
//! if the screen doesn't offer linux-dmabuf; else, once it has drawn its first
//! picture, `{"event": "dmabuf", "advertised": true, "modifier": M, "offered": [..]}`
//! (the buffer's modifier, and the screen's for XRGB8888).
#![forbid(unsafe_code)]

mod dmabuf;
mod dnd;
mod keyboard;
mod log;
mod menu;
mod pointer;
mod seat;
mod window;

use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::process::{self, ExitCode};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::wl_seat;
use wayland_client::{Connection, QueueHandle};

use crate::dmabuf::Dmabuf;
use crate::dnd::Dnd;
use crate::keyboard::Keyboard;
use crate::log::Log;
use crate::menu::Menu;
use crate::pointer::Pointer;
use crate::window::Window;

/// Everything the app holds; the Wayland events of every module land here.
pub struct App {
    pub log: Log,
    pub window: Window,
    /// The colours to paint, top and bottom.
    pub colours: ([u8; 3], [u8; 3]),
    /// Something changed what the window should show.
    pub dirty: bool,
    /// The window has drawn its first picture.
    pub drawn: bool,
    /// How many times input has come.
    inputs: u32,
    /// What the screen's seat offers.
    pub seat: Vec<&'static str>,
    pub wl_seat: Option<wl_seat::WlSeat>,
    /// The menu, while it is open.
    pub menu: Option<Menu>,
    pub pointer: Pointer,
    pub keyboard: Keyboard,
    pub dnd: Dnd,
    /// With `--dmabuf`: the GPU buffers the window is drawn in.
    pub dmabuf: Option<Dmabuf>,
}

impl App {
    /// Logs `event`. A log that can't be written ends the app, so a test
    /// sees the failure instead of missing events.
    pub fn note(&mut self, event: &Value) {
        if let Err(e) = self.log.write(event) {
            eprintln!("hc-test-app: can't write the log: {e}");
            process::exit(1);
        }
    }

    /// Input came: the window turns a new colour.
    pub fn input_seen(&mut self) {
        self.inputs += 1;
        let n = self.inputs;
        let shade = |a: u32, b: u32| ((n * a + b) % 256) as u8;
        let colour = [shade(67, 30), shade(131, 60), shade(29, 90)];
        self.colours = (colour, colour);
        self.dirty = true;
    }

    fn paint(&mut self, qh: &QueueHandle<App>) -> Result<(), Box<dyn Error>> {
        self.dirty = false;
        let (top, bottom) = self.colours;
        match &mut self.dmabuf {
            Some(dmabuf) => {
                let size = self.window.size().ok_or("the screen gave no size")?;
                let modifier = dmabuf.paint(&self.window.surface, size, top, bottom, qh)?;
                if !self.drawn {
                    let offered = dmabuf.modifiers.clone();
                    self.note(&json!({
                        "event": "dmabuf",
                        "advertised": true,
                        "modifier": modifier,
                        "offered": offered,
                    }));
                }
            }
            None => self.window.paint(qh, top, bottom)?,
        }
        self.drawn = true;
        Ok(())
    }
}

struct Args {
    top: [u8; 3],
    bottom: [u8; 3],
    log: Option<PathBuf>,
    dnd: bool,
    app_id: Option<String>,
    app_id_later: Option<String>,
    bad_region: bool,
    dmabuf: Option<PathBuf>,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hc-test-app: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args = parse_args()?;
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<App>(&connection)?;
    let qh = queue.handle();
    let mut app = App {
        log: Log::open(args.log.as_deref())?,
        window: Window::new(&globals, &qh)?,
        colours: (args.top, args.bottom),
        dirty: true,
        drawn: false,
        inputs: 0,
        seat: Vec::new(),
        wl_seat: None,
        menu: None,
        pointer: Pointer::default(),
        keyboard: Keyboard::default(),
        dnd: Dnd::new(args.dnd),
        dmabuf: None,
    };
    if let Some(node) = &args.dmabuf {
        app.dmabuf = Dmabuf::bind(&globals, &qh, node)?;
        if app.dmabuf.is_none() {
            app.note(&json!({"event": "dmabuf", "advertised": false}));
            return Err("the screen doesn't offer linux-dmabuf".into());
        }
    }
    // Optional: with no seat, the app just shows its colours. Like most apps,
    // it takes the keyboard and pointer before it opens its window.
    app.wl_seat = globals.bind(&qh, 5..=9, ()).ok();
    app.dnd.manager = globals.bind(&qh, 3..=3, ()).ok();
    app.take_data_device(&qh);
    queue.roundtrip(&mut app)?;
    app.window.open(&qh, args.app_id.clone());
    while !app.window.configured() {
        queue.blocking_dispatch(&mut app)?;
    }
    if args.bad_region {
        app.window.bad_region(&qh);
    }
    app.paint(&qh)?;
    // Once the screen answers this, it has the picture.
    queue.roundtrip(&mut app)?;
    app.note(&json!({
        "event": "ready",
        "pid": process::id(),
        "display": env::var("DISPLAY").ok(),
        "bus": env::var("DBUS_SESSION_BUS_ADDRESS").ok(),
        "runtime_dir": env::var("XDG_RUNTIME_DIR").ok(),
        "seat": app.seat,
    }));
    if let Some(id) = args.app_id_later {
        thread::sleep(Duration::from_secs(1));
        // Logged first: a screen may end the app as soon as it asks.
        app.note(&json!({"event": "app_id", "app_id": id}));
        app.window.set_app_id(id);
        connection.flush()?;
    }
    loop {
        queue.blocking_dispatch(&mut app)?;
        if app.dirty {
            app.paint(&qh)?;
        }
    }
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        top: [0x80; 3],
        bottom: [0x40; 3],
        log: None,
        dnd: false,
        app_id: None,
        app_id_later: None,
        bad_region: false,
        dmabuf: None,
    };
    let mut given = env::args().skip(1);
    while let Some(flag) = given.next() {
        if flag == "--dnd" {
            args.dnd = true;
            continue;
        }
        if flag == "--bad-region" {
            args.bad_region = true;
            continue;
        }
        let value = given
            .next()
            .ok_or_else(|| format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--top" => args.top = colour(&value)?,
            "--bottom" => args.bottom = colour(&value)?,
            "--log" => args.log = Some(PathBuf::from(value)),
            "--app-id" => args.app_id = Some(value),
            "--app-id-later" => args.app_id_later = Some(value),
            "--dmabuf" => args.dmabuf = Some(PathBuf::from(value)),
            _ => return Err(format!("unknown argument {flag:?}")),
        }
    }
    Ok(args)
}

/// `RRGGBB` as bytes.
fn colour(hex: &str) -> Result<[u8; 3], String> {
    let byte = |at: usize| {
        hex.get(at..at + 2)
            .and_then(|b| u8::from_str_radix(b, 16).ok())
            .ok_or_else(|| format!("not a colour: {hex:?}; use RRGGBB"))
    };
    if hex.len() != 6 {
        return Err(format!("not a colour: {hex:?}; use RRGGBB"));
    }
    Ok([byte(0)?, byte(2)?, byte(4)?])
}
