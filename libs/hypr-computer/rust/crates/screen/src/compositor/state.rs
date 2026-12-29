//! Everything the screen holds, and how it is set up.

use std::error::Error;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use screen::SIZE;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::desktop::{PopupManager, Space, Window};
use smithay::input::{Seat, SeatState};
use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::{LoopHandle, LoopSignal};
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::utils::Transform;
use smithay::wayland::compositor::{CompositorClientState, CompositorState};
use smithay::wayland::dmabuf::DmabufState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shell::xdg::{ToplevelSurface, XdgShellState};
use smithay::wayland::shm::ShmState;
use smithay::wayland::viewporter::ViewporterState;
use smithay::wayland::xdg_activation::XdgActivationState;

#[path = "text_input.rs"]
pub mod text_input;

use crate::backend::Backend;
use crate::clipboard::Clipboard;
use crate::keymap::Keymap;
use crate::overlay::AgentOverlay;
use crate::reading::Reading;
use crate::seat::new_seat;
use crate::state::text_input::TextInputState;
use crate::user::User;
use crate::view::View;

/// The screen's size as Smithay wants it.
pub const WIDTH: i32 = SIZE.0 as i32;
pub const HEIGHT: i32 = SIZE.1 as i32;

pub struct State {
    pub display: DisplayHandle,
    loop_signal: LoopSignal,
    pub loop_handle: LoopHandle<'static, State>,
    started: Instant,
    /// The user's desktop's Wayland socket, if there is one.
    pub desktop: Option<PathBuf>,
    /// The live view, once the daemon has opened it.
    pub view: Option<View>,
    /// How many views were ever opened.
    pub views_opened: u64,
    /// The user taking the screen over from the view.
    pub user: User,
    /// Live-view agent cursor and click ripple state.
    pub overlay: AgentOverlay,
    /// FORK PATCH: #3: pointer buttons the agent left held down.
    pub held_buttons: Vec<ports::Button>,
    /// Cached encoded PNG for the latest rendered `self.frame`, plus reusable
    /// scratch buffers so screenshots avoid repeated multi-MB allocations.
    pub last_png: Option<(u64, Vec<u8>)>,
    pub rgb_scratch: Vec<u8>,

    pub space: Space<Window>,
    pub output: Output,
    /// Every app window, oldest first; one an app brought back to the front
    /// counts as new. Only `shown` is on the screen.
    pub windows: Vec<Window>,
    pub shown: Option<Window>,
    /// Next monotonic id assigned to newly mapped app windows (starts at 1).
    pub next_window_id: u64,
    /// New windows that haven't made their first commit: not on the screen
    /// until they are vetted (`vaults.rs`).
    pub pending: Vec<ToplevelSurface>,
    /// How many windows were refused as password managers'.
    pub refused: u64,
    pub popups: PopupManager,
    /// An app drew something since apps were last told to draw again.
    pub dirty: bool,
    /// How many windows have drawn their first picture.
    pub windows_drawn: u64,
    /// How many times apps have drawn, and when they last did.
    pub commits: u64,
    pub last_commit: Instant,
    /// Whether apps have read the agent's input.
    pub reading: Reading,
    /// How many renders changed what is on the screen.
    pub frame: u64,
    /// How many commits gave a surface a dmabuf buffer.
    pub dmabuf_commits: u64,

    pub backend: Backend,
    pub damage: OutputDamageTracker,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    /// linux-dmabuf; its global exists only on GLES (`dmabuf.rs`).
    pub dmabuf_state: DmabufState,
    pub seat_state: SeatState<State>,
    pub data_device_state: DataDeviceState,
    pub clipboard: Clipboard,
    pub seat: Seat<State>,
    pub xdg_activation_state: XdgActivationState,
    /// The keyboard's keymap, to look keys up in.
    pub keymap: Keymap,
    /// Compositor-driven Wayland text-input (v3 and v1) for UTF-8 / SMP text.
    pub text_input: TextInputState,
    _output_manager_state: OutputManagerState,
    _xdg_decoration_state: XdgDecorationState,
    _viewporter_state: ViewporterState,
}

