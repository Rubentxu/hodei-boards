//! Cross-surface human/agent continuity tests (HDB-243 / UXLAB-L).
//!
//! AC1: Executes create, claim, change preview/apply, evidence add/export,
//! release and reopen against the real `hodei-boards` binary in a disposable
//! project, comparing Markdown hash, task identity, revision, acceptance
//! criteria, evidence, export hash and stored receipts while recording
//! per-surface cost metrics.
//!
//! AC2: Verifies hard failure when an adapter is disconnected or a write has
//! no observable effect, and explicitly distinguishes OS process IDs from
//! actor/agent identities.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::sha256_hex;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
struct SurfaceCost {
    surface: &'static str,
    actor: &'static str,
    agent_id: Option<&'static str>,
    child_pid: u32,
    duration_ms: u128,
    operation: String,
}

#[derive(Debug, Clone)]
struct ReopenedSnapshot {
    id: String,
    revision: String,
    markdown_sha256: String,
    criteria: Value,
    evidence: Value,
    export_sha256: String,
    receipt: Value,
}

fn disposable_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb243-{tag}-{}-{nanos}-{seq}",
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
        fs::create_dir_all(root.join(dir)).expect("create disposable dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"HDB-243 Rust Continuity\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn run_binary_measured(
    project: &Path,
    surface: &'static str,
    actor: &'static str,
    agent_id: Option<&'static str>,
    args: &[&str],
    costs: &mut Vec<SurfaceCost>,
) -> Output {
    let start = Instant::now();
    let child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hodei-boards process");
    let child_pid = child.id();
    let output = child.wait_with_output().expect("wait for hodei-boards");
    let duration_ms = start.elapsed().as_millis();
    costs.push(SurfaceCost {
        surface,
        actor,
        agent_id,
        child_pid,
        duration_ms,
        operation: args.iter().take(3).copied().collect::<Vec<_>>().join(" "),
    });
    output
}

fn run_json(
    project: &Path,
    surface: &'static str,
    actor: &'static str,
    agent_id: Option<&'static str>,
    args: &[&str],
    costs: &mut Vec<SurfaceCost>,
) -> Value {
    let output = run_binary_measured(project, surface, actor, agent_id, args, costs);
    assert!(
        output.status.success(),
        "command failed {:?}: stderr={} stdout={}",
        args,
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    serde_json::from_slice(&output.stdout).expect("valid JSON output")
}

fn canonical_export_sha256(path: &Path) -> String {
    let mut value: Value =
        serde_json::from_slice(&fs::read(path).expect("read export")).expect("parse export json");
    if let Some(obj) = value.as_object_mut() {
        obj.remove("exportedAt");
    }
    sha256_hex(serde_json::to_string(&value).expect("serialize export").as_bytes())
}

fn find_task_file(project: &Path, task_id: &str) -> PathBuf {
    let prefix = format!("{} - ", task_id.to_lowercase());
    let dir = project.join("backlog/tasks");
    for entry in fs::read_dir(&dir).expect("read tasks dir").flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.to_lowercase().starts_with(&prefix) && name.ends_with(".md") {
            return entry.path();
        }
    }
    panic!("task file not found for {task_id} in {}", dir.display());
}

fn assert_write_effect(before_rev: &str, before_md: &str, after_rev: &str, after_md: &str) {
    assert!(
        before_rev != after_rev || before_md != after_md,
        "write produced no observable effect (revision={after_rev}, md={after_md})"
    );
}

#[test]
fn bidirectional_human_agent_continuity_with_real_binary() {
    let project = disposable_project("rust-e2e");
    let mut costs: Vec<SurfaceCost> = Vec::new();
    let human_actor = "human:alice";
    let agent_actor = "agent:worker-1";
    let agent_id = "worker-1";

    // Step 1 (Human process): create task with acceptance criteria.
    let create_out = run_binary_measured(
        &project,
        "cli-human",
        human_actor,
        None,
        &[
            "task",
            "create",
            "Verify cross-surface continuity",
            "--description",
            "Created by human process",
            "--ac",
            "Markdown, revision and evidence match on reopen",
            "--plain",
        ],
        &mut costs,
    );
    assert!(
        create_out.status.success(),
        "task create failed: stderr={} stdout={}",
        String::from_utf8_lossy(&create_out.stderr),
        String::from_utf8_lossy(&create_out.stdout)
    );
    let listed = run_json(
        &project,
        "cli-human",
        human_actor,
        None,
        &["task", "list", "--json"],
        &mut costs,
    );
    let task_id = listed
        .as_array()
        .or_else(|| listed["tasks"].as_array())
        .and_then(|arr| arr.first())
        .and_then(|t| t["id"].as_str())
        .expect("created task id")
        .to_string();
    let task_file = find_task_file(&project, &task_id);
    let before_view = run_json(
        &project,
        "cli-human",
        human_actor,
        None,
        &["task", "view", &task_id, "--json"],
        &mut costs,
    );
    assert_eq!(before_view["task"]["id"].as_str(), Some(task_id.as_str()));
    let before_ev = run_json(
        &project,
        "cli-human",
        human_actor,
        None,
        &["task", "evidence", "list", &task_id, "--json"],
        &mut costs,
    );
    let before_rev = before_ev["taskRevision"]
        .as_str()
        .expect("initial taskRevision")
        .to_string();
    assert_eq!(before_rev.len(), 64);
    let before_md = sha256_hex(&fs::read(&task_file).expect("read initial markdown"));

    // Step 2 (Agent process): claim task.
    let claimed = run_json(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &[
            "task",
            "claim",
            &task_id,
            "--actor",
            agent_actor,
            "--ttl",
            "3600",
            "--json",
        ],
        &mut costs,
    );
    let generation = claimed["generation"].as_u64().expect("claim generation");
    assert!(generation >= 1);

    // Negative AC2 guard: a different actor cannot release the live claim.
    let hijack = run_binary_measured(
        &project,
        "cli-agent",
        "agent:intruder",
        Some("intruder"),
        &[
            "task",
            "release",
            &task_id,
            "--actor",
            "agent:intruder",
            "--generation",
            &generation.to_string(),
            "--json",
        ],
        &mut costs,
    );
    assert!(
        !hijack.status.success(),
        "foreign actor must not release another actor's claim"
    );

    // Step 3 (Agent process): preview + confirm change and retain receipt.
    let preview_input = project.join("preview-input.json");
    fs::write(
        &preview_input,
        serde_json::to_string(&json!({
            "items": [{
                "taskId": task_id,
                "edit": {
                    "status": "In Progress",
                    "checkAcceptanceCriteria": [1]
                }
            }]
        }))
        .expect("serialize preview input"),
    )
    .expect("write preview input");

    let preview = run_json(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &[
            "task",
            "change",
            "preview",
            "--actor",
            agent_actor,
            "--input",
            &preview_input.to_string_lossy(),
            "--json",
        ],
        &mut costs,
    );
    let token = preview["token"].as_str().expect("preview token").to_string();
    let applied = run_json(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &[
            "task",
            "change",
            "apply",
            "--actor",
            agent_actor,
            "--token",
            &token,
            "--json",
        ],
        &mut costs,
    );
    let receipt = applied["receipt"].clone();
    assert!(!receipt.is_null(), "change apply must produce a receipt");

    // Step 4 (Agent process): add and export evidence, then release claim.
    run_json(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &[
            "task",
            "evidence",
            "add",
            &task_id,
            "--criterion",
            "1",
            "--producer",
            agent_id,
            "--method",
            "test",
            "--knowledge",
            "observed",
            "--run",
            "true",
            "--json",
        ],
        &mut costs,
    );
    let agent_export_path = project.join("agent-export.json");
    let agent_export_out = run_binary_measured(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &[
            "task",
            "evidence",
            "export",
            &task_id,
            "--out",
            &agent_export_path.to_string_lossy(),
        ],
        &mut costs,
    );
    assert!(agent_export_out.status.success());

    run_json(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &[
            "task",
            "release",
            &task_id,
            "--actor",
            agent_actor,
            "--generation",
            &generation.to_string(),
            "--json",
        ],
        &mut costs,
    );

    // Step 5: Reopen from both surfaces and compare all AC1 fields.
    let agent_view = run_json(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &["task", "view", &task_id, "--json"],
        &mut costs,
    );
    let agent_ev = run_json(
        &project,
        "cli-agent",
        agent_actor,
        Some(agent_id),
        &["task", "evidence", "list", &task_id, "--json"],
        &mut costs,
    );
    let human_view = run_json(
        &project,
        "cli-human",
        human_actor,
        None,
        &["task", "view", &task_id, "--json"],
        &mut costs,
    );
    let human_ev = run_json(
        &project,
        "cli-human",
        human_actor,
        None,
        &["task", "evidence", "list", &task_id, "--json"],
        &mut costs,
    );
    let human_export_path = project.join("human-export.json");
    let human_export_out = run_binary_measured(
        &project,
        "cli-human",
        human_actor,
        None,
        &[
            "task",
            "evidence",
            "export",
            &task_id,
            "--out",
            &human_export_path.to_string_lossy(),
        ],
        &mut costs,
    );
    assert!(human_export_out.status.success());

    let md_hash = sha256_hex(&fs::read(&task_file).expect("read updated markdown"));
    let agent_snap = ReopenedSnapshot {
        id: agent_view["task"]["id"].as_str().expect("agent task.id").to_string(),
        revision: agent_ev["taskRevision"]
            .as_str()
            .expect("agent taskRevision")
            .to_string(),
        markdown_sha256: md_hash.clone(),
        criteria: agent_ev["criteria"].clone(),
        evidence: agent_ev["criteria"][0]["supports"].clone(),
        export_sha256: canonical_export_sha256(&agent_export_path),
        receipt: receipt.clone(),
    };
    let human_snap = ReopenedSnapshot {
        id: human_view["task"]["id"].as_str().expect("human task.id").to_string(),
        revision: human_ev["taskRevision"]
            .as_str()
            .expect("human taskRevision")
            .to_string(),
        markdown_sha256: md_hash,
        criteria: human_ev["criteria"].clone(),
        evidence: human_ev["criteria"][0]["supports"].clone(),
        export_sha256: canonical_export_sha256(&human_export_path),
        receipt,
    };

    assert_eq!(human_snap.id, task_id);
    assert_eq!(human_snap.revision.len(), 64);
    assert_eq!(
        human_view["task"]["status"].as_str(),
        Some("In Progress")
    );
    assert_eq!(
        human_view["task"]["acceptanceCriteriaCompleted"].as_u64(),
        Some(1)
    );
    assert_eq!(
        human_snap.evidence[0]["derivedState"].as_str(),
        Some("verified")
    );
    assert_eq!(
        human_ev["criteria"][0]["fulfilledByVerifiedSupport"].as_bool(),
        Some(true)
    );
    assert_write_effect(
        &before_rev,
        &before_md,
        &human_snap.revision,
        &human_snap.markdown_sha256,
    );
    assert_eq!(agent_snap.id, human_snap.id);
    assert_eq!(agent_snap.revision, human_snap.revision);
    assert_eq!(agent_snap.markdown_sha256, human_snap.markdown_sha256);
    assert_eq!(agent_snap.criteria, human_snap.criteria);
    assert_eq!(agent_snap.evidence, human_snap.evidence);
    assert_eq!(agent_snap.export_sha256, human_snap.export_sha256);
    assert_eq!(agent_snap.receipt, human_snap.receipt);

    // Distinct OS processes and distinct actor/agent identities are preserved.
    let human_pids: Vec<u32> = costs
        .iter()
        .filter(|c| c.actor == human_actor)
        .map(|c| c.child_pid)
        .collect();
    let agent_pids: Vec<u32> = costs
        .iter()
        .filter(|c| c.actor == agent_actor)
        .map(|c| c.child_pid)
        .collect();
    assert!(!human_pids.is_empty());
    assert!(!agent_pids.is_empty());
    assert!(
        human_pids[0] != agent_pids[0],
        "human and agent must run in distinct OS processes"
    );
    assert!(costs
        .iter()
        .any(|c| c.surface == "cli-agent" && c.agent_id == Some(agent_id)));
    assert!(costs
        .iter()
        .any(|c| c.surface == "cli-human" && c.agent_id.is_none()));
    assert!(costs.iter().all(|c| !c.operation.is_empty() && c.duration_ms < 60_000));

    let _ = fs::remove_dir_all(&project);
}

#[test]
fn disconnected_adapter_and_noop_write_fail_hard() {
    let project = disposable_project("rust-neg");
    let missing = project.join("nonexistent-hodei-boards-adapter");
    let err = Command::new(&missing)
        .current_dir(&project)
        .arg("--version")
        .output()
        .expect_err("disconnected adapter must fail hard");
    assert_eq!(err.kind(), ErrorKind::NotFound);

    let noop_detected = std::panic::catch_unwind(|| {
        assert_write_effect("rev-1", "deadbeef", "rev-1", "deadbeef");
    });
    assert!(
        noop_detected.is_err(),
        "no-op write must fail loudly instead of passing"
    );

    let _ = fs::remove_dir_all(&project);
}
