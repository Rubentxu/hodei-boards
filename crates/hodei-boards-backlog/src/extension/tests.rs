use super::*;
use hodei_boards_core::extension::ExtensionError;
use serde_json::Value;

const SAMPLE: &str = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\napproval:\n  state: awaiting\nhodei:\n  schemaVersion: 1\n  identity:\n    account: acme\n    sourceId: home-repo\n    taskId: TASK-1\n    incarnation: inc-01\n  links:\n    - relation: evidence\n      target: hrn:hodei:boards:global:acme:WorkItem/TASK-2\n      provenance: https://example.invalid/run/1\n      revision: sha256:abc123\n  planning:\n    team: core\n    iteration: 2026-12\n---\n\n## Description\n\nBody\n\n## Extra Notes\n\nKeep this.\n";

#[test]
fn patch_inserts_extension_block_without_touching_other_lines() {
    let plain = "---\nid: TASK-1\ntitle: Plain\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody with criteria.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Keep me\n<!-- AC:END -->\n";
    let patch = PlanningPatch {
        team: Some(Some("core".to_string())),
        work_type: None,
        iteration: Some(Some("2026-12".to_string())),
    };
    let patched = apply_planning_patch(plain, &patch).expect("insert planning block");
    // Every original line survives verbatim and in order; the
    // new block is the only addition.
    let mut original_lines = plain.lines();
    for line in patched.lines() {
        if line.starts_with("hodei:")
            || line.starts_with("  schemaVersion:")
            || line.starts_with("  planning:")
            || line.starts_with("    team:")
            || line.starts_with("    iteration:")
        {
            continue;
        }
        assert_eq!(original_lines.next(), Some(line), "line changed: {line}");
    }
    assert_eq!(original_lines.next(), None);
    // The inserted block is a known version-1 extension.
    match read_planning_fields(&patched) {
        PlanningRead::Known(fields) => {
            assert_eq!(fields.team.as_deref(), Some("core"));
            assert_eq!(fields.iteration.as_deref(), Some("2026-12"));
            assert_eq!(fields.work_type, None);
        }
        other => panic!("expected known planning, got {other:?}"),
    }
    // Idempotent: applying again changes no byte.
    let again = apply_planning_patch(&patched, &patch).expect("idempotent reapply");
    assert_eq!(again, patched);
    // A no-op patch returns the document untouched.
    assert_eq!(
        apply_planning_patch(plain, &PlanningPatch::default()).expect("noop patch"),
        plain
    );
}

#[test]
fn patch_updates_existing_planning_preserving_unknown_extension_fields() {
    let rich = SAMPLE.replace(
        "  planning:\n    team: core\n    iteration: 2026-12\n",
        "  planning:\n    team: core\n    iteration: 2026-12\n  reviewed_by: keeper\n  delegate: factory\n",
    );
    assert_ne!(rich, SAMPLE);
    let patch = PlanningPatch::iteration("2027-01");
    let patched = apply_planning_patch(&rich, &patch).expect("update iteration");
    let before: Vec<&str> = rich.lines().collect();
    let after: Vec<&str> = patched.lines().collect();
    assert_eq!(before.len(), after.len());
    let changed: Vec<(&str, &str)> = before
        .iter()
        .zip(after.iter())
        .filter(|(left, right)| left != right)
        .map(|(left, right)| (*left, *right))
        .collect();
    assert_eq!(
        changed.len(),
        1,
        "only the iteration line may change: {changed:?}"
    );
    assert!(changed[0].0.contains("iteration: 2026-12"), "{changed:?}");
    assert!(changed[0].1.contains("iteration: '2027-01'"), "{changed:?}");
    for kept in [
        "  reviewed_by: keeper",
        "  delegate: factory",
        "  identity:",
        "    incarnation: inc-01",
        "approval:",
        "  state: awaiting",
        "## Extra Notes",
    ] {
        assert!(patched.contains(kept), "lost line: {kept}");
    }
    match read_planning_fields(&patched) {
        PlanningRead::Known(fields) => {
            assert_eq!(fields.team.as_deref(), Some("core"));
            assert_eq!(fields.iteration.as_deref(), Some("2027-01"));
        }
        other => panic!("expected known planning, got {other:?}"),
    }
}

