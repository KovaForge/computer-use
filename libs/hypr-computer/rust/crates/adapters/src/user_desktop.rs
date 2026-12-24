//! FORK PATCH: #2: the user's real desktop on Hyprland, for the desktop tools. Hyprland's IPC
//! socket says what is on it and moves focus and the pointer (its Lua dispatchers, as Hyprland
//! 0.57 with a Lua config takes them); `grim` captures it; `ydotool` clicks and scrolls; `wtype`
//! types and presses keys.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use domain::desktop::{Monitor, Rect, Shortcut, Window, is_address};
use ports::{BoxFuture, Button, DesktopError, DesktopInput, Png, UserDesktop};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::timeout;

use crate::hyprland::Hyprland;

/// How long one of the programs may take.
const PROGRAM_TIME: Duration = Duration::from_secs(30);

/// The user's desktop, given its Wayland socket and `$HYPRLAND_INSTANCE_SIGNATURE`; `None` on a
/// desktop that isn't Hyprland, where the desktop tools say so.
pub fn user_desktop(
    wayland_socket: Option<&Path>,
    hyprland: Option<&OsStr>,
) -> Option<Arc<dyn UserDesktop>> {
    let wayland = wayland_socket?;
    let signature = hyprland.filter(|s| !s.is_empty())?;
    Some(Arc::new(HyprlandDesktop {
        hyprland: Hyprland::new(wayland, signature)?,
        wayland: wayland.to_owned(),
    }))
}

struct HyprlandDesktop {
    hyprland: Hyprland,
    wayland: PathBuf,
}

impl fmt::Debug for HyprlandDesktop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HyprlandDesktop")
            .field("wayland", &self.wayland)
            .finish_non_exhaustive()
    }
}

impl HyprlandDesktop {
    /// Hyprland's answer to the query `j/<what>`.
    async fn query(&self, what: &str) -> Result<Value, DesktopError> {
        let reply = self.hyprland.reply(&format!("j/{what}")).await?;
        serde_json::from_str(&reply)
            .map_err(|e| DesktopError(format!("Hyprland's answer about {what} can't be read: {e}")))
    }

    /// What `program` printed, given `input` on its standard input.
    async fn run(
        &self,
        program: &str,
        args: &[String],
        input: &[u8],
    ) -> Result<Vec<u8>, DesktopError> {
        let failed = |why: &dyn std::fmt::Display| DesktopError(format!("{program}: {why}"));
        let mut command = Command::new(program);
        command
            .args(args)
            .env("WAYLAND_DISPLAY", &self.wayland)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // ydotool's daemon puts its socket in the runtime dir, where the Wayland socket is.
        if std::env::var_os("YDOTOOL_SOCKET").is_none()
            && let Some(runtime) = self.wayland.parent()
        {
            command.env("YDOTOOL_SOCKET", runtime.join(".ydotool_socket"));
        }
        let mut child = command.spawn().map_err(|e| failed(&e))?;
        let stdin = child.stdin.take();
        let done = async {
            if let Some(mut stdin) = stdin {
                stdin.write_all(input).await?;
            }
            child.wait_with_output().await
        };
        let output = timeout(PROGRAM_TIME, done)
            .await
            .map_err(|_| failed(&"it didn't finish in time"))?
            .map_err(|e| failed(&e))?;
        if !output.status.success() {
            let said = String::from_utf8_lossy(&output.stderr);
            return Err(failed(&format!("{}: {}", output.status, said.trim())));
        }
        Ok(output.stdout)
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn number(value: &Value) -> i32 {
    value
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .unwrap_or_default()
}

fn list(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn window(client: &Value) -> Window {
    Window {
        address: text(&client["address"]),
        class: text(&client["class"]),
        initial_class: text(&client["initialClass"]),
        title: text(&client["title"]),
        workspace: text(&client["workspace"]["name"]),
        rect: Rect {
            x: number(&client["at"][0]),
            y: number(&client["at"][1]),
            width: number(&client["size"][0]),
            height: number(&client["size"][1]),
        },
        focused: client["focusHistoryID"] == 0,
        xwayland: client["xwayland"] == true,
        floating: client["floating"] == true || client["pinned"] == true,
        fullscreen: number(&client["fullscreen"]) != 0,
        mapped: client["mapped"] == true,
        hidden: client["hidden"] == true,
    }
}

fn monitor(monitor: &Value) -> Monitor {
    let scale = monitor["scale"]
        .as_f64()
        .filter(|s| *s > 0.0)
        .unwrap_or(1.0);
    let logical = |pixels: &Value| (f64::from(number(pixels)) / scale).round() as i32;
    let (mut width, mut height) = (logical(&monitor["width"]), logical(&monitor["height"]));
    // The odd transforms turn the monitor on its side.
    if number(&monitor["transform"]) % 2 == 1 {
        std::mem::swap(&mut width, &mut height);
    }
    Monitor {
        name: text(&monitor["name"]),
        rect: Rect {
            x: number(&monitor["x"]),
            y: number(&monitor["y"]),
            width,
            height,
        },
        scale,
        focused: monitor["focused"] == true,
        workspace: text(&monitor["activeWorkspace"]["name"]),
        special: text(&monitor["specialWorkspace"]["name"]),
    }
}

impl UserDesktop for HyprlandDesktop {
    fn windows(&self) -> BoxFuture<'_, Result<Vec<Window>, DesktopError>> {
        Box::pin(async {
            Ok(list(self.query("clients").await?)
                .iter()
                .map(window)
                .collect())
        })
    }

    fn monitors(&self) -> BoxFuture<'_, Result<Vec<Monitor>, DesktopError>> {
        Box::pin(async {
            Ok(list(self.query("monitors").await?)
                .iter()
                .filter(|m| m["disabled"] != true)
                .map(monitor)
                .collect())
        })
    }

    fn active_window(&self) -> BoxFuture<'_, Result<Option<String>, DesktopError>> {
        Box::pin(async {
            let active = self.query("activewindow").await?;
            Ok(active["address"].as_str().map(str::to_owned))
        })
    }

