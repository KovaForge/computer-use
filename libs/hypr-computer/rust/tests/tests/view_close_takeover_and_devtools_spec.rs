//! Regression tests for #245 (closing or disconnecting a live view while taken
//! over must automatically hand the screen back so the agent session never
//! wedges) and #246 (large CDP response handling).
#![forbid(unsafe_code)]

#[path = "../spec30/mod.rs"]
mod spec30;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::json;
use smithay::backend::input::{ButtonState, KeyState};
use smithay::desktop::{Window, WindowSurfaceType};
use smithay::input::keyboard::{FilterResult, XkbConfig};
use smithay::input::pointer::{ButtonEvent, MotionEvent};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::{EventLoop, Interest, LoopSignal, PostAction, channel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::{wl_buffer, wl_seat, wl_surface::WlSurface};
use smithay::reexports::wayland_server::{Client, Display, DisplayHandle, ListeningSocket};
use smithay::utils::{SERIAL_COUNTER, Serial, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    CompositorClientState, CompositorHandler, CompositorState, get_parent, is_sync_subsurface,
};
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::wayland::viewporter::ViewporterState;
use smithay::{
    delegate_compositor, delegate_output, delegate_seat, delegate_shm, delegate_viewporter,
    delegate_xdg_shell,
};

use spec30::probe::{Event as ProbeEvent, Probe, presses, typed};
use spec30::{TIMEOUT, WAITS, World, buttons, keys_pressed, one_press_at, wait_until};
use support::hyprland::{Hyprland, PLACE_VIEWS, SHOW_VIEWS, SIGNATURE};
use support::{Daemon, Env, Shim, daemon_bin, hypr_computer};
use view_support::host::{BTN_LEFT, Host};

/// Evdev key code for `'a'`.
const KEY_A: u32 = 30;
const TILE: (i32, i32) = (1280, 800);

/// Disconnects all live views by replacing the host compositor on the same
/// Wayland socket, simulating a desktop/view disconnect while keeping the
/// daemon and agent running.
fn disconnect_and_restart_host(w: &mut World) {
    let socket = w.desk.host.socket().to_path_buf();
    let shared = w.desk.hypr.shared();
    // Move a temporary host on a separate socket in first so the original
    // Host drops, stops its loop, and closes all client Wayland connections.
    let tmp_socket = w.desk.env.path("tmp-host-wayland");
    let _ = fs::remove_file(&tmp_socket);
    let old = std::mem::replace(&mut w.desk.host, Host::start(&tmp_socket, shared.clone()));
    drop(old);
    let _ = fs::remove_file(&socket);
    let _ = fs::remove_file(socket.with_extension("lock"));
    // Bring a fresh host back up at the original socket so `watch` can reopen.
    let tmp = std::mem::replace(&mut w.desk.host, Host::start(&socket, shared));
    drop(tmp);
    let _ = fs::remove_file(&tmp_socket);
    let _ = fs::remove_file(tmp_socket.with_extension("lock"));
}

#[test]
fn disconnecting_the_live_view_while_taken_over_hands_back_and_unblocks_calls() {
    let mut w = World::new();
    let mut agent = w.agent("disconnect-agent");
    w.take_over(&agent, 640.0, 400.0);

    let mark = agent.probe().mark();
    let id = agent.begin("click", json!({"x": 100, "y": 100}));
    agent.assert_waits(id, WAITS, "a click while taken over");

    // Disconnect the live view without pressing Escape or running `give`.
    disconnect_and_restart_host(&mut w);

    let reply = agent.finish(id, TIMEOUT);
    assert!(
        !reply.is_error(),
        "the waiting click must run once the live view disconnects: {}",
        reply.raw
    );
    assert!(
        reply.says_taken_over(),
        "the agent must still be told the user took over its screen: {}",
        reply.raw
    );
    agent.probe().wait_for(mark, |e| !presses(e).is_empty());
    let got = agent.probe().settle(mark);
    assert!(
        one_press_at(&presses(&got), 100.0, 100.0),
        "the waiting click must land once at (100, 100): {got:?}"
    );
    assert!(
        keys_pressed(&got).is_empty(),
        "closing the view must not leak a synthetic Escape key to the app: {got:?}"
    );

    // Subsequent agent calls (screenshot and click) must succeed cleanly.
    let shot = agent.screenshot();
    assert_eq!((shot.width, shot.height), (1280, 800));
    let mark = agent.probe().mark();
    agent.ok("click", json!({"x": 200, "y": 300}));
    agent.probe().wait_for(mark, |e| !presses(e).is_empty());
    assert!(
        one_press_at(&agent.probe().presses_since(mark), 200.0, 300.0),
        "after view disconnect hand-back, subsequent agent clicks must land: {:?}",
        agent.probe().since(mark)
    );

    // Daemon must no longer think any session is taken over.
    let give = w.hypr_computer(&["give"]);
    assert_eq!(
        give.status.code(),
        Some(1),
        "`hypr-computer give` after view disconnect should report nothing taken over: {}{}",
        String::from_utf8_lossy(&give.stdout),
        String::from_utf8_lossy(&give.stderr)
    );

    // Reopening the view with `watch` works and is watch-only again.
    let watch = w.hypr_computer(&["watch"]);
    assert!(
        watch.status.success(),
        "`hypr-computer watch` failed: {}",
        String::from_utf8_lossy(&watch.stderr)
    );
    w.view(agent.session);
}

#[test]
fn disconnecting_the_live_view_after_one_escape_hands_back_cleanly() {
    let mut w = World::new();
    let mut agent = w.agent("one-esc-agent");
    w.take_over(&agent, 640.0, 400.0);

    let mark = agent.probe().mark();
    // Press Escape once: daemon now has `escaped == true` while still taken over.
    w.user_presses(1, &["Escape"]);
    assert!(
        agent
            .probe()
            .wait_for(mark, |e| keys_pressed(e) == ["Escape"]),
        "the first Escape must reach the agent's app"
    );

    let id = agent.begin("screenshot", json!({}));
    agent.assert_waits(id, WAITS, "screenshot after a single Escape");

    disconnect_and_restart_host(&mut w);

    let reply = agent.finish(id, TIMEOUT);
    assert!(
        !reply.is_error() && reply.says_taken_over(),
        "disconnecting after a single Escape must hand back cleanly: {}",
        reply.raw
    );
    assert_eq!(
        keys_pressed(&agent.probe().settle(mark)),
        ["Escape"],
        "only the user's single Escape should have reached the app"
    );

    let give = w.hypr_computer(&["give"]);
    assert_eq!(give.status.code(), Some(1));
}

#[test]
fn disconnecting_the_live_view_during_mid_call_takeover_hands_back_once_call_finishes() {
    let mut w = World::new();
    let mut agent = w.agent("taking-close-agent");
    let text = "abcdefghij".repeat(60);

    let mark = agent.probe().mark();
    let id = agent.begin("type", json!({"text": text}));
    agent.probe().wait_for(mark, |e| !typed(e).is_empty());

    // Click in while `type` is still running (daemon enters `Control::Taking`),
    // then immediately disconnect the live view before `type` finishes.
    w.user_clicks(1, 640.0, 400.0);
    disconnect_and_restart_host(&mut w);

    let reply = agent.finish(id, TIMEOUT);
    assert!(
        !reply.is_error(),
        "in-flight type call must finish cleanly: {}",
        reply.raw
    );

    // Once `type` finished, the daemon emitted TakenOver with no view open;
    // the screen must immediately hand back so the next call does not wedge.
    let shot = agent.screenshot();
    assert_eq!((shot.width, shot.height), (1280, 800));
    let mark = agent.probe().mark();
    agent.ok("click", json!({"x": 300, "y": 250}));
    agent.probe().wait_for(mark, |e| !presses(e).is_empty());
    assert!(
        one_press_at(&agent.probe().presses_since(mark), 300.0, 250.0),
        "subsequent click must land: {:?}",
        agent.probe().since(mark)
    );
    let give = w.hypr_computer(&["give"]);
    assert_eq!(give.status.code(), Some(1));
}

// ---------------------------------------------------------------------------
// Minimal Wayland host that can send genuine `xdg_toplevel::Event::Close` and
// hold keys/buttons down without releasing them before closing the view.
// ---------------------------------------------------------------------------

enum CloseCmd {
    WindowCount(mpsc::Sender<usize>),
    Click((f64, f64), u32, mpsc::Sender<Result<(), String>>),
    Hover((f64, f64), mpsc::Sender<Result<(), String>>),
    HoldButtonAndKey((f64, f64), u32, u32, mpsc::Sender<Result<(), String>>),
    SendClose(mpsc::Sender<Result<(), String>>),
    Stop,
}

struct CloseableHost {
    tx: channel::Sender<CloseCmd>,
    thread: Option<JoinHandle<()>>,
}

impl CloseableHost {
    fn start(socket: &Path) -> Self {
        let (tx, rx) = channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let path = socket.to_path_buf();
        let thread = thread::spawn(move || run_closeable_host(path, rx, ready_tx));
        ready_rx
            .recv_timeout(TIMEOUT)
            .expect("closeable host didn't start")
            .unwrap();
        Self {
            tx,
            thread: Some(thread),
        }
    }

    fn ask<T>(&self, make: impl FnOnce(mpsc::Sender<T>) -> CloseCmd) -> T {
        let (tx, rx) = mpsc::channel();
        self.tx.send(make(tx)).expect("closeable host stopped");
        rx.recv_timeout(TIMEOUT)
            .expect("closeable host didn't answer")
    }

    fn window_count(&self) -> usize {
        self.ask(CloseCmd::WindowCount)
    }

    fn click(&self, at: (f64, f64), button: u32) {
        self.ask(|tx| CloseCmd::Click(at, button, tx)).unwrap();
    }

    fn hover(&self, at: (f64, f64)) {
        self.ask(|tx| CloseCmd::Hover(at, tx)).unwrap();
    }

    fn hold_button_and_key(&self, at: (f64, f64), button: u32, key: u32) {
        self.ask(|tx| CloseCmd::HoldButtonAndKey(at, button, key, tx))
            .unwrap();
    }

    fn send_close(&self) {
        self.ask(CloseCmd::SendClose).unwrap();
    }
}

impl Drop for CloseableHost {
    fn drop(&mut self) {
        let _ = self.tx.send(CloseCmd::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct HostState {
    display: DisplayHandle,
    signal: LoopSignal,
    started: Instant,
    windows: Vec<(Window, ToplevelSurface)>,
    output: Output,
    seat: Seat<HostState>,
    compositor_state: CompositorState,
    xdg_shell_state: XdgShellState,
    shm_state: ShmState,
    seat_state: SeatState<HostState>,
    _output_manager_state: OutputManagerState,
    _viewporter_state: ViewporterState,
}

#[derive(Default)]
struct HostClientState {
    compositor: CompositorClientState,
}

impl ClientData for HostClientState {
    fn initialized(&self, _: ClientId) {}
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {}
}

fn run_closeable_host(
    socket: PathBuf,
    from_test: channel::Channel<CloseCmd>,
    ready: mpsc::Sender<Result<(), String>>,
) {
    let mut event_loop: EventLoop<HostState> = match EventLoop::try_new() {
        Ok(l) => l,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    let mut display: Display<HostState> = Display::new().unwrap();
    let dh = display.handle();
    let output = Output::new(
        "CLOSE-1".to_owned(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "test".to_owned(),
            model: "closeable".to_owned(),
        },
    );
    let mode = Mode {
        size: TILE.into(),
        refresh: 60_000,
    };
    let _global = output.create_global::<HostState>(&dh);
    output.change_current_state(
        Some(mode),
        Some(Transform::Normal),
        Some(Scale::Integer(1)),
        Some((0, 0).into()),
    );
    output.set_preferred(mode);
    let mut seat_state = SeatState::new();
    let mut seat = seat_state.new_wl_seat(&dh, "seat0");
    seat.add_pointer();
    seat.add_keyboard(XkbConfig::default(), 200, 25).unwrap();
    let mut state = HostState {
        compositor_state: CompositorState::new::<HostState>(&dh),
        xdg_shell_state: XdgShellState::new::<HostState>(&dh),
        shm_state: ShmState::new::<HostState>(&dh, vec![]),
        _output_manager_state: OutputManagerState::new_with_xdg_output::<HostState>(&dh),
        _viewporter_state: ViewporterState::new::<HostState>(&dh),
        seat_state,
        seat,
        display: dh,
        signal: event_loop.get_signal(),
        started: Instant::now(),
        windows: Vec::new(),
        output,
    };
    let handle = event_loop.handle();
    let listening = match ListeningSocket::bind_absolute(socket.clone()) {
        Ok(l) => l,
        Err(e) => {
            let _ = ready.send(Err(format!("can't listen on {}: {e}", socket.display())));
            return;
        }
    };
    handle
        .insert_source(
            Generic::new(
                listening,
                Interest::READ,
                smithay::reexports::calloop::Mode::Level,
            ),
            |_, listening, state| {
                while let Some(stream) = listening.accept()? {
                    state
                        .display
                        .insert_client(stream, Arc::new(HostClientState::default()))?;
                }
                Ok(PostAction::Continue)
            },
        )
        .unwrap();
    let fd = display.backend().poll_fd().try_clone_to_owned().unwrap();
    handle
        .insert_source(
            Generic::new(fd, Interest::READ, smithay::reexports::calloop::Mode::Level),
            move |_, _, state| {
                display.dispatch_clients(state)?;
                Ok(PostAction::Continue)
            },
        )
        .unwrap();
    handle
        .insert_source(from_test, |event, _, state| match event {
            channel::Event::Msg(cmd) => state.handle_cmd(cmd),
            channel::Event::Closed => state.signal.stop(),
        })
        .unwrap();
    handle
        .insert_source(
            Timer::from_duration(Duration::from_millis(16)),
            |_, _, s| {
                let elapsed = s.started.elapsed();
                let output = s.output.clone();
                for (win, _) in &s.windows {
                    win.send_frame(&s.output, elapsed, Some(Duration::ZERO), |_, _| {
                        Some(output.clone())
                    });
                }
                TimeoutAction::ToDuration(Duration::from_millis(16))
            },
        )
        .unwrap();
    let _ = ready.send(Ok(()));
    let _ = event_loop.run(None, &mut state, |s| {
        let _ = s.display.flush_clients();
    });
}

impl HostState {
    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    fn pointer_to(&mut self, at: (f64, f64)) -> Result<WlSurface, String> {
        let (win, toplevel) = self.windows.last().ok_or("no live view window")?;
        let root = toplevel.wl_surface().clone();
        let geometry = win.geometry();
        let point = (
            at.0 + f64::from(geometry.loc.x),
            at.1 + f64::from(geometry.loc.y),
        );
        let focus = win
            .surface_under(point, WindowSurfaceType::ALL)
            .map(|(surface, loc)| (surface, (loc - geometry.loc).to_f64()))
            .or_else(|| Some((root.clone(), (0.0, 0.0).into())));
        let pointer = self.seat.get_pointer().ok_or("no pointer")?;
        let event = MotionEvent {
            location: at.into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: self.time(),
        };
        pointer.motion(self, focus, &event);
        pointer.frame(self);
        Ok(root)
    }

    fn handle_cmd(&mut self, cmd: CloseCmd) {
        match cmd {
            CloseCmd::WindowCount(reply) => {
                let _ = reply.send(self.windows.len());
            }
            CloseCmd::Hover(at, reply) => {
                let _ = reply.send(self.pointer_to(at).map(|_| ()));
            }
            CloseCmd::Click(at, button, reply) => {
                let res = self.pointer_to(at).and_then(|root| {
                    let keyboard = self.seat.get_keyboard().ok_or("no keyboard")?;
                    keyboard.set_focus(self, Some(root), SERIAL_COUNTER.next_serial());
                    let pointer = self.seat.get_pointer().ok_or("no pointer")?;
                    for state in [ButtonState::Pressed, ButtonState::Released] {
                        let event = ButtonEvent {
                            serial: SERIAL_COUNTER.next_serial(),
                            time: self.time(),
                            button,
                            state,
                        };
                        pointer.button(self, &event);
                        pointer.frame(self);
                    }
                    Ok(())
                });
                let _ = reply.send(res);
            }
            CloseCmd::HoldButtonAndKey(at, button, key, reply) => {
                let res = self.pointer_to(at).and_then(|root| {
                    let keyboard = self.seat.get_keyboard().ok_or("no keyboard")?;
                    keyboard.set_focus(self, Some(root), SERIAL_COUNTER.next_serial());
                    let pointer = self.seat.get_pointer().ok_or("no pointer")?;
                    let btn_ev = ButtonEvent {
                        serial: SERIAL_COUNTER.next_serial(),
                        time: self.time(),
                        button,
                        state: ButtonState::Pressed,
                    };
                    pointer.button(self, &btn_ev);
                    pointer.frame(self);
                    let time = self.time();
                    keyboard.input::<(), _>(
                        self,
                        (key + 8).into(),
                        KeyState::Pressed,
                        SERIAL_COUNTER.next_serial(),
                        time,
                        |_, _, _| FilterResult::Forward,
                    );
                    Ok(())
                });
                let _ = reply.send(res);
            }
            CloseCmd::SendClose(reply) => {
                let res = match self.windows.last() {
                    Some((_, toplevel)) => {
                        toplevel.send_close();
                        Ok(())
                    }
                    None => Err("no window to close".to_owned()),
                };
                let _ = reply.send(res);
            }
            CloseCmd::Stop => self.signal.stop(),
        }
    }
}

impl CompositorHandler for HostState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        static NONE: LazyLock<CompositorClientState> = LazyLock::new(Default::default);
        match client.get_data::<HostClientState>() {
            Some(data) => &data.compositor,
            None => &NONE,
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some((win, _)) = self.windows.iter().find(|(_, t)| t.wl_surface() == &root) {
                win.on_commit();
            }
        }
        if let Some((_, toplevel)) = self.windows.iter().find(|(_, t)| t.wl_surface() == surface)
            && !toplevel.is_initial_configure_sent()
        {
            toplevel.send_configure();
        }
    }
}

impl BufferHandler for HostState {
    fn buffer_destroyed(&mut self, _: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for HostState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl XdgShellHandler for HostState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|s| {
            s.size = Some(TILE.into());
            s.states.set(xdg_toplevel::State::TiledLeft);
            s.states.set(xdg_toplevel::State::TiledRight);
            s.states.set(xdg_toplevel::State::TiledTop);
            s.states.set(xdg_toplevel::State::TiledBottom);
        });
        self.windows
            .push((Window::new_wayland_window(toplevel.clone()), toplevel));
    }

    fn toplevel_destroyed(&mut self, toplevel: ToplevelSurface) {
        self.windows.retain(|(_, t)| t != &toplevel);
    }

    fn new_popup(&mut self, _: PopupSurface, _: PositionerState) {}
    fn grab(&mut self, _: PopupSurface, _: wl_seat::WlSeat, _: Serial) {}
    fn reposition_request(&mut self, _: PopupSurface, _: PositionerState, _: u32) {}
}

impl OutputHandler for HostState {}

impl SeatHandler for HostState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }
}

