//! The agent's keyboard: key combinations, and text typed as key presses,
//! given straight to the screen's seat, to the app on the screen. A character
//! a US keyboard lacks gets a key of its own in the keymap (see `keymap.rs`).

use std::ops::Range;

use smithay::backend::input::KeyState;
use smithay::input::keyboard::xkb::{self, Keysym};
use smithay::input::keyboard::{FilterResult, KeyboardHandle, Keycode};
use smithay::utils::SERIAL_COUNTER;

use crate::keymap::Key;
use crate::state::State;

/// Some of the symbols to type, and those of them the keymap adds to the US
/// layout to type them.
struct Run {
    syms: Range<usize>,
    added: Vec<Keysym>,
}

impl State {
    /// Types `text`. A control character other than newline and tab is
    /// refused before anything is typed.
    pub fn type_text(&mut self, text: &str) -> Result<(), String> {
        let keyboard = self.keyboard()?;
        // Validate every character before sending anything.
        let syms = text.chars().map(keysym).collect::<Result<Vec<_>, _>>()?;
        self.sync_text_input_focus();

        // When the focused app has enabled Wayland text-input and the text
        // contains non-BMP characters (e.g. emoji > U+FFFF, which toolkits
        // like Chromium truncate to 16 bits over wl_keyboard), deliver
        // non-control segments through text-input while still sending real
        // Return/Tab keys.
        let has_non_bmp = text.chars().any(|c| u32::from(c) > 0xFFFF);
        if has_non_bmp && self.type_via_text_input(&keyboard, text)? {
            return Ok(());
        }

        self.type_syms(&keyboard, &syms)
    }

    fn type_via_text_input(
        &mut self,
        keyboard: &KeyboardHandle<State>,
        text: &str,
    ) -> Result<bool, String> {
        // Probe first segment (or empty check) to see if text-input is active.
        if !self.text_input.is_active() {
            return Ok(false);
        }
        let mut segment = String::new();
        for c in text.chars() {
            if c == '\n' || c == '\t' {
                if !segment.is_empty() {
                    self.text_input.commit_text(&segment);
                    segment.clear();
                }
                let sym = keysym(c)?;
                let key = self.keymap.find(sym).ok_or_else(|| {
                    format!("can't type {}: no key for it", xkb::keysym_get_name(sym))
                })?;
                self.tap(keyboard, key);
            } else {
                segment.push(c);
            }
        }
        if !segment.is_empty() {
            self.text_input.commit_text(&segment);
        }
        Ok(true)
    }

    fn type_syms(
        &mut self,
        keyboard: &KeyboardHandle<State>,
        syms: &[Keysym],
    ) -> Result<(), String> {
        for run in self.runs(syms)? {
            if self.keymap.add(&run.added)? {
                self.send_keymap()?;
            }
            for sym in &syms[run.syms] {
                let key = self.keymap.find(*sym).ok_or_else(|| {
                    format!("can't type {}: no key for it", xkb::keysym_get_name(*sym))
                })?;
                self.tap(keyboard, key);
            }
        }
        Ok(())
    }

    /// Resolves `combo` into keycodes in press order, adding any missing non-US
    /// keysyms to the keymap. A name that isn't a key is refused before
    /// changing anything.
    fn resolve_combo(&mut self, combo: &str) -> Result<Vec<Keycode>, String> {
        let names = parts(combo);
        let chord = names.len() > 1;
        let syms = names
            .into_iter()
            .map(|name| key_named(name, combo, chord))
            .collect::<Result<Vec<_>, _>>()?;
        let mut added: Vec<Keysym> = Vec::new();
        for sym in &syms {
            if !self.keymap.on_us_keyboard(*sym) && !added.contains(sym) {
                added.push(*sym);
            }
        }
        if added.len() > self.keymap.room() {
            return Err(format!("{combo:?} has too many keys a US keyboard lacks"));
        }
        if self.keymap.add(&added)? {
            self.send_keymap()?;
        }
        let shift = self.keymap.shift;
        let mut held = Vec::new();
        for sym in syms {
            let key = self.keymap.find(sym).ok_or_else(|| {
                format!("can't press {}: no key for it", xkb::keysym_get_name(sym))
            })?;
            if key.shift && !held.contains(&shift) {
                held.push(shift);
            }
            held.push(key.code);
        }
        Ok(held)
    }

    /// Presses a combination like `ctrl+shift+t`, then lets go of it. A name
    /// that isn't a key is refused before anything is pressed.
    pub fn press_keys(&mut self, combo: &str) -> Result<(), String> {
        let keyboard = self.keyboard()?;
        let held = self.resolve_combo(combo)?;
        for &code in &held {
            self.key(&keyboard, code, KeyState::Pressed);
        }
        for code in held.into_iter().rev() {
            self.key(&keyboard, code, KeyState::Released);
        }
        Ok(())
    }

    /// Presses and holds a key combination without releasing it yet. A name
    /// that isn't a key is refused before anything is pressed.
    pub fn key_down(&mut self, combo: &str) -> Result<(), String> {
        let keyboard = self.keyboard()?;
        let held = self.resolve_combo(combo)?;
        for code in held {
            self.key(&keyboard, code, KeyState::Pressed);
        }
        Ok(())
    }

