use super::*;

#[test]
fn parse_action_covers_every_command() {
    assert_eq!(
        Command::parse_action("focus-left"),
        Some(Command::Focus {
            direction: Direction::Left
        })
    );
    assert_eq!(
        Command::parse_action("move-window-right"),
        Some(Command::MoveWindow {
            direction: Direction::Right
        })
    );
    assert_eq!(
        Command::parse_action("split-horizontal"),
        Some(Command::Split {
            direction: SplitDirection::Horizontal
        })
    );
    assert_eq!(
        Command::parse_action("split-vertical"),
        Some(Command::Split {
            direction: SplitDirection::Vertical
        })
    );
    assert_eq!(Command::parse_action("close"), Some(Command::Close));
    assert_eq!(
        Command::parse_action("cycle-layout"),
        Some(Command::CycleLayout)
    );
    assert_eq!(
        Command::parse_action("toggle-magnify"),
        Some(Command::ToggleMagnify)
    );
    assert_eq!(
        Command::parse_action("toggle-popout"),
        Some(Command::TogglePopout)
    );
    for preset in LayoutPreset::all() {
        let name = format!("select-layout-{}", preset.name());
        assert_eq!(
            Command::parse_action(&name),
            Some(Command::SelectLayout { preset })
        );
    }
    assert_eq!(
        Command::parse_action("resize-pane-left"),
        Some(Command::ResizePane {
            direction: Direction::Left
        })
    );
    assert_eq!(
        Command::parse_action("resize-pane-down"),
        Some(Command::ResizePane {
            direction: Direction::Down
        })
    );
    assert_eq!(
        Command::parse_action("set-gap-outer-12"),
        Some(Command::SetGapOuter { pixels: 12 })
    );
    assert_eq!(
        Command::parse_action("set-gap-inner-6"),
        Some(Command::SetGapInner { pixels: 6 })
    );
    assert_eq!(Command::parse_action("toggle-bar"), None);
    assert_eq!(
        Command::parse_action("reload-config"),
        Some(Command::ReloadConfig)
    );
    assert_eq!(
        Command::parse_action("query-state"),
        Some(Command::QueryState)
    );
    assert_eq!(Command::parse_action("quit"), Some(Command::Quit));
    assert_eq!(
        Command::parse_action("focus-display-left"),
        Some(Command::FocusDisplay {
            direction: Direction::Left
        })
    );
    assert_eq!(
        Command::parse_action("move-window-to-display-right"),
        Some(Command::MoveWindowToDisplay {
            direction: Direction::Right
        })
    );
}

#[test]
fn parse_action_ids() {
    assert_eq!(
        Command::parse_action("workspace-3"),
        Some(Command::Workspace { id: 3 })
    );
    assert_eq!(
        Command::parse_action("move-window-to-workspace-5"),
        Some(Command::MoveWindowToWorkspace { id: 5 })
    );
}

#[test]
fn parse_action_rejects_invalid() {
    assert_eq!(Command::parse_action("swap-left"), None);
    assert_eq!(Command::parse_action("workspace-0"), None);
    assert_eq!(Command::parse_action("workspace-"), None);
    assert_eq!(Command::parse_action("do-the-hokey-pokey"), None);
    assert_eq!(Command::parse_action(""), None);
}

#[test]
fn parse_action_accepts_any_positive_id() {
    assert_eq!(
        Command::parse_action("workspace-12"),
        Some(Command::Workspace { id: 12 })
    );
}

#[test]
fn pill_card_label_formats_number_and_name() {
    let card = PillCard {
        display_id: 1,
        number: 2,
        name: "work".into(),
        focused: true,
        locked: false,
    };
    assert_eq!(card.label(), "2 · work");
}

#[test]
fn pill_card_label_appends_locked_when_locked() {
    let card = PillCard {
        display_id: 1,
        number: 2,
        name: "work".into(),
        focused: true,
        locked: true,
    };
    assert_eq!(card.label(), "2 · work · locked");
}