#[test]
fn patch_clears_fields_and_drops_the_empty_planning_block() {
    let patch = PlanningPatch {
        team: Some(None),
        work_type: None,
        iteration: Some(None),
    };
    let cleared = apply_planning_patch(SAMPLE, &patch).expect("clear planning");
    assert!(!cleared.contains("planning:"), "{cleared}");
    assert!(!cleared.contains("team: core"), "{cleared}");
    // Identity and links survive the removal of planning.
    assert!(cleared.contains("inc-01"), "{cleared}");
    assert!(cleared.contains("relation: evidence"), "{cleared}");
    match read_planning_fields(&cleared) {
        PlanningRead::Known(fields) => assert!(fields.is_empty()),
        other => panic!("expected known empty planning, got {other:?}"),
    }
    // Clearing again changes nothing.
    let again = apply_planning_patch(&cleared, &patch).expect("clear again");
    assert_eq!(again, cleared);
}

#[test]
fn patch_refuses_unknown_version_flow_duplicates_and_bad_values() {
    let unknown_version = SAMPLE.replace("schemaVersion: 1", "schemaVersion: 2");
    let error = apply_planning_patch(&unknown_version, &PlanningPatch::iteration("2027-01"))
        .expect_err("unknown version must fail closed");
    assert_eq!(error, PlanningPatchError::UnsupportedVersion(2));

    let flow = SAMPLE.replace(
        "  planning:\n    team: core\n    iteration: 2026-12\n",
        "  planning: {team: core}\n",
    );
    let error = apply_planning_patch(&flow, &PlanningPatch::iteration("2027-01"))
        .expect_err("flow planning must fail closed");
    assert_eq!(error, PlanningPatchError::FlowStyle);

    let duplicated = SAMPLE.replace(
        "    iteration: 2026-12\n",
        "    iteration: 2026-12\n    iteration: 2027-01\n",
    );
    let error = apply_planning_patch(&duplicated, &PlanningPatch::iteration("2027-02"))
        .expect_err("duplicate field must fail closed");
    assert_eq!(
        error,
        PlanningPatchError::DuplicateKey("iteration".to_string())
    );

    let error = apply_planning_patch(SAMPLE, &PlanningPatch::iteration("   "))
        .expect_err("empty value must fail");
    assert!(
        matches!(error, PlanningPatchError::InvalidValue(_)),
        "{error}"
    );
}

