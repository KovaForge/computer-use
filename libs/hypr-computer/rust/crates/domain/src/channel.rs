//! Release channels (`stable`, `rc`, `edge`) and CLI version formatting.

use std::fmt;
use std::str::FromStr;

/// Release channel tracked by `install.sh` and `hypr-computer update`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Channel {
    #[default]
    Stable,
    Rc,
    Edge,
}

impl Channel {
    /// All supported release channels in order from most conservative to most recent.
    pub const ALL: [Channel; 3] = [Channel::Stable, Channel::Rc, Channel::Edge];

    /// Canonical lowercase name of this channel.
    pub const fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Rc => "rc",
            Channel::Edge => "edge",
        }
    }

    /// Parses a strict lowercase channel name (`stable`, `rc`, or `edge`).
    pub fn parse(raw: &str) -> Result<Self, BadChannel> {
        match raw {
            "stable" => Ok(Channel::Stable),
            "rc" => Ok(Channel::Rc),
            "edge" => Ok(Channel::Edge),
            _ => Err(BadChannel(())),
        }
    }

    /// Parses the contents of a saved channel file, trimming surrounding whitespace.
    pub fn parse_saved(contents: &str) -> Option<Self> {
        let trimmed = contents.trim();
        if trimmed.is_empty() {
            return None;
        }
        Self::parse(trimmed).ok()
    }
}

impl fmt::Display for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Channel {
    type Err = BadChannel;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Returned when a string is not a recognized release channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BadChannel(());

impl fmt::Display for BadChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("release channel must be stable, rc, or edge")
    }
}

impl std::error::Error for BadChannel {}

/// Formats `hypr-computer version` output.
///
/// Normal stable installs print `pkg_version` verbatim (preserving existing CLI
/// contract). When a `build-version` file is present, the version carries an
/// `-edge` or `-rc` pre-release tag, or the saved channel is non-stable, the
/// channel is appended in parentheses (e.g. `1.6.0-edge.e59af91 (edge)` or
/// `1.7.0-rc.1 (rc)`).
pub fn format_version(
    pkg_version: &str,
    build_version: Option<&str>,
    saved_channel: Option<Channel>,
) -> String {
    let build = build_version.map(str::trim).filter(|s| !s.is_empty());
    let ver = build.unwrap_or(pkg_version);
    let inferred = if ver.contains("-edge") {
        Some(Channel::Edge)
    } else if ver.contains("-rc") {
        Some(Channel::Rc)
    } else {
        None
    };
    match (inferred, saved_channel) {
        (Some(ch), _) => format!("{ver} ({ch})"),
        (None, Some(ch)) if ch != Channel::Stable => format!("{ver} ({ch})"),
        (None, _) => ver.to_owned(),
    }
}
