//! Extension import tests: preserving/idempotent import and the
//! fail-closed rejection of missing, unknown or contradictory
//! incarnations, versions, schemas and identities.

use super::*;
#[test]
fn import_is_preserving_idempotent_and_omits_non_portable_input() {
    let project = unique_project("import");
    let content = format!(
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: [@alex]\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n{FOREIGN_BLOCK}---\n\n## Description\n\nOriginal body\n{EXTRA_SECTION}"
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let input_path = project.join("import.json");
    fs::write(
        &input_path,
        r#"{
  "schema": "hodei-boards/extension-export@1",
  "namespace": {"name": "hodei-boards/extension", "version": 1, "knownByBaseline": false},
  "extension": {
    "status": "known",
    "identity": {"account": "acme", "sourceId": "home-repo", "taskId": "TASK-1", "incarnation": "inc-07"},
    "links": [
      {"relation": "work-item", "target": "hrn:hodei:boards:global:acme:WorkItem/TASK-2", "provenance": "https://example.invalid/plan"}
    ],
    "planning": {"team": "core", "iteration": "2026-12"},
    "token": "must-not-be-written",
    "claims": ["admin"]
  },
  "token": "top-secret"
}"#,
    )
    .expect("write import input");
    let input_arg = input_path.to_string_lossy().into_owned();
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input_arg,
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let result: Value = serde_json::from_str(&stdout(&output)).expect("import json");
    assert_eq!(result["status"], "imported");
    let omitted: Vec<&str> = result["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(omitted.contains(&"extension.token"));
    assert!(omitted.contains(&"extension.claims"));
    assert!(omitted.contains(&"input.token"));

    let written = fs::read_to_string(&path).expect("read task");
    assert!(written.contains("hodei:\n  schemaVersion: 1"));
    assert!(written.contains("incarnation: 'inc-07'"));
    assert!(written.contains("relation: 'work-item'"));
    assert!(written.contains("team: 'core'"));
    assert!(!written.contains("must-not-be-written"));
    assert!(!written.contains("top-secret"));
    assert!(!written.contains("admin"));
    assert!(written.contains("approval:\n  origin:\n    app: example-capture"));
    assert!(written.contains("external: &external {ratio: 1.10}\nexternal_copy: *external"));
    assert!(written.contains("## Extra Notes\n\nKeep this section byte for byte."));

    let view = run(&project, &["task", "view", "1", "--json"]);
    assert!(view.status.success(), "{}", stderr(&view));
    let view_json: Value = serde_json::from_str(&stdout(&view)).expect("view json");
    assert_eq!(view_json["task"]["id"], "TASK-1");

    let again = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input_arg,
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(again.status.success(), "{}", stderr(&again));
    let second: Value = serde_json::from_str(&stdout(&again)).expect("second import json");
    assert_eq!(second["status"], "unchanged");
    assert_eq!(fs::read_to_string(&path).expect("reread"), written);
}

#[test]
fn import_fails_closed_on_missing_incarnation_and_unknown_version() {
    let project = unique_project("import-fail");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let before = fs::read_to_string(&path).expect("read task");

    let missing_incarnation = project.join("missing.json");
    fs::write(
        &missing_incarnation,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1"},"links":[],"planning":{}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &missing_incarnation.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("identity.incarnation"));

    let unknown = project.join("unknown.json");
    fs::write(
        &unknown,
        r#"{"schema":"hodei-boards/extension-export@1","namespace":{"version":2},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &unknown.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("unsupported extension schemaVersion 2"));

    assert_eq!(
        fs::read_to_string(&path).expect("read task"),
        before,
        "failed imports leave the task unchanged"
    );
}

#[test]
fn import_fails_closed_when_identity_names_another_task() {
    let project = unique_project("import-task-mismatch");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody\n",
    );
    let before = fs::read_to_string(&path).expect("read task");
    let input = project.join("mismatch.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-999","incarnation":"inc-01"},"links":[],"planning":{}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("does not match requested identity"));
    let after = fs::read_to_string(&path).expect("read task");
    assert_eq!(before, after);
    assert!(!after.contains("TASK-999"));
}

#[test]
fn import_rejects_truncated_and_non_integer_versions() {
    let project = unique_project("import-versions");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody\n",
    );
    let before = fs::read_to_string(&path).expect("read task");
    let identity =
        r#"{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"}"#;
    let documents = [
        format!(
            r#"{{"schemaVersion":4294967297,"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
        format!(r#"{{"schemaVersion":"2","identity":{identity},"links":[],"planning":{{}}}}"#),
        format!(r#"{{"schemaVersion":1.0,"identity":{identity},"links":[],"planning":{{}}}}"#),
        format!(
            r#"{{"schemaVersion":1,"namespace":{{"version":4294967297}},"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
        format!(
            r#"{{"schemaVersion":1,"namespace":{{"version":"1"}},"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
        format!(
            r#"{{"schemaVersion":1,"namespace":{{"version":1.5}},"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
    ];
    for (index, document) in documents.iter().enumerate() {
        let input = project.join(format!("version-{index}.json"));
        fs::write(&input, document).expect("write input");
        let output = run(
            &project,
            &[
                "extension",
                "import",
                "1",
                "--input",
                &input.to_string_lossy(),
                "--json",
            ],
        );
        assert!(
            !output.status.success(),
            "loose version accepted: {document}"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("read task"),
            before,
            "failed import must leave the task unchanged"
        );
    }
}

#[test]
fn import_fails_closed_over_existing_unknown_extension_block() {
    let project = unique_project("import-over-unknown");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 2\n  future: keepme\n---\n\n## Description\n\nBody\n",
    );
    let before = fs::read_to_string(&path).expect("read task");
    let input = project.join("valid.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("schemaVersion 2"));
    let after = fs::read_to_string(&path).expect("read task");
    assert_eq!(before, after);
    assert!(after.contains("future: keepme"));
}

#[test]
fn import_fails_closed_on_unknown_schema_and_namespace() {
    let project = unique_project("schema");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let before = fs::read_to_string(&path).expect("read task");
    let identity = serde_json::json!({
        "account": "acme",
        "sourceId": "home-repo",
        "taskId": "TASK-1",
        "incarnation": "inc-07"
    });
    for (index, document) in [
        serde_json::json!({
            "schema": "hodei-boards/extension-export@2",
            "namespace": {"version": 1},
            "extension": {"status": "known", "identity": identity, "links": [], "planning": {}}
        }),
        serde_json::json!({
            "schema": "hodei-boards/extension-export@1",
            "namespace": "v2",
            "extension": {"status": "known", "identity": identity, "links": [], "planning": {}}
        }),
        serde_json::json!({
            "schema": "hodei-boards/extension-export@1",
            "namespace": {"version": 2},
            "extension": {"status": "known", "identity": identity, "links": [], "planning": {}}
        }),
    ]
    .iter()
    .enumerate()
    {
        let input = project.join(format!("schema-{index}.json"));
        fs::write(&input, document.to_string()).expect("write import");
        let output = run(
            &project,
            &[
                "extension",
                "import",
                "1",
                "--input",
                input.to_str().expect("input path"),
                "--json",
            ],
        );
        assert!(
            !output.status.success(),
            "import accepted an unknown schema: {document}"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("read task"),
            before,
            "failed import changed the task"
        );
    }
}

#[test]
fn import_reports_the_extension_fields_it_replaces() {
    let project = unique_project("replace");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  reviewed_by: KEEPME\n  delegate: factory\n---\n\n## Description\n\nOriginal body\n";
    let path = write_task(&project, "task-1 - Original.md", content);
    let input = project.join("import.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-07"},"links":[],"planning":{}}"#,
    )
    .expect("write import");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            input.to_str().expect("input path"),
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let document: Value = serde_json::from_str(&stdout(&output)).expect("import json");
    let dropped: Vec<String> =
        serde_json::from_value(document["report"]["droppedByReplacement"].clone())
            .expect("dropped by replacement");
    for path in [
        "existing.extension.reviewed_by",
        "existing.extension.delegate",
    ] {
        assert!(
            dropped.iter().any(|entry| entry == path),
            "missing dropped path {path}: {dropped:?}"
        );
    }
    let written = fs::read_to_string(&path).expect("read task");
    assert!(written.contains("incarnation: 'inc-07'"), "{written}");
}

#[test]
fn import_rejects_an_identity_that_contradicts_the_recorded_one() {
    let project = unique_project("identity");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let before = fs::read_to_string(&path).expect("read task");
    let input = project.join("import.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"other","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-07"},"links":[],"planning":{}}"#,
    )
    .expect("write import");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            input.to_str().expect("input path"),
            "--json",
        ],
    );
    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("does not match the identity recorded on"),
        "{}",
        stderr(&output)
    );
    assert_eq!(
        fs::read_to_string(&path).expect("read task"),
        before,
        "failed import changed the task"
    );
}