#[test]
fn planning_reader_declares_surgical_shapes_uninterpretable() {
    let patch = PlanningPatch::iteration("2027-01");
    // Flow planning: not read as known-empty, and the
    // writer keeps its specific refusal.
    let flow = SAMPLE.replace(
        "  planning:\n    team: core\n    iteration: 2026-12\n",
        "  planning: {iteration: '2026-12'}\n",
    );
    assert_eq!(read_planning_fields(&flow), PlanningRead::Unparseable);
    assert_eq!(
        apply_planning_patch(&flow, &patch),
        Err(PlanningPatchError::FlowStyle)
    );
    // Duplicated field: ambiguous, never last-wins known.
    let duplicated = SAMPLE.replace(
        "    iteration: 2026-12\n",
        "    iteration: 2026-12\n    iteration: 2026-11\n",
    );
    assert_eq!(read_planning_fields(&duplicated), PlanningRead::Unparseable);
    assert_eq!(
        apply_planning_patch(&duplicated, &patch),
        Err(PlanningPatchError::DuplicateKey("iteration".to_string()))
    );
    // Nested value under the touched field.
    let nested = SAMPLE.replace(
        "    iteration: 2026-12\n",
        "    iteration:\n      sub: '2026-12'\n",
    );
    assert_eq!(read_planning_fields(&nested), PlanningRead::Unparseable);
    assert_eq!(
        apply_planning_patch(&nested, &patch),
        Err(PlanningPatchError::UnsupportedShape(
            "iteration".to_string()
        ))
    );
    // Tab-indented block: the baseline YAML reader cannot
    // read the file at all, so this writer refuses too.
    let tabs = "---\nid: TASK-1\ntitle: Tabs\nstatus: To Do\n\
        assignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n\
        dependencies: []\nhodei:\n\tschemaVersion: 1\n\tplanning:\n\
        \t\titeration: '2026-11'\n---\n\n## Description\n\nT.\n";
    assert_eq!(read_planning_fields(tabs), PlanningRead::Unparseable);
    assert_eq!(
        apply_planning_patch(tabs, &patch),
        Err(PlanningPatchError::Unparseable)
    );
    // Duplicated top-level extension key.
    let dup_root = "---\nid: TASK-1\ntitle: Dup\nstatus: To Do\n\
        assignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n\
        dependencies: []\nhodei:\n  schemaVersion: 1\n  planning:\n\
        \x20   iteration: '2026-11'\nhodei:\n  schemaVersion: 1\n  planning:\n\
        \x20   iteration: '2026-10'\n---\n\n## Description\n\nD.\n";
    assert_eq!(read_planning_fields(dup_root), PlanningRead::Unparseable);
    assert_eq!(
        apply_planning_patch(dup_root, &patch),
        Err(PlanningPatchError::Unparseable)
    );
    // An unknown extension sub-block beside well-formed
    // planning is not uninterpretable: it is preserved
    // and the assignment prospers.
    let known_other = SAMPLE.replace(
        "  planning:\n",
        "  custom_tracking:\n    foo: bar\n  planning:\n",
    );
    match read_planning_fields(&known_other) {
        PlanningRead::Known(fields) => {
            assert_eq!(fields.iteration.as_deref(), Some("2026-12"));
        }
        other => panic!("known-other must stay known, got {other:?}"),
    }
    let patched = apply_planning_patch(&known_other, &patch).expect("patch known-other");
    assert!(patched.contains("custom_tracking:"));
    assert!(patched.contains("'2027-01'"));
}

#[test]
fn renders_and_parses_known_version_roundtrip() {
    let parsed = parse_extension(SAMPLE);
    assert_eq!(parsed.status, ExtensionStatus::Known);
    let doc = parsed.document.expect("document");
    assert_eq!(
        doc.identity.as_ref().unwrap().incarnation.as_deref(),
        Some("inc-01")
    );
    assert_eq!(doc.links.len(), 1);
    assert_eq!(doc.planning.team.as_deref(), Some("core"));
    let rendered = render_extension_block(&doc);
    let wrapped = format!("---\nid: TASK-1\n{rendered}---\n\nBody\n");
    let reparsed = parse_extension(&wrapped);
    assert_eq!(reparsed.document, Some(doc));
}

#[test]
fn unknown_version_is_preserved_but_not_interpreted() {
    let content =
        "---\nid: TASK-1\nhodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n---\nBody\n";
    let parsed = parse_extension(content);
    assert_eq!(parsed.status, ExtensionStatus::UnknownVersion(2));
    assert!(parsed.document.is_none());
    let raw = parsed.raw.as_deref().expect("raw");
    assert!(raw.contains("schemaVersion: 2"));
    assert!(raw.contains("acl: '[REDACTED]'"));
    assert!(!raw.contains("attacker"));
    assert!(parsed.preserved.contains(&"extension.raw".to_string()));
    assert!(parsed
        .not_representable
        .contains(&"extension.version=2".to_string()));
    assert!(parsed
        .omitted_by_policy
        .contains(&"extension.acl".to_string()));
}

#[test]
fn authority_keys_inside_known_extension_are_omitted_by_policy() {
    let content = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: acme\n    sourceId: home-repo\n    taskId: TASK-1\n    incarnation: inc-01\n  token: secret-value\n  claims: [admin]\n---\nBody\n";
    let parsed = parse_extension(content);
    assert_eq!(parsed.status, ExtensionStatus::Known);
    assert!(parsed
        .omitted_by_policy
        .contains(&"extension.token".to_string()));
    assert!(parsed
        .omitted_by_policy
        .contains(&"extension.claims".to_string()));
    let doc = parsed.document.unwrap();
    assert!(doc.links.is_empty());
    assert!(doc.planning.is_empty());
}

