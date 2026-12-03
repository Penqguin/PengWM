use std::time::{Duration, Instant};

use pengwm_core::command::Command;

use crate::config::keybinds::{
    find_keybind, key_name_to_keycode, parse_modifiers, split_keybind_str, KeybindConfig,
    ModifierFlags, MODIFIER_ALT, MODIFIER_CMD, MODIFIER_CTRL, MODIFIER_NONE, MODIFIER_SHIFT,
};
use crate::config::Settings;

const MODIFIER_MASK: ModifierFlags = MODIFIER_CMD | MODIFIER_ALT | MODIFIER_CTRL | MODIFIER_SHIFT;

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
mod tests {
    use super::*;
    use crate::config::keybinds::Keybind;
    use pengwm_core::tree::Direction;

    fn now() -> Instant {
        Instant::now()
    }

    fn default_dispatcher() -> KeyDispatcher {
        KeyDispatcher::new(KeybindConfig::default(), PrefixConfig::default())
    }

    #[test]
    fn prefix_chord_arms() {
        let mut d = KeyDispatcher::new(KeybindConfig { bindings: vec![] }, PrefixConfig::default());
        let t0 = now();
        let out = d.on_keydown(0x31, MODIFIER_ALT, false, t0);
        assert_eq!(out, KeyDecision::Swallow);
        assert!(d.is_armed(t0));
    }

    #[test]
    fn unrelated_key_passes_through_unarmed() {
        let mut d = KeyDispatcher::new(KeybindConfig { bindings: vec![] }, PrefixConfig::default());
        let out = d.on_keydown(0x04, MODIFIER_ALT, false, now());
        assert_eq!(out, KeyDecision::Pass);
    }

    #[test]
    fn bare_followup_inherits_prefix_modifiers() {
        let mut d = default_dispatcher();
        let t0 = now();
        assert_eq!(
            d.on_keydown(0x31, MODIFIER_ALT, false, t0),
            KeyDecision::Swallow
        );
        // Bare `h` behaves like `alt-h` (focus left).
        assert_eq!(
            d.on_keydown(0x04, MODIFIER_NONE, false, t0),
            KeyDecision::Dispatch(Command::Focus {
                direction: Direction::Left
            })
        );
    }

    #[test]
    fn repeatable_followup_extends_arm() {
        let mut d = default_dispatcher();
        let t0 = now();
        d.on_keydown(0x31, MODIFIER_ALT, false, t0);
        d.on_keydown(0x04, MODIFIER_NONE, false, t0);
        assert!(d.is_armed(t0), "focus is repeatable: arm extends");
    }

    #[test]
    fn oneshot_followup_disarms() {
        let binds = KeybindConfig {
            bindings: vec![Keybind {
                keycode: 0x02,
                modifiers: MODIFIER_ALT,
                action: Command::Close,
            }],
        };
        let mut d = KeyDispatcher::new(binds, PrefixConfig::default());
        let t0 = now();
        d.on_keydown(0x31, MODIFIER_ALT, false, t0);
        // `alt-d` (close) is a one-shot: fires once, then disarms.
        assert_eq!(
            d.on_keydown(0x02, MODIFIER_ALT, false, t0),
            KeyDecision::Dispatch(Command::Close)
        );
        assert!(!d.is_armed(t0));
    }

    #[test]
    fn unknown_followup_disarms_and_passes() {
        let mut d = default_dispatcher();
        let t0 = now();
        d.on_keydown(0x31, MODIFIER_ALT, false, t0);
        assert_eq!(
            d.on_keydown(0xFF, MODIFIER_NONE, false, t0),
            KeyDecision::Pass
        );
        assert!(!d.is_armed(t0));
    }

    #[test]
    fn expired_arm_passes_through() {
        let mut d = KeyDispatcher::new(
            KeybindConfig::default(),
            PrefixConfig {
                timeout: Duration::ZERO,
                ..PrefixConfig::default()
            },
        );
        let t0 = Instant::now();
        d.on_keydown(0x31, MODIFIER_ALT, false, t0);
        assert_eq!(
            d.on_keydown(0x04, MODIFIER_NONE, false, t0 + Duration::from_nanos(1)),
            KeyDecision::Pass
        );
    }

    #[test]
    fn prefix_chord_rearms_while_armed() {
        let mut d = default_dispatcher();
        let t0 = now();
        d.on_keydown(0x31, MODIFIER_ALT, false, t0);
        assert_eq!(
            d.on_keydown(0x31, MODIFIER_ALT, false, t0),
            KeyDecision::Swallow
        );
        assert!(d.is_armed(t0));
    }

    #[test]
    fn parse_or_default_bad_key_falls_back() {
        let cfg = PrefixConfig::parse_or_default("alt-frobnicate", 500);
        assert_eq!(cfg.keycode, 0x31);
        assert_eq!(cfg.modifiers, MODIFIER_ALT);
        assert_eq!(cfg.timeout, Duration::from_millis(500));
    }

    #[test]
    fn parse_or_default_custom_chord() {
        let cfg = PrefixConfig::parse_or_default("ctrl-b", 2000);
        assert_eq!(cfg.keycode, 0x0B);
        assert_eq!(cfg.modifiers, MODIFIER_CTRL);
        assert_eq!(cfg.timeout, Duration::from_secs(2));
    }

