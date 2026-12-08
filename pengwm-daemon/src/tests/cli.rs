use super::*;

#[test]
fn toggle_popout_uses_the_shared_command() {
    let cli = Cli::try_parse_from(["pengwm", "toggle-popout"]).unwrap();
    assert_eq!(Command::from(cli.command.unwrap()), Command::TogglePopout);
}

#[test]
fn consent_rule() {
    assert!(accepts("y\n"));
    assert!(accepts("Y"));
    assert!(accepts(" yes "));
    assert!(!accepts("n\n"));
    assert!(!accepts(""));
    assert!(!accepts("no\n"));
    assert!(!accepts("y es"));
}
