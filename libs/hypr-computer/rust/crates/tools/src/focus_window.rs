//! `focus_window`: bring an open window to the front by id, app, and/or title.

use domain::limits::{Action, Refusal as LimitRefusal, is_password_manager};
use ports::{BoxFuture, Screen, WindowInfo};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{Admit, CallError, Guard, Tool, ToolOutput, ToolSpec};
use crate::windows::{display_app, format_window};

pub struct FocusWindow;

struct Selector {
    id: Option<u64>,
    app: Option<String>,
    title: Option<String>,
}

impl Selector {
    fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(id) = self.id {
            parts.push(format!("id={id}"));
        }
        if let Some(app) = &self.app {
            parts.push(format!("app={app:?}"));
        }
        if let Some(title) = &self.title {
            parts.push(format!("title={title:?}"));
        }
        parts.join(", ")
    }
}

impl Tool for FocusWindow {
    fn name(&self) -> &'static str {
        "focus_window"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Window id from `windows`."
                },
                "app": {
                    "type": "string",
                    "description": "Match a window by its app name or app_id (case-insensitive; exact match preferred, then substring)."
                },
                "title": {
                    "type": "string",
                    "description": "Match a window by its title (case-insensitive substring)."
                },
                "screenshot": args::screenshot_schema(),
            }
        });
        ToolSpec::new(
            "focus_window",
            format!(
                "Bring an open window to the front and give it focus, by `id` (from \
                 `windows`), `app`, and/or `title`. Combine `app` and `title` to \
                 disambiguate when multiple windows share an app. {}",
                args::INPUT_HINT
            ),
            schema,
        )
    }

    fn takes_screenshot(&self) -> bool {
        true
    }

    fn call<'a>(
        &'a self,
        screen: &'a dyn Screen,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let Some(selector) = parse_selector(&args)? else {
                return Ok(ToolOutput::error(
                    "Pass `id` (from `windows`), `app`, or `title` to pick a window.",
                ));
            };
            Ok(focus(screen, None, &selector).await)
        })
    }

    fn call_guarded<'a>(
        &'a self,
        screen: &'a dyn Screen,
        guard: &'a Guard<'a>,
        mut args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            args::flag(&args, "screenshot")?;
            args.remove("screenshot");
            let Some(selector) = parse_selector(&args)? else {
                return Ok(ToolOutput::error(
                    "Pass `id` (from `windows`), `app`, or `title` to pick a window.",
                ));
            };
            Ok(focus(screen, Some(guard.session()), &selector).await)
        })
    }
}

fn parse_selector(args: &Map<String, Value>) -> Result<Option<Selector>, CallError> {
    let id = match args.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|n| *n >= 1)
                .ok_or_else(|| invalid(format!("`id` must be a whole number >= 1, not {v}")))?,
        ),
    };
    let app = match args.get("app") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(other) => {
            return Err(invalid(format!(
                "`app` must be a non-empty string, not {other}"
            )));
        }
    };
    let title = match args.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(other) => {
            return Err(invalid(format!(
                "`title` must be a non-empty string, not {other}"
            )));
        }
    };
    if id.is_none() && app.is_none() && title.is_none() {
        return Ok(None);
    }
    Ok(Some(Selector { id, app, title }))
}

async fn focus(
    screen: &dyn Screen,
    session: Option<&dyn Admit>,
    selector: &Selector,
) -> ToolOutput {
    let windows = match screen.windows().await {
        Ok(list) => list,
        Err(e) => return ToolOutput::error(format!("Couldn't list windows: {e}")),
    };
    let target = match select_window(&windows, selector) {
        Ok(win) => win,
        Err(why) => return ToolOutput::error(why),
    };
    if is_password_manager(&target.app_id) {
        return ToolOutput::error(
            LimitRefusal::PasswordManager {
                name: target.app_id.clone(),
            }
            .to_string(),
        );
    }
    if let Some(session) = session
        && let Err(refused) = session.allows(Action::Input {
            app: target.app.as_deref(),
        })
    {
        return ToolOutput::error(refused.to_string());
    }
    match screen.focus_window(target.id).await {
        Ok(()) => ToolOutput::text(format!(
            "Focused window [{}] {} {:?}.",
            target.id,
            display_app(target),
            target.title
        )),
        Err(e) => ToolOutput::error(format!("Couldn't focus window: {e}")),
    }
}

