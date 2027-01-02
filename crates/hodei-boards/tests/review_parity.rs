//! Anchored review parity tests (HDB-375): `review
//! open|verdict|show` on the CLI and the local API share one
//! derivation, one state model and the REVIEW_* codes. MCP
//! coverage lives in `tests/mcp_stdio/review.rs`.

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
use hodei_boards_core::{criterion_identity, sha256_hex, verify_package, ReviewPackage};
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
        "hodei-boards-hdb375-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Review Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Review Work.md")
}

/// Writes criteria ticked: together with verified evidence
/// per criterion that leaves the sealed package without open
/// blockers, the state the fresh-approval assertions exercise.
fn write_task(root: &Path, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [x] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Review Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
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
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env("NO_COLOR", "1")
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
    serde_json::from_str(stdout(output).trim())
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

fn add_verified_evidence(root: &Path, criterion: &str) -> Value {
    let added = run(
        root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            criterion,
            "--producer",
            "runner",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--json",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    parse_json(&added)
}

/// AC1/AC2/AC5: opening anchors task, incarnation and criteria;
/// a verdict authorizes only while current; editing a criterion
/// stales it (even with no code revision), and dictating over a
/// stale anchor fails closed. Neither command touches the task.
#[test]
fn open_verdict_show_and_stale_after_criterion_edit() {
    let root = unique_project("lifecycle");
    let task_file = write_task(
        &root,
        &["First criterion holds", "Second criterion renders"],
    );
    let record = add_verified_evidence(&root, "1");
    add_verified_evidence(&root, "2");
    let bytes_before = fs::read(&task_file).expect("task bytes");

    let opened = run(
        &root,
        &["review", "open", "TASK-1", "--actor", "alice", "--json"],
    );
    assert!(opened.status.success(), "{}", stderr(&opened));
    let outcome = parse_json(&opened);
    assert_eq!(outcome["session"]["id"], json!("rev-1"));
    assert_eq!(outcome["session"]["state"], json!("open"));
    assert_eq!(outcome["session"]["freshness"], json!("current"));
    let package = &outcome["package"];
    assert_eq!(package["taskId"], json!("TASK-1"));
    assert_eq!(
        package["anchor"]["criteria"][0]["hash"],
        json!(criterion_identity("First criterion holds"))
    );
    assert_eq!(
        package["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    assert_eq!(package["evidence"][0]["recordId"], record["id"]);
    assert_eq!(package["evidence"][0]["derivedState"], json!("verified"));
    assert!(
        verify_package(&serde_json::from_value::<ReviewPackage>(package.clone()).expect("package")),
        "sealed package verifies"
    );
    assert_eq!(fs::read(&task_file).expect("task bytes"), bytes_before);

    let duplicate = run(&root, &["review", "open", "TASK-1", "--actor", "alice"]);
    assert!(!duplicate.status.success());
    assert!(
        stderr(&duplicate).contains("REVIEW_DUPLICATE_OPEN"),
        "{}",
        stderr(&duplicate)
    );

    let verdict = run(
        &root,
        &[
            "review",
            "verdict",
            "TASK-1",
            "--actor",
            "bob",
            "--verdict",
            "approve",
            "--reason",
            "looks good",
            "--json",
        ],
    );
    assert!(verdict.status.success(), "{}", stderr(&verdict));
    let verdict_json = parse_json(&verdict);
    assert_eq!(verdict_json["id"], json!("verdict-1"));
    assert_eq!(verdict_json["authorizesClose"], json!(true));
    assert_eq!(fs::read(&task_file).expect("task bytes"), bytes_before);

    let duplicate_verdict = run(
        &root,
        &[
            "review",
            "verdict",
            "TASK-1",
            "--actor",
            "bob",
            "--verdict",
            "approve",
            "--reason",
            "again",
        ],
    );
    assert!(!duplicate_verdict.status.success());
    assert!(
        stderr(&duplicate_verdict).contains("REVIEW_DUPLICATE_VERDICT"),
        "{}",
        stderr(&duplicate_verdict)
    );

    // Editing one criterion stales the approval even though no
    // code revision is comparably known in this project.
    write_task(
        &root,
        &["First criterion changed", "Second criterion renders"],
    );
    let shown = run(&root, &["review", "show", "TASK-1", "--json"]);
    assert!(shown.status.success(), "{}", stderr(&shown));
    let show = parse_json(&shown);
    assert_eq!(show["verdicts"][0]["freshness"], json!("stale"));
    assert_eq!(show["verdicts"][0]["authorizesClose"], json!(false));
    assert!(show["verdicts"][0]["staleReasons"]
        .as_array()
        .expect("reasons")
        .iter()
        .any(|reason| reason == "criteria_changed"));

    // A fresh round opens over the new revision; moving the
    // revision again makes dictating over it fail closed.
    let reopened = run(
        &root,
        &["review", "open", "TASK-1", "--actor", "alice", "--json"],
    );
    assert!(reopened.status.success(), "{}", stderr(&reopened));
    assert_eq!(parse_json(&reopened)["session"]["id"], json!("rev-2"));
    write_task(
        &root,
        &["First criterion changed again", "Second criterion renders"],
    );
    let late = run(
        &root,
        &[
            "review",
            "verdict",
            "TASK-1",
            "--actor",
            "bob",
            "--verdict",
            "approve",
            "--reason",
            "too late",
        ],
    );
    assert!(!late.status.success());
    assert!(
        stderr(&late).contains("REVIEW_STALE_ANCHOR"),
        "{}",
        stderr(&late)
    );

    let no_actor = run(&root, &["review", "open", "TASK-1", "--actor", ""]);
    assert!(!no_actor.status.success());
    assert!(
        stderr(&no_actor).contains("REVIEW_INVALID_ACTOR"),
        "{}",
        stderr(&no_actor)
    );
    let missing = run(&root, &["review", "open", "TASK-9", "--actor", "alice"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("REVIEW_TASK_NOT_FOUND"),
        "{}",
        stderr(&missing)
    );
    let _ = fs::remove_dir_all(&root);
}

/// Key-sorted canonical serialization, built independently
/// of the production canonicalizer: what an external verifier
/// hashing sorted JSON recomputes.
fn canonical_string(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            let parts: Vec<String> = entries
                .iter()
                .map(|(key, entry)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).expect("key"),
                        canonical_string(entry)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_string)
                .collect::<Vec<String>>()
                .join(",")
        ),
        other => other.to_string(),
    }
}

/// Same document with object keys in reverse order at every
/// level (content unchanged, key order manipulated).
fn reversed_keys(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut reversed = serde_json::Map::new();
            for (key, entry) in map.iter().rev() {
                reversed.insert(key.clone(), reversed_keys(entry));
            }
            Value::Object(reversed)
        }
        Value::Array(items) => Value::Array(items.iter().map(reversed_keys).collect()),
        other => other.clone(),
    }
}

