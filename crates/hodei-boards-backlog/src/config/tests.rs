//! Internal tests carried over verbatim from the former single
//! `config.rs`; the durable characterization journey lives in
//! `tests/config_journey.rs` and exercises the same behaviour
//! through the public API only.

use std::path::Path;

use super::*;

#[test]
fn parses_defaults_and_rejects_scalar_list() {
    let doc = parse_config(
        "project_name: \"P\"\nstatuses: [\"To Do\", \"Done\"]\n",
        Path::new("/x/config.yml"),
    )
    .expect("parse");
    assert_eq!(doc.config.project_name, "P");
    assert_eq!(doc.config.statuses, vec!["To Do", "Done"]);
    assert_eq!(doc.config.date_format, "yyyy-mm-dd");
    let error = parse_config("statuses: nope\n", Path::new("/x/config.yml")).unwrap_err();
    assert_eq!(
            error.to_string(),
            "Backlog could not start because /x/config.yml has an invalid value for \"statuses\": expected a list, got a scalar. Edit that key so its value is a list, then run the command again."
        );
}

#[test]
fn project_values_trim_dedup_case_insensitively_and_drop_blanks() {
    let mut config = parse_config(
        "project_name: \"P\"\nprojects: [\"Core\", \"core\", \" WEB \", \"\", \"  \"]\n",
        Path::new("/x/config.yml"),
    )
    .expect("parse")
    .config;
    assert_eq!(project_values(&config), vec!["Core", "WEB"]);
    config.projects = Some(vec![" ".to_string(), String::new()]);
    assert!(project_values(&config).is_empty());
    config.projects = None;
    assert!(project_values(&config).is_empty());
}

#[test]
fn roundtrip_preserves_comments_custom_keys_and_aliases() {
    let original = "# top\nproject_name: \"P\" # inline\ncustom_key: keep\non_status_change: \"echo hi\"\nfilesystemOnly: false\nauto_commit: false\n";
    let parsed = parse_config(original, Path::new("/x/config.yml")).expect("parse");
    let mut config = parsed.config;
    config.auto_commit = Some(true);
    let written = serialize_config(&config, Some(original), false);
    assert!(written.contains("# top\n"));
    assert!(written.contains("project_name: \"P\" # inline\n"));
    assert!(written.contains("custom_key: keep\n"));
    assert!(written.contains("onStatusChange: \"echo hi\"\n"));
    assert!(written.contains("filesystem_only: false\n"));
    assert!(written.contains("auto_commit: true\n"));
    let reparsed = parse_config(&written, Path::new("/x/config.yml")).expect("reparse");
    assert_eq!(reparsed.config.auto_commit, Some(true));
}

#[test]
fn migration_fills_missing_oracle_defaults() {
    let parsed = parse_config(
        "project_name: \"P\"\nstatuses: [\"To Do\", \"Done\"]\n",
        Path::new("/x/config.yml"),
    )
    .expect("parse");
    assert!(parsed.config.requires_schema_migration());
    let migrated = parsed.config.migrate();
    assert_eq!(migrated.max_column_width, Some(ConfigNumber::Int(80)));
    assert_eq!(migrated.default_port, Some(ConfigNumber::Int(6420)));
    assert_eq!(migrated.remote_operations, Some(true));
    assert_eq!(migrated.auto_commit, Some(false));
}

#[test]
fn validates_browser_hostname_like_oracle() {
    for (value, expected) in [
        ("::1", "::1"),
        ("[::1]", "::1"),
        ("localhost", "localhost"),
        ("LOCALHOST", "localhost"),
        ("127.0.0.1 ", "127.0.0.1"),
        ("fe80::1", "fe80::1"),
        ("a.b.", "a.b."),
    ] {
        let doc = parse_config(
            &format!("project_name: \"P\"\nbrowser_hostname: \"{value}\"\n"),
            Path::new("/x/config.yml"),
        )
        .unwrap_or_else(|error| panic!("{value}: {error}"));
        assert_eq!(
            doc.config.browser_hostname.as_deref(),
            Some(expected),
            "{value}"
        );
    }
    for value in [
        "",
        " ",
        "-5",
        "[]",
        "{}",
        "999.999.999.999",
        "a_b",
        "my_host",
        "a..b",
        "256.1.1.1",
        "1.2.3.4.5",
    ] {
        let error = parse_config(
            &format!("project_name: \"P\"\nbrowser_hostname: \"{value}\"\n"),
            Path::new("/x/config.yml"),
        )
        .expect_err(value);
        assert_eq!(
                error.to_string(),
                "Backlog could not start because /x/config.yml has an invalid value for \"browser_hostname\": Invalid browser hostname: use a hostname or IP address without a protocol, port, or path.. Use a quoted hostname or IP address without a protocol, port, or path.",
                "{value}"
            );
    }
}

#[test]
fn rejects_unclosed_flow_list_and_accepts_multiline_flow() {
    let error = parse_config(
        "labels: [unclosed\nstatuses: [\"To Do\", \"Done\"]\n",
        Path::new("/x/config.yml"),
    )
    .expect_err("unclosed");
    assert_eq!(
            error.to_string(),
            "Backlog could not start because /x/config.yml has an invalid value for \"labels\": YAML Parse error: Unexpected token. Edit that key so its value is valid YAML, then run the command again."
        );
    let multiline = parse_config(
        "labels: [\n  \"one\",\n  \"two\"\n]\nstatuses: [\"To Do\", \"Done\"]\n",
        Path::new("/x/config.yml"),
    )
    .expect("multiline");
    assert_eq!(multiline.config.labels, vec!["one", "two"]);
    let error = parse_config("labels: [\"one]\n", Path::new("/x/config.yml"))
        .expect_err("unterminated quote");
    assert!(error
        .to_string()
        .contains("YAML Parse error: Unexpected EOF."));
}

#[test]
fn preserves_oracle_numeric_parsing_and_serialization() {
    let doc = parse_config(
            "project_name: \"P\"\nmax_column_width: -5\ndefault_port: abc\nzero_padded_ids: abc\nactive_branch_days: -5\nauto_open_browser: true\nremote_operations: false\nauto_commit: false\n",
            Path::new("/x/config.yml"),
        )
        .expect("parse");
    assert_eq!(doc.config.max_column_width, Some(ConfigNumber::Int(-5)));
    assert_eq!(doc.config.default_port, Some(ConfigNumber::NotANumber));
    assert_eq!(doc.config.zero_padded_ids, Some(ConfigNumber::NotANumber));
    assert_eq!(doc.config.active_branch_days, Some(ConfigNumber::Int(-5)));
    assert!(!doc.config.requires_schema_migration());
    let written = serialize_config(&doc.config, None, false);
    assert!(written.contains("max_column_width: -5\n"));
    assert!(!written.contains("default_port:"));
    assert!(written.contains("zero_padded_ids: .nan\n"));
    assert!(written.contains("active_branch_days: -5\n"));
    let zero = parse_config(
        "max_column_width: 0\ndefault_port: 0\n",
        Path::new("/x/config.yml"),
    )
    .expect("zero");
    let written = serialize_config(&zero.config, None, false);
    assert!(!written.contains("max_column_width:"));
    assert!(!written.contains("default_port:"));
}
