//! `launch_app`: start an installed app on the agent's screen.

use ports::{AppCommand, BoxFuture, Launched, Screen};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct LaunchApp;

/// FORK PATCH: #4: variables that would weaken the sandbox, hijack the dynamic
/// loader, redirect the path, or alter proxy routing.
const RESERVED_ENV: &[&str] = &[
    "WAYLAND_DISPLAY",
    "WAYLAND_SOCKET",
    "XDG_RUNTIME_DIR",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "PATH",
    "http_proxy",
    "https_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
];

/// FORK PATCH: #6: where an app keeps its files. Settable, so an agent can
/// test an app on a throwaway home instead of wrapping it in `env`.
const HOME_ENV: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
];

fn parse_env(args: &Map<String, Value>) -> Result<Vec<(String, String)>, CallError> {
    let Some(value) = args.get("env").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let Some(map) = value.as_object() else {
        return Err(invalid(
            "`env` must be an object mapping variable names to string values",
        ));
    };
    let mut env = Vec::with_capacity(map.len());
    for (name, val) in map {
        if !valid_env_name(name) {
            return Err(invalid(format!(
                "`env` variable name {name:?} must be non-empty, use only ASCII letters, \
                 digits, and '_', and not start with a digit"
            )));
        }
        if is_reserved_env(name) {
            return Err(invalid(format!(
                "`env` variable {name:?} is reserved and cannot be overridden"
            )));
        }
        let Some(text) = val.as_str() else {
            return Err(invalid(format!(
                "`env.{name}` must be a string, not a non-string value"
            )));
        };
        if text.contains('\0') {
            return Err(invalid(format!(
                "`env.{name}` must not contain a NUL character"
            )));
        }
        // Apps ignore a relative XDG directory and use the user's real one.
        if HOME_ENV.contains(&name.as_str()) && !text.starts_with('/') {
            return Err(invalid(format!("`env.{name}` must be an absolute path")));
        }
        env.push((name.clone(), text.to_owned()));
    }
    env.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(env)
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_reserved_env(name: &str) -> bool {
    RESERVED_ENV.contains(&name) || name.starts_with("LD_") || name.starts_with("HYPR_COMPUTER_")
}

impl Tool for LaunchApp {
    fn name(&self) -> &'static str {
        "launch_app"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "app": {
                    "type": "string",
                    "description": "The program: a name on PATH, like foot or pinta, or a path.",
                },
                "args": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Its arguments, one string each.",
                },
                "env": {
                    "type": "object",
                    "additionalProperties": {"type": "string"},
                    "description": "Optional extra environment variables (KEY: VALUE) for the app. Sandbox, loader (LD_*), PATH, proxy, and HYPR_COMPUTER_* variables are refused. To try an app on a throwaway home, set HOME to an absolute path: the XDG_*_HOME directories then follow it, unless you set them here too. Setting only an XDG_*_HOME leaves the rest on the user's real home.",
                },
                "screenshot": args::screenshot_schema(),
            },
            "required": ["app"],
        });
        ToolSpec::new(
            "launch_app",
            "Start an installed app on your screen. Returns once its window is \
             there: it fills the screen, in front of any other. The app, and \
             everything it starts, ends with your session. Pass `screenshot: true` \
             to include a screenshot after it opens.",
            schema,
        )
    }

    fn effect(&self) -> Effect {
        Effect::Launch
    }

    fn takes_screenshot(&self) -> bool {
        true
    }

    /// FORK PATCH: #4: log only env variable keys, never their values.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        let mut logged = Map::new();
        for (key, value) in args {
            let safe = match key.as_str() {
                "app" | "args" | "screenshot" => value.clone(),
                "env" => match value.as_object() {
                    Some(map) => {
                        let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
                        keys.sort_unstable();
                        json!(keys)
                    }
                    None => args::characters(value),
                },
                _ => args::characters(value),
            };
            logged.insert(key.clone(), safe);
        }
        logged
    }

    fn call<'a>(
        &'a self,
        screen: &'a dyn Screen,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let program = args::string(&args, "app")?;
            let app = AppCommand {
                program: program.clone(),
                args: args::strings(&args, "args")?,
                env: parse_env(&args)?,
            };
            Ok(match screen.launch(app).await {
                Ok(Launched::Window { pid }) => ToolOutput::text(format!(
                    "Started {program} (pid {pid}); its window is on your screen."
                )),
                Ok(Launched::NoWindow { pid, waited }) => ToolOutput::text(format!(
                    "Started {program} (pid {pid}), but it opened no window within {}s. \
                     Take a screenshot to see whether it has since.",
                    waited.as_secs()
                )),
                Ok(Launched::Exited {
                    status,
                    failed,
                    output,
                }) => {
                    let said = if output.is_empty() {
                        String::new()
                    } else {
                        format!(" It printed:\n{output}")
                    };
                    if failed {
                        ToolOutput::error(format!(
                            "{program} exited ({status}) before it opened a window.{said}"
                        ))
                    } else {
                        ToolOutput::text(format!(
                            "{program} ran and exited ({status}), and no window opened.{said}"
                        ))
                    }
                }
                Ok(Launched::PasswordManager) => ToolOutput::error(format!(
                    "Refused: {program}'s window is a password manager's or a password \
                     prompt's, which agents may never see or use, so it was ended. Ask the user \
                     to do this part themselves."
                )),
                Err(e) => ToolOutput::error(format!("Couldn't start {program}: {e}")),
            })
        })
    }
}
