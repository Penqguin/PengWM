use super::*;

#[test]
fn runtime_mode_classifies_all_four_ui_combinations() {
    let mut settings = Settings::default();

    settings.menubar.enabled = true;
    settings.pill_enabled = true;
    assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Ui);

    settings.menubar.enabled = true;
    settings.pill_enabled = false;
    assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Ui);

    settings.menubar.enabled = false;
    settings.pill_enabled = true;
    assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Ui);

    settings.menubar.enabled = false;
    settings.pill_enabled = false;
    assert_eq!(RuntimeMode::from_settings(&settings), RuntimeMode::Headless);
}

#[test]
fn ui_handle_distinguishes_headless_from_noop_and_test_channels() {
    assert!(UiHandle::headless().is_headless());
    assert!(!UiHandle::headless().receives_bar_messages());
    assert!(!UiHandle::noop().is_headless());
    assert!(!UiHandle::noop().receives_bar_messages());
    let (tx, _rx) = mpsc::sync_channel(1);
    let chan = UiHandle::from_channel(tx);
    assert!(!chan.is_headless());
    assert!(chan.receives_bar_messages());
    let cb = UiHandle::from_callback(Arc::new(|_| {}));
    assert!(!cb.is_headless());
    assert!(cb.receives_bar_messages());
}
