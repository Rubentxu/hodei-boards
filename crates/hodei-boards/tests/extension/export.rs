//! Extension export tests: deterministic export, identity
//! resolution and authority filtering/redaction on the export path.

use super::*;
#[test]
fn export_is_deterministic_and_reports_every_bucket() {
    let project = unique_project("export");
    let content = format!(
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: [@alex]\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\ntoken: secret-top-level\napiKey: secret-api-key\n{FOREIGN_BLOCK}hodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  links:\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'\n      provenance: 'https://example.invalid/run/1'\n      revision: 'sha256:abc123'\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-3'\n      provenance: 'https://example.invalid/run/2'\n  planning:\n    team: 'core'\n  claims: ['admin']\n  delegate: 'factory'\n---\n\n## Description\n\nOriginal body\n{EXTRA_SECTION}"
    );
    let task_path = write_task(&project, "task-1 - Original.md", &content);

    let first = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(first.status.success(), "{}", stderr(&first));
    let text_a = stdout(&first);
    let second = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(second.status.success(), "{}", stderr(&second));
    assert_eq!(text_a, stdout(&second), "export must be deterministic");

    let document: Value = serde_json::from_str(&text_a).expect("export json");
    assert_eq!(document["schema"], "hodei-boards/extension-export@1");
    assert_eq!(document["namespace"]["knownByBaseline"], false);
    assert_eq!(document["namespace"]["version"], 1);
    assert_eq!(document["identityResolution"]["status"], "resolved");
    assert_eq!(
        document["identityResolution"]["evidenceScopeKey"],
        "acme/home-repo/TASK-1/inc-01"
    );
    assert!(document["baseline"]["contentRevision"]
        .as_str()
        .is_some_and(|value| value.starts_with("sha256:")));

    let preserved: Vec<&str> = document["report"]["preserved"]
        .as_array()
        .expect("preserved")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(preserved.contains(&"frontmatter.approval"));
    assert!(preserved.contains(&"section.Extra Notes"));
    assert!(preserved.contains(&"extension.identity"));
    assert!(preserved.contains(&"extension.links[0]"));
    assert!(preserved.contains(&"section.Description"));

    let omitted: Vec<&str> = document["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(omitted.contains(&"frontmatter.token"));
    assert!(omitted.contains(&"frontmatter.apiKey"));
    assert!(omitted.contains(&"extension.claims"));

    let not_representable: Vec<&str> = document["report"]["notRepresentable"]
        .as_array()
        .expect("not representable")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(not_representable.contains(&"extension.delegate"));
    assert!(not_representable
        .iter()
        .any(|entry| entry.starts_with("extension.links[1]")));
    assert!(document["extension"]["rawPreserved"].is_string());

    assert!(!text_a.contains("secret-top-level"));
    assert!(!text_a.contains("secret-api-key"));
    assert!(!text_a.contains("admin"));

    let before = fs::read_to_string(&task_path).expect("read task");
    let edit = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(edit.status.success(), "{}", stderr(&edit));
    let after = fs::read_to_string(&task_path).expect("read task");
    assert!(after.contains("approval:\n  origin:\n    app: example-capture"));
    assert!(after.contains("external_copy: *external"));
    assert!(after.contains("## Extra Notes\n\nKeep this section byte for byte."));
    assert!(after.contains("hodei:\n  schemaVersion: 1"));
    assert_ne!(before, after);

    let third = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(third.status.success(), "{}", stderr(&third));
    let edited: Value = serde_json::from_str(&stdout(&third)).expect("edited export json");
    assert_eq!(
        edited["identityResolution"]["evidenceScopeKey"], "acme/home-repo/TASK-1/inc-01",
        "content revision changes, identity does not"
    );
    assert_ne!(
        edited["baseline"]["contentRevision"],
        document["baseline"]["contentRevision"]
    );
}

#[test]
fn export_without_persisted_incarnation_declares_ambiguity() {
    let project = unique_project("ambiguous");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Original.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let document: Value = serde_json::from_str(&stdout(&output)).expect("export json");
    assert_eq!(document["extension"]["status"], "absent");
    assert!(document["extension"]["identity"]["incarnation"].is_null());
    assert_eq!(document["identityResolution"]["status"], "ambiguous");
    assert!(document["identityResolution"]["reason"]
        .as_str()
        .expect("reason")
        .contains("does not persist"));
    assert!(document["report"]["notRepresentable"]
        .as_array()
        .expect("not representable")
        .iter()
        .any(|entry| entry == "identity.incarnation"));
}

#[test]
fn homonymous_sources_reused_ids_and_moved_projects_keep_evidence_separate() {
    let project_a = unique_project("source-a");
    write_task(
        &project_a,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let export_a = run(
        &project_a,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(export_a.status.success(), "{}", stderr(&export_a));
    let doc_a: Value = serde_json::from_str(&stdout(&export_a)).expect("export a");
    let key_a = doc_a["identityResolution"]["evidenceScopeKey"]
        .as_str()
        .expect("key a")
        .to_string();

    // Homonymous source: same visible ID and account, different sourceId. The
    // recorded identity belongs to home-repo, so exporting as another source
    // fails closed instead of mixing evidence.
    let conflict = run(
        &project_a,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "other-repo",
            "--json",
        ],
    );
    assert!(!conflict.status.success());
    assert!(stderr(&conflict).contains("does not match requested identity"));

    // Deleted and recreated task: same visible ID in the same source, new
    // persistent incarnation.
    let project_b = unique_project("source-b");
    write_task(
        &project_b,
        "task-1 - Original.md",
        &task_with_extension("inc-02"),
    );
    let export_b = run(
        &project_b,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(export_b.status.success(), "{}", stderr(&export_b));
    let doc_b: Value = serde_json::from_str(&stdout(&export_b)).expect("export b");
    let key_b = doc_b["identityResolution"]["evidenceScopeKey"]
        .as_str()
        .expect("key b")
        .to_string();
    assert_ne!(key_a, key_b);

    // A task in another source with the same visible ID is a different scope.
    let project_c = unique_project("source-c");
    let foreign =
        task_with_extension("inc-01").replace("sourceId: 'home-repo'", "sourceId: 'other-repo'");
    write_task(&project_c, "task-1 - Original.md", &foreign);
    let export_c = run(
        &project_c,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "other-repo",
            "--json",
        ],
    );
    assert!(export_c.status.success(), "{}", stderr(&export_c));
    let doc_c: Value = serde_json::from_str(&stdout(&export_c)).expect("export c");
    let key_c = doc_c["identityResolution"]["evidenceScopeKey"]
        .as_str()
        .expect("key c")
        .to_string();
    assert_ne!(key_a, key_c);
    assert_eq!(key_c, "acme/other-repo/TASK-1/inc-01");

    // Moving the project directory (source move / project reorganization)
    // preserves the stored identity and content revision.
    let moved = project_a.with_file_name(format!(
        "{}-moved",
        project_a.file_name().expect("name").to_string_lossy()
    ));
    fs::rename(&project_a, &moved).expect("move project");
    let export_moved = run(
        &moved,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(export_moved.status.success(), "{}", stderr(&export_moved));
    let doc_moved: Value = serde_json::from_str(&stdout(&export_moved)).expect("moved export");
    assert_eq!(
        doc_moved["identityResolution"]["evidenceScopeKey"],
        key_a.as_str()
    );
    assert_eq!(
        doc_moved["baseline"]["contentRevision"],
        doc_a["baseline"]["contentRevision"]
    );
}

#[test]
fn unknown_version_is_preserved_verbatim_and_not_interpreted() {
    let project = unique_project("unknown-version");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n  claims: [admin]\n---\n\n## Description\n\nBody\n";
    let path = write_task(&project, "task-1 - Original.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let document: Value = serde_json::from_str(&text).expect("export json");
    assert_eq!(document["extension"]["status"], "unknown-version-preserved");
    assert!(document["extension"]["links"]
        .as_array()
        .expect("links")
        .is_empty());
    assert!(document["extension"]["planning"]
        .as_object()
        .expect("planning")
        .is_empty());
    assert!(document["extension"]["identity"]["incarnation"].is_null());
    assert_eq!(document["identityResolution"]["status"], "ambiguous");
    assert!(document["extension"]["rawPreserved"]
        .as_str()
        .expect("raw")
        .contains("schemaVersion: 2"));
    assert!(document["extension"]["rawPreserved"]
        .as_str()
        .expect("raw")
        .contains("acl: '[REDACTED]'"));
    assert!(!text.contains("owner: attacker"));
    assert!(!text.contains("admin"));
    let report_omitted: Vec<&str> = document["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(report_omitted.contains(&"extension.acl"));
    assert!(report_omitted.contains(&"extension.claims"));
    let report_not_representable: Vec<&str> = document["report"]["notRepresentable"]
        .as_array()
        .expect("not representable")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(report_not_representable.contains(&"extension.version=2"));
    let report_preserved: Vec<&str> = document["report"]["preserved"]
        .as_array()
        .expect("preserved")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(report_preserved.contains(&"extension.raw"));

    // A normal baseline edit keeps the unknown version block untouched.
    let edit = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(edit.status.success(), "{}", stderr(&edit));
    let after = fs::read_to_string(&path).expect("read task");
    assert!(after
        .contains("hodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n  claims: [admin]"));
}

#[test]
fn export_filters_nested_and_flow_authority_values_in_foreign_and_extension_blocks() {
    let project = unique_project("policy-hardening");
    let content = "---\nid: TASK-1\ntitle: Policy\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\napproval:\n  state: awaiting\n  token: NESTSECRET\nclient_secret: CLIENTSECRET\nauth_token: AUTHTOKEN\nauthz: [ADMINVAL]\nflowed: {token: FLOWSECRET, acl: x}\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  extra: {token: KNOWNFLOWSECRET}\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Policy.md", content);
    let flow_content = "---\nid: TASK-2\ntitle: Flow\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei: {schemaVersion: 2, token: RAWFLOWSECRET, acl: x}\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-2 - Flow.md", flow_content);

    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let document: Value = serde_json::from_str(&text).expect("export json");
    let omitted: Vec<&str> = document["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for path in [
        "frontmatter.approval.token",
        "frontmatter.client_secret",
        "frontmatter.auth_token",
        "frontmatter.authz",
        "frontmatter.flowed.token",
        "frontmatter.flowed.acl",
        "extension.extra.token",
    ] {
        assert!(omitted.contains(&path), "missing {path}: {omitted:?}");
    }
    for secret in [
        "NESTSECRET",
        "CLIENTSECRET",
        "AUTHTOKEN",
        "ADMINVAL",
        "FLOWSECRET",
        "KNOWNFLOWSECRET",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    assert!(document["extension"]["rawPreserved"]
        .as_str()
        .expect("rawPreserved")
        .contains("token: '[REDACTED]'"));

    let flow = run(
        &project,
        &[
            "extension",
            "export",
            "2",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(flow.status.success(), "{}", stderr(&flow));
    let flow_text = stdout(&flow);
    assert!(!flow_text.contains("RAWFLOWSECRET"), "{flow_text}");
    let flow_doc: Value = serde_json::from_str(&flow_text).expect("flow json");
    let flow_omitted: Vec<&str> = flow_doc["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(flow_omitted.contains(&"extension.token"));
    assert!(flow_omitted.contains(&"extension.acl"));
    assert!(flow_doc["extension"]["rawPreserved"]
        .as_str()
        .expect("rawPreserved")
        .contains("token: '[REDACTED]'"));
}

#[test]
fn export_fails_closed_when_identity_names_another_task() {
    let project = unique_project("export-task-mismatch");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-999'\n    incarnation: 'inc-01'\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Original.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("does not match requested identity"));
    assert!(stdout(&output).is_empty());
}

#[test]
fn export_redacts_the_extended_authority_names_and_keeps_plain_words() {
    let project = unique_project("authority-names");
    let content = "---\nid: TASK-1\ntitle: Names\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nssh_key: LEAKSSH\nencrypt_key: LEAKENC\njwt: LEAKJWT\nbearer: LEAKBEARER\nauth: LEAKAUTH\nrelease: keep-release\nreclaim: keep-reclaim\nacclaim: keep-acclaim\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Names.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    for secret in ["LEAKSSH", "LEAKENC", "LEAKJWT", "LEAKBEARER", "LEAKAUTH"] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    for kept in ["keep-release", "keep-reclaim", "keep-acclaim"] {
        assert!(text.contains(kept), "dropped {kept}: {text}");
    }
    let document: Value = serde_json::from_str(&text).expect("export json");
    let omitted: Vec<String> =
        serde_json::from_value(document["report"]["omittedByPolicy"].clone())
            .expect("omitted by policy");
    for path in [
        "frontmatter.ssh_key",
        "frontmatter.encrypt_key",
        "frontmatter.jwt",
        "frontmatter.bearer",
        "frontmatter.auth",
    ] {
        assert!(
            omitted.iter().any(|entry| entry == path),
            "missing omitted path {path}: {omitted:?}"
        );
    }
}

#[test]
fn export_never_leaks_secrets_in_valid_yaml_shapes() {
    let project = unique_project("shapes");
    let content = format!(
        "---\nid: TASK-1\ntitle: Shapes\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n{FOREIGN_BLOCK}approval:\n  token: |\n    LEAKSCALAR\n  state: awaiting\nmultiflow: {{state: ok,\n  state2: ok, token: LEAKMULTIFLOW}}\nsequence:\n  - {{safe: yes, token: LEAKSEQ}}\nsecret_access_key: LEAKSAK\nsession_cookie: LEAKSC\npassword_hash: LEAKPH\npassphrase: LEAKPP\napi_token: LEAKAT\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n---\n\n## Description\n\nOriginal body\n"
    );
    write_task(&project, "task-1 - Shapes.md", &content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    for secret in [
        "LEAKSCALAR",
        "LEAKMULTIFLOW",
        "LEAKSEQ",
        "LEAKSAK",
        "LEAKSC",
        "LEAKPH",
        "LEAKPP",
        "LEAKAT",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    let document: Value = serde_json::from_str(&text).expect("export json");
    let omitted: Vec<String> =
        serde_json::from_value(document["report"]["omittedByPolicy"].clone())
            .expect("omitted by policy");
    for path in [
        "frontmatter.approval.token",
        "frontmatter.multiflow.token",
        "frontmatter.sequence.token",
        "frontmatter.secret_access_key",
        "frontmatter.session_cookie",
        "frontmatter.password_hash",
        "frontmatter.passphrase",
        "frontmatter.api_token",
    ] {
        assert!(
            omitted.iter().any(|entry| entry == path),
            "missing omitted path {path}: {omitted:?}"
        );
    }
}
