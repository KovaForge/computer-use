//! FORK PATCH: #2: `desktop_windows`: the windows and monitors of the user's real desktop.

use ports::{BoxFuture, Screen, UserDesktop};
use serde_json::{Map, Value, json};

use crate::desktop_screenshot::NO_DESKTOP;
use crate::registry::{CallError, Effect, Guard, Tool, ToolOutput, ToolSpec};

pub struct DesktopWindows;

impl Tool for DesktopWindows {
    fn name(&self) -> &'static str {
        "desktop_windows"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec::new(
            "desktop_windows",
            "List the windows and monitors of the user's real desktop (not your screen): each \
             window's address, class, title, workspace, position `at`, `size`, whether it has \
             focus, is an XWayland window and is in view. Positions are Hyprland's logical \
             pixels. The address is what desktop_screenshot and desktop_input take.",
            json!({"type": "object", "properties": {}}),
        )
    }

    fn effect(&self) -> Effect {
        Effect::Look
    }

    fn call_guarded<'a>(
        &'a self,
        _screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        _args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let Some(desktop) = guard.session().user_desktop() else {
                return Ok(ToolOutput::error(NO_DESKTOP));
            };
            Ok(match list(desktop).await {
                Ok(list) => ToolOutput::text(list.to_string()),
                Err(e) => ToolOutput::error(format!("Couldn't list the desktop's windows: {e}")),
            })
        })
    }
}

async fn list(desktop: &dyn UserDesktop) -> Result<Value, ports::DesktopError> {
    let monitors = desktop.monitors().await?;
    let windows: Vec<Value> = desktop
        .windows()
        .await?
        .iter()
        .filter(|w| w.mapped)
        .map(|w| {
            // A password manager's title can name the entry that is open.
            let title = w
                .password_manager()
                .map_or(w.title.as_str(), |_| "(hidden)");
            json!({
                "address": w.address,
                "class": w.class,
                "title": title,
                "workspace": w.workspace,
                "at": [w.rect.x, w.rect.y],
                "size": [w.rect.width, w.rect.height],
                "focused": w.focused,
                "xwayland": w.xwayland,
                "in_view": w.shown(&monitors),
            })
        })
        .collect();
    let monitors: Vec<Value> = monitors
        .iter()
        .map(|m| {
            json!({
                "name": m.name,
                "at": [m.rect.x, m.rect.y],
                "size": [m.rect.width, m.rect.height],
                "scale": m.scale,
                "focused": m.focused,
                "workspace": m.workspace,
            })
        })
        .collect();
    Ok(json!({"monitors": monitors, "windows": windows}))
}
