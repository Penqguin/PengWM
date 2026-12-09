use super::*;
use crate::config::keybinds::Keybind;
use pengwm_core::tree::Direction;

fn now() -> Instant {
    Instant::now()
}

#[test]
fn bare_escape_requires_no_standard_modifiers() {
    assert!(is_bare_escape(0x35, 0));
    assert!(!is_bare_escape(0x35, MODIFIER_CMD));
    assert!(!is_bare_escape(0x34, 0));
}

#[test]
fn cancel_prefix_disarms_active_prefix_window() {
    let mut dispatcher = default_dispatcher();
    let t = now();
    assert_eq!(
        dispatcher.on_keydown(0x31, MODIFIER_ALT, false, t),
        KeyDecision::Swallow
    );
    assert!(dispatcher.is_armed(t));
    dispatcher.cancel_prefix();
    assert!(!dispatcher.is_armed(t));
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