delegate_compositor!(HostState);
delegate_shm!(HostState);
delegate_xdg_shell!(HostState);
delegate_viewporter!(HostState);
delegate_output!(HostState);
delegate_seat!(HostState);

#[test]
fn closing_live_view_via_xdg_toplevel_close_releases_held_inputs_and_hands_back() {
    let env = Env::new();
    let dir = env.path("desktop");
    fs::create_dir(&dir).unwrap();
    let socket = dir.join("wayland-0");
    let host = CloseableHost::start(&socket);
    let _hypr = Hyprland::start(&dir);

    let mut cmd = env.command(&daemon_bin());
    cmd.env("WAYLAND_DISPLAY", &socket)
        .env("HYPRLAND_INSTANCE_SIGNATURE", SIGNATURE);
    let daemon = Daemon::spawn(&env, cmd, "daemon.log");

    let mut shim = Shim::start(&env);
    shim.initialize_as("xdg-close-agent");
    shim.screenshot();
    let probe = Probe::start(&env.screen_socket(1));
    probe.wait_keyboard_focus();

    assert!(
        wait_until(TIMEOUT, || host.window_count() == 1),
        "live view never opened on host\n{}",
        daemon.log()
    );

    // Click into the live view to take over, and wait for user motion to reach the probe.
    host.click((640.0, 400.0), BTN_LEFT);
    let mark = probe.mark();
    let taken = wait_until(TIMEOUT, || {
        host.hover((642.0, 400.0));
        probe
            .since(mark)
            .iter()
            .any(|e| matches!(e, ProbeEvent::Motion { .. }))
    });
    assert!(taken, "user never took over\n{}", daemon.log());

    // Press and HOLD a mouse button and a key without releasing them.
    let hold_mark = probe.mark();
    host.hold_button_and_key((500.0, 350.0), BTN_LEFT, KEY_A);
    assert!(
        probe.wait_for(hold_mark, |e| {
            let has_btn = buttons(e).iter().any(|(b, p, _, _)| *b == BTN_LEFT && *p);
            let has_key = e
                .iter()
                .any(|ev| matches!(ev, ProbeEvent::Key { name, pressed: true, .. } if name == "a"));
            has_btn && has_key
        }),
        "held button and key never reached probe: {:?}\n{}",
        probe.since(hold_mark),
        daemon.log()
    );

    // Send a genuine `xdg_toplevel::Event::Close` (like pressing Super+Q / clicking X).
    let close_mark = probe.mark();
    host.send_close();
    assert!(
        wait_until(TIMEOUT, || host.window_count() == 0),
        "live view did not close after xdg_toplevel::Close\n{}",
        daemon.log()
    );

    // Held button and key must be released on the agent's screen, with no synthetic Escape.
    assert!(
        probe.wait_for(close_mark, |e| {
            let released_btn = buttons(e).iter().any(|(b, p, _, _)| *b == BTN_LEFT && !*p);
            let released_key = e.iter().any(
                |ev| matches!(ev, ProbeEvent::Key { name, pressed: false, .. } if name == "a"),
            );
            released_btn && released_key
        }),
        "held button/key were not released on xdg_toplevel::Close: {:?}\n{}",
        probe.since(close_mark),
        daemon.log()
    );
    let after_close = probe.settle(close_mark);
    assert!(
        keys_pressed(&after_close).is_empty(),
        "closing the view must not deliver a synthetic Escape press: {after_close:?}"
    );

    // Subsequent agent screenshot and click must complete cleanly (not hang!),
    // and the first call after hand-back must tell the agent the user took over.
    let shot_reply = spec30::Reply {
        raw: shim.request("tools/call", json!({"name": "screenshot", "arguments": {}})),
    };
    assert!(
        !shot_reply.is_error(),
        "screenshot after xdg_toplevel::Close failed: {}",
        shot_reply.raw
    );
    assert!(
        shot_reply.says_taken_over(),
        "first call after xdg_toplevel::Close hand-back must mention take-over: {}",
        shot_reply.raw
    );
    let shot = shot_reply.image();
    assert_eq!((shot.width, shot.height), (1280, 800));
    let follow_up = shim.screenshot();
    assert_eq!((follow_up.width, follow_up.height), (1280, 800));

    let click_mark = probe.mark();
    let resp = shim.request(
        "tools/call",
        json!({"name": "click", "arguments": {"x": 250, "y": 250}}),
    );
    assert!(resp.get("error").is_none(), "click failed: {resp}");
    assert!(
        probe.wait_for(click_mark, |e| !presses(e).is_empty()),
        "agent click after xdg_toplevel::Close did not reach probe: {:?}",
        probe.since(click_mark)
    );
    assert!(
        one_press_at(&probe.presses_since(click_mark), 250.0, 250.0),
        "expected agent click at (250, 250): {:?}",
        probe.since(click_mark)
    );

    // `hypr-computer give` must report nothing taken over.
    let give = hypr_computer(&env, &["give"]);
    assert!(
        !give.success,
        "`hypr-computer give` should fail after view close: {}{}",
        give.stdout, give.stderr
    );

    // `hypr-computer watch` can reopen the view cleanly on the same host
    // (idempotent if the subsequent tool call already reopened it per #253).
    let watch = hypr_computer(&env, &["watch"]);
    assert!(
        watch.success,
        "`hypr-computer watch` failed: {}",
        watch.stderr
    );
    assert!(
        wait_until(TIMEOUT, || host.window_count() == 1),
        "`hypr-computer watch` did not keep the view open\n{}",
        daemon.log()
    );
}

