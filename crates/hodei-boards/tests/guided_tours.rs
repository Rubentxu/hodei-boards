//! Integration tests for guided tours, `instructions.get` parity,
//! isolated example space lifecycle, and denied-action alternatives
//! (HDB-240 / UXLAB-S22).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};

use hodei_boards::capabilities::{
    describe, DescribeStatus, DiscoveryRequest, Permission, Profile, Surface,
};
use hodei_boards::guided_tours::{
    find_tour, guided_tours, guided_tours_markdown, resolve_capability_access, resolve_tour,
    ExampleSpace, ExampleSpaceError,
};
use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE");
    command
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-guided-tours-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn seed_active_project(root: &Path) {
    let backlog = root.join("backlog");
    for folder in ["tasks", "decisions", "docs"] {
        std::fs::create_dir_all(backlog.join(folder)).expect("create folder");
    }
    std::fs::write(
        backlog.join("config.yml"),
        "project_name: \"Active Real Project\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\ntask_prefix: \"act\"\n",
    )
    .expect("write config");
    std::fs::write(
        backlog.join("tasks/act-1.md"),
        "---\nid: ACT-1\ntitle: Keep me intact\nstatus: To Do\n---\n\nReal task body.\n",
    )
    .expect("write active task");
}

struct McpSession {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl McpSession {
    fn start(cwd: &Path) -> Self {
        let mut child = binary()
            .current_dir(cwd)
            .args(["mcp", "start"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mcp");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines: rx,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{payload}").expect("write jsonrpc");
        stdin.flush().expect("flush");
        loop {
            let line = self.lines.recv().expect("mcp response");
            let value: Value = serde_json::from_str(&line).expect("json response");
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                return value;
            }
        }
    }

    fn initialize(&mut self) {
        let _ = self.request(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "guided-tours-test", "version": "1"}
            }),
        );
    }
}

impl Drop for McpSession {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn ac1_instructions_get_exposes_same_guided_tours_on_cli_and_mcp() {
    let base = temp_dir("instructions-parity");
    let active = base.join("active");
    seed_active_project(&active);

    let list_out = binary()
        .current_dir(&active)
        .args(["instructions", "--list"])
        .output()
        .expect("instructions --list");
    assert!(list_out.status.success());
    let list_text = String::from_utf8(list_out.stdout).expect("utf8");
    assert!(list_text.contains("guided-tours"), "{list_text}");

    let cli_out = binary()
        .current_dir(&active)
        .args(["instructions", "guided-tours"])
        .output()
        .expect("instructions guided-tours");
    assert!(cli_out.status.success());
    let cli_text = String::from_utf8(cli_out.stdout).expect("utf8");
    assert_eq!(cli_text.trim_end(), guided_tours_markdown().trim_end());

