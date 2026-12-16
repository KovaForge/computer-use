//! FORK PATCH: #2: `desktop_input`: the user's real mouse and keyboard, on one window of their
//! desktop. Off unless their configuration turns it on. Input goes out only while the window it
//! names has focus.

use std::time::Duration;

use domain::desktop::{Combo, Window, covering, is_address};
use domain::limits::{Action, Refusal as LimitRefusal, is_browser};
use domain::view::APP_ID;
use ports::{BoxFuture, Button, DesktopInput, Screen, UserDesktop};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use tokio::time::sleep;

use crate::args;
use crate::desktop_screenshot::NO_DESKTOP;
use crate::key::Key;
use crate::registry::{Admit, CallError, Effect, Guard, Tool, ToolOutput, ToolSpec};

pub struct DesktopInputTool;

/// There is one mouse and one keyboard: calls, of any session, take turns.
static TURN: Mutex<()> = Mutex::const_new(());

/// How long Hyprland gets to move focus and the windows that move with it.
const SETTLE: Duration = Duration::from_millis(250);

/// How many characters are typed between two looks at which window has focus.
const CHUNK: usize = 32;

const OFF: &str = "Refused: desktop_input is turned off. It moves the user's real mouse and \
                   keyboard, so only they can turn it on (`desktop_input = true` in \
                   ~/.config/hypr-computer/config.toml, then restart hypr-computer). Use your own \
                   screen instead.";

const STOPPED: &str = "Stopped by the user.";

const ACTIONS: [&str; 5] = ["click", "move", "scroll", "type", "key"];

const DIRECTIONS: [&str; 4] = ["down", "up", "left", "right"];

/// What a call asks for. A point is measured from the window's top left corner.
enum Ask {
    Click {
        at: (i32, i32),
        button: Button,
        count: u32,
    },
    Move {
        at: (i32, i32),
    },
    Scroll {
        at: (i32, i32),
        down: i32,
        right: i32,
    },
    Type(String),
    Key {
        combo: Combo,
        keys: String,
    },
}

impl Ask {
    fn at(&self) -> Option<(i32, i32)> {
        match self {
            Ask::Click { at, .. } | Ask::Move { at } | Ask::Scroll { at, .. } => Some(*at),
            Ask::Type(_) | Ask::Key { .. } => None,
        }
    }
}

fn parse(args: &Map<String, Value>) -> Result<(Ask, String), CallError> {
    let action = args::string(args, "action")?;
    let address = args::string(args, "address")?;
    if !is_address(&address) {
        return Err(args::invalid(
            "`address` must be a window's address from desktop_windows, like 0x55d1c0de",
        ));
    }
    let at = || -> Result<(i32, i32), CallError> {
        let coordinate = |name| {
            i32::try_from(args::coordinate(args, name)?)
                .map_err(|_| args::invalid(format!("`{name}` is too large")))
        };
        Ok((coordinate("x")?, coordinate("y")?))
    };
    let ask = match action.as_str() {
        "click" => {
            let names = Button::ALL.map(Button::name);
            let button = args::choice(args, "button", "left", &names)?;
            Ask::Click {
                at: at()?,
                button: Button::from_name(button).unwrap_or(Button::Left),
                count: if args::flag(args, "double")? { 2 } else { 1 },
            }
        }
        "move" => Ask::Move { at: at()? },
        "scroll" => {
            let direction = args::choice(args, "direction", "down", &DIRECTIONS)?;
            let amount = args::count(args, "amount", 3, (1, 50))? as i32;
            let (down, right) = match direction {
                "up" => (-amount, 0),
                "right" => (0, amount),
                "left" => (0, -amount),
                _ => (amount, 0),
            };
            Ask::Scroll {
                at: at()?,
                down,
                right,
            }
        }
        "type" => {
            let text = args::string(args, "text")?;
            args::check_typable(&text)?;
            Ask::Type(text)
        }
        "key" => {
            let keys = args::string(args, "keys")?;
            let combo = Combo::parse(&keys).map_err(args::invalid)?;
            Ask::Key { combo, keys }
        }
        _ => {
            return Err(args::invalid(format!(
                "`action` must be one of {}",
                ACTIONS.join(", ")
            )));
        }
    };
    Ok((ask, address))
}

