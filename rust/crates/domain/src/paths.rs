//! Where the daemon listens, and where the user's desktop is. The daemon and
//! the shim both use this, so they can't disagree.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

/// The directory under `$XDG_RUNTIME_DIR` that holds the daemon's socket.
pub const DIR_NAME: &str = "hypr-computer";
/// The socket's file name inside [`DIR_NAME`].
pub const SOCKET_NAME: &str = "daemon.sock";
/// The file name of the socket the `hypr-computer` commands use, inside
/// [`DIR_NAME`].
pub const CONTROL_NAME: &str = "control.sock";
/// The file name of the limits `hypr-computer allow` sets, inside [`DIR_NAME`] (`limits::Limits::record`).
pub const LIMITS_NAME: &str = "limits";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeDirError {
    Unset,
    NotAbsolute(PathBuf),
}

impl fmt::Display for RuntimeDirError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeDirError::Unset => f.write_str(
                "XDG_RUNTIME_DIR is not set; run this inside your login session (it is usually /run/user/$UID)",
            ),
            RuntimeDirError::NotAbsolute(p) => write!(
                f,
                "XDG_RUNTIME_DIR must be an absolute path, not {}",
                p.display()
            ),
        }
    }
}

impl std::error::Error for RuntimeDirError {}

/// The daemon's directory, given the value of `$XDG_RUNTIME_DIR`.
pub fn daemon_dir(runtime_dir: Option<&OsStr>) -> Result<PathBuf, RuntimeDirError> {
    let dir = match runtime_dir {
        Some(d) if !d.is_empty() => Path::new(d),
        _ => return Err(RuntimeDirError::Unset),
    };
    if !dir.is_absolute() {
        return Err(RuntimeDirError::NotAbsolute(dir.to_path_buf()));
    }
    Ok(dir.join(DIR_NAME))
}

/// The daemon's socket, given the value of `$XDG_RUNTIME_DIR`.
pub fn daemon_socket(runtime_dir: Option<&OsStr>) -> Result<PathBuf, RuntimeDirError> {
    Ok(daemon_dir(runtime_dir)?.join(SOCKET_NAME))
}

/// The socket the `hypr-computer` commands use, given the value of
/// `$XDG_RUNTIME_DIR`.
pub fn control_socket(runtime_dir: Option<&OsStr>) -> Result<PathBuf, RuntimeDirError> {
    Ok(daemon_dir(runtime_dir)?.join(CONTROL_NAME))
}

/// The limits `hypr-computer allow` sets, given the value of `$XDG_RUNTIME_DIR`: in the runtime dir, so
/// they hold across a restart of the daemon and end with the login session.
pub fn limits_file(runtime_dir: Option<&OsStr>) -> Result<PathBuf, RuntimeDirError> {
    Ok(daemon_dir(runtime_dir)?.join(LIMITS_NAME))
}

/// hypr-computer's own dir in the user's state dir:
/// `$XDG_STATE_HOME/hypr-computer`, or `~/.local/state/hypr-computer`.
pub fn state_dir(xdg_state_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    xdg_dir(xdg_state_home, home, ".local/state")
}

/// The user's settings: `$XDG_CONFIG_HOME/hypr-computer/config.toml`, or
/// `~/.config/hypr-computer/config.toml`.
pub fn config_file(xdg_config_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    Some(xdg_dir(xdg_config_home, home, ".config")?.join("config.toml"))
}

/// The saved release channel file name inside `$XDG_CONFIG_HOME/hypr-computer`.
pub const CHANNEL_NAME: &str = "channel";

/// The optional build version metadata file name inside the install lib dir.
pub const BUILD_VERSION_NAME: &str = "build-version";

/// The user's saved release channel: `$XDG_CONFIG_HOME/hypr-computer/channel`, or
/// `~/.config/hypr-computer/channel`.
pub fn channel_file(xdg_config_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    Some(xdg_dir(xdg_config_home, home, ".config")?.join(CHANNEL_NAME))
}

/// The optional build version metadata file beside an installed binary:
/// `<lib_dir>/build-version`.
pub fn build_version_file(lib_dir: &Path) -> PathBuf {
    lib_dir.join(BUILD_VERSION_NAME)
}

/// hypr-computer's dir in an XDG base dir: in `$XDG_..._HOME` (`xdg`), or in
/// `~/<default>` when that is unset, empty or not absolute, as the XDG spec
/// says. `None` if neither gives an absolute path.
fn xdg_dir(xdg: Option<&OsStr>, home: Option<&OsStr>, default: &str) -> Option<PathBuf> {
    let absolute =
        |dir: Option<&OsStr>| dir.map(PathBuf::from).filter(|d: &PathBuf| d.is_absolute());
    let base = match absolute(xdg) {
        Some(base) => base,
        None => absolute(home)?.join(default),
    };
    Some(base.join(DIR_NAME))
}

/// The action log's dir, inside [`state_dir`].
pub const LOG_NAME: &str = "log";

/// The browser downloads dir, inside [`state_dir`].
pub const DOWNLOADS_NAME: &str = "downloads";

/// The folder that holds downloaded browser files:
/// `$XDG_STATE_HOME/hypr-computer/downloads`, or
/// `~/.local/state/hypr-computer/downloads`.
pub fn downloads_dir(xdg_state_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    Some(state_dir(xdg_state_home, home)?.join(DOWNLOADS_NAME))
}

/// The folder that holds the saved browser profiles:
/// `$XDG_DATA_HOME/hypr-computer/profiles`, or
/// `~/.local/share/hypr-computer/profiles`.
pub fn profiles_dir(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    Some(xdg_dir(xdg_data_home, home, ".local/share")?.join("profiles"))
}

/// The folder that holds the saved workflows:
/// `$XDG_DATA_HOME/hypr-computer/workflows`, or
/// `~/.local/share/hypr-computer/workflows`.
pub fn workflows_dir(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    Some(xdg_dir(xdg_data_home, home, ".local/share")?.join("workflows"))
}

/// The user's desktop's Wayland socket, given the values of
/// `$WAYLAND_DISPLAY` and `$XDG_RUNTIME_DIR`, as Wayland apps find it:
/// `$WAYLAND_DISPLAY` if it is absolute, otherwise inside the runtime dir.
pub fn desktop_socket(
    wayland_display: Option<&OsStr>,
    runtime_dir: Option<&OsStr>,
) -> Option<PathBuf> {
    let display = Path::new(wayland_display.filter(|d| !d.is_empty())?);
    if display.is_absolute() {
        return Some(display.to_path_buf());
    }
    let dir = Path::new(runtime_dir.filter(|d| !d.is_empty())?);
    dir.is_absolute().then(|| dir.join(display))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_lives_in_its_own_dir_under_the_runtime_dir() {
        assert_eq!(
            daemon_socket(Some(OsStr::new("/run/user/1000"))),
            Ok(Path::new("/run/user/1000/hypr-computer/daemon.sock").to_path_buf())
        );
    }

    #[test]
    fn unset_or_empty_runtime_dir_is_an_error_that_says_what_to_do() {
        assert_eq!(daemon_socket(None), Err(RuntimeDirError::Unset));
        assert_eq!(
            daemon_socket(Some(OsStr::new(""))),
            Err(RuntimeDirError::Unset)
        );
        assert!(RuntimeDirError::Unset.to_string().contains("login session"));
    }

    #[test]
    fn relative_runtime_dir_is_refused() {
        assert_eq!(
            daemon_socket(Some(OsStr::new("run/user/1000"))),
            Err(RuntimeDirError::NotAbsolute(PathBuf::from("run/user/1000")))
        );
    }
}
