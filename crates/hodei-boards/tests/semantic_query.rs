//! HDB-37 (SEM-01) integration: one bounded semantic explanation
//! composed from eligibility (AG-01) and criterion evidence
//! (AG-03), answered identically by CLI, MCP stdio and the local
//! API; explicit partiality under budget exhaustion and provider
//! failure; support withdrawal at the owning authority; and the
//! hosted gate (visibility, hidden dependencies counted unnamed,
//! claim dimension unknown without a composed service).

use std::collections::{BTreeMap, BTreeSet};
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
        "hodei-boards-hdb37-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Semantic Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, deps: &[&str], criteria: &[&str], status: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let dep_lines = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = deps.iter().map(|dep| format!("  - {dep}\n")).collect();
        format!("dependencies:\n{}", items.concat())
    };
    let crit: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let ac = if criteria.is_empty() {
        String::new()
    } else {
        format!(
            "\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
            crit.join("\n")
        )
    };
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nBody {id}.\n{ac}"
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

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    parse_json(&output)
}

fn semantic_cli(root: &Path, task: &str, extra: &[&str]) -> Value {
    let mut args = vec!["task", "semantic-explain", task, "--json"];
    args.extend(extra.iter().copied());
    run_json(root, &args)
}

fn tree_hashes(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).expect("read dir") {
            let entry = entry.expect("entry");
            let path = entry.path();
            if path.is_dir() {
                walk(&path, base, out);
            } else if path.is_file() {
                let bytes = fs::read(&path).expect("read file");
                out.insert(
                    path.strip_prefix(base)
                        .expect("under root")
                        .to_string_lossy()
                        .into_owned(),
                    hodei_boards_core::sha256_hex(&bytes),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn criterion_by_hash<'a>(groups: &'a [Value], hash: &str) -> &'a Value {
    groups
        .iter()
        .find(|group| group["criterionHash"] == json!(hash))
        .unwrap_or_else(|| panic!("criterion {hash} in {groups:?}"))
}

// --- Minimal MCP stdio client (same handshake as claims tests) ---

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
            json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "hdb37-test", "version": "1"}}),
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
async fn same_semantic_dto_across_cli_mcp_and_api_without_writing() {
    let root = unique_project("surfaces");
    write_task(&root, "TASK-2", &[], &["Dependency criterion"], "To Do");
    write_task(
        &root,
        "TASK-1",
        &["TASK-2", "TASK-9-secret"],
        &["First criterion holds", "Second criterion renders fast"],
        "To Do",
    );
    fs::write(root.join("artifact-a.txt"), "a").expect("artifact a");
    fs::write(root.join("artifact-b.txt"), "b").expect("artifact b");
    let support1 = run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "hdb37",
            "--method",
            "run:true",
            "--run",
            "true",
            "--artifact",
            "artifact-a.txt",
            "--json",
        ],
    );
    let support1_id = support1["id"].as_str().expect("support1 id").to_string();
    let _support2 = run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "hdb37",
            "--method",
            "run:true",
            "--run",
            "true",
            "--artifact",
            "artifact-b.txt",
            "--json",
        ],
    );
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "claim",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "alice",
            "--method",
            "review",
            "--support",
            &support1_id,
            "--json",
        ],
    );
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "evaluate",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "bob",
            "--method",
            "scope",
            "--verdict",
            "relevant",
            "--support",
            &support1_id,
            "--json",
        ],
    );
    let claimed = run_json(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    let generation = claimed["generation"].clone();
    let lease = claimed["leaseExpiresAtUnix"].clone();

    let before = tree_hashes(&root);
    let cli_dto = semantic_cli(&root, "TASK-1", &["--actor", "bob"]);

    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(
        names.contains(&"task_semantic_explain"),
        "tools/list must announce task_semantic_explain: {names:?}"
    );
    let mcp = session.call_tool(
        "task_semantic_explain",
        json!({"id": "TASK-1", "actor": "bob"}),
    );
    let mcp_dto = mcp["result"]["structuredContent"].clone();
    drop(session);

    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_dto) = api_call(
        app,
        "GET",
        "/api/tasks/TASK-1/semantic-explanation?actor=bob",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{api_dto}");
    assert_eq!(mcp_dto, cli_dto, "MCP diverges from CLI\n{cli_dto}");
    assert_eq!(api_dto, cli_dto, "API diverges from CLI\n{cli_dto}");

    // AC1/AC5: querying wrote nothing on disk.
    assert_eq!(
        tree_hashes(&root),
        before,
        "semantic query mutated the tree"
    );

    let dto = &cli_dto;
    assert_eq!(dto["schemaVersion"], json!(1));
    assert_eq!(dto["globalAtomicSnapshot"], json!(false));
    assert_eq!(dto["mutatesWork"], json!(false));
    assert_eq!(dto["suggestionDoesNotReserve"], json!(true));
    assert!(dto["taskRevision"].as_str().is_some_and(|r| !r.is_empty()));

    let rendered = serde_json::to_string(dto).expect("render");
    assert!(
        !rendered.contains("TASK-9-secret"),
        "hidden leaked: {rendered}"
    );
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    // Eligibility: blocked + hidden counted + held by other.
    let eligibility = &dto["eligibility"];
    assert_eq!(eligibility["verdict"], json!("not-eligible"));
    assert_eq!(eligibility["isReady"], json!(false));
    assert_eq!(eligibility["claimState"], json!("held-by-other"));
    assert_eq!(eligibility["hiddenOrMissingDependencies"], json!(1));
    assert_eq!(
        eligibility["visibleBlockingDependencies"],
        json!(["TASK-2"])
    );
    let causes = eligibility["causes"].as_array().expect("causes");
    for item in causes {
        assert!(
            item["nextCheck"]
                .as_str()
                .is_some_and(|next| !next.is_empty()),
            "cause without concrete next check: {item}"
        );
        assert!(!item["reference"]["id"]
            .as_str()
            .unwrap_or_default()
            .is_empty());
    }
    let blocked = causes
        .iter()
        .find(|item| item["code"] == "blocked-by-dependencies")
        .expect("blocked cause");
    assert!(
        blocked["nextCheck"]
            .as_str()
            .expect("next")
            .contains("TASK-2"),
        "{blocked}"
    );
    let hidden = causes
        .iter()
        .find(|item| item["code"] == "hidden-or-missing-dependencies")
        .expect("hidden cause");
    assert_eq!(
        hidden["reference"]["kind"],
        json!("hidden-dependency-count")
    );
    assert_eq!(hidden["reference"]["id"], json!("1"));
    let held = causes
        .iter()
        .find(|item| item["code"] == "held-by-other")
        .expect("held cause");
    let held_next = held["nextCheck"].as_str().expect("held next");
    assert!(held_next.contains(&generation.to_string()), "{held_next}");
    assert!(held_next.contains(&lease.to_string()), "{held_next}");

    // Evidence: criterion 1 missing (complete section), 2 verified.
    assert_eq!(dto["evidence"]["section"]["status"], json!("complete"));
    let criteria = dto["evidence"]["criteria"].as_array().expect("criteria");
    assert_eq!(criteria.len(), 2);
    let missing = &criteria[0];
    assert_eq!(missing["status"], json!("missing"));
    assert_eq!(missing["fulfilledByVerifiedSupport"], json!(false));
    let missing_cause = &missing["causes"][0];
    assert_eq!(missing_cause["code"], json!("evidence-missing"));
    assert_eq!(missing_cause["reference"]["id"], missing["criterionHash"]);
    assert!(missing_cause["nextCheck"]
        .as_str()
        .expect("next")
        .contains(missing["criterionHash"].as_str().expect("hash")));
    let fulfilled = &criteria[1];
    assert_eq!(fulfilled["status"], json!("verified"));
    assert_eq!(fulfilled["fulfilledByVerifiedSupport"], json!(true));

    // AC2: same pair, two relation types, never merged.
    let relations = dto["graph"]["relations"].as_array().expect("relations");
    let pair: BTreeSet<(String, String)> = relations
        .iter()
        .filter(|r| r["fromNode"] == "task:TASK-1" && r["toNode"] == "task:TASK-2")
        .map(|r| {
            (
                r["relationType"].as_str().expect("type").to_string(),
                r["knowledgeClass"].as_str().expect("knowledge").to_string(),
            )
        })
        .collect();
    assert!(
        pair.contains(&("task-dependency".to_string(), "declared".to_string())),
        "{pair:?}"
    );
    assert!(
        pair.contains(&("eligibility-blocking".to_string(), "derived".to_string())),
        "{pair:?}"
    );
    for relation in relations {
        assert!(
            !relation["source"].as_str().unwrap_or_default().is_empty(),
            "{relation}"
        );
        assert!(
            relation["revision"].as_str().is_some_and(|r| !r.is_empty()),
            "relation without revision: {relation}"
        );
        assert!(relation["supports"].is_array(), "{relation}");
    }
    let to_support: BTreeSet<&str> = relations
        .iter()
        .filter(|r| r["toNode"] == json!(format!("evidence:{support1_id}")))
        .filter_map(|r| r["relationType"].as_str())
        .collect();
    assert!(
        to_support.contains("evidence-claim-references-support"),
        "{to_support:?}"
    );
    assert!(
        to_support.contains("evidence-evaluation-references-support"),
        "{to_support:?}"
    );
    let support_relation = relations
        .iter()
        .find(|r| {
            r["relationType"] == "evidence-support-for-criterion"
                && r["fromNode"] == json!(format!("evidence:{support1_id}"))
        })
        .expect("support relation");
    assert!(
        support_relation["supports"]
            .as_array()
            .expect("supports")
            .iter()
            .any(|locator| locator == "artifact-a.txt"),
        "{support_relation}"
    );
}