    let mut mcp = McpSession::start(&active);
    mcp.initialize();
    let response = mcp.request(
        "tools/call",
        json!({
            "name": "get_backlog_instructions",
            "arguments": {"instruction": "guided-tours"}
        }),
    );
    let mcp_text = response["result"]["structuredContent"]["text"]
        .as_str()
        .expect("structured text");
    assert_eq!(mcp_text.trim_end(), guided_tours_markdown().trim_end());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn ac1_question_to_decision_and_agent_to_receipt_open_real_capabilities() {
    let tours = guided_tours();
    assert_eq!(tours.len(), 10);

    let request = DiscoveryRequest::new(Profile::Local);
    for tour in tours {
        assert!(tour.is_example, "tour {} must be marked as example", tour.id);
        let resolved = resolve_tour(tour.id, &request).expect("resolve tour");
        for step in &resolved.steps {
            let live = describe(step.step.capability_id, &request);
            assert_eq!(
                live.status,
                DescribeStatus::Available,
                "tour {} step '{}' references unavailable capability {}",
                tour.id,
                step.step.title,
                step.step.capability_id
            );
            assert_eq!(step.access.status, "available");
            assert_eq!(
                step.step.project, "example-hod",
                "tour steps must stay scoped to the isolated example project"
            );
            assert!(!step.access.handles.is_empty());
        }
    }

    let q2d = find_tour("question-to-decision").expect("question-to-decision tour");
    let q2d_ids: Vec<&str> = q2d.steps.iter().map(|s| s.capability_id).collect();
    assert_eq!(
        q2d_ids,
        vec!["task.ask", "task.answer", "task.promote-answer", "decision.view"]
    );

    let a2r = find_tour("agent-to-receipt").expect("agent-to-receipt tour");
    let a2r_ids: Vec<&str> = a2r.steps.iter().map(|s| s.capability_id).collect();
    assert_eq!(
        a2r_ids,
        vec![
            "task.claim",
            "evidence.add",
            "evidence.accept",
            "evidence.list",
            "change.view"
        ]
    );
}

#[test]
fn ac2_example_space_is_lazy_isolated_and_reset_or_exit_preserves_active_project() {
    let base = temp_dir("isolation");
    let active = base.join("active");
    let example = base.join("isolated-example");
    seed_active_project(&active);
    let task_file = active.join("backlog/tasks/act-1.md");
    let before = std::fs::read_to_string(&task_file).expect("read active task");

    // Overlapping paths must be rejected so examples can never touch the active project.
    assert!(matches!(
        ExampleSpace::open(&active, &active, "example-guide", "example-hod"),
        Err(ExampleSpaceError::OverlapsActiveProject { .. })
    ));
    assert!(matches!(
        ExampleSpace::open(
            &active,
            active.join("backlog"),
            "example-guide",
            "example-hod"
        ),
        Err(ExampleSpaceError::OverlapsActiveProject { .. })
    ));

    // Lazy loading: opening does not create example files yet.
    let mut space = ExampleSpace::open(&active, &example, "example-guide", "example-hod")
        .expect("open isolated example space");
    assert!(!space.is_loaded());
    assert!(!example.exists());

    // First snapshot lazily loads the marked example seed.
    let snap = space.snapshot().expect("snapshot");
    assert!(snap.is_example);
    assert!(snap.loaded);
    assert_eq!(snap.actor, "example-guide");
    assert_eq!(snap.project_id, "example-hod");
    assert_eq!(snap.effects, "isolated-example-only");
    assert_eq!(snap.revision, 0);
    assert!(example.join(".example-space.json").exists());

    // Record example mutations and reset.
    let rev = space
        .record_example_effect("Edited HOD-104 in example space")
        .expect("record effect");
    assert_eq!(rev, 1);
    let reset_snap = space.reset().expect("reset example space");
    assert!(reset_snap.is_example);
    assert_eq!(reset_snap.revision, 0);
    assert_eq!(reset_snap.item_count, 3);

    // Exit confirms active project preservation.
    let _ = space
        .record_example_effect("Another temporary example edit")
        .expect("record second effect");
    let exit_summary = space.exit();
    assert!(exit_summary.active_project_preserved);
    assert_eq!(exit_summary.example_revision_discarded, 1);
    assert_eq!(exit_summary.example_effects_discarded, 1);

    // Active project remains byte-for-byte intact.
    let after = std::fs::read_to_string(&task_file).expect("read active task after");
    assert_eq!(before, after);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn ac2_denied_actions_explain_reason_and_offer_available_alternative() {
    // Read-only actor: mutating steps are denied with a read-only alternative.
    let mut read_only = DiscoveryRequest::new(Profile::Local);
    read_only.presented = Some(Permission::Read);
    read_only.surface = Some(Surface::Mcp);

    let denied_promote = resolve_capability_access("task.promote-answer", &read_only);
    assert_eq!(denied_promote.status, "denied");
    assert_eq!(denied_promote.reason, "permission-denied");
    assert!(
        denied_promote.explanation.contains("permission"),
        "{}",
        denied_promote.explanation
    );
    let alt = denied_promote.alternative.expect("alternative for denied task write");
    assert_eq!(alt.capability_id, "task.view");
    assert!(alt.handles.contains_key("mcp"));

    let denied_evidence = resolve_capability_access("evidence.accept", &read_only);
    assert_eq!(denied_evidence.status, "denied");
    let alt_ev = denied_evidence
        .alternative
        .expect("alternative for denied evidence write");
    assert_eq!(alt_ev.capability_id, "evidence.list");

    let denied_decision = resolve_capability_access("decision.create", &read_only);
    assert_eq!(denied_decision.status, "denied");
    let alt_dec = denied_decision
        .alternative
        .expect("alternative for denied decision write");
    assert_eq!(alt_dec.capability_id, "decision.view");

    // Unknown capability stays `absent`, distinct from `denied`.
    let absent = resolve_capability_access("tour.does-not-exist", &read_only);
    assert_eq!(absent.status, "absent");
    assert_eq!(absent.reason, "unknown-capability");
}
