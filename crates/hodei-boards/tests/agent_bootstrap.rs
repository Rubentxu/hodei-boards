//! Agent bootstrap contract tests (HDB-87 / DIST-AG2).
//!
//! Criterion 1: an agent starting in a subdirectory receives the
//! applicable configuration revisions and versioned references to
//! tenant, project, repository and task plus authorized skill
//! references, without any private instruction text being copied
//! into the repository (the tree is unchanged and a sentinel body
//! never appears in the document). Criterion 2: a local ceiling
//! never widens permissions (a requested write skill under a read
//! ceiling verdicts denied on both surfaces), and missing or
//! incompatible skill versions verdict absent or
//! incompatible-version with nothing installed. Criterion 3: CLI
//! from a subdirectory and MCP from the project root resolve the
//! identical scope, and budget omissions are declared, never cut
//! silently.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env("NO_COLOR", "1");
    command
}

fn temporary(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_nanos())
        .unwrap_or_default();
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-bootstrap-{name}-{}-{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    base
}

/// Minimal project bound by a committed `.board` association, with
/// one task and a private local file whose body must never leak
/// into a bootstrap document or be copied anywhere.
fn project(directory: &Path) -> PathBuf {
    let backlog = directory.join("backlog");
    for folder in [
        "tasks",
        "drafts",
        "docs",
        "decisions",
        "milestones",
        "archive/tasks",
        "archive/drafts",
        "archive/docs",
        "archive/decisions",
        "archive/milestones",
    ] {
        fs::create_dir_all(backlog.join(folder)).expect("create project folder");
    }
    fs::write(
        backlog.join("config.yml"),
        "project_name: \"Bootstrap\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    fs::write(
        directory.join(".board"),
        "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n",
    )
    .expect("write board association");
    fs::write(
        backlog.join("tasks/task-1 - bootstrap task.md"),
        "---\nid: TASK-1\ntitle: Bootstrap task\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Bootstrap answers from a subdirectory\n<!-- AC:END -->\n",
    )
    .expect("write task");
    let local = directory.join(".local");
    fs::create_dir_all(&local).expect("create local folder");
    fs::write(
        local.join("skill-body.md"),
        "PRIVATE-SKILL-BODY-MARKER never cross into git\n",
    )
    .expect("write private sentinel");
    directory.to_path_buf()
}

fn run_cli(directory: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(directory)
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn cli_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output)).expect("CLI JSON output")
}

/// Sorted relative paths of every file under a directory: the
/// no-write oracle. Names only, so read-only Git index refreshes
/// cannot flake the comparison.
fn tree_names(root: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        for entry in entries {
            if entry.is_dir() {
                walk(base, &entry, out);
            } else {
                out.push(
                    entry
                        .strip_prefix(base)
                        .expect("entry under root")
                        .display()
                        .to_string(),
                );
            }
        }
    }
    let mut names = Vec::new();
    walk(root, root, &mut names);
    names.sort();
    names
}

fn skill_verdicts(document: &Value) -> BTreeMap<String, (String, String)> {
    document["skills"]
        .as_array()
        .expect("skills array")
        .iter()
        .map(|skill| {
            (
                skill["id"].as_str().expect("skill id").to_string(),
                (
                    skill["status"].as_str().expect("status").to_string(),
                    skill["reason"].as_str().expect("reason").to_string(),
                ),
            )
        })
        .collect()
}