/// AC4: the sealed package exports portably as JSON and
/// Markdown; the fingerprint verifies offline and tampering is
/// detected. Exporting before any opening fails typed.
#[test]
fn export_json_and_markdown_carry_verifiable_fingerprint() {
    let root = unique_project("export");
    write_task(&root, &["First criterion holds"]);

    let early = run(
        &root,
        &["review", "show", "TASK-1", "--export", "early.json"],
    );
    assert!(!early.status.success());
    assert!(
        stderr(&early).contains("REVIEW_NO_OPEN"),
        "{}",
        stderr(&early)
    );

    let json_path = root.join("package.json");
    let opened = run(
        &root,
        &[
            "review",
            "open",
            "TASK-1",
            "--actor",
            "alice",
            "--export",
            json_path.to_str().expect("path"),
        ],
    );
    assert!(opened.status.success(), "{}", stderr(&opened));
    let exported: ReviewPackage =
        serde_json::from_str(&fs::read_to_string(&json_path).expect("export")).expect("package");
    assert!(verify_package(&exported));
    let mut tampered = exported.clone();
    tampered.criteria[0].text = "Tampered criterion".to_string();
    assert!(!verify_package(&tampered));

    // Re-exporting the same package is byte-identical.
    let json_path2 = root.join("package2.json");
    let reshown = run(
        &root,
        &[
            "review",
            "show",
            "TASK-1",
            "--export",
            json_path2.to_str().expect("path"),
            "--json",
        ],
    );
    assert!(reshown.status.success(), "{}", stderr(&reshown));
    assert_eq!(
        fs::read(&json_path).expect("first export"),
        fs::read(&json_path2).expect("second export")
    );

    // The fingerprint is canonical: an external verifier
    // hashing the key-sorted document (fingerprint cleared)
    // recomputes the same digest, and reordering the exported
    // keys (order only, not content) still verifies.
    let exported_value: Value =
        serde_json::from_str(&fs::read_to_string(&json_path).expect("export")).expect("value");
    let mut cleared = exported_value.clone();
    cleared["fingerprint"] = json!("");
    assert_eq!(
        exported.fingerprint,
        sha256_hex(canonical_string(&cleared).as_bytes())
    );
    let reparsed: ReviewPackage =
        serde_json::from_value(reversed_keys(&exported_value)).expect("reordered package");
    assert!(verify_package(&reparsed));

    let md_path = root.join("package.md");
    let shown = run(
        &root,
        &[
            "review",
            "show",
            "TASK-1",
            "--export",
            md_path.to_str().expect("path"),
            "--json",
        ],
    );
    assert!(shown.status.success(), "{}", stderr(&shown));
    let markdown = fs::read_to_string(&md_path).expect("markdown export");
    assert!(markdown.contains("# Review package TASK-1"), "{markdown}");
    assert!(
        markdown.contains(&format!("`{}`", exported.fingerprint)),
        "{markdown}"
    );
    assert!(markdown.contains("First criterion holds"), "{markdown}");

    // Manipulating a stored field breaks the sealed
    // fingerprint: loading fails closed as store unavailable.
    let store_path = root.join("backlog/.reviews/TASK-1.json");
    let mut store: Value =
        serde_json::from_str(&fs::read_to_string(&store_path).expect("store")).expect("store");
    store["sessions"][0]["package"]["criteria"][0]["text"] = json!("Tampered criterion");
    fs::write(
        &store_path,
        serde_json::to_string(&store).expect("store"),
    )
    .expect("write store");
    let tampered_show = run(&root, &["review", "show", "TASK-1", "--json"]);
    assert!(!tampered_show.status.success());
    assert!(
        stderr(&tampered_show).contains("REVIEW_STORE_UNAVAILABLE"),
        "{}",
        stderr(&tampered_show)
    );
    let _ = fs::remove_dir_all(&root);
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

/// AC3: the local API answers the same states and REVIEW_*
/// codes as the CLI for open, verdict and show.
#[tokio::test]
async fn api_review_open_verdict_show_share_codes() {
    let root = unique_project("api");
    write_task(
        &root,
        &["First criterion holds", "Second criterion renders"],
    );
    add_verified_evidence(&root, "1");
    add_verified_evidence(&root, "2");
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);

    let (status, shown) = api_call(app.clone(), "GET", "/api/tasks/TASK-1/review", None).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert!(shown["sessions"].as_array().expect("sessions").is_empty());

    let (status, opened) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/review/open",
        Some(json!({"actor": "alice"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{opened}");
    assert_eq!(opened["session"]["id"], json!("rev-1"));
    assert_eq!(
        opened["package"]["criteria"]
            .as_array()
            .expect("criteria")
            .len(),
        2
    );

    let (status, duplicate) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/review/open",
        Some(json!({"actor": "alice"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate}");
    assert!(
        duplicate["error"]
            .as_str()
            .expect("error")
            .contains("REVIEW_DUPLICATE_OPEN"),
        "{duplicate}"
    );

    let (status, verdict) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/review/verdict",
        Some(json!({"actor": "bob", "verdict": "approve", "reason": "looks good"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{verdict}");
    assert_eq!(verdict["authorizesClose"], json!(true));

    let (status, duplicate_verdict) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/review/verdict",
        Some(json!({"actor": "bob", "verdict": "approve", "reason": "again"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{duplicate_verdict}");
    assert!(
        duplicate_verdict["error"]
            .as_str()
            .expect("error")
            .contains("REVIEW_DUPLICATE_VERDICT"),
        "{duplicate_verdict}"
    );

    let (status, bad_actor) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/review/verdict",
        Some(json!({"actor": "", "verdict": "approve", "reason": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_actor}");
    assert!(
        bad_actor["error"]
            .as_str()
            .expect("error")
            .contains("REVIEW_INVALID_ACTOR"),
        "{bad_actor}"
    );

    write_task(
        &root,
        &["First criterion changed", "Second criterion renders"],
    );
    let (status, shown) = api_call(app.clone(), "GET", "/api/tasks/TASK-1/review", None).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["verdicts"][0]["freshness"], json!("stale"));
    assert_eq!(shown["verdicts"][0]["authorizesClose"], json!(false));

    let (status, _) = api_call(app, "GET", "/api/tasks/TASK-9/review", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let _ = fs::remove_dir_all(&root);
}