impl State {
    pub fn new(
        display: DisplayHandle,
        loop_signal: LoopSignal,
        loop_handle: LoopHandle<'static, State>,
        desktop: Option<PathBuf>,
    ) -> Result<Self, Box<dyn Error>> {
        let backend = Backend::from_env()?;

        let output = Output::new(
            "hypr-computer".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "hypr-computer".to_owned(),
                model: "agent screen".to_owned(),
            },
        );
        let mode = Mode {
            size: (WIDTH, HEIGHT).into(),
            refresh: 60_000,
        };
        let _global = output.create_global::<State>(&display);
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Integer(1)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        let mut space = Space::default();
        space.map_output(&output, (0, 0));
        let damage = OutputDamageTracker::from_output(&output);
        let mut seat_state = SeatState::new();
        let seat = new_seat(&mut seat_state, &display)?;

        let mut state = State {
            compositor_state: CompositorState::new::<State>(&display),
            xdg_shell_state: XdgShellState::new::<State>(&display),
            shm_state: ShmState::new::<State>(&display, vec![]),
            dmabuf_state: DmabufState::new(),
            seat_state,
            data_device_state: DataDeviceState::new::<State>(&display),
            clipboard: Clipboard::default(),
            seat,
            xdg_activation_state: XdgActivationState::new::<State>(&display),
            text_input: TextInputState::new(&display),
            _output_manager_state: OutputManagerState::new_with_xdg_output::<State>(&display),
            _xdg_decoration_state: XdgDecorationState::new::<State>(&display),
            _viewporter_state: ViewporterState::new::<State>(&display),
            display,
            loop_signal,
            loop_handle,
            started: Instant::now(),
            desktop,
            view: None,
            views_opened: 0,
            user: User::default(),
            overlay: AgentOverlay::default(),
            held_buttons: Vec::new(),
            last_png: None,
            rgb_scratch: Vec::new(),
            space,
            output,
            windows: Vec::new(),
            shown: None,
            next_window_id: 1,
            pending: Vec::new(),
            refused: 0,
            popups: PopupManager::default(),
            dirty: true,
            windows_drawn: 0,
            commits: 0,
            last_commit: Instant::now(),
            reading: Reading::default(),
            frame: 0,
            dmabuf_commits: 0,
            backend,
            damage,
            keymap: Keymap::us()?,
        };
        state.send_keymap()?;
        state.offer_dmabuf()?;
        Ok(state)
    }

    pub fn stop(&self) {
        self.loop_signal.stop();
    }

    /// The time for an input event, in milliseconds.
    pub fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }

    /// Synchronizes text-input focus with the current keyboard focus.
    pub fn sync_text_input_focus(&mut self) {
        let focused = self
            .seat
            .get_keyboard()
            .and_then(|keyboard| keyboard.current_focus());
        self.text_input.sync_focus(focused);
    }

    /// Lets the shown app draw its next frame, if it drew since the last one,
    /// and advances any live-view ripple animation independently of app commits.
    pub fn frame_tick(&mut self) {
        self.sync_text_input_focus();
        if self.overlay.is_animating() {
            self.tick_view_overlay();
        }
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if let Some(window) = &self.shown {
            let output = &self.output;
            window.send_frame(
                output,
                self.started.elapsed(),
                Some(Duration::ZERO),
                |_, _| Some(output.clone()),
            );
        }
        self.space.refresh();
        self.popups.cleanup();
        self.draw_view();
    }
}

/// What the screen keeps for each app connected to it.
#[derive(Default)]
pub struct ClientState {
    pub compositor: CompositorClientState,
    /// The process that connected, and when it started (`vaults.rs`).
    pub process: OnceLock<(i32, u64)>,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