#[test]
fn budget_exhaustion_is_explicit_partiality_never_absent() {
    let root = unique_project("budgets");
    write_task(&root, "TASK-3", &[], &["Third"], "To Do");
    write_task(&root, "TASK-2", &["TASK-3"], &["Second"], "To Do");
    write_task(
        &root,
        "TASK-1",
        &["TASK-2"],
        &["Alpha criterion", "Beta criterion"],
        "To Do",
    );

    // Depth 0: no declared dependency edge, explicit truncation.
    let depth0 = semantic_cli(&root, "TASK-1", &["--max-depth", "0"]);
    assert_eq!(depth0["partial"], json!(true));
    assert_eq!(depth0["graph"]["truncatedDepth"], json!(true));
    assert_eq!(depth0["graph"]["section"]["status"], json!("partial"));
    let depth_cause = depth0["graph"]["causes"]
        .as_array()
        .expect("graph causes")
        .iter()
        .find(|item| item["code"] == "depth-budget-exhausted")
        .expect("depth cause")
        .clone();
    assert!(
        depth_cause["nextCheck"]
            .as_str()
            .expect("next")
            .contains("TASK-1"),
        "{depth_cause}"
    );
    assert!(
        !depth0["graph"]["relations"]
            .as_array()
            .expect("relations")
            .iter()
            .any(|r| r["relationType"] == "task-dependency"),
        "depth 0 must not emit declared edges"
    );

    // Nodes 1 at depth 2: the focus is visited, its dependency is not.
    let nodes1 = semantic_cli(&root, "TASK-1", &["--max-depth", "2", "--max-nodes", "1"]);
    assert_eq!(nodes1["graph"]["truncatedNodes"], json!(true));
    assert_eq!(nodes1["graph"]["nodes"], json!(["TASK-1"]));
    assert_eq!(nodes1["graph"]["visitedTaskNodes"], json!(1));
    assert!(nodes1["graph"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .any(|item| item["code"] == "node-budget-exhausted"));

    // Time 0: exhausted before any expansion.
    let time0 = semantic_cli(&root, "TASK-1", &["--max-time-ms", "0"]);
    assert_eq!(time0["graph"]["truncatedTime"], json!(true));
    assert!(time0["graph"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .any(|item| item["code"] == "time-budget-exhausted"));

    // Pagination: page 1 of 2, then page 2 via the advertised offset.
    let page1 = semantic_cli(&root, "TASK-1", &["--page-size", "1"]);
    assert_eq!(page1["partial"], json!(true));
    assert_eq!(page1["evidence"]["pagination"]["hasMore"], json!(true));
    assert_eq!(page1["evidence"]["pagination"]["nextOffset"], json!(1));
    assert_eq!(page1["evidence"]["pagination"]["totalCriteria"], json!(2));
    let first_hash = page1["evidence"]["criteria"][0]["criterionHash"].clone();
    let page2 = semantic_cli(&root, "TASK-1", &["--page-size", "1", "--page-offset", "1"]);
    assert_eq!(page2["evidence"]["pagination"]["hasMore"], json!(false));
    assert_ne!(
        page2["evidence"]["criteria"][0]["criterionHash"], first_hash,
        "second page must carry the other criterion"
    );

    // Requested values above the hard cap are clamped and reported.
    let clamped = semantic_cli(&root, "TASK-1", &["--max-depth", "99"]);
    assert_eq!(clamped["budget"]["maxDepth"], json!(5));
    assert!(clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "maxDepth"));

    // maxNodes follows the same rule symmetrically: over the cap it
    // is clamped to 200 and reported; at or under the cap (and when
    // absent, falling back to the default) it is not reported.
    let nodes_clamped = semantic_cli(&root, "TASK-1", &["--max-nodes", "9999"]);
    assert_eq!(nodes_clamped["budget"]["maxNodes"], json!(200));
    assert!(nodes_clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "maxNodes"));
    for extra in [
        vec!["--max-nodes", "10"],
        vec!["--max-nodes", "200"],
        vec![],
    ] {
        let unclamped = semantic_cli(&root, "TASK-1", &extra);
        assert!(
            !unclamped["budget"]["clamped"]
                .as_array()
                .expect("clamped")
                .iter()
                .any(|name| name == "maxNodes"),
            "maxNodes must not be reported clamped for {extra:?}: {}",
            unclamped["budget"]["clamped"]
        );
    }
    assert_eq!(
        semantic_cli(&root, "TASK-1", &["--max-nodes", "10"])["budget"]["maxNodes"],
        json!(10)
    );

    // The remaining budget fields report clamps the same way.
    let time_clamped = semantic_cli(&root, "TASK-1", &["--max-time-ms", "99999"]);
    assert_eq!(time_clamped["budget"]["maxTimeMs"], json!(5_000));
    assert!(time_clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "maxTimeMs"));
    let page_clamped = semantic_cli(&root, "TASK-1", &["--page-size", "999"]);
    assert_eq!(page_clamped["budget"]["pageSize"], json!(50));
    assert!(page_clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "pageSize"));
}

