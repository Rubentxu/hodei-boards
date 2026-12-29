//! HDB-29 (AG-01) local-profile integration: native claims with real
//! races and mutation fencing on disk, quarantine, diamond impact,
//! hidden dependencies, and the same eligibility query answered
//! identically by CLI, MCP stdio and the local API.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::claims::{file_revision, FileClaimStore};
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    ClaimError, ClaimToken, VerifiedPrincipal, PRINCIPAL_LOCAL, PRINCIPAL_USER,
    PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL,
};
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
        "hodei-boards-hdb29-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Claims Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, deps: &[&str], status: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let dep_lines = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = deps.iter().map(|dep| format!("  - {dep}\n")).collect();
        format!("dependencies:\n{}", items.concat())
    };
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - Title {id}.md"));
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
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

#[test]
fn cli_claim_race_renew_release_and_stale_generation() {
    let root = unique_project("race");
    let _path = write_task(&root, "TASK-1", &[], "To Do");

    // Assignee (alice in frontmatter) never substitutes the actor.
    let no_actor = run(&root, &["task", "claim", "TASK-1", "--json"]);
    assert!(!no_actor.status.success(), "{}", stderr(&no_actor));
    assert!(
        stderr(&no_actor).contains("--actor is required"),
        "{}",
        stderr(&no_actor)
    );

    let claimed = run(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    assert!(claimed.status.success(), "{}", stderr(&claimed));
    let record = parse_json(&claimed);
    assert_eq!(record["generation"], json!(1), "{record}");
    assert_eq!(record["provider"], json!("compatible-file"));
    assert_eq!(record["delegationSupported"], json!(false));

    // Competing actor contends; readiness is not free.
    let contended = run(
        &root,
        &["task", "claim", "TASK-1", "--actor", "bob", "--json"],
    );
    assert!(
        !contended.status.success(),
        "bob must not claim: {}",
        stdout(&contended)
    );
    let explained_bob = run(
        &root,
        &["task", "explain", "TASK-1", "--actor", "bob", "--json"],
    );
    let report_bob = parse_json(&explained_bob);
    assert_eq!(report_bob["isReady"], json!(true), "{report_bob}");
    assert_eq!(report_bob["eligible"], json!(false), "{report_bob}");
    assert_eq!(report_bob["claimState"], json!("held-by-other"));
    assert!(report_bob["reasons"]
        .as_array()
        .expect("reasons")
        .iter()
        .any(|reason| reason == "held-by-other"));

    let explained_alice = run(
        &root,
        &["task", "explain", "TASK-1", "--actor", "alice", "--json"],
    );
    let report_alice = parse_json(&explained_alice);
    assert_eq!(report_alice["claimState"], json!("held-by-you"));
    assert_eq!(report_alice["eligible"], json!(true));

    // Renew requires the held generation.
    let wrong_gen = run(
        &root,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "9",
            "--json",
        ],
    );
    assert!(!wrong_gen.status.success(), "{}", stdout(&wrong_gen));
    let renewed = run(
        &root,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert!(renewed.status.success(), "{}", stderr(&renewed));
    assert_eq!(parse_json(&renewed)["generation"], json!(1));

    // Release then succession: generation 2 fences token 1 forever.
    let released = run(
        &root,
        &[
            "task",
            "release",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
    );
    assert!(released.status.success(), "{}", stderr(&released));
    let bob_claim = run(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "bob", "--ttl", "3600", "--json",
        ],
    );
    assert_eq!(parse_json(&bob_claim)["generation"], json!(2));
    let stale_renew = run(
        &root,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
    );
    assert!(!stale_renew.status.success());
    assert!(
        stderr(&stale_renew).contains("stale claim generation"),
        "{}",
        stderr(&stale_renew)
    );
}

#[test]
fn stale_token_never_confirms_a_real_edit_task_mutation() {
    let root = unique_project("fencing");
    let path = write_task(&root, "TASK-1", &[], "To Do");
    let project = ProjectContext::open(&root).expect("open project");
    let store = FileClaimStore::for_project(&project);
    let principal = |subject: &str| VerifiedPrincipal {
        subject: subject.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    };
    let request = |subject: &str, now: i64| hodei_boards_core::ClaimRequest {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: principal(subject),
        lease_ttl_secs: 3_600,
        now_unix: now,
        observed_revision: file_revision(&path),
        delegation: None,
        delegator_may: false,
    };
    let first = store.claim(request("alice", 1_000)).expect("alice claim");
    let old_token: ClaimToken = first.token().expect("token");
    // Renew-then-release-succession through the real store paths.
    store
        .renew(&old_token, 3_600, 1_100)
        .expect("alice renews her own lease");
    store.release(&old_token).expect("alice releases");
    let second = store.claim(request("bob", 1_200)).expect("bob succeeds");
    assert_eq!(second.generation, 2);
    let bob_token: ClaimToken = second.token().expect("token");

    let before = fs::read_to_string(&path).expect("read before");
    let edit = |description: &str| {
        let mut input = EditTaskInput::default();
        input.description = Some(description.to_string());
        edit_task(&project, "TASK-1", input)
    };
    // Stale holder attempts a real mutation inside the confirmation
    // point: it must be refused and the file must stay byte-identical.
    let error = store
        .confirm_mutation(&old_token, 1_300, file_revision(&path).as_deref(), || {
            edit("STALE-WRITE")
        })
        .expect_err("stale generation must not confirm");
    assert!(
        matches!(
            error,
            hodei_boards_backlog::claims::ClaimStoreError::Claim(
                ClaimError::StaleGeneration { .. }
            )
        ),
        "{error:?}"
    );
    assert_eq!(fs::read_to_string(&path).expect("read after"), before);

    // The current holder confirms the same real mutation fine.
    let now_revision = file_revision(&path);
    let result = store
        .confirm_mutation(&bob_token, 1_300, now_revision.as_deref(), || {
            edit("BOB-WRITE")
        })
        .expect("current holder confirms");
    result.expect("edit task applies");
    assert!(fs::read_to_string(&path)
        .expect("read after bob")
        .contains("BOB-WRITE"));
}

#[test]
fn expired_lease_plus_indeterminate_quarantines_until_reconciled() {
    let root = unique_project("quarantine");
    write_task(&root, "TASK-1", &[], "To Do");
    let project = ProjectContext::open(&root).expect("open project");
    let store = FileClaimStore::for_project(&project);
    let principal = |subject: &str| VerifiedPrincipal {
        subject: subject.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    };
    let request = |subject: &str, now: i64| hodei_boards_core::ClaimRequest {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: principal(subject),
        lease_ttl_secs: 60,
        now_unix: now,
        observed_revision: None,
        delegation: None,
        delegator_may: false,
    };
    store.claim(request("alice", 100)).expect("alice claim");
    store
        .reconcile_unresolved("TASK-1", 1)
        .expect("one indeterminate");

    // CLI sees the quarantine.
    let explained = run(
        &root,
        &["task", "explain", "TASK-1", "--actor", "bob", "--json"],
    );
    let report = parse_json(&explained);
    assert_eq!(report["claimState"], json!("quarantined"), "{report}");
    assert_eq!(report["eligible"], json!(false));

    // Lease expired aeons ago: succession still refused.
    let error = store
        .claim(request("bob", 1_000_000))
        .expect_err("quarantine blocks succession regardless of the clock");
    assert!(matches!(
        error,
        hodei_boards_backlog::claims::ClaimStoreError::Claim(ClaimError::Quarantined { .. })
    ));

    // Explicit reconciliation frees the scope with the next generation.
    store.reconcile_unresolved("TASK-1", 0).expect("reconciled");
    let second = store
        .claim(request("bob", 1_000_000))
        .expect("bob succeeds");
    assert_eq!(second.generation, 2);
}

#[test]
fn external_writer_revision_move_is_detected_and_not_fenced() {
    let root = unique_project("external");
    let path = write_task(&root, "TASK-1", &[], "To Do");
    let claimed = run(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    assert!(claimed.status.success(), "{}", stderr(&claimed));
    let generation = parse_json(&claimed)["generation"]
        .as_u64()
        .expect("generation");

    // External writer outside the protocol edits the file directly.
    let mut content = fs::read_to_string(&path).expect("read");
    content.push_str("\nExternal edit outside the protocol.\n");
    fs::write(&path, &content).expect("external write");

    let explained = run(
        &root,
        &["task", "explain", "TASK-1", "--actor", "alice", "--json"],
    );
    let report = parse_json(&explained);
    assert_eq!(report["freshness"], json!("stale"), "{report}");
    assert_eq!(report["eligible"], json!(false), "{report}");

    // The holder's confirmation fails closed; the external bytes stay.
    let project = ProjectContext::open(&root).expect("open project");
    let store = FileClaimStore::for_project(&project);
    let token = ClaimToken::new(
        "TASK-1",
        PROVIDER_COMPATIBLE_FILE,
        &VerifiedPrincipal {
            subject: "alice".to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        },
        generation,
    );
    let marker = root.join("should-not-exist.txt");
    let error = store
        .confirm_mutation(
            &token,
            hodei_boards_backlog::claims::now_unix(),
            file_revision(&path).as_deref(),
            || fs::write(&marker, "holder").expect("marker"),
        )
        .expect_err("moved revision must fail closed");
    assert!(matches!(
        error,
        hodei_boards_backlog::claims::ClaimStoreError::Claim(ClaimError::RevisionMoved)
    ));
    assert!(!marker.exists());
}

#[test]
fn diamond_impact_deduplicates_and_pending_branch_stays_not_ready() {
    let root = unique_project("diamond");
    write_task(&root, "TASK-1", &[], "To Do");
    write_task(&root, "TASK-2", &["TASK-1"], "To Do");
    write_task(&root, "TASK-3", &["TASK-1"], "Done");
    write_task(&root, "TASK-4", &["TASK-2", "TASK-3"], "To Do");
    write_task(&root, "TASK-5", &["TASK-9"], "To Do");

    let root_report = parse_json(&run(&root, &["task", "explain", "TASK-1", "--json"]));
    assert_eq!(root_report["dependentsCount"], json!(3), "{root_report}");
    assert_eq!(
        root_report["dependents"],
        json!(["TASK-2", "TASK-3", "TASK-4"]),
        "diamond descendant listed exactly once: {root_report}"
    );

    let leaf = parse_json(&run(&root, &["task", "explain", "TASK-4", "--json"]));
    assert_eq!(leaf["isReady"], json!(false), "{leaf}");
    assert_eq!(leaf["eligible"], json!(false), "{leaf}");
    assert_eq!(
        leaf["visibleBlockingDependencies"],
        json!(["TASK-2"]),
        "{leaf}"
    );

    // Hidden/missing dependency: counted, never named in the output.
    let explained = run(&root, &["task", "explain", "TASK-5", "--json"]);
    let hidden = parse_json(&explained);
    assert_eq!(hidden["hiddenOrMissingDependencies"], json!(1), "{hidden}");
    assert_eq!(hidden["isReady"], json!(false));
    assert!(
        !stdout(&explained).contains("TASK-9"),
        "{}",
        stdout(&explained)
    );
}

// --- Minimal MCP stdio client (same handshake as mcp_stdio tests) ---

struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
        command
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .env_remove("BACKLOG_CWD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn MCP server");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
            next_id: 1,
        }
    }

    fn send(&mut self, payload: &Value) {
        let mut line = serde_json::to_string(payload).expect("serialize");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("open session");
        stdin.write_all(line.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let line = self.lines.recv().expect("server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(request_id) = message.get("id").cloned() {
                    self.send(
                        &json!({"jsonrpc": "2.0", "id": request_id, "result": {"roots": []}}),
                    );
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn initialize(&mut self) {
        let _ = self.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "hdb29-test", "version": "1"}}),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
async fn same_claim_and_eligibility_query_across_cli_mcp_and_api() {
    let root = unique_project("surfaces");
    write_task(&root, "TASK-1", &[], "To Do");

    // Claim through the CLI once; all surfaces must then agree.
    let claimed = run(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    assert!(claimed.status.success(), "{}", stderr(&claimed));
    let cli_report = parse_json(&run(
        &root,
        &["task", "explain", "TASK-1", "--actor", "alice", "--json"],
    ));

    // MCP stdio answers the same use case.
    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "task_explain_eligibility",
        "task_claim",
        "task_renew",
        "task_release",
    ] {
        assert!(
            names.contains(&expected),
            "tools/list must announce {expected}: {names:?}"
        );
    }
    let mcp_message = session.call_tool(
        "task_explain_eligibility",
        json!({"id": "TASK-1", "actor": "alice"}),
    );
    let mcp_report = mcp_message["result"]["structuredContent"].clone();
    assert!(!mcp_report.is_null(), "{mcp_message}");
    let mcp_race = session.call_tool("task_claim", json!({"id": "TASK-1", "actor": "bob"}));
    assert_eq!(mcp_race["result"]["isError"], json!(true), "{mcp_race}");
    assert_eq!(
        mcp_race["result"]["structuredContent"]["code"],
        json!("CLAIM_CONFLICT"),
        "{mcp_race}"
    );

    // Local API answers the same use case.
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_report) = api_call(
        app.clone(),
        "GET",
        "/api/tasks/TASK-1/eligibility?actor=alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{api_report}");
    let (status, conflict) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/claim",
        Some(json!({"actor": "bob", "leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    let (status, renewed) = api_call(
        app.clone(),
        "POST",
        "/api/tasks/TASK-1/renew",
        Some(json!({"actor": "alice", "generation": 1, "leaseTtlSeconds": 3600})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(renewed["generation"], json!(1));

    // The three surfaces agree on the decisive fields.
    for field in [
        "taskId",
        "isReady",
        "eligible",
        "claimState",
        "claimGeneration",
        "provider",
        "authorization",
        "delegationSupported",
        "suggestionDoesNotReserve",
    ] {
        assert_eq!(
            cli_report[field], mcp_report[field],
            "CLI vs MCP field {field}"
        );
        assert_eq!(
            cli_report[field], api_report[field],
            "CLI vs API field {field}"
        );
    }
    assert_eq!(cli_report["claimState"], json!("held-by-you"));
    assert_eq!(cli_report["provider"], json!("compatible-file"));
}

/// HDB-270: reservation (claim) and acceptance share the same
/// 2048-byte local subject limit. Overlong reservation actors are
/// refused without echoing the actor and persist no claim; a
/// 2048-byte actor reserves with the same local identity shape the
/// acceptor carries. The hosted provider keeps requiring a
/// verified account and never accepts the local actor shape.
/// Assertions use byte lengths and field names only.
#[test]
fn local_actor_length_boundary_and_hosted_provider_requirements() {
    let root = unique_project("actorlen");
    let _path = write_task(&root, "TASK-1", &[], "To Do");
    let actor_max: String = "a".repeat(2048);
    let actor_over: String = "a".repeat(2049);
    let actor_over2: String = "a".repeat(2050);
    assert_eq!(actor_max.len(), 2048);
    assert_eq!(actor_over.len(), 2049);
    assert_eq!(actor_over2.len(), 2050);

    let project = ProjectContext::open(&root).expect("open project");
    let store = FileClaimStore::for_project(&project);

    for actor in [&actor_over, &actor_over2] {
        let refused = run(
            &root,
            &[
                "task", "claim", "TASK-1", "--actor", actor, "--ttl", "3600", "--json",
            ],
        );
        assert!(!refused.status.success());
        assert!(!stderr(&refused).contains(actor.as_str()));
        assert!(!stdout(&refused).contains(actor.as_str()));
        assert!(store.current("TASK-1").expect("current").is_none());
    }

    let claimed = run(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", &actor_max, "--ttl", "3600", "--json",
        ],
    );
    assert!(claimed.status.success(), "{}", stderr(&claimed));
    let record = store
        .current("TASK-1")
        .expect("current")
        .expect("claim persisted");
    assert_eq!(record.holder_subject.as_deref(), Some(actor_max.as_str()));
    assert_eq!(record.holder_kind.as_deref(), Some(PRINCIPAL_LOCAL));
    assert_eq!(record.holder_account, None);
    assert_eq!(record.provider, PROVIDER_COMPATIBLE_FILE);

    // The locally declared shape ({subject, local, no account})
    // never validates under the hosted provider, and hosted user
    // principals still require a verified account.
    let local = VerifiedPrincipal::new(
        actor_max.clone(),
        PRINCIPAL_LOCAL,
        None,
        PROVIDER_COMPATIBLE_FILE,
    )
    .expect("local principal at the limit");
    assert!(local.validate(PROVIDER_HOSTED_SQL).is_err());
    assert!(VerifiedPrincipal::new(
        actor_max.clone(),
        PRINCIPAL_LOCAL,
        None,
        PROVIDER_HOSTED_SQL,
    )
    .is_err());
    assert!(
        VerifiedPrincipal::new("hosted-user", PRINCIPAL_USER, None, PROVIDER_HOSTED_SQL).is_err()
    );
    assert!(VerifiedPrincipal::new(
        "hosted-user",
        PRINCIPAL_USER,
        Some("acct-1".to_string()),
        PROVIDER_HOSTED_SQL,
    )
    .is_ok());
    let _ = fs::remove_dir_all(&root);
}