impl Tool for DesktopInputTool {
    fn name(&self) -> &'static str {
        "desktop_input"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ACTIONS},
                "address": {"type": "string", "description": "The window's address from desktop_windows."},
                "x": {"type": "integer", "description": "For click, move and scroll: logical pixels from the window's left edge."},
                "y": {"type": "integer", "description": "For click, move and scroll: logical pixels from the window's top edge."},
                "button": {"type": "string", "enum": ["left", "right", "middle"], "description": "For click. Default left."},
                "double": {"type": "boolean", "description": "For click: double click. Default false."},
                "direction": {"type": "string", "enum": DIRECTIONS, "description": "For scroll. Default down."},
                "amount": {"type": "integer", "minimum": 1, "maximum": 50, "description": "For scroll: wheel notches. Default 3."},
                "text": {"type": "string", "description": "For type."},
                "keys": {"type": "string", "description": "For key: Return, Escape, Tab, ctrl+l, ctrl+shift+t. Super and the desktop's own shortcuts are refused."},
            },
            "required": ["action", "address"],
        });
        ToolSpec::new(
            "desktop_input",
            "Moves the user's real mouse and keyboard: click, move, scroll, type or press keys in \
             one window of their own desktop, which they may be using. Your own screen (click, \
             type, key, scroll) is the default; use this only when the task is about a window on \
             the user's desktop. It gives that window focus first, switching workspace if it has \
             to, and sends nothing unless the window then has focus. Look with desktop_screenshot \
             of the window before and after.",
            schema,
        )
    }

    fn effect(&self) -> Effect {
        Effect::UserInput
    }

    fn call_guarded<'a>(
        &'a self,
        screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let session = guard.session();
            if !session.desktop_input() {
                return Ok(ToolOutput::error(OFF));
            }
            let (ask, address) = parse(&args)?;
            let Some(desktop) = session.user_desktop() else {
                return Ok(ToolOutput::error(NO_DESKTOP));
            };
            let _turn = TURN.lock().await;
            let target = Target {
                session,
                screen,
                desktop,
                address,
            };
            Ok(match target.send(ask).await {
                Ok(done) => ToolOutput::text(done),
                Err(why) => ToolOutput::error(why),
            })
        })
    }

    /// Typed text is kept as its length, and a key that may type a character as `key` keeps it.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        let mut logged = Map::new();
        for (name, value) in args {
            let known = |names: &[&str]| value.as_str().is_some_and(|v| names.contains(&v));
            let keep = match name.as_str() {
                "action" => known(&ACTIONS),
                "button" => known(&["left", "right", "middle"]),
                "direction" => known(&DIRECTIONS),
                "address" => value.as_str().is_some_and(is_address),
                "x" | "y" | "amount" => value.is_u64(),
                "double" => value.is_boolean(),
                _ => false,
            };
            let safe = if keep {
                value.clone()
            } else if name == "keys" {
                let only = Map::from_iter([(name.clone(), value.clone())]);
                Key.logged(&only)
                    .remove(name)
                    .unwrap_or_else(|| args::characters(value))
            } else {
                args::characters(value)
            };
            logged.insert(name.clone(), safe);
        }
        logged
    }
}

/// One call's window, and what it takes to send it input.
struct Target<'a> {
    session: &'a dyn Admit,
    screen: &'a dyn Screen,
    desktop: &'a dyn UserDesktop,
    address: String,
}

fn failed(e: ports::DesktopError) -> String {
    format!("Couldn't send input to the desktop: {e}")
}