#[test]
fn withdrawing_supports_at_origin_changes_applicability_without_rewriting_history() {
    let root = unique_project("withdraw");
    write_task(
        &root,
        "TASK-1",
        &[],
        &["Alpha criterion", "Beta criterion"],
        "To Do",
    );
    fs::write(root.join("artifact-a.txt"), "a").expect("artifact a");
    fs::write(root.join("artifact-b.txt"), "b").expect("artifact b");
    let support1 = run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "hdb37",
            "--method",
            "run:true",
            "--run",
            "true",
            "--artifact",
            "artifact-a.txt",
            "--json",
        ],
    );
    let support1_id = support1["id"].as_str().expect("support1").to_string();
    let hash = support1["criterionHash"]
        .as_str()
        .expect("hash")
        .to_string();
    let support2 = run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "hdb37",
            "--method",
            "run:true",
            "--run",
            "true",
            "--artifact",
            "artifact-b.txt",
            "--json",
        ],
    );
    let support2_id = support2["id"].as_str().expect("support2").to_string();
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "2",
            "--accept-by",
            "carol",
            "--target-status",
            "Done",
            "--support",
            &support1_id,
            "--json",
        ],
    );

    let semantic_group = |dto: &Value| -> Value {
        criterion_by_hash(
            dto["evidence"]["criteria"].as_array().expect("criteria"),
            &hash,
        )
        .clone()
    };
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let group = semantic_group(&dto);
    assert_eq!(group["status"], json!("verified"));
    assert_eq!(
        group["acceptances"].as_array().expect("acceptances").len(),
        1
    );

    // The owning authority of artifact-a withdraws it (file removed
    // at its origin). The other support still fulfills; the answer
    // names the withdrawn support and keeps the fulfilled one.
    fs::remove_file(root.join("artifact-a.txt")).expect("withdraw a");
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let group = semantic_group(&dto);
    assert_eq!(group["status"], json!("verified"), "{group}");
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let states: BTreeMap<String, Value> = group["supports"]
        .as_array()
        .expect("supports")
        .iter()
        .map(|s| {
            (
                s["recordId"].as_str().expect("id").to_string(),
                s["derivedState"].clone(),
            )
        })
        .collect();
    assert_eq!(states.get(&support1_id), Some(&json!("not-available")));
    assert_eq!(states.get(&support2_id), Some(&json!("verified")));
    let withdrawn_cause = group["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .find(|item| item["code"] == "support-artifact-unavailable")
        .expect("withdrawn cause")
        .clone();
    assert_eq!(withdrawn_cause["reference"]["id"], json!(support1_id));
    assert!(
        withdrawn_cause["nextCheck"]
            .as_str()
            .expect("next")
            .contains("artifact-a.txt"),
        "{withdrawn_cause}"
    );

    // Withdrawing the last support changes applicability to
    // not-available, without deleting any stored record.
    fs::remove_file(root.join("artifact-b.txt")).expect("withdraw b");
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let group = semantic_group(&dto);
    assert_eq!(group["status"], json!("not-available"), "{group}");
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(group["supports"].as_array().expect("supports").len(), 2);
    assert_eq!(
        group["acceptances"].as_array().expect("acceptances").len(),
        1
    );
    let raw = run_json(&root, &["task", "evidence", "list", "TASK-1", "--json"]);
    let raw_group = criterion_by_hash(raw["criteria"].as_array().expect("criteria"), &hash);
    assert_eq!(raw_group["supports"].as_array().expect("supports").len(), 2);

    // Editing the criterion text moves that history to stale; it is
    // never reassigned to the new incarnation.
    write_task(
        &root,
        "TASK-1",
        &[],
        &["Alpha criterion", "Beta criterium"],
        "To Do",
    );
    let dto = semantic_cli(&root, "TASK-1", &[]);
    let historical = criterion_by_hash(
        dto["evidence"]["historical"]
            .as_array()
            .expect("historical"),
        &hash,
    )
    .clone();
    assert_eq!(historical["status"], json!("stale"));
    assert_eq!(
        historical["supports"].as_array().expect("supports").len(),
        2
    );
    assert_eq!(
        historical["acceptances"].as_array().expect("acceptances")[0]["confirmation"],
        json!("historical")
    );
    let current_hashes: Vec<Value> = dto["evidence"]["criteria"]
        .as_array()
        .expect("criteria")
        .iter()
        .map(|group| group["criterionHash"].clone())
        .collect();
    assert!(!current_hashes.contains(&json!(hash)));
}

