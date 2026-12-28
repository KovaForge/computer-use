//! `open_url`: open a web page in the browser on the agent's screen.

use std::borrow::Cow;

use domain::profiles::ProfileName;
use ports::{BoxFuture, Screen, WebPage};
use serde_json::{Map, Value, json};

use crate::args::{self, invalid};
use crate::registry::{CallError, Effect, Tool, ToolOutput, ToolSpec};

pub struct OpenUrl;

impl Tool for OpenUrl {
    fn name(&self) -> &'static str {
        "open_url"
    }

    fn spec(&self) -> ToolSpec {
        let schema = json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "The page: an http:// or https:// URL.",
                },
                "private": {
                    "type": "boolean",
                    "description": "Open it in a private window, without your session's \
                                    cookies. Default false.",
                },
                "new_tab": {
                    "type": "boolean",
                    "default": false,
                    "description": "Open the page in a new tab instead of replacing the \
                                    current tab. Default false.",
                },
                "profile": {
                    "type": "string",
                    "description": "A saved browser profile the user made and told you the \
                                    name of, with their logins. Only on your session's first \
                                    page: a session keeps one profile, named or fresh, until \
                                    it ends. Default: a fresh profile.",
                },
                "screenshot": args::screenshot_on_schema(),
            },
            "required": ["url"],
        });
        ToolSpec::new(
            "open_url",
            "Open a web page in the browser on your screen. Returns once the page has \
             loaded and is in front, with a screenshot of the page, so you see it \
             without another call (`screenshot: false` leaves it out). The browser \
             starts the first time, with a fresh profile of your session's own: \
             cookies last until your session ends. With `profile`, it starts on a \
             profile the user saved instead, and what you sign in to is kept there. \
             With `private`, the page opens in a private window, which has none of \
             them. Pass `new_tab: true` to open in a new tab without replacing the \
             current tab.",
            schema,
        )
    }

    fn effect(&self) -> Effect {
        Effect::Open
    }

    fn takes_screenshot(&self) -> bool {
        true
    }

    fn screenshot_by_default(&self) -> bool {
        true
    }

    fn call<'a>(
        &'a self,
        screen: &'a dyn Screen,
        args: Map<String, Value>,
    ) -> BoxFuture<'a, Result<ToolOutput, CallError>> {
        Box::pin(async move {
            let url = web_url(&args)?;
            let private = args::flag(&args, "private")?;
            let new_tab = args::flag(&args, "new_tab")?;
            let page = WebPage {
                url: url.clone(),
                private,
                new_tab,
                profile: profile(&args)?,
                lock: None,
            };
            Ok(match screen.open_page(page).await {
                Ok(page) if page.loaded => ToolOutput::text(format!(
                    "Opened {} ({:?}); it has loaded and is on your screen.",
                    redact_userinfo(&page.url),
                    page.title
                )),
                Ok(page) => ToolOutput::text(format!(
                    "Opened {} ({:?}), still loading when the wait ended.",
                    redact_userinfo(&page.url),
                    page.title
                )),
                Err(e) => {
                    ToolOutput::error(format!("Couldn't open {}: {e}", redact_userinfo(&url)))
                }
            })
        })
    }

    /// A URL's user info, path, query and fragment can hold secrets (reset
    /// links, tokens): only its origin is kept, or its length if it has none.
    fn logged(&self, args: &Map<String, Value>) -> Map<String, Value> {
        let mut logged = args.clone();
        if let Some(url) = logged.get_mut("url") {
            *url = match url.as_str().and_then(origin) {
                Some(origin) => Value::String(origin),
                None => args::characters(url),
            };
        }
        logged
    }
}

/// Strips any embedded `userinfo@` from `url`'s authority so credentials are
/// never echoed back in MCP responses or errors.
fn redact_userinfo(url: &str) -> Cow<'_, str> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Cow::Borrowed(url);
    };
    let auth_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(auth_end);
    match authority.rsplit_once('@') {
        Some((_, host_port)) => Cow::Owned(format!("{scheme}://{host_port}{suffix}")),
        None => Cow::Borrowed(url),
    }
}

/// `url`'s origin, `scheme://host[:port]`, if it is a URL with a host.
fn origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let mut scheme_chars = scheme.chars();
    let scheme_ok = scheme_chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && scheme_chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
    let host_port = authority.rsplit('@').next().unwrap_or_default();
    let split = match host_port.strip_prefix('[') {
        Some(v6) => v6.find(']').map(|end| host_port.split_at(end + 2)),
        None => Some(host_port.split_at(host_port.find(':').unwrap_or(host_port.len()))),
    };
    let (host, port) = split?;
    let port_ok = port.is_empty()
        || port
            .strip_prefix(':')
            .is_some_and(|p| p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()));
    let host_ok = !host.is_empty()
        && host != "[]"
        && !host.chars().any(|c| c.is_whitespace() || c.is_control());
    (scheme_ok && host_ok && port_ok).then(|| {
        let port = if port == ":" { "" } else { port };
        format!("{}://{host}{port}", scheme.to_ascii_lowercase())
    })
}

/// The `url` argument, if it is an http or https URL with a host. Other
/// schemes (`file:`, `javascript:`, `chrome:` and the like) reach past the
/// web, so they are refused before any browser starts.
fn web_url(args: &Map<String, Value>) -> Result<String, CallError> {
    let url = match args.get("url") {
        Some(Value::String(url)) => url,
        Some(other) => {
            return Err(invalid(format!(
                "`url` must be a string, an http:// or https:// URL, not {other}"
            )));
        }
        None => {
            return Err(invalid("`url` is required: an http:// or https:// URL"));
        }
    };
    let valid_web = !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && origin(url).is_some_and(|o| o.starts_with("http://") || o.starts_with("https://"));
    if valid_web {
        Ok(url.clone())
    } else {
        Err(invalid(format!(
            "`url` must be an http:// or https:// URL with a host, not {url:?}"
        )))
    }
}

/// The `profile` argument, if given: a profile's name, never a path.
fn profile(args: &Map<String, Value>) -> Result<Option<ProfileName>, CallError> {
    match args.get("profile") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => ProfileName::parse(name).map(Some).map_err(|why| {
            invalid(format!(
                "`profile` must be the name of a profile the user made: {why}"
            ))
        }),
        Some(other) => Err(invalid(format!(
            "`profile` must be a string, the name of a profile the user made, not {other}"
        ))),
    }
}
