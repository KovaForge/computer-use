//! FORK PATCH: #2: the user's real desktop as the desktop tools see it: its windows and monitors,
//! and the rules on them (where a point lands, what is on top of it, which key presses belong to
//! the desktop rather than to a window). All lengths are the compositor's logical pixels.

use crate::limits::is_password_manager;

/// A rectangle of the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        (self.x..self.x.saturating_add(self.width)).contains(&x)
            && (self.y..self.y.saturating_add(self.height)).contains(&y)
    }

    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.x.saturating_add(other.width)
            && other.x < self.x.saturating_add(self.width)
            && self.y < other.y.saturating_add(other.height)
            && other.y < self.y.saturating_add(self.height)
    }

    /// The smallest rectangle holding both.
    pub fn union(&self, other: &Rect) -> Rect {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x.saturating_add(self.width)).max(other.x.saturating_add(other.width));
        let bottom = (self.y.saturating_add(self.height)).max(other.y.saturating_add(other.height));
        Rect {
            x,
            y,
            width: right.saturating_sub(x),
            height: bottom.saturating_sub(y),
        }
    }
}

/// A window on the user's desktop.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Window {
    /// The compositor's name for it, `0x` and hex digits.
    pub address: String,
    pub class: String,
    /// The class it opened with, which it may have changed since.
    pub initial_class: String,
    pub title: String,
    /// Its workspace's name.
    pub workspace: String,
    pub rect: Rect,
    pub focused: bool,
    pub xwayland: bool,
    pub floating: bool,
    pub fullscreen: bool,
    pub mapped: bool,
    pub hidden: bool,
}

impl Window {
    /// The class that makes it a password manager's or a password prompt's window, if one does.
    pub fn password_manager(&self) -> Option<&str> {
        [&self.class, &self.initial_class]
            .into_iter()
            .map(String::as_str)
            .find(|class| is_password_manager(class))
    }

    /// Whether it is on a workspace a monitor is showing now.
    pub fn shown(&self, monitors: &[Monitor]) -> bool {
        self.mapped
            && !self.hidden
            && monitors.iter().any(|m| {
                m.workspace == self.workspace
                    || (!m.special.is_empty() && m.special == self.workspace)
            })
    }

    /// The desktop point at (`x`, `y`) from the window's top left corner, if that is inside it.
    pub fn point(&self, x: i32, y: i32) -> Option<(i32, i32)> {
        let inside = (0..self.rect.width).contains(&x) && (0..self.rect.height).contains(&y);
        inside.then(|| (self.rect.x.saturating_add(x), self.rect.y.saturating_add(y)))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Monitor {
    pub name: String,
    /// Where it sits on the desktop, in logical pixels (its mode over its scale).
    pub rect: Rect,
    pub scale: f64,
    pub focused: bool,
    /// The names of the workspace and the special workspace (or "") it is showing.
    pub workspace: String,
    pub special: String,
}

/// A floating window that lies over (`x`, `y`) of `target`, a tiled one: floating windows are
/// drawn above tiled ones, so a click there would go to it.
pub fn covering<'a>(
    windows: &'a [Window],
    monitors: &[Monitor],
    target: &Window,
    x: i32,
    y: i32,
) -> Option<&'a Window> {
    if target.floating || target.fullscreen {
        return None;
    }
    windows.iter().find(|w| {
        w.address != target.address && w.floating && w.shown(monitors) && w.rect.contains(x, y)
    })
}

