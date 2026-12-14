use pengwm_core::command::Command;
use pengwm_core::tree::Direction;
use pengwm_core::workspace::LayoutPreset;

use super::store::{
    Keybind, KeybindConfig, ModifierFlags, MODIFIER_ALT, MODIFIER_CMD, MODIFIER_CTRL,
    MODIFIER_SHIFT,
};

const HJKL_KEYS: [(u16, Direction); 4] = [
    (0x04, Direction::Left),  // H
    (0x26, Direction::Down),  // J
    (0x28, Direction::Up),    // K
    (0x25, Direction::Right), // L
];

const DIGIT_KEYS: [(u16, u32); 9] = [
    (0x12, 1),
    (0x13, 2),
    (0x14, 3),
    (0x15, 4),
    (0x17, 5),
    (0x16, 6),
    (0x1A, 7),
    (0x1C, 8),
    (0x19, 9),
];

fn push_hjkl(
    out: &mut Vec<Keybind>,
    modifiers: ModifierFlags,
    make: impl Fn(Direction) -> Command,
) {
    for (keycode, direction) in HJKL_KEYS {
        out.push(Keybind {
            keycode,
            modifiers,
            action: make(direction),
        });
    }
}

fn push_digits(out: &mut Vec<Keybind>, modifiers: ModifierFlags, make: impl Fn(u32) -> Command) {
    for (keycode, id) in DIGIT_KEYS {
        out.push(Keybind {
            keycode,
            modifiers,
            action: make(id),
        });
    }
}

impl Default for KeybindConfig {
    fn default() -> Self {
        let mut bindings = Vec::with_capacity(47);

        // Arrow keys are never bound: Option+Arrow is macOS text-editing navigation.
        push_hjkl(&mut bindings, MODIFIER_ALT, |direction| Command::Focus {
            direction,
        });
        push_hjkl(&mut bindings, MODIFIER_ALT | MODIFIER_SHIFT, |direction| {
            Command::MoveWindow { direction }
        });
        push_digits(&mut bindings, MODIFIER_ALT, |id| Command::Workspace { id });
        push_digits(&mut bindings, MODIFIER_ALT | MODIFIER_SHIFT, |id| {
            Command::MoveWindowToWorkspace { id }
        });

        bindings.extend([
            Keybind {
                keycode: 0x11, // T
                modifiers: MODIFIER_ALT,
                action: Command::CycleLayout,
            },
            Keybind {
                keycode: 0x2E, // M
                modifiers: MODIFIER_ALT,
                action: Command::ToggleMagnify,
            },
            Keybind {
                keycode: 0x23, // P
                modifiers: MODIFIER_ALT,
                action: Command::TogglePopout,
            },
            Keybind {
                keycode: 0x0F, // R
                modifiers: MODIFIER_CMD | MODIFIER_SHIFT,
                action: Command::ReloadConfig,
            },
        ]);

        push_hjkl(&mut bindings, MODIFIER_ALT | MODIFIER_CTRL, |direction| {
            Command::FocusDisplay { direction }
        });
        push_hjkl(&mut bindings, MODIFIER_ALT | MODIFIER_CMD, |direction| {
            Command::MoveWindowToDisplay { direction }
        });
        push_hjkl(
            &mut bindings,
            MODIFIER_ALT | MODIFIER_CTRL | MODIFIER_SHIFT,
            |direction| Command::ResizePane { direction },
        );

        // Preset layouts: alt-ctrl-1..5
        for ((keycode, _), preset) in DIGIT_KEYS.iter().zip(LayoutPreset::all()) {
            bindings.push(Keybind {
                keycode: *keycode,
                modifiers: MODIFIER_ALT | MODIFIER_CTRL,
                action: Command::SelectLayout { preset },
            });
        }

        KeybindConfig { bindings }
    }
}
