//! HDB-193 characterization journey for configuration through the
//! public API only. This file pins, before `config.rs` is split into
//! private submodules (reading/parsing separated from the effective
//! values), the precedence walk and the format-error behaviour:
//! an explicitly set option wins over the project configuration and
//! the project configuration wins over the built-in default, a
//! format error is reported as such without any partially applied
//! document escaping, and the oracle numeric parsing/serialization
//! is preserved. The refactor must keep every assertion here green
//! unchanged.

use std::path::Path;

use hodei_boards_backlog::{
    decision_status_values, parse_config, priority_options, project_values, serialize_config,
    task_type_values, BacklogConfig, ConfigError, ConfigNumber, DEFAULT_DECISION_STATUSES,
    DEFAULT_PRIORITIES, DEFAULT_STATUSES, DEFAULT_TASK_TYPES,
};

fn parse(content: &str) -> BacklogConfig {
    parse_config(content, Path::new("/x/config.yml"))
        .expect("valid config")
        .config
}

#[test]
fn explicit_option_wins_over_project_and_project_wins_over_default() {
    // Default tier: nothing configured anywhere, so every effective
    // value falls back to the built-in defaults (projects have none).
    let default = BacklogConfig::default();
    assert_eq!(
        priority_options(&default),
        DEFAULT_PRIORITIES
            .iter()
            .map(|(label, value)| ((*label).to_string(), (*value).to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        task_type_values(&default),
        DEFAULT_TASK_TYPES
            .iter()
            .map(|entry| (*entry).to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        decision_status_values(&default),
        DEFAULT_DECISION_STATUSES
            .iter()
            .map(|entry| (*entry).to_string())
            .collect::<Vec<_>>()
    );
    assert!(project_values(&default).is_empty());

    // Project tier: values written in the project configuration file
    // win over the defaults, with their normalization applied.
    let mut project = parse(
        "project_name: \"P\"\npriorities: [\"Urgent  Now\", \"Low\"]\ntypes: [\"Bug\", \"bug\", \"Feature\"]\ndecision_statuses: [\"draft\", \"agreed\"]\nprojects: [\"Core\", \"core\", \" WEB \", \"\", \"  \"]\n",
    );
    assert_eq!(
        priority_options(&project),
        vec![
            ("Urgent Now".to_string(), "urgent now".to_string()),
            ("Low".to_string(), "low".to_string()),
        ]
    );
    assert_eq!(task_type_values(&project), vec!["Bug", "Feature"]);
    assert_eq!(decision_status_values(&project), vec!["draft", "agreed"]);
    assert_eq!(project_values(&project), vec!["Core", "WEB"]);

    // Explicit tier: a value set on the config after loading wins
    // over the project configuration for the same key.
    project.priorities = Some(vec!["Explicit".to_string()]);
    project.task_types = Some(vec!["explicit".to_string()]);
    project.decision_statuses = Some(vec!["explicit".to_string()]);
    project.projects = Some(vec!["Explicit".to_string()]);
    assert_eq!(
        priority_options(&project),
        vec![("Explicit".to_string(), "explicit".to_string())]
    );
    assert_eq!(task_type_values(&project), vec!["explicit"]);
    assert_eq!(decision_status_values(&project), vec!["explicit"]);
    assert_eq!(project_values(&project), vec!["Explicit"]);

    // A configured-but-empty explicit/project value does not win over
    // the default tier: it falls through to the defaults again, except
    // projects, which simply stay empty.
    project.priorities = Some(vec![]);
    project.task_types = Some(vec![" ".to_string(), String::new()]);
    project.decision_statuses = Some(vec![]);
    project.projects = Some(vec![]);
    assert_eq!(
        priority_options(&project),
        DEFAULT_PRIORITIES
            .iter()
            .map(|(label, value)| ((*label).to_string(), (*value).to_string()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        task_type_values(&project),
        DEFAULT_TASK_TYPES
            .iter()
            .map(|entry| (*entry).to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        decision_status_values(&project),
        DEFAULT_DECISION_STATUSES
            .iter()
            .map(|entry| (*entry).to_string())
            .collect::<Vec<_>>()
    );
    assert!(project_values(&project).is_empty());
}

#[test]
fn parse_time_defaults_yield_to_project_values() {
    // Statuses and date format take their load-time defaults only when
    // the project configuration omits them.
    let omitted = parse("project_name: \"P\"\n");
    assert_eq!(
        omitted.statuses,
        DEFAULT_STATUSES
            .iter()
            .map(|entry| (*entry).to_string())
            .collect::<Vec<_>>()
    );
    assert_eq!(omitted.date_format, "yyyy-mm-dd");

    let written = parse("statuses: [\"Backlog\", \"Doing\"]\ndate_format: dd/mm/yyyy\n");
    assert_eq!(written.statuses, vec!["Backlog", "Doing"]);
    assert_eq!(written.date_format, "dd/mm/yyyy");

    // An explicitly empty flow list is a written project value too:
    // it replaces the default with an empty list at parse time.
    let emptied = parse("statuses: []\n");
    assert!(emptied.statuses.is_empty());
}

#[test]
fn format_error_is_reported_as_such_without_partial_document() {
    // A scalar where a list is expected is an InvalidList error even
    // when valid keys precede the offending one: the caller receives
    // the error, never a half-applied document.
    let error = parse_config(
        "project_name: \"P\"\nlabels: [\"x\"]\nstatuses: nope\n",
        Path::new("/x/config.yml"),
    )
    .expect_err("scalar statuses");
    assert_eq!(
        error,
        ConfigError::InvalidList {
            path: "/x/config.yml".to_string(),
            key: "statuses".to_string(),
            detail: "expected a list, got a scalar".to_string(),
        }
    );
    assert_eq!(
        error.to_string(),
        "Backlog could not start because /x/config.yml has an invalid value for \"statuses\": expected a list, got a scalar. Edit that key so its value is a list, then run the command again."
    );

    // A mapping where a list is expected is told apart in the detail.
    let error = parse_config("statuses: {a: 1}\n", Path::new("/x/config.yml"))
        .expect_err("mapping statuses");
    assert_eq!(
        error,
        ConfigError::InvalidList {
            path: "/x/config.yml".to_string(),
            key: "statuses".to_string(),
            detail: "expected a list, got a mapping".to_string(),
        }
    );

    // An unclosed flow list is an InvalidYaml error, not a fallback.
    let error = parse_config(
        "project_name: \"P\"\nlabels: [unclosed\nstatuses: [\"To Do\", \"Done\"]\n",
        Path::new("/x/config.yml"),
    )
    .expect_err("unclosed labels");
    assert_eq!(
        error,
        ConfigError::InvalidYaml {
            path: "/x/config.yml".to_string(),
            key: "labels".to_string(),
            detail: "YAML Parse error: Unexpected token".to_string(),
        }
    );
    assert_eq!(
        error.to_string(),
        "Backlog could not start because /x/config.yml has an invalid value for \"labels\": YAML Parse error: Unexpected token. Edit that key so its value is valid YAML, then run the command again."
    );

    // An unterminated quote inside a closed flow list ends in EOF.
    let error = parse_config("labels: [\"one]\n", Path::new("/x/config.yml"))
        .expect_err("unterminated quote");
    assert_eq!(
        error,
        ConfigError::InvalidYaml {
            path: "/x/config.yml".to_string(),
            key: "labels".to_string(),
            detail: "YAML Parse error: Unexpected EOF".to_string(),
        }
    );

    // An invalid browser hostname gets its own error kind.
    let error = parse_config(
        "project_name: \"P\"\nbrowser_hostname: \"a_b\"\n",
        Path::new("/x/config.yml"),
    )
    .expect_err("hostname");
    assert_eq!(
        error,
        ConfigError::InvalidBrowserHostname {
            path: "/x/config.yml".to_string(),
        }
    );
    assert_eq!(
        error.to_string(),
        "Backlog could not start because /x/config.yml has an invalid value for \"browser_hostname\": Invalid browser hostname: use a hostname or IP address without a protocol, port, or path.. Use a quoted hostname or IP address without a protocol, port, or path."
    );
}

#[test]
fn oracle_numeric_parsing_and_serialization_are_preserved() {
    // JavaScript `parseInt(value, 10)` semantics on the decimal prefix.
    for (raw, expected) in [
        ("123abc", ConfigNumber::Int(123)),
        ("  -5x", ConfigNumber::Int(-5)),
        ("+42", ConfigNumber::Int(42)),
        ("3.9", ConfigNumber::Int(3)),
        ("0", ConfigNumber::Int(0)),
        ("abc", ConfigNumber::NotANumber),
        ("", ConfigNumber::NotANumber),
        ("-", ConfigNumber::NotANumber),
        ("99999999999999999999999", ConfigNumber::NotANumber),
    ] {
        assert_eq!(ConfigNumber::parse_decimal_prefix(raw), expected, "{raw:?}");
    }
    assert_eq!(ConfigNumber::Int(-5).to_string(), "-5");
    assert_eq!(ConfigNumber::NotANumber.to_string(), "NaN");

    // Parsing keeps the numeric kinds; serialization drops a zero or
    // non-numeric max_column_width/default_port, writes `.nan` for a
    // non-numeric zero_padded_ids and the integer prefix elsewhere.
    let doc = parse(
        "project_name: \"P\"\nmax_column_width: -5\ndefault_port: abc\nzero_padded_ids: abc\nactive_branch_days: 30days\nauto_open_browser: true\nremote_operations: false\nauto_commit: false\n",
    );
    assert_eq!(doc.max_column_width, Some(ConfigNumber::Int(-5)));
    assert_eq!(doc.default_port, Some(ConfigNumber::NotANumber));
    assert_eq!(doc.zero_padded_ids, Some(ConfigNumber::NotANumber));
    assert_eq!(doc.active_branch_days, Some(ConfigNumber::Int(30)));
    let written = serialize_config(&doc, None, false);
    assert!(written.contains("max_column_width: -5\n"), "{written}");
    assert!(!written.contains("default_port:"), "{written}");
    assert!(written.contains("zero_padded_ids: .nan\n"), "{written}");
    assert!(written.contains("active_branch_days: 30\n"), "{written}");
    let reparsed = parse(&written);
    assert_eq!(reparsed.zero_padded_ids, Some(ConfigNumber::NotANumber));

    let zero = parse("max_column_width: 0\ndefault_port: 0\nzero_padded_ids: 4\n");
    let written = serialize_config(&zero, None, false);
    assert!(!written.contains("max_column_width:"), "{written}");
    assert!(!written.contains("default_port:"), "{written}");
    assert!(written.contains("zero_padded_ids: 4\n"), "{written}");
}

#[test]
fn migration_fills_only_absent_values_and_keeps_explicit_numbers() {
    // Absent schema fields are filled by the oracle migration defaults.
    let parsed = parse("project_name: \"P\"\nstatuses: [\"To Do\", \"Done\"]\n");
    assert!(parsed.requires_schema_migration());
    let migrated = parsed.migrate();
    assert_eq!(migrated.max_column_width, Some(ConfigNumber::Int(80)));
    assert_eq!(migrated.default_port, Some(ConfigNumber::Int(6420)));
    assert_eq!(migrated.auto_open_browser, Some(true));
    assert_eq!(migrated.remote_operations, Some(true));
    assert_eq!(migrated.auto_commit, Some(false));
    assert_eq!(migrated.bypass_git_hooks, Some(false));
    assert_eq!(migrated.check_active_branches, Some(true));
    assert_eq!(migrated.active_branch_days, Some(ConfigNumber::Int(30)));

    // Explicit values win over the migration defaults, including a
    // non-numeric port: present-but-NaN is still present, so nothing
    // is migrated and NaN is kept instead of the default port.
    let parsed = parse(
        "max_column_width: 120\ndefault_port: abc\nauto_open_browser: false\nremote_operations: true\nauto_commit: true\n",
    );
    assert!(!parsed.requires_schema_migration());
    let migrated = parsed.migrate();
    assert_eq!(migrated.max_column_width, Some(ConfigNumber::Int(120)));
    assert_eq!(migrated.default_port, Some(ConfigNumber::NotANumber));
    assert_eq!(migrated.auto_open_browser, Some(false));
    assert_eq!(migrated.auto_commit, Some(true));
}