#[test]
fn closing_live_view_reopens_silently_on_next_tool_call_without_watch() {
    let env = Env::new();
    let dir = env.path("desktop");
    fs::create_dir(&dir).unwrap();
    let socket = dir.join("wayland-0");
    let host = CloseableHost::start(&socket);
    let hypr = Hyprland::start(&dir);

    let mut cmd = env.command(&daemon_bin());
    cmd.env("WAYLAND_DISPLAY", &socket)
        .env("HYPRLAND_INSTANCE_SIGNATURE", SIGNATURE);
    let daemon = Daemon::spawn(&env, cmd, "daemon.log");

    let mut shim = Shim::start(&env);
    shim.initialize_as("reopen-agent");
    shim.screenshot();
    let probe = Probe::start(&env.screen_socket(1));
    probe.wait_keyboard_focus();

    assert!(
        wait_until(TIMEOUT, || host.window_count() == 1),
        "initial live view never opened\n{}",
        daemon.log()
    );
    assert_eq!(hypr.view_requests(), [PLACE_VIEWS]);

    // User closes the live view on Workspace 10 (e.g. Super+W / xdg_toplevel::Close).
    host.send_close();
    assert!(
        wait_until(TIMEOUT, || host.window_count() == 0),
        "live view did not close after xdg_toplevel::Close\n{}",
        daemon.log()
    );
    daemon.wait_for_log("session 1: live view closed");

    // While idle, the view stays closed and Hyprland gets no extra requests.
    thread::sleep(Duration::from_millis(200));
    assert_eq!(host.window_count(), 0);
    assert_eq!(hypr.view_requests(), [PLACE_VIEWS]);

    // Later, the agent runs another tool call on the SAME session without `watch`.
    let mark = probe.mark();
    let resp = shim.request(
        "tools/call",
        json!({"name": "click", "arguments": {"x": 320, "y": 240}}),
    );
    assert!(resp.get("error").is_none(), "click failed: {resp}");
    assert!(
        probe.wait_for(mark, |e| !presses(e).is_empty()),
        "click did not reach probe"
    );

    // The live view must automatically reopen silently on Workspace 10 (no SHOW_VIEWS).
    assert!(
        wait_until(TIMEOUT, || host.window_count() == 1),
        "subsequent tool call did not automatically reopen the closed live view\n{}",
        daemon.log()
    );
    let requests = hypr.view_requests();
    assert_eq!(
        requests,
        [PLACE_VIEWS, PLACE_VIEWS],
        "expected silent place_views before reopen, never show_views: {requests:?}"
    );
    assert!(
        !requests.contains(&SHOW_VIEWS.to_owned()),
        "reopening must be silent and never steal focus: {requests:?}"
    );

    // Closing a second time and running another tool call must reopen again.
    host.send_close();
    assert!(
        wait_until(TIMEOUT, || host.window_count() == 0),
        "live view did not close on second xdg_toplevel::Close\n{}",
        daemon.log()
    );
    assert!(
        wait_until(TIMEOUT, || {
            daemon.log().matches("session 1: live view closed").count() >= 2
        }),
        "daemon did not record second view close:\n{}",
        daemon.log()
    );

    let shot = shim.screenshot();
    assert_eq!((shot.width, shot.height), (1280, 800));
    assert!(
        wait_until(TIMEOUT, || host.window_count() == 1),
        "second tool call after second close did not reopen the live view\n{}",
        daemon.log()
    );
    assert_eq!(
        hypr.view_requests(),
        [PLACE_VIEWS, PLACE_VIEWS, PLACE_VIEWS]
    );
}

#[test]
fn disconnecting_live_view_reopens_silently_on_next_tool_call_without_watch() {
    let mut w = World::new();
    let mut agent = w.agent("reopen-disconnect-agent");
    assert!(w.has_view(agent.session));

    // Desktop disconnects the live view while the agent is idle (not taken over).
    disconnect_and_restart_host(&mut w);
    w.daemon.wait_for_log("session 1: live view closed");
    assert!(!w.has_view(agent.session));

    // A subsequent tool call on the same session must reopen the view without `watch`.
    let shot = agent.screenshot();
    assert_eq!((shot.width, shot.height), (1280, 800));
    w.view(agent.session);
    assert!(w.has_view(agent.session));
}