#[test]
fn corrupt_stores_answer_unknown_sections_without_server_paths() {
    let root = unique_project("corrupt");
    write_task(&root, "TASK-1", &[], &["Only criterion"], "To Do");
    run_json(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "alice",
            "--method",
            "manual",
            "--result",
            "pass",
            "--json",
        ],
    );
    run_json(
        &root,
        &["task", "claim", "TASK-1", "--actor", "alice", "--json"],
    );
    let evidence_file = root.join("backlog/.evidence/TASK-1.json");
    let evidence_good = fs::read_to_string(&evidence_file).expect("evidence file");
    let locks_dir = root.join("backlog/.locks");
    let claim_files: Vec<PathBuf> = fs::read_dir(&locks_dir)
        .expect("locks dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert!(!claim_files.is_empty(), "claim record must exist");
    let claim_good: Vec<String> = claim_files
        .iter()
        .map(|path| fs::read_to_string(path).expect("claim file"))
        .collect();

    // Simulated provider failure (labelled fixture): the evidence
    // store is unreadable, so the section is unknown — the DTO must
    // not present that as "no evidence".
    fs::write(&evidence_file, "{ corrupt").expect("corrupt evidence");
    let dto = semantic_cli(&root, "TASK-1", &[]);
    assert_eq!(dto["evidence"]["section"]["status"], json!("unknown"));
    assert_eq!(
        dto["evidence"]["section"]["source"],
        json!("local-evidence-store")
    );
    assert_eq!(dto["partial"], json!(true));
    assert!(dto["evidence"]["criteria"]
        .as_array()
        .expect("criteria")
        .is_empty());
    assert_eq!(dto["evidence"]["pagination"]["totalCriteria"], json!(null));
    assert_eq!(
        dto["evidence"]["causes"][0]["code"],
        json!("evidence-store-unavailable")
    );
    let rendered = serde_json::to_string(&dto).expect("render");
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    // Restore evidence; corrupt the claim record instead: the
    // reservation is unknown, never free.
    fs::write(&evidence_file, evidence_good).expect("restore evidence");
    for path in &claim_files {
        fs::write(path, "{ corrupt").expect("corrupt claim");
    }
    let dto = semantic_cli(&root, "TASK-1", &[]);
    assert_eq!(dto["eligibility"]["verdict"], json!("unknown"));
    assert_eq!(dto["eligibility"]["claimState"], json!("unknown"));
    assert_eq!(dto["eligibility"]["section"]["status"], json!("unknown"));
    assert!(dto["eligibility"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .any(|item| item["code"] == "reservation-unknown"));
    let rendered = serde_json::to_string(&dto).expect("render");
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    for (path, good) in claim_files.iter().zip(claim_good.iter()) {
        fs::write(path, good).expect("restore claim");
    }
    let dto = semantic_cli(&root, "TASK-1", &[]);
    assert_eq!(dto["evidence"]["section"]["status"], json!("complete"));
    assert_eq!(dto["eligibility"]["verdict"], json!("not-eligible"));
}

// --- Hosted gate (same fixture pattern as evidence_hosted) ---

use std::collections::BTreeMap as StdBTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{
    HostedAuthorizer, HostedCorpus, HostedQueryService, InMemoryCorpusLoader, PolicyBundleDraft,
};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};
use hodei_boards_backlog::task::load_all_tasks;
use hodei_hrn::Hrn;

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(StdBTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(claims_for("acme", "User", "alice")),
            "bob" => Ok(claims_for("acme", "User", "bob")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

// Alice reads HDB-1 (not HDB-2, not any write); bob reads the source only.
const HOSTED_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn hosted_source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("source hrn")
}

#[tokio::test]
async fn hosted_semantic_explain_follows_visibility_without_oracle() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb37-hosted-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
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
        "\"project_name\": \"Hosted Semantic\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"HDB\"\n",
    )
    .expect("write config");
    fs::write(
        root.join("backlog/tasks/hdb-2 - Secret Dependency Title.md"),
        "---\nid: HDB-2\ntitle: Secret Dependency Title\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nWithheld body.\n",
    )
    .expect("write withheld task");
    fs::write(
        root.join("backlog/tasks/hdb-1 - Hosted Work.md"),
        "---\nid: HDB-1\ntitle: Hosted Work\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies:\n  - HDB-2\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Hosted criterion holds\n<!-- AC:END -->\n",
    )
    .expect("write task");

    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let task1 = tasks
        .iter()
        .find(|candidate| candidate.id == "HDB-1")
        .expect("seeded task")
        .clone();
    let record = hodei_boards::task_evidence::add_support(
        &project,
        &task1,
        hodei_boards::task_evidence::AddSupportInput {
            criterion: hodei_boards::task_evidence::CriterionSelector::Index(1),
            producer: "runner".to_string(),
            method: "cmd:true".to_string(),
            knowledge_class: hodei_boards_core::KnowledgeClass::Declared,
            result: None,
            run_command: Some("true".to_string()),
            code_revision: None,
            artifacts: Vec::new(),
            note: None,
            recorded_at: 1_700_000_000,
        },
    )
    .expect("record support");

    let effective = PolicyBundleDraft::new("rev1", None, HOSTED_POLICY)
        .publish()
        .expect("valid bundle");
    let authorizer = Arc::new(HostedAuthorizer::new(effective));
    let loader = Arc::new(InMemoryCorpusLoader::new());
    let mut corpus = HostedCorpus::default();
    corpus.config = project.config.clone();
    corpus.tasks = tasks.clone();
    loader.insert(&hosted_source_hrn(), corpus);
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    {
        use hodei_boards::registry::{RegisterProject, RegisterSource};
        use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
        let source_id = SourceId::new("src-main").expect("source id");
        registry
            .register_source(
                &alice,
                RegisterSource {
                    source_id: source_id.clone(),
                    canonical_location: CanonicalLocation::new(format!(
                        "mem://{}/{}",
                        alice.account(),
                        "src-main"
                    ))
                    .expect("location"),
                    authority_mode: AuthorityMode::Owner,
                    capabilities: SourceCapabilities::read_write(),
                },
            )
            .expect("register source");
        registry
            .register_project(
                &alice,
                RegisterProject {
                    project_path: "proj-main".to_string(),
                    name: "proj-main".to_string(),
                    owner_source: source_id,
                    repositories: vec![],
                },
            )
            .expect("register project");
    }
    let service = HostedQueryService::new(authorizer, registry, loader);
    let call = |name: &str, arguments: Value| HostedToolCall {
        source_hrn: hosted_source_hrn().canonical(),
        name: name.to_string(),
        arguments,
    };

    // Alice sees HDB-1: evidence verified; HDB-2 withheld so the
    // dependency is counted, never named; without a claim service
    // the reservation is unknown, and without a write permit the
    // authorization cause is explicit.
    let dto = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call("task_semantic_explain", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect("alice reads semantic explanation");
    assert_eq!(dto["taskId"], json!("HDB-1"));
    assert_eq!(
        dto["eligibility"]["section"]["source"],
        json!("hosted-claims")
    );
    assert_eq!(dto["eligibility"]["claimState"], json!("unknown"));
    assert_eq!(dto["eligibility"]["hiddenOrMissingDependencies"], json!(1));
    assert_eq!(dto["evidence"]["criteria"][0]["status"], json!("verified"));
    assert_eq!(
        dto["evidence"]["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    let codes: Vec<&str> = dto["eligibility"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .filter_map(|item| item["code"].as_str())
        .collect();
    assert!(codes.contains(&"not-authorized"), "{codes:?}");
    assert!(codes.contains(&"reservation-unknown"), "{codes:?}");
    let rendered = serde_json::to_string(&dto).expect("render");
    assert!(
        !rendered.contains("\"HDB-2\""),
        "withheld id leaked: {rendered}"
    );
    assert!(
        !rendered.contains("Secret Dependency Title"),
        "withheld title leaked: {rendered}"
    );
    assert!(
        !rendered.contains(&root.to_string_lossy().to_string()),
        "server path leaked: {rendered}"
    );

    // Bob cannot read HDB-1: identical to a missing task, no oracle.
    let bob_error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("bob"),
        &service,
        call("task_semantic_explain", json!({"taskId": "HDB-1"})),
    )
    .await
    .expect_err("bob must not read withheld task");
    let missing_error = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call("task_semantic_explain", json!({"taskId": "HDB-99"})),
    )
    .await
    .expect_err("missing task must fail the same way");
    assert_eq!(bob_error.to_string(), missing_error.to_string());
    assert!(
        !bob_error.to_string().contains(record.id.as_str()),
        "withheld record id leaked: {bob_error}"
    );
}

