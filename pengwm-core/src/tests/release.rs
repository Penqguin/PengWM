use super::*;

#[test]
fn parses_thumbtack_tag() {
    let body = r#"{"url":"https://…","tag_name":"v0.6.0","name":"x"}"#;
    assert_eq!(parse_tag(body), Some("v0.6.0".to_string()));
}

#[test]
fn parse_tag_missing_or_empty() {
    assert_eq!(parse_tag(r#"{"message":"Not Found"}"#), None);
    assert_eq!(parse_tag(r#"{"tag_name":""}"#), None);
}

#[test]
fn dotted_compare() {
    assert!(is_newer("v0.6.0", "0.5.1"));
    assert!(is_newer("v1.0.0", "0.9.9"));
    assert!(!is_newer("v0.5.1", "0.5.1"));
    assert!(!is_newer("v0.5.0", "0.5.1"));
    assert!(!is_newer("v0.4.0-rc.1", "0.5.1"));
}

#[test]
fn prerelease_suffixes_are_ignored() {
    assert!(is_newer("v0.6.0-rc.2", "0.5.1"));
    assert!(!is_newer("v0.5.1+build.9", "0.5.1"));
}

#[test]
fn garbage_tags_report_nothing() {
    assert!(!is_newer("banana", "0.5.1"));
}

#[test]
fn equal_core_different_tag_is_not_an_update() {
    // The unified semantic: a re-published same-version release never
    // counts as "update available" — the user cannot distinguish it from
    // what they already run, so do not ask them to pay a re-grant.
    assert!(!is_newer("v0.6.1", "0.6.1"));
    assert!(!is_newer("v0.6.1-rc.1", "0.6.1"));
}