/// Whether `address` is a window address: `0x` and up to 16 hex digits, and so safe to quote.
pub fn is_address(address: &str) -> bool {
    address.strip_prefix("0x").is_some_and(|hex| {
        !hex.is_empty() && hex.len() <= 16 && hex.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

/// The factor that fits a `width` by `height` picture into `max` pixels a side; never above 1.
pub fn scale_to_fit(width: i32, height: i32, max: i32) -> f64 {
    let long = width.max(height);
    if long <= max {
        1.0
    } else {
        f64::from(max) / f64::from(long)
    }
}

/// A key press, or keys held together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Combo {
    /// Modifiers, as `wtype -M` names them: `shift`, `ctrl`, `alt`, `logo`.
    pub modifiers: Vec<&'static str>,
    /// The key's xkb keysym name.
    pub key: String,
}

/// A shortcut the desktop itself binds: the modifiers as Hyprland's mask, and the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub modmask: u32,
    pub key: String,
}

const MODIFIERS: &[(&[&str], &str, u32)] = &[
    (&["shift"], "shift", 1),
    (&["ctrl", "control"], "ctrl", 4),
    (&["alt"], "alt", 8),
    (&["super", "meta", "win", "cmd", "logo"], "logo", 64),
];

/// Names agents use for keys, and the keysym names they stand for.
const KEYS: &[(&str, &str)] = &[
    ("return", "Return"),
    ("enter", "Return"),
    ("escape", "Escape"),
    ("esc", "Escape"),
    ("tab", "Tab"),
    ("backspace", "BackSpace"),
    ("delete", "Delete"),
    ("del", "Delete"),
    ("insert", "Insert"),
    ("home", "Home"),
    ("end", "End"),
    ("up", "Up"),
    ("down", "Down"),
    ("left", "Left"),
    ("right", "Right"),
    ("page_up", "Prior"),
    ("pageup", "Prior"),
    ("pgup", "Prior"),
    ("page_down", "Next"),
    ("pagedown", "Next"),
    ("pgdn", "Next"),
    ("space", "space"),
    ("menu", "Menu"),
    ("+", "plus"),
    ("-", "minus"),
    ("=", "equal"),
    ("/", "slash"),
    ("\\", "backslash"),
    (".", "period"),
    (",", "comma"),
    (";", "semicolon"),
    ("'", "apostrophe"),
    ("`", "grave"),
    ("[", "bracketleft"),
    ("]", "bracketright"),
];

impl Combo {
    /// Reads `ctrl+shift+t`, `Return`, `ctrl++`.
    pub fn parse(combo: &str) -> Result<Combo, String> {
        let bad =
            || format!("`keys` must be a key, or modifiers and a key joined with +: {combo:?}");
        let (held, key) = match combo.strip_suffix("++") {
            Some(held) => (held, "+"),
            None if combo == "+" => ("", combo),
            None => combo.rsplit_once('+').unwrap_or(("", combo)),
        };
        let mut modifiers = Vec::new();
        for part in held.split('+').filter(|_| !held.is_empty()) {
            let found = MODIFIERS
                .iter()
                .find(|(names, _, _)| names.iter().any(|n| n.eq_ignore_ascii_case(part)));
            let (_, name, _) = found.ok_or_else(bad)?;
            if !modifiers.contains(name) {
                modifiers.push(*name);
            }
        }
        let named = KEYS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|(_, keysym)| (*keysym).to_owned());
        let function = key
            .strip_prefix(['f', 'F'])
            .and_then(|n| n.parse::<u8>().ok())
            .filter(|n| (1..=24).contains(n))
            .map(|n| format!("F{n}"));
        let plain = (!key.is_empty()
            && key.len() <= 32
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .then(|| key.to_owned());
        let key = named.or(function).or(plain).ok_or_else(bad)?;
        Ok(Combo { modifiers, key })
    }

    /// Its modifiers as Hyprland's mask.
    pub fn modmask(&self) -> u32 {
        MODIFIERS
            .iter()
            .filter(|(_, name, _)| self.modifiers.contains(name))
            .map(|(_, _, bit)| bit)
            .sum()
    }

    /// Whether the desktop, not the window in front, would act on it: anything with Super, anything
    /// `shortcuts` binds, and the console switch keys.
    pub fn is_desktop_shortcut(&self, shortcuts: &[Shortcut]) -> bool {
        let mask = self.modmask();
        let console = mask & 12 == 12 && (self.key.starts_with('F') || self.key == "Delete");
        mask & 64 != 0
            || console
            || shortcuts
                .iter()
                .any(|s| s.modmask == mask && s.key.eq_ignore_ascii_case(&self.key))
    }
}
