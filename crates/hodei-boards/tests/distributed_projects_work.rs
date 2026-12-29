//! HDB-95 (DIST-UX1) integration: My Work in parallel over several
//! projects. Two homonym projects (same display name, same visible
//! task id) keep distinct accessible destinations; opening a detail
//! stays pinned to its authorized lane; Git publication and Boards
//! pending states are shown simultaneously and independently; a
//! selective refresh rebuilds only the affected project. The CLI
//! `work projects` output is the parity oracle for the API view.

use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards::work_experience;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::{FileProposalStore, StoredDraft};
use hodei_boards_core::{refresh_parallel_lane, ProposalBinding, WorkFilter};
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str, project_name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb95-{tag}-{}-{nanos}-{counter}",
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
        format!(
            "\"project_name\": \"{project_name}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n"
        ),
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str, assignees: &[&str]) -> PathBuf {
    let slug = id.to_lowercase();
    let assignee_block = if assignees.is_empty() {
        "assignee: []\n".to_string()
    } else {
        let lines: String = assignees
            .iter()
            .map(|assignee| format!("  - {assignee}\n"))
            .collect();
        format!("assignee:\n{lines}")
    };
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\n{assignee_block}created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 It works\n<!-- AC:END -->\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn git_init(root: &Path) {
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.invalid"],
        vec!["config", "user.name", "HDB-95 Test"],
        vec!["add", "-A"],
        vec!["commit", "-qm", "chore: seed"],
    ] {
        let output = Command::new("git")
            .args(&args)
            .current_dir(root)
            .output()
            .expect("git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Records one push attempt in the DIST-GIT3 registry of `root`.
fn write_push(root: &Path, state: &str) {
    let registry = root.join(".git/hodei-boards/git-pushes.json");
    fs::create_dir_all(registry.parent().expect("parent")).expect("registry dir");
    let document = json!({
        "version": 1,
        "pushes": [{
            "id": "push-test-1",
            "remoteName": "origin",
            "remoteLocatorDigest": "digest-test",
            "refs": [{
                "localRef": "refs/heads/main",
                "remoteRef": "refs/heads/main",
                "expectedCommit": "abc123",
                "previousRemoteCommit": "000000",
                "state": state,
                "confirmedBy": if state == "confirmed" { json!("remote-reference") } else { Value::Null },
            }],
        }],
    });
    fs::write(&registry, document.to_string()).expect("write push registry");
}

/// Preserves one Boards draft for `task_id` (DIST-SYN5 pending work).
fn write_draft(root: &Path, task_id: &str) {
    let project = ProjectContext::open(root).expect("project");
    let store = FileProposalStore::for_project(&project);
    let content = format!("candidate for {task_id}");
    let draft = StoredDraft {
        schema_version: 1,
        draft_id: FileProposalStore::draft_id("token-test", task_id, &content),
        token: "token-test".to_string(),
        binding: ProposalBinding {
            tenant: "local".to_string(),
            actor: "alice".to_string(),
            scope: "local".to_string(),
        },
        task_id: task_id.to_string(),
        proposed_content: content,
        expected_revision: "expected".to_string(),
        current_revision: None,
        reason: "preserved".to_string(),
        preserved_at_unix: 1_700_000_000,
    };
    store.save_draft(&draft).expect("save draft");
}

/// Binds one DIST-WT1 worktree manifest (session + ready tree).
fn write_worktree_manifest(root: &Path, task_id: &str, session_id: &str) {
    let common = root.join(".git");
    let path =
        hodei_boards_backlog::workspace::task_worktree_manifest_path(&common, task_id, session_id);
    fs::create_dir_all(path.parent().expect("parent")).expect("manifest dir");
    let document = json!({
        "version": 1,
        "taskId": task_id,
        "sessionId": session_id,
        "actor": "alice",
        "claimScope": format!("local/{task_id}"),
        "claimGeneration": 1,
        "primaryRoot": root.display().to_string(),
        "primaryCommonDir": common.display().to_string(),
        "entries": [{
            "source": root.display().to_string(),
            "sourceCommonDir": common.display().to_string(),
            "worktree": root.display().to_string(),
            "branch": format!("work/{task_id}"),
            "status": "ready",
        }],
    });
    fs::write(&path, document.to_string()).expect("write manifest");
}

fn run_cli(project: &Path, args: &[&str]) -> Output {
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

fn parse_stdout(output: &Output) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(text.trim())
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {text}"))
}

fn state_for(root: &Path) -> LocalApiState {
    let project = ProjectContext::open(root).expect("project");
    LocalApiState::new(project, "127.0.0.1", IpAddr::V4(Ipv4Addr::LOCALHOST))
}

async fn api_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("host", "127.0.0.1:6420")
                .header("content-type", "application/json")
                .body(payload)
                .expect("request"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// Two homonym projects: same display name, same visible task id.
fn homonym_pair() -> (PathBuf, PathBuf) {
    let root_a = unique_project("alpha", "Acme");
    let root_b = unique_project("beta", "Acme");
    write_task(&root_a, "TASK-1", "Alpha work", &["alice"]);
    write_task(&root_b, "TASK-1", "Beta work", &["alice"]);
    git_init(&root_a);
    git_init(&root_b);
    (root_a, root_b)
}

#[tokio::test]
async fn parallel_homonyms_expose_distinct_destinations_and_independent_states() {
    let (root_a, root_b) = homonym_pair();
    write_push(&root_a, "confirmed");
    write_draft(&root_a, "TASK-1");
    write_worktree_manifest(&root_a, "TASK-1", "session-alpha");

    let app = local_router(state_for(&root_a));
    let uri = format!(
        "/api/work/projects?actor=alice&project={}&project={}",
        root_a.display(),
        root_b.display()
    );
    let (status, view) = api_call(app.clone(), "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let lanes = view["lanes"].as_array().expect("lanes");
    assert_eq!(lanes.len(), 2, "{view}");

    // Homonyms: same name, distinct spoken destinations and keys.
    assert_eq!(lanes[0]["displayName"], json!("Acme"));
    assert_eq!(lanes[1]["displayName"], json!("Acme"));
    assert_eq!(lanes[0]["isHomonym"], json!(true));
    assert_eq!(lanes[1]["isHomonym"], json!(true));
    assert_ne!(lanes[0]["accessibleLabel"], lanes[1]["accessibleLabel"]);
    assert_ne!(lanes[0]["laneId"], lanes[1]["laneId"]);
    let task_a = &lanes[0]["tasks"][0];
    let task_b = &lanes[1]["tasks"][0];
    assert_eq!(task_a["taskId"], json!("TASK-1"));
    assert_eq!(task_b["taskId"], json!("TASK-1"));
    assert_eq!(task_a["title"], json!("Alpha work"));
    assert_eq!(task_b["title"], json!("Beta work"));
    assert_ne!(task_a["stableKey"], task_b["stableKey"]);
    assert_ne!(task_a["accessibleLabel"], task_b["accessibleLabel"]);
    // Homonym deep links carry the lane discriminator: the naive
    // boards://local/Acme/TASK-1 would collide between both lanes.
    assert_ne!(task_a["deepLink"], task_b["deepLink"]);
    let link_a = task_a["deepLink"].as_str().expect("deep link a");
    let link_b = task_b["deepLink"].as_str().expect("deep link b");
    let lane_a_token = lanes[0]["laneId"].as_str().expect("lane a token");
    let lane_b_token = lanes[1]["laneId"].as_str().expect("lane b token");
    assert!(
        link_a.contains(&format!("/{lane_a_token}/TASK-1")),
        "link A lacks its lane segment: {link_a}"
    );
    assert!(
        link_b.contains(&format!("/{lane_b_token}/TASK-1")),
        "link B lacks its lane segment: {link_b}"
    );
    // And the generated links still parse as deep links.
    for link in [link_a, link_b] {
        let parsed = hodei_boards_core::DeepLink::parse(link).expect("generated link parses");
        assert_eq!(parsed.format(), *link);
    }

    // Git published and Boards pending at the same time (lane A);
    // neither recorded nor pending in lane B.
    assert_eq!(lanes[0]["git"]["state"], json!("confirmed"));
    assert_eq!(
        lanes[0]["git"]["refs"][0]["remoteRef"],
        json!("refs/heads/main")
    );
    assert_eq!(lanes[0]["git"]["refs"][0]["state"], json!("confirmed"));
    assert_eq!(lanes[0]["boards"]["state"], json!("pending"));
    assert_eq!(lanes[0]["boards"]["pendingItems"], json!(1));
    assert_eq!(lanes[1]["git"]["state"], json!("not-recorded"));
    assert_eq!(lanes[1]["boards"]["state"], json!("synced"));

    // Session and worktree travel with the task of lane A.
    assert_eq!(task_a["session"], json!("session-alpha"));
    let worktree = task_a["worktree"].as_str().expect("worktree label");
    assert!(worktree.contains("work/TASK-1"), "{worktree}");
    assert!(worktree.contains("(ready)"), "{worktree}");

    // Pinned detail: each key opens its own homonym, never the other.
    let key_a = task_a["stableKey"].as_str().expect("key a");
    let key_b = task_b["stableKey"].as_str().expect("key b");
    let detail_uri = |key: &str| {
        format!(
            "/api/work/projects/detail?actor=alice&key={key}&project={}&project={}",
            root_a.display(),
            root_b.display()
        )
    };
    let (status, detail) = api_call(app.clone(), "GET", &detail_uri(key_b), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["title"], json!("Beta work"));
    assert_eq!(detail["stableKey"], json!(key_b));
    let (status, detail) = api_call(app.clone(), "GET", &detail_uri(key_a), None).await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["title"], json!("Alpha work"));
    // The Beta key against only the Alpha roots: uniform absence.
    let lonely_uri = format!(
        "/api/work/projects/detail?actor=alice&key={key_b}&project={}",
        root_a.display()
    );
    let (status, detail) = api_call(app.clone(), "GET", &lonely_uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{detail}");
    assert_eq!(detail["error"], json!("task not found"));

    // CLI parity: the same roots through `work projects --json`.
    let output = run_cli(
        &root_a,
        &[
            "work",
            "projects",
            "--actor",
            "alice",
            "--source",
            root_a.to_str().expect("root a"),
            "--source",
            root_b.to_str().expect("root b"),
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli_view = parse_stdout(&output);
    assert_eq!(
        cli_view["lanes"], view["lanes"],
        "CLI and API lanes must coincide"
    );

    // Plain CLI shows both delivery states side by side.
    let output = run_cli(
        &root_a,
        &[
            "work",
            "projects",
            "--actor",
            "alice",
            "--source",
            root_a.to_str().expect("root a"),
            "--source",
            root_b.to_str().expect("root b"),
        ],
    );
    assert!(output.status.success());
    let plain = String::from_utf8_lossy(&output.stdout);
    assert!(plain.contains("git: confirmed"), "{plain}");
    assert!(plain.contains("boards: pending"), "{plain}");
    assert!(plain.contains("session: session-alpha"), "{plain}");
    assert!(plain.contains("homonym name"), "{plain}");

    // CLI pinned open agrees with the API detail.
    let output = run_cli(
        &root_a,
        &[
            "work",
            "projects",
            "open",
            key_b,
            "--actor",
            "alice",
            "--source",
            root_a.to_str().expect("root a"),
            "--source",
            root_b.to_str().expect("root b"),
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let opened = parse_stdout(&output);
    assert_eq!(opened["title"], json!("Beta work"));
    assert_eq!(opened["stableKey"], json!(key_b));
}

#[tokio::test]
async fn parallel_refresh_rebuilds_only_the_affected_project() {
    let (root_a, root_b) = homonym_pair();
    let app = local_router(state_for(&root_a));
    let uri = format!(
        "/api/work/projects?actor=alice&project={}&project={}",
        root_a.display(),
        root_b.display()
    );
    let (status, view) = api_call(app.clone(), "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let lane_a_id = view["lanes"][0]["laneId"]
        .as_str()
        .expect("lane a")
        .to_string();
    let lane_b_before = view["lanes"][1].clone();

    // The project moves under the view: Alpha's task is retitled.
    let task_path = root_a.join("backlog/tasks/task-1 - Alpha work.md");
    let revised = fs::read_to_string(&task_path)
        .expect("read task")
        .replace("title: Alpha work", "title: Alpha work revised");
    fs::write(&task_path, revised).expect("rewrite task");

    let (status, lane) = api_call(
        app.clone(),
        "POST",
        "/api/work/projects/refresh",
        Some(json!({
            "actor": "alice",
            "project": root_a.display().to_string(),
            "laneId": lane_a_id,
            "projects": [root_a.display().to_string(), root_b.display().to_string()],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{lane}");
    assert_eq!(lane["laneId"], json!(lane_a_id));
    assert_eq!(lane["tasks"][0]["title"], json!("Alpha work revised"));
    // The refreshed lane keeps its homonym flag (whole-view property).
    assert_eq!(lane["isHomonym"], json!(true), "{lane}");

    // Core-level selective replacement keeps the other lane intact.
    let roots = vec![root_a.clone(), root_b.clone()];
    let mut current = work_experience::parallel_work_local(&roots, "alice", &WorkFilter::default())
        .expect("parallel view");
    let untouched_b = current.lanes[1].clone();
    assert_eq!(untouched_b, {
        let value = serde_json::to_value(&untouched_b).expect("lane json");
        serde_json::from_value(value).expect("lane round-trip")
    });
    let refreshed = work_experience::refresh_parallel_lane_local(
        &root_a,
        &lane_a_id,
        "alice",
        &WorkFilter::default(),
        &roots,
    )
    .expect("refreshed lane");
    assert!(refreshed.is_homonym, "sibling-aware refresh keeps the flag");
    assert_eq!(refresh_parallel_lane(&mut current, refreshed), 1);
    assert!(current.lanes[0].is_homonym);
    assert_eq!(
        current.lanes[1], untouched_b,
        "lane B must survive lane A refresh"
    );
    assert_eq!(
        serde_json::to_value(&current.lanes[1]).expect("lane b json"),
        serde_json::to_value(&lane_b_before).expect("lane b before json"),
        "lane B serialized form must be unchanged by the refresh"
    );
}

#[tokio::test]
async fn parallel_projects_requires_actor_and_rejects_malformed_key() {
    let (root_a, root_b) = homonym_pair();
    let app = local_router(state_for(&root_a));
    let uri = format!(
        "/api/work/projects?project={}&project={}",
        root_a.display(),
        root_b.display()
    );
    let (status, body) = api_call(app.clone(), "GET", &uri, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let uri = format!(
        "/api/work/projects/detail?actor=alice&key=not-a-key&project={}",
        root_a.display()
    );
    let (status, body) = api_call(app.clone(), "GET", &uri, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body["error"].as_str().expect("error message");
    assert!(message.contains("malformed"), "{message}");

    // An unreadable root is a typed failure, not a silent drop.
    let missing = root_a.join("no-such-project");
    let uri = format!(
        "/api/work/projects?actor=alice&project={}&project={}",
        root_a.display(),
        missing.display()
    );
    let (status, body) = api_call(app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
}

fn pct_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The reviewer counterexample (HDB-95 re-review): opening Beta's
/// lane-pinned link from inside Alpha must never silently open
/// Alpha's homonym task. It opens Beta when both roots are in
/// context, answers uniform NotFound otherwise, and legacy
/// lane-less links keep opening as before in a single project.
#[tokio::test]
async fn lane_pinned_deep_link_never_opens_the_wrong_homonym() {
    let (root_a, root_b) = homonym_pair();
    let roots = vec![root_a.clone(), root_b.clone()];
    let view = work_experience::parallel_work_local(&roots, "alice", &WorkFilter::default())
        .expect("parallel view");
    let link_a = &view.lanes[0].tasks[0].deep_link;
    let link_b = &view.lanes[1].tasks[0].deep_link;
    assert_ne!(
        link_a, link_b,
        "homonym links must differ: {link_a} vs {link_b}"
    );
    let (root_a_str, root_b_str) = (
        root_a.to_str().expect("root a"),
        root_b.to_str().expect("root b"),
    );

    // Counterexample: Beta's link opened from Alpha, single-root
    // context => failure, and neither title leaks onto stdout.
    let output = run_cli(&root_a, &["work", "open", link_b, "--actor", "alice"]);
    assert!(
        !output.status.success(),
        "beta link from alpha must not open: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stderr.contains("task not found"), "{stderr}");
    assert!(
        !stdout.contains("Alpha work"),
        "silent homonym jump: {stdout}"
    );
    assert!(!stdout.contains("Beta work"), "{stdout}");

    // With both roots in context the same link opens Beta, pinned.
    let output = run_cli(
        &root_a,
        &[
            "work", "open", link_b, "--actor", "alice", "--source", root_a_str, "--source",
            root_b_str, "--json",
        ],
    );
    assert!(
        output.status.success(),
        "beta link with both roots: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let opened = parse_stdout(&output);
    assert_eq!(opened["item"]["title"], json!("Beta work"));
    assert_eq!(opened["item"]["deepLink"], json!(link_b));
    assert_eq!(opened["link"]["lane"], json!(view.lanes[1].lane_id));

    // Alpha's own lane link opens Alpha from Alpha.
    let output = run_cli(
        &root_a,
        &["work", "open", link_a, "--actor", "alice", "--json"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(parse_stdout(&output)["item"]["title"], json!("Alpha work"));

    // Legacy lane-less link keeps opening as before (single project).
    let legacy = "boards://local/Acme/TASK-1";
    let output = run_cli(
        &root_a,
        &["work", "open", legacy, "--actor", "alice", "--json"],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(parse_stdout(&output)["item"]["title"], json!("Alpha work"));

    // …but with both homonym roots in context it is ambiguous and
    // refuses instead of guessing a destination.
    let output = run_cli(
        &root_a,
        &[
            "work", "open", legacy, "--actor", "alice", "--source", root_a_str, "--source",
            root_b_str,
        ],
    );
    assert!(
        !output.status.success(),
        "ambiguous legacy link must refuse"
    );

    // API: the same pin holds on /api/work/open.
    let app = local_router(state_for(&root_a));
    let uri = format!("/api/work/open?actor=alice&link={}", pct_encode(link_b));
    let (status, body) = api_call(app.clone(), "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], json!("task not found"));

    let uri = format!(
        "/api/work/open?actor=alice&link={}&project={}&project={}",
        pct_encode(link_b),
        root_a.display(),
        root_b.display()
    );
    let (status, body) = api_call(app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["item"]["title"], json!("Beta work"));
    assert_eq!(body["item"]["deepLink"], json!(link_b));
}

#[test]
fn navigation_return_state_preserves_filter_selection_and_safe_links() {
    use hodei_boards::work_experience::{
        build_return_href, sanitize_return_route, workspace_nav_links, NavigationReturnState,
    };

    assert_eq!(sanitize_return_route(None), "/board");
    assert_eq!(sanitize_return_route(Some("/tasks?tab=1")), "/tasks");
    assert_eq!(
        sanitize_return_route(Some("https://evil.example/board")),
        "/board"
    );
    assert_eq!(sanitize_return_route(Some("//evil.example")), "/board");
    assert_eq!(sanitize_return_route(Some("/unknown")), "/board");

    let state = NavigationReturnState {
        return_to: "/board".to_string(),
        filter: WorkFilter {
            statuses: vec!["To Do".to_string()],
            text: Some("beta".to_string()),
            label: Some("ux".to_string()),
            ..WorkFilter::default()
        },
        selected_task: Some("TASK-2".to_string()),
        stable_key: Some("local/git/Acme/lane-b/TASK-2".to_string()),
        focus: Some("TASK-2".to_string()),
        scope: None,
    };

    let href = build_return_href(&state);
    assert!(href.starts_with("/board?"), "{href}");
    assert!(href.contains("task=TASK-2"), "{href}");
    assert!(
        href.contains("key=local%2Fgit%2FAcme%2Flane-b%2FTASK-2"),
        "{href}"
    );
    assert!(href.contains("focus=TASK-2"), "{href}");
    assert!(href.contains("status=To%20Do"), "{href}");
    assert!(href.contains("text=beta"), "{href}");
    assert!(href.contains("label=ux"), "{href}");

    let links = workspace_nav_links(&state);
    let ids: Vec<&str> = links.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "board",
            "my-work",
            "docs",
            "decisions",
            "milestones",
            "trash",
            "projects"
        ]
    );
    assert_eq!(links[0].href, href);
    assert_eq!(links[2].href, "/documentation");
    assert_eq!(links[3].href, "/decisions");
    assert_eq!(links[4].href, "/milestones");
    assert_eq!(links[5].href, "/archived");
}
