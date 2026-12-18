//! HDB-48 (Agent Skills A06) integration: external findings
//! (Guard, AgentChanges, independent reviews) project into the
//! work dossier as references only — producer, anchor and
//! declared status verbatim, producer bodies never copied.
//! A finding creates no task file, modifies none and blocks no
//! closure (AC1); producer/anchor/`vigencia` survive (AC2); a
//! finding bound to a Boards evidence record resolves inside
//! the same dossier and through the existing semantic
//! references, while unbound findings stay external (AC3).
//! CLI and local API answer the same projection shape.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb48-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"External Findings Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - External Findings.md")
}

fn write_task(root: &Path, status: &str, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: External Findings\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
        lines.join("\n")
    );
    let path = task_path(root);
    fs::write(&path, content).expect("write task");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("json stdout")
}

/// Byte-exact snapshot of the task files (`backlog/tasks` and
/// its archive twin): relative path to file bytes. Scoped to
/// task files on purpose (AC1): opening a project normalizes
/// `config.yml` defaults, which is pre-existing app behaviour
/// outside the task files this contract covers.
fn snapshot_backlog(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("dir entry").path())
            .collect();
        entries.sort();
        for path in entries {
            let relative = format!("{prefix}{}", path.file_name().unwrap().to_string_lossy());
            if path.is_dir() {
                walk(&path, &format!("{relative}/"), out);
            } else {
                out.insert(relative, fs::read(&path).expect("read file"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&root.join("backlog/tasks"), "tasks/", &mut out);
    walk(
        &root.join("backlog/archive/tasks"),
        "archive/tasks/",
        &mut out,
    );
    out
}

fn findings_in(view: &Value) -> &Vec<Value> {
    view["observed"]["externalFindings"]
        .as_array()
        .expect("externalFindings array")
}

#[test]
fn finding_never_creates_or_modifies_task_and_never_blocks() {
    let root = unique_project("negative");
    write_task(&root, "Done", &["Criterion holds"]);
    let before = snapshot_backlog(&root);
    let findings_path = root.join("findings-generic.json");
    fs::write(
        &findings_path,
        json!({
            "findings": [{
                "producer": "independent-review",
                "findingId": "rev-open-1",
                "status": "open",
                "observedAtUnix": 1900000000,
                "anchor": {
                    "file": "src/lib.rs",
                    "line": 42,
                    "symbol": "run_local",
                    "hash": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                },
                "note": "SECRET-MARKER-FOREIGN-BODY"
            }]
        })
        .to_string(),
    )
    .expect("write findings doc");

    let output = run(
        &root,
        &[
            "dossier",
            "TASK-1",
            "--json",
            "--now",
            "1900000100",
            "--findings",
            findings_path.to_str().expect("path utf8"),
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));

    // AC1 negative: no task file created or modified, and the
    // native Done state is untouched by the open finding.
    assert_eq!(
        snapshot_backlog(&root),
        before,
        "dossier read mutated task files"
    );
    let view = parse_json(&output);
    assert_eq!(view["native"]["status"], json!("Done"));
    assert_eq!(view["native"]["statusClass"], json!("completed"));
    assert_eq!(view["coverage"]["externalFindingsStatus"], json!("present"));

    // AC2: producer, anchor and vigencia verbatim; authority
    // flags always false; foreign body never copied.
    let findings = findings_in(&view);
    assert_eq!(findings.len(), 1);
    let finding = &findings[0];
    assert_eq!(finding["producer"], json!("independent-review"));
    assert_eq!(finding["findingId"], json!("rev-open-1"));
    assert_eq!(finding["status"], json!("open"));
    assert_eq!(finding["anchorFile"], json!("src/lib.rs"));
    assert_eq!(finding["anchorLine"], json!(42));
    assert_eq!(finding["anchorSymbol"], json!("run_local"));
    assert_eq!(finding["resolution"], json!("external"));
    assert_eq!(finding["createsTask"], json!(false));
    assert_eq!(finding["blocksClosure"], json!(false));
    assert!(finding
        .get("resolvesTo")
        .is_none_or(|value| value.is_null()));
    let raw = stdout(&output);
    assert!(!raw.contains("SECRET-MARKER"), "foreign body leaked: {raw}");
    let interventions = serde_json::to_string(&view["interventions"]).expect("interventions");
    assert!(
        !interventions.contains("rev-open-1"),
        "finding entered the intervention tray: {interventions}"
    );
}

#[test]
fn guard_and_agentchanges_documents_project_as_references_only() {
    let root = unique_project("producers");
    write_task(&root, "To Do", &["Criterion holds"]);
    let before = snapshot_backlog(&root);

    // Guard-shaped fixture: field names per the real
    // `cognicode-guard next-actions` output schema (synthetic
    // observation; the live envelope is exercised by the
    // HDB-48 receipt runner).
    let guard_path = root.join("guard-scan.json");
    fs::write(
        &guard_path,
        json!({
            "workspace": "/fixture/ws",
            "pack_digest": "d35-fixture",
            "observations": [{
                "rule_id": "rule-secret-marker",
                "file_path": "src/lib.rs",
                "line": 29,
                "kind": "architecture_constraint",
                "source": "cognicode-core",
                "provenance": "SECRET-PROVENANCE",
                "fingerprint": "fp-guard-1",
                "message": "SECRET-MESSAGE"
            }],
            "unsupported": []
        })
        .to_string(),
    )
    .expect("write guard doc");

    // AgentChanges-shaped fixture from the documented note
    // contract (id/file/line/anchor hash/kind/status).
    let agc_path = root.join("agc-notes.json");
    fs::write(
        &agc_path,
        json!({
            "notes": [{
                "id": "n-07",
                "file": "src/main.rs",
                "line": 7,
                "anchorHash": "abc123",
                "kind": "blocker",
                "status": "in_progress",
                "title": "SECRET-TITLE",
                "body": "SECRET-BODY"
            }]
        })
        .to_string(),
    )
    .expect("write agc doc");

    let output = run(
        &root,
        &[
            "dossier",
            "TASK-1",
            "--json",
            "--now",
            "1900000100",
            "--findings",
            guard_path.to_str().expect("guard path"),
            "--findings",
            agc_path.to_str().expect("agc path"),
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(snapshot_backlog(&root), before);

    let raw = stdout(&output);
    assert!(
        !raw.contains("SECRET"),
        "producer secret leaked into dossier: {raw}"
    );
    let view = parse_json(&output);
    // Kind/rule absence is asserted on the findings subtree:
    // the pre-existing capsule verbatim may carry its own
    // unrelated `blockers` vocabulary elsewhere in the view.
    let findings_raw =
        serde_json::to_string(&view["observed"]["externalFindings"]).expect("findings subtree");
    for secret in ["SECRET", "rule-secret-marker", "blocker"] {
        assert!(
            !findings_raw.contains(secret),
            "{secret} leaked into findings projection: {findings_raw}"
        );
    }
    let findings = findings_in(&view);
    assert_eq!(findings.len(), 2);
    let by_producer = |producer: &str| {
        findings
            .iter()
            .find(|finding| finding["producer"] == json!(producer))
            .unwrap_or_else(|| panic!("finding for {producer} projected"))
    };
    let guard = by_producer("cognicode-guard");
    assert_eq!(guard["findingId"], json!("fp-guard-1"));
    assert_eq!(guard["status"], json!("observed"));
    assert_eq!(guard["anchorFile"], json!("src/lib.rs"));
    assert_eq!(guard["anchorLine"], json!(29));
    let agc = by_producer("agentchanges");
    assert_eq!(agc["findingId"], json!("n-07"));
    assert_eq!(agc["status"], json!("in_progress"));
    assert_eq!(agc["anchorHash"], json!("abc123"));
}

#[test]
fn bound_finding_resolves_inside_store_and_semantic_query_names_it() {
    let root = unique_project("resolve");
    write_task(&root, "To Do", &["Criterion holds"]);
    // Declared not-run support: the semantic explanation names
    // its record as an evidence-record reference.
    let added = run(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "reviewer",
            "--method",
            "review",
            "--result",
            "not-run",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let record_id = parse_json(&added)["id"]
        .as_str()
        .expect("support record id")
        .to_string();

    let findings_path = root.join("findings-bound.json");
    fs::write(
        &findings_path,
        json!({
            "findings": [
                {
                    "producer": "independent-review",
                    "findingId": "rev-bound",
                    "status": "open",
                    "evidenceRecordId": record_id,
                    "anchor": {"file": "src/lib.rs", "line": 9}
                },
                {
                    "producer": "independent-review",
                    "findingId": "rev-unbound",
                    "status": "open",
                    "anchor": {"file": "src/other.rs", "line": 1}
                }
            ]
        })
        .to_string(),
    )
    .expect("write bound findings");

    let output = run(
        &root,
        &[
            "dossier",
            "TASK-1",
            "--json",
            "--now",
            "1900000100",
            "--findings",
            findings_path.to_str().expect("findings path"),
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let view = parse_json(&output);
    let findings = findings_in(&view);
    let by_id = |id: &str| {
        findings
            .iter()
            .find(|finding| finding["findingId"] == json!(id))
            .unwrap_or_else(|| panic!("finding {id} projected"))
    };
    let bound = by_id("rev-bound");
    assert_eq!(bound["resolution"], json!("internal"));
    assert_eq!(bound["resolvesTo"], json!(record_id));
    let unbound = by_id("rev-unbound");
    assert_eq!(unbound["resolution"], json!("external"));
    assert!(unbound
        .get("resolvesTo")
        .is_none_or(|value| value.is_null()));

    // AC3: the resolution target lives in this same authorized
    // evidence plane, and the existing semantic explanation
    // names the same record through its evidence-record
    // references — navigation needs no new surface.
    let evidence_plane = serde_json::to_string(&view["evidence"]).expect("evidence plane");
    assert!(
        evidence_plane.contains(&record_id),
        "record missing in dossier evidence"
    );
    let semantic = run(
        &root,
        &[
            "task",
            "semantic-explain",
            "TASK-1",
            "--json",
            "--actor",
            "alice",
        ],
    );
    assert!(semantic.status.success(), "{}", stderr(&semantic));
    let semantic_dto = parse_json(&semantic);
    assert!(
        semantic_dto.to_string().contains(&record_id),
        "semantic explanation does not name the resolvable record: {semantic_dto}"
    );
}

async fn api_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn cli_and_api_share_projection_shape_without_findings() {
    let root = unique_project("parity");
    write_task(&root, "To Do", &["Criterion holds"]);

    let cli_output = run(
        &root,
        &["dossier", "TASK-1", "--json", "--now", "1900000100"],
    );
    assert!(cli_output.status.success(), "{}", stderr(&cli_output));
    let cli_view = parse_json(&cli_output);

    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_view) = api_call(app, "GET", "/api/work/tasks/TASK-1/dossier", None).await;
    assert_eq!(status, StatusCode::OK, "{api_view}");

    // Same projection shape on both surfaces: without a
    // findings document both declare the dimension unknown.
    assert_eq!(
        findings_in(&api_view),
        findings_in(&cli_view),
        "CLI/API external findings diverge"
    );
    assert_eq!(
        api_view["coverage"]["externalFindingsStatus"],
        cli_view["coverage"]["externalFindingsStatus"]
    );
    assert_eq!(
        cli_view["coverage"]["externalFindingsStatus"],
        json!("unknown")
    );
    assert!(findings_in(&cli_view).is_empty());
}
