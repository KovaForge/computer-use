//! FORK PATCH: #2: `desktop_screenshot`: what is on the user's real screen now.

use domain::desktop::{Rect, is_address, scale_to_fit};
use ports::{BoxFuture, Png, Screen, UserDesktop};
use serde_json::{Map, Value, json};

use crate::args;
use crate::registry::{CallError, Content, Effect, Guard, Tool, ToolOutput, ToolSpec};

pub struct DesktopScreenshot;

/// The most pixels a side of the picture has.
const MAX_SIDE: i32 = 1920;

/// What to take a picture of.
enum Of {
    Desktop,
    Output(String),
    Window(String),
}

impl Tool for DesktopScreenshot {
    fn name(&self) -> &'static str {
        "desktop_screenshot"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "desktop_screenshot",
            "Take a screenshot of the user's real desktop: the screen they are using, with their \
             own windows, not your screen. Your own screen (screenshot) is the default; use this \
             only when the task is about something on the user's desktop. All monitors by default, \
             or one `output`, or one `window` by its address from desktop_windows. The text with \
             the picture says how its pixels map to desktop positions.",
            json!({
                "type": "object",
                "properties": {
                    "window": {"type": "string", "description": "A window's address from desktop_windows. It must be in view."},
                    "output": {"type": "string", "description": "A monitor's name from desktop_windows."},
                },
            }),
        )
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call_guarded<'a>(
        &'a self,
        _screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let window = args::optional_string(&args, "window")?;
            let output = args::optional_string(&args, "output")?;
            let of = match (window, output) {
                (Some(_), Some(_)) => {
                    return Err(args::invalid("give `window` or `output`, not both"));
                }
                (Some(window), None) if is_address(&window) => Of::Window(window),
                (Some(_), None) => {
                    return Err(args::invalid(
                        "`window` must be an address from desktop_windows, like 0x55d1c0de",
                    ));
                }
                (None, Some(output)) => Of::Output(output),
                (None, None) => Of::Desktop,
            };
            let Some(desktop) = guard.session().user_desktop() else {
                return Ok(ToolOutput::error(NO_DESKTOP));
            };
            Ok(match take(desktop, of).await {
                Ok((png, text)) => ToolOutput {
                    content: vec![Content::Image(png), Content::Text(text)],
                    is_error: false,
                },
                Err(why) => ToolOutput::error(why),
            })
        })
    }
}

pub(crate) const NO_DESKTOP: &str =
    "There is no desktop to reach: the desktop tools need the user's Hyprland session.";

/// The picture and what to say about it.
async fn take(desktop: &dyn UserDesktop, of: Of) -> Result<(Png, String), String> {
    let failed = |e: ports::DesktopError| format!("Couldn't take a screenshot of the desktop: {e}");
    let monitors = desktop.monitors().await.map_err(failed)?;
    let windows = desktop.windows().await.map_err(failed)?;
    let (region, what, window): (Rect, String, bool) = match of {
        Of::Desktop => {
            let region = monitors
                .iter()
                .map(|m| m.rect)
                .reduce(|a, b| a.union(&b))
                .ok_or("The desktop has no monitor to take a screenshot of.")?;
            (region, "the whole desktop".to_owned(), false)
        }
        Of::Output(name) => {
            let monitor = monitors
                .iter()
                .find(|m| m.name == name)
                .ok_or_else(|| format!("There is no monitor called {name}."))?;
            (monitor.rect, format!("monitor {name}"), false)
        }
        Of::Window(address) => {
            let window = windows
                .iter()
                .find(|w| w.address == address)
                .ok_or_else(|| format!("There is no window at {address} now."))?;
            if !window.shown(&monitors) {
                return Err(format!(
                    "The window at {address} is on workspace {}, which no monitor is showing. \
                     desktop_input with `move` on it would bring it into view.",
                    window.workspace
                ));
            }
            let what = format!("the {} window {address}", window.class);
            (window.rect, what, true)
        }
    };
    if let Some(secret) = windows
        .iter()
        .filter(|w| w.shown(&monitors) && w.rect.intersects(&region))
        .find_map(|w| w.password_manager())
    {
        return Err(format!(
            "Refused: {secret}, a password manager or a password prompt, is on that part of the \
             screen, which agents may never see. Ask the user to close it first."
        ));
    }
    let scale = scale_to_fit(region.width, region.height, MAX_SIDE);
    let png = desktop.capture(region, scale).await.map_err(failed)?;
    let size = size(&png).map_or(String::new(), |(w, h)| format!("{w}x{h} "));
    let map = if window {
        format!(
            "For desktop_input on this window, image pixel (px, py) is x = px / {scale:.4}, \
             y = py / {scale:.4}. Its top left is at desktop ({}, {}). Anything drawn over the \
             window shows too.",
            region.x, region.y
        )
    } else {
        format!(
            "Image pixel (px, py) is desktop ({} + px / {scale:.4}, {} + py / {scale:.4}) in \
             Hyprland's logical pixels.",
            region.x, region.y
        )
    };
    let text = format!("{size}picture of {what}. {map}");
    Ok((png, text))
}

/// A PNG's width and height, from its header.
fn size(png: &Png) -> Option<(u32, u32)> {
    let number = |at: usize| Some(u32::from_be_bytes(png.0.get(at..at + 4)?.try_into().ok()?));
    Some((number(16)?, number(20)?))
}