fn select_window<'a>(
    windows: &'a [WindowInfo],
    selector: &Selector,
) -> Result<&'a WindowInfo, String> {
    if windows.is_empty() {
        return Err("No open windows to focus.".to_owned());
    }
    if let Some(id) = selector.id {
        let Some(win) = windows.iter().find(|w| w.id == id) else {
            return Err(format!(
                "No open window with id {id}. Open windows:\n{}",
                format_list(windows)
            ));
        };
        if let Some(app) = &selector.app
            && !app_substr(win, app)
        {
            return Err(format!(
                "Window [{}] {} {:?} does not match app {app:?}.",
                win.id,
                display_app(win),
                win.title
            ));
        }
        if let Some(title) = &selector.title
            && !title_substr(win, title)
        {
            return Err(format!(
                "Window [{}] {} {:?} does not match title {title:?}.",
                win.id,
                display_app(win),
                win.title
            ));
        }
        return Ok(win);
    }

    let exact: Vec<&WindowInfo> = windows
        .iter()
        .filter(|w| {
            selector.app.as_deref().is_none_or(|a| app_exact(w, a))
                && selector.title.as_deref().is_none_or(|t| title_exact(w, t))
        })
        .collect();
    let app_exact_title_sub: Vec<&WindowInfo> =
        if exact.is_empty() && selector.app.is_some() && selector.title.is_some() {
            windows
                .iter()
                .filter(|w| {
                    selector.app.as_deref().is_none_or(|a| app_exact(w, a))
                        && selector.title.as_deref().is_none_or(|t| title_substr(w, t))
                })
                .collect()
        } else {
            Vec::new()
        };
    let candidates = if !exact.is_empty() {
        exact
    } else if !app_exact_title_sub.is_empty() {
        app_exact_title_sub
    } else {
        windows
            .iter()
            .filter(|w| {
                selector.app.as_deref().is_none_or(|a| app_substr(w, a))
                    && selector.title.as_deref().is_none_or(|t| title_substr(w, t))
            })
            .collect()
    };

    match candidates.as_slice() {
        [] => Err(format!(
            "No open window matches {}. Open windows:\n{}",
            selector.describe(),
            format_list(windows)
        )),
        [one] => Ok(*one),
        many => Err(format!(
            "Multiple windows match {} (pass `id` or refine `app`/`title`):\n{}",
            selector.describe(),
            format_refs(many)
        )),
    }
}

fn app_exact(w: &WindowInfo, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    w.app.as_deref().is_some_and(|a| a.to_lowercase() == q)
        || (!w.app_id.is_empty() && w.app_id.to_lowercase() == q)
}

fn app_substr(w: &WindowInfo, query: &str) -> bool {
    let q = query.trim().to_lowercase();
    w.app
        .as_deref()
        .is_some_and(|a| a.to_lowercase().contains(&q))
        || w.app_id.to_lowercase().contains(&q)
}

fn title_exact(w: &WindowInfo, query: &str) -> bool {
    w.title.to_lowercase() == query.trim().to_lowercase()
}

fn title_substr(w: &WindowInfo, query: &str) -> bool {
    w.title
        .to_lowercase()
        .contains(&query.trim().to_lowercase())
}

fn format_list(windows: &[WindowInfo]) -> String {
    windows
        .iter()
        .map(format_window)
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_refs(windows: &[&WindowInfo]) -> String {
    windows
        .iter()
        .map(|w| format_window(w))
        .collect::<Vec<_>>()
        .join("\n")
}