#[test]
fn export_omits_non_portable_fields_and_reports_loss() {
    let task = Task {
        id: "TASK-1".to_string(),
        title: "Sample".to_string(),
        status: "To Do".to_string(),
        ..Task::default()
    };
    let content = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\ntoken: secret-value\napi_key: abc\napproval:\n  state: awaiting\nhodei:\n  schemaVersion: 2\n  acl: [owner]\n---\n\n## Description\n\nBody\n\n## Extra Notes\n\nKeep this.\n";
    let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
    assert_eq!(export.extension.status, "unknown-version-preserved");
    assert!(export
        .report
        .omitted_by_policy
        .contains(&"frontmatter.token".to_string()));
    assert!(export
        .report
        .omitted_by_policy
        .contains(&"frontmatter.api_key".to_string()));
    assert!(export
        .report
        .preserved
        .contains(&"frontmatter.approval".to_string()));
    assert!(export
        .report
        .preserved
        .contains(&"section.Extra Notes".to_string()));
    assert!(export.report.is_lossy());
    let text = serde_json::to_string(&export).expect("json");
    assert!(!text.contains("secret-value"));
    assert!(!text.contains("abc"));
}

#[test]
fn identity_conflict_between_sources_fails_closed() {
    let task = Task {
        id: "TASK-1".to_string(),
        title: "Sample".to_string(),
        status: "To Do".to_string(),
        ..Task::default()
    };
    let err =
        build_export_document(&task, SAMPLE, "acme", "other-source").expect_err("source mismatch");
    assert!(matches!(err, ExtensionError::IdentityConflict { .. }));
}

#[test]
fn import_rejects_active_identity_without_incarnation_and_omits_authority() {
    let value: Value = serde_json::from_str(
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{},"token":"x"}"#,
    )
    .expect("json");
    let outcome = prepare_import(&value).expect("import");
    assert!(outcome
        .report
        .omitted_by_policy
        .contains(&"input.token".to_string()));
    assert_eq!(
        outcome
            .document
            .identity
            .as_ref()
            .unwrap()
            .incarnation
            .as_deref(),
        Some("inc-01")
    );

    let missing: Value = serde_json::from_str(
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1"},"links":[],"planning":{}}"#,
    )
    .expect("json");
    assert_eq!(
        prepare_import(&missing),
        Err(ExtensionError::InvalidField("identity.incarnation"))
    );
}