/// HDB-175 AC1 characterization: the partial-explanation path under
/// a minimal budget (depth 0, one node, one criterion per page),
/// pinned through the public semantic API only so it survives the
/// internal split unchanged. Expected values were traced against
/// the builder rules on the base (ca81fdf): depth 0 truncates
/// before emitting the declared edge, the single visited node
/// truncates the dependent listing, and pagination reports more.
#[test]
fn partial_explanation_with_minimal_budget_is_reproducible() {
    use hodei_boards::semantic_query::{
        build_semantic_explanation, render_semantic_plain, EvidenceBundle, SemanticBudget,
        SemanticBudgetRequest, SemanticParts,
    };
    use hodei_boards_backlog::claims::EligibilityReport;
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::task::Task;
    use hodei_boards_core::{CriterionGroup, EvidenceReport};

    fn trace_task(id: &str, dependencies: &[&str]) -> Task {
        Task {
            id: id.to_string(),
            title: format!("Title {id}"),
            status: "To Do".to_string(),
            dependencies: dependencies.iter().map(|dep| dep.to_string()).collect(),
            ..Task::default()
        }
    }

    fn criterion_group(hash: &str, index: u32, text: &str) -> CriterionGroup {
        CriterionGroup {
            criterion_hash: hash.to_string(),
            criterion_text: text.to_string(),
            current_index: Some(index),
            supports: Vec::new(),
            claims: Vec::new(),
            evaluations: Vec::new(),
            acceptances: Vec::new(),
            fulfilled_by_verified_support: false,
        }
    }

    fn minimal_parts<'a>(
        visible: &'a [Task],
        config: &'a BacklogConfig,
        report: EligibilityReport,
        bundle: EvidenceBundle,
    ) -> SemanticParts<'a> {
        SemanticParts {
            task: &visible[0],
            visible_tasks: visible,
            config,
            task_revision: Some("rev-1".to_string()),
            eligibility: Ok(report),
            evidence: Ok(bundle),
            eligibility_source: "local-file-claims".to_string(),
            evidence_source: "local-evidence-store".to_string(),
            budget: SemanticBudgetRequest {
                max_depth: Some(0),
                max_nodes: Some(1),
                max_time_ms: None,
                page_size: Some(1),
                page_offset: None,
            },
        }
    }

    let report = EligibilityReport {
        task_id: "TASK-1".to_string(),
        status: "To Do".to_string(),
        is_ready: false,
        is_blocked: true,
        visible_blocking_dependencies: vec!["TASK-2".to_string()],
        hidden_or_missing_dependencies: 0,
        authorization: "denied".to_string(),
        claim_state: "free".to_string(),
        claim_holder_subject: None,
        claim_generation: None,
        lease_expires_at_unix: None,
        provider: "local-file-claims".to_string(),
        claim_scope_visibility: "local".to_string(),
        delegation_supported: false,
        freshness: "fresh".to_string(),
        eligible: false,
        reasons: vec![
            "blocked-by-dependencies".to_string(),
            "no-confirmed-reservation".to_string(),
        ],
        resume_condition: "finish blocking TASK-2 and re-query TASK-1".to_string(),
        dependents: vec!["TASK-0".to_string()],
        dependents_count: 1,
        suggestion_does_not_reserve: true,
    };
    let bundle = EvidenceBundle {
        report: EvidenceReport {
            task_id: "TASK-1".to_string(),
            task_revision: None,
            current_code_revision: None,
            required_freshness: None,
            rewrites: Vec::new(),
            task_status: "To Do".to_string(),
            criteria: vec![
                criterion_group("hash-alpha", 1, "Alpha criterion"),
                criterion_group("hash-beta", 2, "Beta criterion"),
            ],
            historical: Vec::new(),
        },
        // Never resolved: both criterion groups carry no supports
        // or artifacts.
        artifact_root: PathBuf::from("/nonexistent-artifact-root"),
    };
    let visible = vec![trace_task("TASK-1", &["TASK-2"]), trace_task("TASK-2", &[])];
    let config = BacklogConfig::default();

    let explanation = build_semantic_explanation(minimal_parts(
        &visible,
        &config,
        report.clone(),
        bundle.clone(),
    ));
    // Deterministic: the same composed parts answer identically.
    assert_eq!(
        explanation,
        build_semantic_explanation(minimal_parts(&visible, &config, report, bundle))
    );

    assert_eq!(explanation.schema_version, 1);
    assert_eq!(explanation.task_id, "TASK-1");
    assert_eq!(explanation.status, "To Do");
    assert_eq!(explanation.task_revision.as_deref(), Some("rev-1"));
    assert_eq!(
        explanation.budget,
        SemanticBudget {
            max_depth: 0,
            max_nodes: 1,
            max_time_ms: 1_000,
            page_size: 1,
            page_offset: 0,
            clamped: Vec::new(),
        }
    );

    let eligibility = &explanation.eligibility;
    assert_eq!(eligibility.section.status, "partial");
    assert_eq!(
        eligibility.section.coverage,
        "answered by local-file-claims; dependent listing truncated by the node budget"
    );
    assert_eq!(eligibility.verdict, "not-eligible");
    assert!(!eligibility.eligible);
    assert_eq!(eligibility.dependents, Vec::<String>::new());
    assert_eq!(eligibility.dependents_total, 1);
    let eligibility_codes: Vec<&str> = eligibility
        .causes
        .iter()
        .map(|cause| cause.code.as_str())
        .collect();
    assert_eq!(
        eligibility_codes,
        ["blocked-by-dependencies", "dependent-budget-truncated"]
    );

    let evidence = &explanation.evidence;
    assert_eq!(evidence.section.status, "complete");
    assert_eq!(evidence.section.revision.as_deref(), Some("rev-1"));
    assert_eq!(evidence.criteria.len(), 1);
    assert_eq!(evidence.criteria[0].criterion_hash, "hash-alpha");
    assert_eq!(evidence.criteria[0].status, "missing");
    assert_eq!(evidence.criteria[0].causes.len(), 1);
    assert_eq!(evidence.criteria[0].causes[0].code, "evidence-missing");
    assert_eq!(evidence.pagination.total_criteria, Some(2));
    assert!(evidence.pagination.has_more);
    assert_eq!(evidence.pagination.next_offset, Some(1));
    assert_eq!(evidence.pagination.returned_criteria, 1);

    let graph = &explanation.graph;
    assert_eq!(graph.section.status, "partial");
    assert_eq!(graph.nodes, ["TASK-1"]);
    assert_eq!(graph.visited_task_nodes, 1);
    assert!(graph.truncated_depth);
    assert!(graph.truncated_nodes);
    assert!(!graph.truncated_time);
    assert_eq!(graph.hidden_or_missing_dependencies, 0);
    let graph_codes: Vec<&str> = graph
        .causes
        .iter()
        .map(|cause| cause.code.as_str())
        .collect();
    assert_eq!(
        graph_codes,
        ["depth-budget-exhausted", "node-budget-exhausted"]
    );
    let relation_types: Vec<&str> = graph
        .relations
        .iter()
        .map(|relation| relation.relation_type.as_str())
        .collect();
    assert_eq!(
        relation_types,
        ["eligibility-blocking", "task-has-criterion"]
    );
    assert!(
        !graph
            .relations
            .iter()
            .any(|relation| relation.relation_type == "task-dependency"),
        "depth 0 must not emit declared edges"
    );

    assert!(explanation.partial);
    assert!(!explanation.global_atomic_snapshot);
    assert!(!explanation.mutates_work);
    assert!(explanation.suggestion_does_not_reserve);
    let next_checks: Vec<&str> = explanation.next_checks.iter().map(String::as_str).collect();
    assert_eq!(
        next_checks,
        [
            "finish blocking dependencies TASK-2 first, then re-query TASK-1",
            "re-query TASK-1 with a larger maxNodes budget to list all 1 dependents",
            "record support evidence for criterion hash-alpha of TASK-1 (executed or honestly declared) and re-query",
            "re-query TASK-1 with a larger maxDepth budget to expand its dependency chain",
            "re-query TASK-1 with a larger maxNodes budget; unvisited nodes are truncated, not absent",
        ]
    );

    assert_eq!(
        render_semantic_plain(&explanation),
        "Task TASK-1 (To Do) revision rev-1\n\
         Partial: true (global atomic snapshot: false)\n\
         Eligibility: not-eligible (section partial, claim free, authorization denied, freshness fresh)\n\
         - blocked-by-dependencies [task:TASK-1] \u{2192} finish blocking dependencies TASK-2 first, then re-query TASK-1\n\
         - dependent-budget-truncated [task:TASK-1] \u{2192} re-query TASK-1 with a larger maxNodes budget to list all 1 dependents\n\
         Criterion hash-alpha [missing]: Alpha criterion\n\
         - evidence-missing [criterion:hash-alpha] \u{2192} record support evidence for criterion hash-alpha of TASK-1 (executed or honestly declared) and re-query\n\
         Graph: 1 nodes, 2 relations (section partial)\n\
         - depth-budget-exhausted [budget:maxDepth:0] \u{2192} re-query TASK-1 with a larger maxDepth budget to expand its dependency chain\n\
         - node-budget-exhausted [budget:maxNodes:1] \u{2192} re-query TASK-1 with a larger maxNodes budget; unvisited nodes are truncated, not absent\n"
    );
}