/// Minimal MCP stdio session, as in the discovery tests.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        let mut command = binary();
        command
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command.spawn().expect("spawn the MCP server");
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
            next_id: 0,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().expect("an open session");
        writeln!(stdin, "{payload}").expect("write request");
        stdin.flush().expect("flush request");
        loop {
            let line = self.lines.recv().expect("a server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if message.get("method").is_some() {
                if let Some(request_id) = message.get("id").cloned() {
                    self.request_raw(&json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "result": {"roots": []}
                    }));
                }
                continue;
            }
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn request_raw(&mut self, payload: &Value) {
        let stdin = self.stdin.as_mut().expect("an open session");
        writeln!(stdin, "{payload}").expect("write raw message");
        stdin.flush().expect("flush raw message");
    }

    fn initialize(&mut self) {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb87-bootstrap", "version": "1"}
            }),
        );
        self.request_raw(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }));
    }

    fn bootstrap(&mut self, arguments: Value) -> Value {
        let message = self.request(
            "tools/call",
            json!({"name": "context_bootstrap", "arguments": arguments}),
        );
        message["result"]["structuredContent"].clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn bootstrap_from_subdirectory_references_scope_config_and_skills_without_writing() {
    let root = project(&temporary("subdir"));
    let deep = root.join("deep/nested/dir");
    fs::create_dir_all(&deep).expect("create deep subdirectory");
    let before = tree_names(&root);

    let output = run_cli(
        &deep,
        &["context", "bootstrap", "--json", "--task", "TASK-1"],
    );
    assert!(output.status.success(), "{}", stdout(&output));
    let document = cli_json(&output);
    assert_eq!(
        document["schemaVersion"],
        json!("hodei-boards/agent-bootstrap@1")
    );
    assert_eq!(document["scope"]["instance"], json!("hodei.example"));
    assert_eq!(document["scope"]["tenant"], json!("acme"));
    assert_eq!(document["scope"]["project"], json!("boards"));
    assert_eq!(document["scope"]["origin"], json!("board-file"));
    assert_eq!(
        document["scope"]["projectHrn"],
        json!("hrn:hodei:boards:global:acme:Project/boards")
    );
    let config_bytes = fs::read(root.join("backlog/config.yml")).expect("read config");
    assert_eq!(
        document["configuration"]["configRevision"],
        json!(format!(
            "sha256:{}",
            hodei_boards_core::sha256_hex(&config_bytes)
        ))
    );
    assert_eq!(
        document["configuration"]["backlogPath"],
        json!(root.join("backlog").display().to_string())
    );
    let verdicts = skill_verdicts(&document);
    assert_eq!(
        verdicts.get("context.bootstrap"),
        Some(&("available".to_string(), "ok".to_string()))
    );
    let task = &document["task"];
    assert_eq!(task["id"], json!("TASK-1"));
    assert_eq!(task["status"], json!("ready"));
    assert_eq!(task["criteriaCount"], json!(1));
    assert!(task["capsuleId"]
        .as_str()
        .is_some_and(|id| id.starts_with("ctx-")));
    assert!(task["revision"]
        .as_str()
        .is_some_and(|revision| revision.starts_with("sha256:")));
    assert!(!stdout(&output).contains("PRIVATE-SKILL-BODY-MARKER"));
    assert_eq!(tree_names(&root), before, "bootstrap wrote into the tree");

    // Plain rendering carries the same scope and omissions story.
    let plain = run_cli(&deep, &["context", "bootstrap", "--task", "TASK-1"]);
    assert!(plain.status.success(), "{}", stdout(&plain));
    let text = stdout(&plain);
    assert!(text.contains("tenant=acme"), "{text}");
    assert!(text.contains("omissions: none"), "{text}");
    assert_eq!(tree_names(&root), before);

    fs::remove_dir_all(&root).ok();
}

#[test]
fn local_ceiling_never_widens_and_missing_or_incompatible_never_installs() {
    let root = project(&temporary("ceiling"));
    let before = tree_names(&root);

    let output = run_cli(
        &root,
        &[
            "context",
            "bootstrap",
            "--json",
            "--permission",
            "read",
            "--skill",
            "task.create",
            "--skill",
            "no.such.skill",
        ],
    );
    assert!(output.status.success(), "{}", stdout(&output));
    let document = cli_json(&output);
    assert_eq!(document["effectivePermissions"], json!(["read"]));
    let verdicts = skill_verdicts(&document);
    assert_eq!(
        verdicts.get("task.create"),
        Some(&("denied".to_string(), "permission-denied".to_string())),
        "{verdicts:?}"
    );
    assert_eq!(
        verdicts.get("no.such.skill"),
        Some(&("absent".to_string(), "unknown-skill".to_string()))
    );
    for skill in document["skills"].as_array().expect("skills") {
        if skill["status"] == json!("available") {
            assert_eq!(skill["permission"], json!("read"), "{skill}");
        }
    }

    let output = run_cli(
        &root,
        &[
            "context",
            "bootstrap",
            "--json",
            "--version",
            "99",
            "--skill",
            "task.view",
        ],
    );
    assert!(output.status.success(), "{}", stdout(&output));
    let document = cli_json(&output);
    assert_eq!(document["catalog"]["versionStatus"], json!("unsupported"));
    assert_eq!(document["catalog"]["requestedVersion"], json!(99));
    assert_eq!(
        skill_verdicts(&document).get("task.view"),
        Some(&(
            "incompatible-version".to_string(),
            "unsupported-version".to_string()
        ))
    );
    assert!(document["skills"]
        .as_array()
        .expect("skills")
        .iter()
        .all(|skill| skill["status"] != json!("available")));
    assert_eq!(tree_names(&root), before, "a verdict installed a skill");

    // MCP answers the same ceiling and version verdicts.
    let mut session = Session::start(&root);
    session.initialize();
    let document = session.bootstrap(json!({
        "permission": "read",
        "requestedSkills": ["task.create", "no.such.skill"]
    }));
    assert_eq!(document["effectivePermissions"], json!(["read"]));
    let verdicts = skill_verdicts(&document);
    assert_eq!(
        verdicts.get("task.create"),
        Some(&("denied".to_string(), "permission-denied".to_string()))
    );
    assert_eq!(
        verdicts.get("no.such.skill"),
        Some(&("absent".to_string(), "unknown-skill".to_string()))
    );
    let document = session.bootstrap(json!({
        "version": 99,
        "requestedSkills": ["task.view"]
    }));
    assert_eq!(document["catalog"]["versionStatus"], json!("unsupported"));
    assert_eq!(
        skill_verdicts(&document).get("task.view"),
        Some(&(
            "incompatible-version".to_string(),
            "unsupported-version".to_string()
        ))
    );
    drop(session);
    assert_eq!(tree_names(&root), before);

    fs::remove_dir_all(&root).ok();
}

#[test]
fn budget_omissions_are_declared_and_cli_mcp_resolve_the_same_scope() {
    let root = project(&temporary("budget"));
    let deep = root.join("deep/nested");
    fs::create_dir_all(&deep).expect("create deep subdirectory");

    // Generous run reports the exact mandatory minimum.
    let output = run_cli(
        &deep,
        &["context", "bootstrap", "--json", "--task", "TASK-1"],
    );
    assert!(output.status.success(), "{}", stdout(&output));
    let generous = cli_json(&output);
    let minimum = generous["budget"]["mandatoryMinimum"]
        .as_u64()
        .expect("mandatory minimum");
    let tight = minimum + 600;

    // One byte below the mandatory block refuses with the minimum.
    let output = run_cli(
        &deep,
        &[
            "context",
            "bootstrap",
            "--json",
            "--budget",
            &(minimum - 1).to_string(),
        ],
    );
    assert!(!output.status.success());
    let refused = cli_json(&output);
    assert_eq!(refused["code"], json!("BUDGET_INSUFFICIENT"));
    assert_eq!(refused["minimumBudget"], json!(minimum));

    // A tight but admissible budget declares what it omits.
    let output = run_cli(
        &deep,
        &[
            "context",
            "bootstrap",
            "--json",
            "--task",
            "TASK-1",
            "--budget",
            &tight.to_string(),
        ],
    );
    assert!(output.status.success(), "{}", stdout(&output));
    let tight_cli = cli_json(&output);
    assert!(tight_cli["budget"]["used"].as_u64().expect("used") <= tight);
    let omissions = tight_cli["omissions"].as_array().expect("omissions");
    assert!(
        !omissions.is_empty(),
        "tight budget cut silently: {tight_cli}"
    );
    for omission in omissions {
        assert_eq!(omission["reason"], json!("budget"));
        let field = omission["field"].as_str().expect("omission field");
        assert!(
            field == "task" || field.starts_with("skills."),
            "unexpected omission field {field}"
        );
    }

    // CLI from a subdirectory and MCP from the root resolve the
    // identical scope, configuration revision, task reference and
    // skill verdicts (handles are surface names and may differ).
    let mut session = Session::start(&root);
    session.initialize();
    let mcp = session.bootstrap(json!({"taskId": "TASK-1"}));
    assert_eq!(mcp["scope"], generous["scope"]);
    assert_eq!(
        mcp["effectivePermissions"],
        generous["effectivePermissions"]
    );
    assert_eq!(mcp["catalog"], generous["catalog"]);
    assert_eq!(
        mcp["configuration"]["configRevision"],
        generous["configuration"]["configRevision"]
    );
    assert_eq!(
        mcp["configuration"]["backlogPath"],
        generous["configuration"]["backlogPath"]
    );
    assert_eq!(mcp["task"]["id"], generous["task"]["id"]);
    assert_eq!(mcp["task"]["hrn"], generous["task"]["hrn"]);
    assert_eq!(mcp["task"]["capsuleId"], generous["task"]["capsuleId"]);
    assert_eq!(mcp["omissions"], generous["omissions"]);
    // Verdicts agree on every skill both surfaces handle; CLI-only
    // and MCP-only references stay on their own surface, exactly
    // like capability discovery announces them.
    let cli_verdicts = skill_verdicts(&generous);
    let mcp_verdicts = skill_verdicts(&mcp);
    for (id, verdict) in &mcp_verdicts {
        if let Some(cli_verdict) = cli_verdicts.get(id) {
            assert_eq!(cli_verdict, verdict, "verdict drifted for {id}");
        }
    }
    assert!(cli_verdicts.contains_key("context.explain"));
    assert!(!mcp_verdicts.contains_key("context.explain"));
    assert!(mcp_verdicts.contains_key("dod.get"));
    assert!(!cli_verdicts.contains_key("dod.get"));

    // MCP declares its own budget omissions instead of cutting.
    let mcp_tight = session.bootstrap(json!({"taskId": "TASK-1", "budget": tight}));
    let omissions = mcp_tight["omissions"].as_array().expect("omissions");
    assert!(!omissions.is_empty(), "MCP tight budget cut silently");
    assert!(omissions
        .iter()
        .all(|omission| omission["reason"] == json!("budget")));
    assert!(mcp_tight["budget"]["used"].as_u64().expect("used") <= tight);
    assert_eq!(mcp_tight["scope"], generous["scope"]);
    drop(session);

    fs::remove_dir_all(&root).ok();
}