    /// Releases a key combination previously held by [`Self::key_down`].
    pub fn key_up(&mut self, combo: &str) -> Result<(), String> {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return Ok(());
        };
        let held = self.resolve_combo(combo)?;
        for code in held.into_iter().rev() {
            self.key(&keyboard, code, KeyState::Released);
        }
        Ok(())
    }

    /// Splits `syms` into runs that one keymap each can type.
    fn runs(&self, syms: &[Keysym]) -> Result<Vec<Run>, String> {
        let room = self.keymap.room();
        let mut runs = Vec::new();
        let (mut start, mut added) = (0, Vec::new());
        for (i, sym) in syms.iter().enumerate() {
            if self.keymap.on_us_keyboard(*sym) || added.contains(sym) {
                continue;
            }
            if room == 0 {
                return Err(
                    "can't type characters a US keyboard lacks: no keys are free".to_owned(),
                );
            }
            if added.len() == room {
                runs.push(Run {
                    syms: start..i,
                    added: std::mem::take(&mut added),
                });
                start = i;
            }
            added.push(*sym);
        }
        runs.push(Run {
            syms: start..syms.len(),
            added,
        });
        Ok(runs)
    }

    /// Presses and releases `key`, holding Shift if it needs it.
    fn tap(&mut self, keyboard: &KeyboardHandle<State>, key: Key) {
        let shift = self.keymap.shift;
        if key.shift {
            self.key(keyboard, shift, KeyState::Pressed);
        }
        self.key(keyboard, key.code, KeyState::Pressed);
        self.key(keyboard, key.code, KeyState::Released);
        if key.shift {
            self.key(keyboard, shift, KeyState::Released);
        }
    }

    fn key(&mut self, keyboard: &KeyboardHandle<State>, code: Keycode, state: KeyState) {
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.time();
        keyboard.input::<(), _>(self, code, state, serial, time, |_, _, _| {
            FilterResult::Forward
        });
    }

    /// The keyboard, if an app has it to type into.
    fn keyboard(&self) -> Result<KeyboardHandle<State>, String> {
        let keyboard = self
            .seat
            .get_keyboard()
            .ok_or("the screen has no keyboard")?;
        if keyboard.current_focus().is_none() {
            return Err("there is no app on your screen to type into".to_owned());
        }
        Ok(keyboard)
    }
}

/// Names agents use for keys, besides xkb's own (`Return`, `Page_Down`).
const KEY_NAMES: &[(&str, u32)] = &[
    ("ctrl", xkb::keysyms::KEY_Control_L),
    ("control", xkb::keysyms::KEY_Control_L),
    ("shift", xkb::keysyms::KEY_Shift_L),
    ("alt", xkb::keysyms::KEY_Alt_L),
    ("super", xkb::keysyms::KEY_Super_L),
    ("meta", xkb::keysyms::KEY_Super_L),
    ("win", xkb::keysyms::KEY_Super_L),
    ("cmd", xkb::keysyms::KEY_Super_L),
    ("enter", xkb::keysyms::KEY_Return),
    ("esc", xkb::keysyms::KEY_Escape),
    ("backspace", xkb::keysyms::KEY_BackSpace),
    ("del", xkb::keysyms::KEY_Delete),
    ("pageup", xkb::keysyms::KEY_Page_Up),
    ("pgup", xkb::keysyms::KEY_Page_Up),
    ("pagedown", xkb::keysyms::KEY_Page_Down),
    ("pgdn", xkb::keysyms::KEY_Page_Down),
];

/// The keys of a combination: `ctrl+shift+t` is `ctrl`, `shift`, `t`, and
/// `ctrl++` is `ctrl`, `+`.
fn parts(combo: &str) -> Vec<&str> {
    match combo.strip_suffix("++") {
        Some(rest) => rest.split('+').chain(["+"]).collect(),
        None if combo == "+" => vec!["+"],
        None => combo.split('+').collect(),
    }
}

/// The key symbol of a key's name, in any case: a name from `KEY_NAMES`,
/// an xkb key name, or a single character. In a chord (`CTRL+L`, `ctrl+Ä`),
/// a single letter is lowercased to its physical key so the chord does not
/// inject an unintended Shift; as a standalone key (`A`, `!`), its case is
/// kept so uppercase letters shift just like shifted punctuation.
fn key_named(name: &str, combo: &str, chord: bool) -> Result<Keysym, String> {
    let lower = name.to_lowercase();
    if let Some((_, sym)) = KEY_NAMES.iter().find(|(alias, _)| *alias == lower) {
        return Ok(Keysym::from(*sym));
    }
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let c = if chord {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(lower), None) => lower,
                _ => c,
            }
        } else {
            c
        };
        return Ok(xkb::utf32_to_keysym(u32::from(c)));
    }
    for flags in [xkb::KEYSYM_NO_FLAGS, xkb::KEYSYM_CASE_INSENSITIVE] {
        let sym = xkb::keysym_from_name(name, flags);
        if sym.raw() != xkb::keysyms::KEY_NoSymbol {
            return Ok(sym);
        }
    }
    Err(format!(
        "{name:?} in {combo:?} isn't a key. Name keys like ctrl, shift, alt, super, Return, \
         Tab, Escape, BackSpace, Delete, Up, Page_Down or F5, or give a single character, \
         joined with +"
    ))
}

/// The key symbol that types `c`.
fn keysym(c: char) -> Result<Keysym, String> {
    match c {
        '\n' => Ok(Keysym::from(xkb::keysyms::KEY_Return)),
        '\t' => Ok(Keysym::from(xkb::keysyms::KEY_Tab)),
        c if c.is_control() => Err(format!("can't type the control character {c:?}")),
        c => Ok(xkb::utf32_to_keysym(u32::from(c))),
    }
}