#[test]
fn foreign_nested_and_flow_authority_values_are_redacted() {
    let task = Task {
        id: "TASK-1".to_string(),
        title: "Sample".to_string(),
        status: "To Do".to_string(),
        ..Task::default()
    };
    let content = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\napproval:\n  state: awaiting\n  token: NESTSECRET\nclient_secret: CLIENTSECRET\nauth_token: AUTHTOKEN\nauthz: [ADMINVAL]\nflowed: {token: FLOWSECRET, acl: x}\n---\n\n## Description\n\nBody\n";
    let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
    for path in [
        "frontmatter.approval.token",
        "frontmatter.client_secret",
        "frontmatter.auth_token",
        "frontmatter.authz",
        "frontmatter.flowed.token",
        "frontmatter.flowed.acl",
    ] {
        assert!(
            export.report.omitted_by_policy.contains(&path.to_string()),
            "missing omitted path {path}: {:?}",
            export.report.omitted_by_policy
        );
    }
    let text = serde_json::to_string(&export).expect("json");
    for secret in [
        "NESTSECRET",
        "CLIENTSECRET",
        "AUTHTOKEN",
        "ADMINVAL",
        "FLOWSECRET",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    let foreign = export
        .baseline
        .foreign_frontmatter
        .iter()
        .find(|field| field.key == "approval")
        .expect("approval preserved");
    assert!(foreign.raw.contains("token: '[REDACTED]'"));
    let flowed = export
        .baseline
        .foreign_frontmatter
        .iter()
        .find(|field| field.key == "flowed")
        .expect("flowed preserved");
    assert_eq!(
        flowed.raw,
        "flowed: {token: '[REDACTED]', acl: '[REDACTED]'}"
    );
}

#[test]
fn extension_raw_flow_and_nested_authority_values_are_redacted() {
    let unknown_flow =
        "---\nid: TASK-1\nhodei: {schemaVersion: 2, token: FLOWSECRET, acl: x}\n---\nBody\n";
    let parsed = parse_extension(unknown_flow);
    let raw = parsed.raw.as_deref().expect("raw");
    assert!(!raw.contains("FLOWSECRET"));
    assert!(raw.contains("token: '[REDACTED]'"));
    assert!(parsed
        .omitted_by_policy
        .contains(&"extension.token".to_string()));
    assert!(parsed
        .omitted_by_policy
        .contains(&"extension.acl".to_string()));

    let known_flow = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: acme\n    sourceId: home-repo\n    taskId: TASK-1\n    incarnation: inc-01\n  extra: {token: KNOWNFLOWSECRET}\n  approval:\n    token: NESTEDEXT\n---\nBody\n";
    let parsed = parse_extension(known_flow);
    assert_eq!(parsed.status, ExtensionStatus::Known);
    assert!(parsed
        .omitted_by_policy
        .contains(&"extension.extra.token".to_string()));
    assert!(parsed
        .omitted_by_policy
        .contains(&"extension.approval.token".to_string()));
    let task = Task {
        id: "TASK-1".to_string(),
        title: "Sample".to_string(),
        status: "To Do".to_string(),
        ..Task::default()
    };
    let export = build_export_document(&task, known_flow, "acme", "home-repo").expect("export");
    let text = serde_json::to_string(&export).expect("json");
    assert!(!text.contains("KNOWNFLOWSECRET"));
    assert!(!text.contains("NESTEDEXT"));
    assert!(export
        .extension
        .raw_preserved
        .as_deref()
        .is_some_and(|raw| raw.contains("token: '[REDACTED]'")));
}

#[test]
fn export_rejects_identity_naming_another_task() {
    let task = Task {
        id: "TASK-1".to_string(),
        title: "Sample".to_string(),
        status: "To Do".to_string(),
        ..Task::default()
    };
    let content = SAMPLE.replace("taskId: TASK-1", "taskId: TASK-999");
    let err =
        build_export_document(&task, &content, "acme", "home-repo").expect_err("task mismatch");
    assert!(matches!(err, ExtensionError::IdentityConflict { .. }));
}

#[test]
fn import_binds_identity_to_destination_task_and_rejects_loose_versions() {
    let mismatched: Value = serde_json::from_str(
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-999","incarnation":"inc-01"},"links":[],"planning":{}}"#,
    )
    .expect("json");
    assert!(matches!(
        prepare_import_for_task(&mismatched, "TASK-1"),
        Err(ExtensionError::IdentityConflict { .. })
    ));
    assert!(prepare_import_for_task(&mismatched, "TASK-999").is_ok());

    for document in [
        r#"{"schemaVersion":4294967297,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
        r#"{"schemaVersion":"2","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
        r#"{"schemaVersion":1.0,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
        r#"{"schemaVersion":1,"namespace":{"version":4294967297},"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
        r#"{"schemaVersion":1,"namespace":{"version":"1"},"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
    ] {
        let value: Value = serde_json::from_str(document).expect("json");
        assert!(
            prepare_import(&value).is_err(),
            "loose version accepted: {document}"
        );
    }
    let unsupported: Value = serde_json::from_str(
        r#"{"schema":"hodei-boards/extension-export@1","namespace":{"version":2},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}}"#,
    )
    .expect("json");
    assert_eq!(
        prepare_import(&unsupported),
        Err(ExtensionError::UnsupportedVersion(2))
    );
}

#[test]
fn import_blocker_detects_unknown_and_unparseable_existing_blocks() {
    let unknown = "---\nid: TASK-1\nhodei:\n  schemaVersion: 2\n  future: keepme\n---\nBody\n";
    assert!(extension_import_blocker(unknown)
        .as_deref()
        .is_some_and(|reason| reason.contains("schemaVersion 2")));
    let unparseable = "---\nid: TASK-1\nhodei: {schemaVersion: 1}\n---\nBody\n";
    assert!(extension_import_blocker(unparseable)
        .as_deref()
        .is_some_and(|reason| reason.contains("unparseable")));
    assert!(extension_import_blocker(SAMPLE).is_none());
    assert!(extension_import_blocker("---\nid: TASK-1\n---\nBody\n").is_none());
}

#[test]
fn scalar_blocks_multiline_flow_and_flow_sequences_never_leak_authority() {
    let task = Task {
        id: "TASK-1".to_string(),
        title: "Sample".to_string(),
        status: "To Do".to_string(),
        ..Task::default()
    };
    let content = "---\nid: TASK-1\ntitle: Sample\nstatus: To Do\napproval:\n  token: |\n    LEAKSCALAR\n  state: awaiting\nfolded:\n  pass: >\n    token: LEAKFOLDED\nmultiflow: {state: ok,\n  state2: ok, token: LEAKMULTIFLOW}\nsequence:\n  - {safe: yes, token: LEAKSEQ}\nforeign:\n  - {safe: yes, token: LEAKSEQ2}\nhodei:\n  schemaVersion: 2\n  token: |\n    LEAKHODECI\n---\n\n## Description\n\nBody\n";
    let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
    let text = serde_json::to_string(&export).expect("json");
    for secret in [
        "LEAKSCALAR",
        "LEAKFOLDED",
        "LEAKMULTIFLOW",
        "LEAKSEQ",
        "LEAKSEQ2",
        "LEAKHODECI",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    for path in [
        "frontmatter.approval.token",
        "frontmatter.folded.pass.token",
        "frontmatter.multiflow.token",
        "frontmatter.sequence.token",
        "frontmatter.foreign.token",
        "extension.token",
    ] {
        assert!(
            export.report.omitted_by_policy.contains(&path.to_string()),
            "missing omitted path {path}: {:?}",
            export.report.omitted_by_policy
        );
    }
}

#[test]
fn export_redacts_the_extended_authority_name_policy() {
    let task = Task {
        id: "TASK-1".to_string(),
        title: "Sample".to_string(),
        status: "To Do".to_string(),
        ..Task::default()
    };
    let content = "---\nid: TASK-1\nsecret_access_key: LEAKSAK\naccess_key: LEAKAK\nsession_cookie: LEAKSC\npassword_hash: LEAKPH\npassphrase: LEAKPP\napi_token: LEAKAT\nx-api-key: LEAKXAK\nauthorization: LEAKAUTH\ncredentials: LEAKCR\n---\nBody\n";
    let export = build_export_document(&task, content, "acme", "home-repo").expect("export");
    let text = serde_json::to_string(&export).expect("json");
    for secret in [
        "LEAKSAK", "LEAKAK", "LEAKSC", "LEAKPH", "LEAKPP", "LEAKAT", "LEAKXAK", "LEAKAUTH",
        "LEAKCR",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    for path in [
        "frontmatter.secret_access_key",
        "frontmatter.access_key",
        "frontmatter.session_cookie",
        "frontmatter.password_hash",
        "frontmatter.passphrase",
        "frontmatter.api_token",
        "frontmatter.x-api-key",
        "frontmatter.authorization",
        "frontmatter.credentials",
    ] {
        assert!(
            export.report.omitted_by_policy.contains(&path.to_string()),
            "missing omitted path {path}: {:?}",
            export.report.omitted_by_policy
        );
    }
}

#[test]
fn import_fails_closed_on_unknown_schema_and_namespace() {
    let identity =
        r#"{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"}"#;
    for document in [
        format!(
            r#"{{"schema":"hodei-boards/extension-export@2","namespace":{{"version":1}},"extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
        ),
        format!(
            r#"{{"schema":"hodei-boards/extension-export@1","namespace":"v2","extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
        ),
        format!(
            r#"{{"schema":"other/extension@1","extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
        ),
        format!(
            r#"{{"schema":"hodei-boards/extension-export@1","namespace":{{"version":2}},"extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
        ),
        format!(
            r#"{{"schema":"hodei-boards/extension-export@1","namespace":{{"name":"other","version":1}},"extension":{{"status":"known","identity":{identity},"links":[],"planning":{{}}}}}}"#
        ),
    ] {
        let value: Value = serde_json::from_str(&document).expect("json");
        assert!(
            prepare_import(&value).is_err(),
            "loose schema accepted: {document}"
        );
    }
}

#[test]
fn existing_extension_fields_report_dropped_and_omitted() {
    let content = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  reviewed_by: KEEPME\n  delegate: factory\n  token: SECRETVALUE\n---\nBody\n";
    let fields = existing_extension_fields(content);
    assert_eq!(
        fields.dropped,
        vec![
            "existing.extension.reviewed_by".to_string(),
            "existing.extension.delegate".to_string()
        ]
    );
    assert_eq!(fields.omitted, vec!["existing.extension.token".to_string()]);
    assert!(existing_extension_fields("---\nid: TASK-1\n---\nBody\n")
        .dropped
        .is_empty());
}

#[test]
fn repeated_import_is_idempotent_and_reports_reserved_existing_fields() {
    let value: Value = serde_json::from_str(
        r#"{"schema":"hodei-boards/extension-export@1","namespace":{"name":"hodei-boards/extension","version":1,"baselineFormat":"backlogmd","knownByBaseline":false,"baselinePreservesUnknownFrontmatter":true},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[{"relation":"evidence","target":"hrn:hodei:boards:global:acme:WorkItem/TASK-2","provenance":"https://example.invalid/run/1","revision":"sha256:abc123"}],"planning":{"team":"core","iteration":"2026-12"},"rawPreserved":"hodei:\n  schemaVersion: 2\n  token: '[REDACTED]'\n","token":"SECRETVALUE"},"report":{"preserved":[],"omittedByPolicy":[],"notRepresentable":[]}}"#,
    )
    .expect("json");

    let first = prepare_import(&value).expect("first import");
    let second = prepare_import(&value).expect("second import");
    assert_eq!(first, second);
    assert_eq!(
        prepare_import_for_task(&value, "TASK-1").expect("bound import"),
        first
    );

    assert!(first
        .report
        .omitted_by_policy
        .contains(&"extension.token".to_string()));
    assert!(first
        .report
        .not_representable
        .contains(&"extension.rawPreserved".to_string()));
    for path in [
        "extension.identity",
        "extension.links",
        "extension.planning",
    ] {
        assert!(
            first.report.preserved.contains(&path.to_string()),
            "missing preserved path {path}: {:?}",
            first.report.preserved
        );
    }
    let document_text = serde_json::to_string(&first.document).expect("document json");
    assert!(!document_text.contains("SECRETVALUE"));

    let unsupported: Value = serde_json::from_str(
        r#"{"schema":"hodei-boards/extension-export@1","namespace":{"version":2},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}}"#,
    )
    .expect("json");
    assert_eq!(
        prepare_import(&unsupported),
        Err(ExtensionError::UnsupportedVersion(2))
    );
    assert_eq!(
        prepare_import(&unsupported),
        Err(ExtensionError::UnsupportedVersion(2))
    );

    let destination = "---\nid: TASK-1\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  reviewed_by: KEEPME\n  delegate: factory\n  token: SECRETVALUE\n---\nBody\n";
    let fields_first = existing_extension_fields(destination);
    let fields_second = existing_extension_fields(destination);
    assert_eq!(fields_first, fields_second);
    assert_eq!(
        fields_first.dropped,
        vec![
            "existing.extension.reviewed_by".to_string(),
            "existing.extension.delegate".to_string()
        ]
    );
    assert_eq!(
        fields_first.omitted,
        vec!["existing.extension.token".to_string()]
    );
}
