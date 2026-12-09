use std::time::{Duration, Instant};

use pengwm_core::command::Command;

use crate::config::keybinds::{
    find_keybind, key_name_to_keycode, parse_modifiers, split_keybind_str, KeybindConfig,
    ModifierFlags, MODIFIER_ALT, MODIFIER_CMD, MODIFIER_CTRL, MODIFIER_NONE, MODIFIER_SHIFT,
};
use crate::config::Settings;

const MODIFIER_MASK: ModifierFlags = MODIFIER_CMD | MODIFIER_ALT | MODIFIER_CTRL | MODIFIER_SHIFT;

/// True only for Escape with no command, option, control, or shift modifiers.
pub(crate) fn is_bare_escape(keycode: u16, raw_flags: u64) -> bool {
    keycode == 0x35 && (raw_flags & MODIFIER_MASK) == 0
}

/// System shortcuts that must never be intercepted, even if user binds them.
const SYSTEM_SAFE_SHORTCUTS: &[(u16, ModifierFlags)] = &[
    (0x30, MODIFIER_CMD),                  // Cmd+Tab — app switcher
    (0x30, MODIFIER_CMD | MODIFIER_SHIFT), // Cmd+Shift+Tab — reverse app switcher
    (0x32, MODIFIER_CMD),                  // Cmd+` — same-app window cycling (backtick)
    (0x32, MODIFIER_CMD | MODIFIER_SHIFT), // Cmd+Shift+` — reverse window cycling
    (0x31, MODIFIER_CMD),                  // Cmd+Space — Spotlight
    (0x31, MODIFIER_CMD | MODIFIER_ALT),   // Cmd+Alt+Space — Finder Spotlight
];

/// The chord (keycode + modifiers) that arms the prefix, plus how long the
/// armed window lasts. Defaults to `alt-space` / 1s.
#[derive(Debug, Clone)]
pub struct PrefixConfig {
    pub keycode: u16,
    pub modifiers: ModifierFlags,
    pub timeout: Duration,
}

impl Default for PrefixConfig {
    fn default() -> Self {
        Self {
            keycode: 0x31, // space
            modifiers: MODIFIER_ALT,
            timeout: Duration::from_secs(1),
        }
    }
}

impl PrefixConfig {
    /// Parse `"alt-space"` plus a timeout, falling back to defaults on bad
    /// input so a typo in the config can't brick the prefix.
    pub fn parse_or_default(s: &str, timeout_ms: u64) -> Self {
        let timeout = Duration::from_millis(timeout_ms.max(1));
        let (mod_str, key_name) = split_keybind_str(s);
        match key_name_to_keycode(key_name) {
            Some(keycode) => Self {
                keycode,
                modifiers: parse_modifiers(mod_str),
                timeout,
            },
            None => Self {
                timeout,
                ..Self::default()
            },
        }
    }
}

/// Decision returned by [`KeyDispatcher::on_keydown`] for a single key event.
#[derive(Debug, PartialEq)]
pub enum KeyDecision {
    /// Leave the event untouched so the focused application receives it.
    Pass,
    /// Suppress the OS key event without queuing a command (prefix arm or
    /// throttled non-repeatable key repeat).
    Swallow,
    /// Queue the matched command and swallow the key event once queued.
    Dispatch(Command),
}

/// Pure key-dispatch policy module: owns keybinds, prefix arming/timeout,
/// modifier masking, system-safe bypass, and autorepeat suppression behind one lock.
pub struct KeyDispatcher {
    keybinds: KeybindConfig,
    prefix: PrefixConfig,
    armed_until: Option<Instant>,
}

impl KeyDispatcher {
    /// Build a dispatcher with explicit keybinds and prefix configuration.
    pub fn new(keybinds: KeybindConfig, prefix: PrefixConfig) -> Self {
        Self {
            keybinds,
            prefix,
            armed_until: None,
        }
    }

    /// Build a dispatcher from resolved startup settings and keybinds.
    pub fn from_settings(settings: &Settings, keybinds: KeybindConfig) -> Self {
        Self::new(
            keybinds,
            PrefixConfig::parse_or_default(&settings.prefix, settings.prefix_timeout_ms),
        )
    }

    /// Atomically replace both keybinds and prefix config, clearing any active
    /// prefix arm window, and return the loaded binding count.
    pub fn reload(&mut self, keybinds: KeybindConfig, prefix: PrefixConfig) -> usize {
        self.keybinds = keybinds;
        self.prefix = prefix;
        self.armed_until = None;
        self.keybinds.bindings.len()
    }

    /// Whether a previously triggered prefix chord is still armed at `now`.
    pub fn is_armed(&self, now: Instant) -> bool {
        matches!(self.armed_until, Some(until) if now <= until)
    }

    /// Clear any armed prefix chord (e.g., when Escape dismisses the menubar dropdown).
    pub fn cancel_prefix(&mut self) {
        self.armed_until = None;
    }

    /// Classify one keydown event at `now` and advance prefix state.
    pub fn on_keydown(
        &mut self,
        keycode: u16,
        raw_flags: ModifierFlags,
        is_repeat: bool,
        now: Instant,
    ) -> KeyDecision {
        let modifiers = raw_flags & MODIFIER_MASK;
        let armed = self.is_armed(now);
        if !armed {
            self.armed_until = None;
        }
        if modifiers == MODIFIER_NONE && !armed {
            return KeyDecision::Pass;
        }
        if SYSTEM_SAFE_SHORTCUTS.contains(&(keycode, modifiers)) {
            return KeyDecision::Pass;
        }
        if keycode == self.prefix.keycode && modifiers == self.prefix.modifiers {
            self.armed_until = Some(now + self.prefix.timeout);
            return KeyDecision::Swallow;
        }
        if armed {
            // Exact chord first (works for any custom binds); then the short
            // follow-up: a bare key inherits the prefix modifiers, so with the
            // default `alt-space` prefix, `prefix, h` behaves like `alt-h`.
            let cmd = find_keybind(keycode, modifiers, &self.keybinds).or_else(|| {
                if modifiers == MODIFIER_NONE {
                    find_keybind(keycode, self.prefix.modifiers, &self.keybinds)
                } else {
                    None
                }
            });
            return match cmd {
                Some(command) => {
                    self.armed_until = if command.is_repeatable() {
                        Some(now + self.prefix.timeout)
                    } else {
                        None
                    };
                    Self::decide_command(command, is_repeat)
                }
                None => {
                    self.armed_until = None;
                    KeyDecision::Pass
                }
            };
        }
        if let Some(command) = find_keybind(keycode, modifiers, &self.keybinds) {
            return Self::decide_command(command, is_repeat);
        }
        KeyDecision::Pass
    }

    fn decide_command(command: Command, is_repeat: bool) -> KeyDecision {
        // Held one-shots/toggles must neither bounce state nor leak keystrokes
        // into the focused application.
        if is_repeat && !command.is_repeatable() {
            return KeyDecision::Swallow;
        }
        KeyDecision::Dispatch(command)
    }
}

#[cfg(test)]
#[path = "tests/key_dispatch.rs"]
mod tests;