    #[test]
    fn unmodified_fast_path_and_non_modifier_flags_stripped() {
        let mut d = default_dispatcher();
        // Simulated CapsLock / Fn / non-standard bits outside MODIFIER_MASK:
        let non_modifier_bits: ModifierFlags = 0x0081_0100;
        // Unmodified `h` with noise bits must pass when prefix is unarmed.
        assert_eq!(
            d.on_keydown(0x04, non_modifier_bits, false, now()),
            KeyDecision::Pass
        );
        // `alt-h` with extra noise bits still masks cleanly and matches.
        assert_eq!(
            d.on_keydown(0x04, MODIFIER_ALT | non_modifier_bits, false, now()),
            KeyDecision::Dispatch(Command::Focus {
                direction: Direction::Left
            })
        );
    }

    #[test]
    fn system_safe_shortcuts_always_pass_even_if_bound() {
        let binds = KeybindConfig {
            bindings: vec![
                Keybind {
                    keycode: 0x30,
                    modifiers: MODIFIER_CMD,
                    action: Command::Close,
                },
                Keybind {
                    keycode: 0x31,
                    modifiers: MODIFIER_CMD,
                    action: Command::TogglePopout,
                },
            ],
        };
        let mut d = KeyDispatcher::new(binds, PrefixConfig::default());
        assert_eq!(
            d.on_keydown(0x30, MODIFIER_CMD, false, now()),
            KeyDecision::Pass
        );
        assert_eq!(
            d.on_keydown(0x31, MODIFIER_CMD, false, now()),
            KeyDecision::Pass
        );
    }

    #[test]
    fn direct_keybind_dispatches() {
        let mut d = default_dispatcher();
        assert_eq!(
            d.on_keydown(0x04, MODIFIER_ALT, false, now()),
            KeyDecision::Dispatch(Command::Focus {
                direction: Direction::Left
            })
        );
    }

    #[test]
    fn autorepeat_swallows_non_repeatable_but_allows_repeatable() {
        let binds = KeybindConfig {
            bindings: vec![
                Keybind {
                    keycode: 0x23,
                    modifiers: MODIFIER_ALT,
                    action: Command::TogglePopout,
                },
                Keybind {
                    keycode: 0x2E,
                    modifiers: MODIFIER_ALT,
                    action: Command::ToggleMagnify,
                },
                Keybind {
                    keycode: 0x02,
                    modifiers: MODIFIER_ALT,
                    action: Command::Close,
                },
                Keybind {
                    keycode: 0x12,
                    modifiers: MODIFIER_ALT,
                    action: Command::Workspace { id: 1 },
                },
                Keybind {
                    keycode: 0x04,
                    modifiers: MODIFIER_ALT,
                    action: Command::Focus {
                        direction: Direction::Left,
                    },
                },
                Keybind {
                    keycode: 0x26,
                    modifiers: MODIFIER_ALT,
                    action: Command::ResizePane {
                        direction: Direction::Down,
                    },
                },
            ],
        };
        let mut d = KeyDispatcher::new(binds, PrefixConfig::default());
        let t0 = now();
        for keycode in [0x23u16, 0x2E, 0x02, 0x12] {
            assert_ne!(
                d.on_keydown(keycode, MODIFIER_ALT, false, t0),
                KeyDecision::Swallow,
                "initial press for {keycode:#x} should dispatch"
            );
            assert_eq!(
                d.on_keydown(keycode, MODIFIER_ALT, true, t0),
                KeyDecision::Swallow,
                "repeat for non-repeatable {keycode:#x} must swallow"
            );
        }
        assert_eq!(
            d.on_keydown(0x04, MODIFIER_ALT, true, t0),
            KeyDecision::Dispatch(Command::Focus {
                direction: Direction::Left
            })
        );
        assert_eq!(
            d.on_keydown(0x26, MODIFIER_ALT, true, t0),
            KeyDecision::Dispatch(Command::ResizePane {
                direction: Direction::Down
            })
        );
    }

    #[test]
    fn reload_replaces_keybinds_and_prefix_and_clears_arm() {
        let mut d = default_dispatcher();
        let t0 = now();
        assert_eq!(
            d.on_keydown(0x31, MODIFIER_ALT, false, t0),
            KeyDecision::Swallow
        );
        assert!(d.is_armed(t0));

        let new_binds = KeybindConfig {
            bindings: vec![Keybind {
                keycode: 0x04,
                modifiers: MODIFIER_CTRL,
                action: Command::Focus {
                    direction: Direction::Right,
                },
            }],
        };
        let count = d.reload(new_binds, PrefixConfig::parse_or_default("ctrl-b", 2000));
        assert_eq!(count, 1);
        assert!(
            !d.is_armed(t0),
            "reload must disarm an active prefix window"
        );
        // Old alt-h is gone; old alt-space no longer arms.
        assert_eq!(
            d.on_keydown(0x04, MODIFIER_ALT, false, t0),
            KeyDecision::Pass
        );
        assert_eq!(
            d.on_keydown(0x31, MODIFIER_ALT, false, t0),
            KeyDecision::Pass
        );
        // New prefix `ctrl-b` arms and bare `h` inherits CTRL to match `ctrl-h`.
        assert_eq!(
            d.on_keydown(0x0B, MODIFIER_CTRL, false, t0),
            KeyDecision::Swallow
        );
        assert_eq!(
            d.on_keydown(0x04, MODIFIER_NONE, false, t0),
            KeyDecision::Dispatch(Command::Focus {
                direction: Direction::Right
            })
        );
    }
}