impl Target<'_> {
    /// The window, if it is still there.
    async fn window(&self) -> Result<Window, String> {
        let windows = self.desktop.windows().await.map_err(failed)?;
        windows
            .into_iter()
            .find(|w| w.address == self.address && w.mapped)
            .ok_or_else(|| {
                format!(
                    "Refused: there is no window at {} now. Look again with desktop_windows.",
                    self.address
                )
            })
    }

    /// Refuses a window that agents may not send input to.
    fn allowed(&self, window: &Window) -> Result<(), String> {
        if let Some(name) = window.password_manager() {
            return Err(LimitRefusal::PasswordManager {
                name: name.to_owned(),
            }
            .to_string());
        }
        if window.class == APP_ID {
            return Err("Refused: that window is hypr-computer's own viewer.".to_owned());
        }
        // The sites limit is kept by hypr-computer's proxy, which the user's browser doesn't use.
        let class = window.class.as_str();
        let browser = is_browser(class)
            || ["chrome-", "chromium-", "brave-", "msedge-"]
                .iter()
                .any(|web_app| class.starts_with(web_app));
        let sites = matches!(
            self.session.allows(Action::Open { host: "" }),
            Err(LimitRefusal::Site { .. } | LimitRefusal::App { .. })
        );
        if browser && sites {
            return Err(
                "Refused: the user has limited which sites agents may open, which can't be kept \
                 to in their own browser. Use open_url on your screen."
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// The window, if input may go to it this instant: not stopped, and it has focus.
    async fn ready(&self) -> Result<Window, String> {
        if !self.screen.allow_input().await {
            return Err(STOPPED.to_owned());
        }
        let window = self.window().await?;
        self.allowed(&window)?;
        let active = self.desktop.active_window().await.map_err(failed)?;
        if active.as_deref() != Some(self.address.as_str()) {
            return Err(format!(
                "Refused: the window at {} doesn't have focus, so nothing was sent to it. \
                 Something else took focus: the user, or another window at that spot.",
                self.address
            ));
        }
        Ok(window)
    }

    /// Puts the pointer on (`x`, `y`) of the focused window.
    async fn point(&self, window: &Window, (x, y): (i32, i32)) -> Result<(), String> {
        let (at_x, at_y) = window.point(x, y).ok_or_else(|| outside(window, (x, y)))?;
        let monitors = self.desktop.monitors().await.map_err(failed)?;
        if !monitors.iter().any(|m| m.rect.contains(at_x, at_y)) {
            return Err(format!(
                "Refused: ({x}, {y}) of the window is off the edge of the screen."
            ));
        }
        let windows = self.desktop.windows().await.map_err(failed)?;
        if let Some(over) = covering(&windows, &monitors, window, at_x, at_y) {
            return Err(format!(
                "Refused: a floating {} window lies over ({x}, {y}), so the input would go to it.",
                over.class
            ));
        }
        self.desktop
            .move_pointer(at_x, at_y)
            .await
            .map_err(failed)?;
        // Focus follows the mouse: what is under the pointer now says where input would go.
        self.ready().await?;
        let (now_x, now_y) = self.desktop.pointer().await.map_err(failed)?;
        if now_x.abs_diff(at_x) > 1 || now_y.abs_diff(at_y) > 1 {
            return Err(
                "Refused: the pointer didn't stay where it was put (is the user \
                        moving the mouse?)."
                    .to_owned(),
            );
        }
        Ok(())
    }

    async fn input(&self, input: DesktopInput) -> Result<(), String> {
        self.desktop.input(input).await.map_err(failed)
    }

    async fn send(&self, ask: Ask) -> Result<String, String> {
        if self.desktop.locked().await.map_err(failed)? {
            return Err("Refused: the desktop is locked.".to_owned());
        }
        // Everything that can refuse the call does so before focus moves.
        let window = self.window().await?;
        self.allowed(&window)?;
        if let Some((x, y)) = ask.at()
            && window.point(x, y).is_none()
        {
            return Err(outside(&window, (x, y)));
        }
        if let Ask::Key { combo, keys } = &ask {
            let shortcuts = self.desktop.shortcuts().await.map_err(failed)?;
            if combo.is_desktop_shortcut(&shortcuts) {
                return Err(format!(
                    "Refused: {keys} is a shortcut of the desktop itself, not of the window."
                ));
            }
        }
        if !self.screen.allow_input().await {
            return Err(STOPPED.to_owned());
        }
        self.desktop
            .focus(self.address.clone())
            .await
            .map_err(failed)?;
        sleep(SETTLE).await;
        let window = self.ready().await?;
        let to = format!("the {} window {}", window.class, self.address);
        Ok(match ask {
            Ask::Click { at, button, count } => {
                self.point(&window, at).await?;
                self.input(DesktopInput::Click { button, count }).await?;
                let times = if count == 2 {
                    "Double-clicked"
                } else {
                    "Clicked"
                };
                format!(
                    "{times} the {} button at ({}, {}) in {to}.",
                    button.name(),
                    at.0,
                    at.1
                )
            }
            Ask::Move { at } => {
                self.point(&window, at).await?;
                format!("Moved the pointer to ({}, {}) in {to}.", at.0, at.1)
            }
            Ask::Scroll { at, down, right } => {
                self.point(&window, at).await?;
                self.input(DesktopInput::Scroll { down, right }).await?;
                format!("Scrolled at ({}, {}) in {to}.", at.0, at.1)
            }
            Ask::Type(text) => {
                let characters: Vec<char> = text.chars().collect();
                let mut typed = 0;
                for chunk in characters.chunks(CHUNK) {
                    let sent = match self.ready().await {
                        Ok(_) => {
                            let chunk = chunk.iter().collect();
                            self.input(DesktopInput::Type(chunk)).await
                        }
                        Err(why) => Err(why),
                    };
                    sent.map_err(|why| {
                        format!(
                            "{why} {typed} of {} characters were typed.",
                            characters.len()
                        )
                    })?;
                    typed += chunk.len();
                }
                format!("Typed {typed} characters into {to}.")
            }
            Ask::Key { combo, keys } => {
                self.ready().await?;
                self.input(DesktopInput::Key(combo)).await?;
                format!("Pressed {keys} in {to}.")
            }
        })
    }
}

fn outside(window: &Window, (x, y): (i32, i32)) -> String {
    format!(
        "Refused: ({x}, {y}) is outside the window, which is {}x{}.",
        window.rect.width, window.rect.height
    )
}