    fn locked(&self) -> BoxFuture<'_, Result<bool, DesktopError>> {
        Box::pin(async {
            let locked = self.query("locked").await?;
            locked["locked"]
                .as_bool()
                .ok_or_else(|| DesktopError("Hyprland didn't say if it is locked".to_owned()))
        })
    }

    fn shortcuts(&self) -> BoxFuture<'_, Result<Vec<Shortcut>, DesktopError>> {
        Box::pin(async {
            Ok(list(self.query("binds").await?)
                .iter()
                .map(|bind| Shortcut {
                    modmask: bind["modmask"]
                        .as_u64()
                        .and_then(|m| u32::try_from(m).ok())
                        .unwrap_or_default(),
                    key: text(&bind["key"]),
                })
                .collect())
        })
    }

    fn focus(&self, address: String) -> BoxFuture<'_, Result<(), DesktopError>> {
        Box::pin(async move {
            // It is quoted into Lua: nothing but an address goes in.
            if !is_address(&address) {
                return Err(DesktopError(format!("{address:?} isn't a window address")));
            }
            let request = format!("/dispatch hl.dsp.focus({{window = \"address:{address}\"}})");
            self.hyprland.done(request).await
        })
    }

    fn move_pointer(&self, x: i32, y: i32) -> BoxFuture<'_, Result<(), DesktopError>> {
        Box::pin(async move {
            let request = format!("/dispatch hl.dsp.cursor.move({{x = {x}, y = {y}}})");
            self.hyprland.done(request).await
        })
    }

    fn pointer(&self) -> BoxFuture<'_, Result<(i32, i32), DesktopError>> {
        Box::pin(async {
            let at = self.query("cursorpos").await?;
            Ok((number(&at["x"]), number(&at["y"])))
        })
    }

    fn capture(&self, region: Rect, scale: f64) -> BoxFuture<'_, Result<Png, DesktopError>> {
        Box::pin(async move {
            let args = [
                "-s".to_owned(),
                format!("{scale:.6}"),
                "-g".to_owned(),
                format!(
                    "{},{} {}x{}",
                    region.x, region.y, region.width, region.height
                ),
                "-t".to_owned(),
                "png".to_owned(),
                "-".to_owned(),
            ];
            Ok(Png(self.run("grim", &args, &[]).await?))
        })
    }

    fn input(&self, input: DesktopInput) -> BoxFuture<'_, Result<(), DesktopError>> {
        Box::pin(async move {
            let words = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
            let (program, args, stdin) = match input {
                DesktopInput::Click { button, count } => {
                    // ydotool's codes: press and release of the button.
                    let code = match button {
                        Button::Left => "0xC0",
                        Button::Right => "0xC1",
                        Button::Middle => "0xC2",
                    };
                    let count = count.to_string();
                    let args = words(&["click", "--repeat", &count, "--next-delay", "60", code]);
                    ("ydotool", args, String::new())
                }
                DesktopInput::Scroll { down, right } => {
                    // The wheel counts up as positive.
                    let (x, y) = (right.to_string(), (-down).to_string());
                    let args = words(&["mousemove", "--wheel", "-x", &x, "-y", &y]);
                    ("ydotool", args, String::new())
                }
                // On standard input, so what is typed isn't in the process list.
                DesktopInput::Type(typed) => ("wtype", words(&["-"]), typed),
                DesktopInput::Key(combo) => {
                    let mut args = Vec::new();
                    for modifier in &combo.modifiers {
                        args.extend(words(&["-M", modifier]));
                    }
                    args.extend(words(&["-k", &combo.key]));
                    for modifier in combo.modifiers.iter().rev() {
                        args.extend(words(&["-m", modifier]));
                    }
                    ("wtype", args, String::new())
                }
            };
            self.run(program, &args, stdin.as_bytes()).await.map(|_| ())
        })
    }
}
