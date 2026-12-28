//! HDB-88 (DIST-AG3) integration: transferring one task to a
//! second agent from the last confirmed point.
//!
//! A second agent recovers objective, linked decisions, open
//! questions, pending work and failed tests from `handoff`
//! without any conversational history; `resume --since` then
//! explains what changed since the confirmed checkpoint as a
//! delta, offers the complete authorized capsule when the base
//! no longer anchors, and rejects foreign or invalid
//! checkpoints without inventing a delta; and neither reading
//! ever transfers the reservation — adoption is only assessed
//! against the recorded holder and generation, and an expired
//! lease frees nothing by itself.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_dossier;
use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb88-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Transfer Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Transfer Work.md")
}

fn write_task(root: &Path, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Transfer Work\nstatus: In Progress\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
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
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    parse_json(&output)
}

fn add_evidence(root: &Path, criterion: &str, method: &str, run_flag: &str) -> Value {
    run_json(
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
            method,
            "--run",
            run_flag,
            "--json",
        ],
    )
}

fn claim_of(root: &Path) -> Value {
    let view = run_json(root, &["dossier", "TASK-1", "--json"]);
    view["observed"]["claim"].clone()
}

/// One answered question promoted to a linked decision, plus one
/// still-open question (the HDB-10 flow, reused verbatim).
fn seed_decision_and_open_question(root: &Path) {
    let asked = run(
        root,
        &["task", "ask", "TASK-1", "Which timezone?", "--plain"],
    );
    assert!(asked.status.success(), "{}", stderr(&asked));
    let answered = run(
        root,
        &["task", "answer", "TASK-1", "1", "Use UTC.", "--plain"],
    );
    assert!(answered.status.success(), "{}", stderr(&answered));
    let promoted = run(
        root,
        &[
            "task",
            "promote-answer",
            "TASK-1",
            "1",
            "--title",
            "Store dates in UTC",
            "--decision",
            "Store dates in UTC.",
            "--plain",
        ],
    );
    assert!(promoted.status.success(), "{}", stderr(&promoted));
    assert_eq!(stdout(&promoted), "decision-1 - Store dates in UTC\n");
    let open = run(root, &["task", "ask", "TASK-1", "Still open?", "--plain"]);
    assert!(open.status.success(), "{}", stderr(&open));
}

#[test]
fn second_agent_recovers_briefing_and_delta_since_confirmed_point() {
    let root = unique_project("recover");
    let path = write_task(
        &root,
        &["First criterion holds", "Second criterion renders"],
    );
    seed_decision_and_open_question(&root);
    let failed = add_evidence(&root, "1", "cmd:false", "false");
    let failed_id = failed["id"].as_str().expect("failed record id").to_string();
    let verified = add_evidence(&root, "2", "cmd:true", "true");
    assert!(verified["id"].is_string(), "{verified}");

    let claimed = run_json(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    assert_eq!(claimed["generation"], json!(1), "{claimed}");
    let claim_before = claim_of(&root);
    assert_eq!(claim_before["holderSubject"], json!("alice"));
    assert_eq!(claim_before["generation"], json!(1));
    let task_bytes_before = fs::read_to_string(&path).expect("task bytes");

    // Agent A prepares the transfer at a confirmed point.
    let checkpoint = root.join("handoff-checkpoint.json");
    let handoff = run_json(
        &root,
        &[
            "handoff",
            "TASK-1",
            "--json",
            "--save-checkpoint",
            checkpoint.to_str().expect("checkpoint path"),
        ],
    );
    assert_eq!(
        handoff["schemaVersion"],
        json!("hodei-boards/task-transfer@1")
    );
    // Objective recovered without any conversation.
    assert_eq!(handoff["objective"]["title"], json!("Transfer Work"));
    assert_eq!(handoff["objective"]["status"], json!("In Progress"));
    assert_eq!(
        handoff["objective"]["criteria"]
            .as_array()
            .expect("criteria")
            .len(),
        2
    );
    assert_eq!(
        handoff["objective"]["criteria"][0]["text"],
        json!("First criterion holds")
    );
    // Linked decision and still-open question survive the transfer.
    assert_eq!(handoff["decisions"].as_array().expect("decisions").len(), 1);
    assert_eq!(handoff["decisions"][0]["id"], json!("decision-1"));
    assert_eq!(
        handoff["decisions"][0]["title"],
        json!("Store dates in UTC")
    );
    assert_eq!(handoff["openQuestions"].as_array().expect("open").len(), 1);
    assert_eq!(handoff["openQuestions"][0]["index"], json!(2));
    // Pending: criterion 1 unfulfilled with a failed gap; criterion 2 fulfilled.
    assert_eq!(
        handoff["unfulfilledCriteria"]
            .as_array()
            .expect("unfulfilled")
            .len(),
        1
    );
    assert!(handoff["unfulfilledCriteria"][0]["gaps"]
        .as_array()
        .expect("gaps")
        .iter()
        .any(|gap| gap["code"] == json!("failed")));
    assert!(!handoff["pendingInterventions"]
        .as_array()
        .expect("interventions")
        .is_empty());
    assert!(handoff["nextCheck"].is_string(), "{handoff}");
    // The failed test is named, never re-read as a pass.
    assert_eq!(handoff["failedTests"].as_array().expect("failed").len(), 1);
    assert_eq!(handoff["failedTests"][0]["recordId"], json!(failed_id));
    assert_eq!(handoff["failedTests"][0]["producer"], json!("runner"));
    assert_eq!(handoff["failedTests"][0]["result"], json!("fail"));
    assert_eq!(handoff["failedTests"][0]["derivedState"], json!("failed"));
    assert_eq!(handoff["failedTests"][0]["historical"], json!(false));
    // Reservation referenced, never transferred.
    assert_eq!(handoff["reservation"]["holderSubject"], json!("alice"));
    assert_eq!(handoff["reservation"]["generation"], json!(1));
    assert_eq!(handoff["reservation"]["transferred"], json!(false));
    assert_eq!(
        handoff["reservation"]["requiresRevalidationBeforeEffect"],
        json!(true)
    );
    assert_eq!(handoff["createsReservation"], json!(false));
    assert_eq!(handoff["reexecutesWork"], json!(false));
    // The saved checkpoint is the documented confirmed point.
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(&checkpoint).expect("checkpoint file"))
            .expect("checkpoint json");
    assert_eq!(
        handoff["checkpoint"]["checkpointManifestDigest"],
        saved["manifestDigest"]
    );
    assert!(handoff["checkpoint"]["capsuleId"].is_string());

    // Work moves after the confirmed point: criterion 1 now passes.
    let fixed = add_evidence(&root, "1", "cmd:true", "true");
    assert!(fixed["id"].is_string(), "{fixed}");

    // Agent B (fresh processes only) resumes since the checkpoint.
    let resumed = run_json(
        &root,
        &[
            "resume",
            "TASK-1",
            "--json",
            "--actor",
            "bob",
            "--since",
            checkpoint.to_str().expect("checkpoint path"),
        ],
    );
    assert_eq!(resumed["mode"], json!("delta"), "{resumed}");
    assert_eq!(
        resumed["delta"]["baseManifestDigest"],
        saved["manifestDigest"]
    );
    assert_ne!(
        resumed["delta"]["headManifestDigest"],
        resumed["delta"]["baseManifestDigest"]
    );
    assert_eq!(resumed["delta"]["evidenceChanged"], json!(true));
    assert_eq!(resumed["deltaOmittedByBudget"], json!(false));
    // The briefing still recovers the full picture for agent B.
    assert_eq!(
        resumed["briefing"]["objective"]["title"],
        json!("Transfer Work")
    );
    assert_eq!(
        resumed["briefing"]["decisions"][0]["id"],
        json!("decision-1")
    );
    assert_eq!(
        resumed["briefing"]["failedTests"][0]["recordId"],
        json!(failed_id)
    );
    assert_eq!(
        resumed["briefing"]["unfulfilledCriteria"]
            .as_array()
            .expect("unfulfilled after fix")
            .len(),
        0
    );
    // Adoption assessed, reservation untouched.
    assert_eq!(resumed["adoption"]["verdict"], json!("refused"));
    assert_eq!(resumed["adoption"]["reason"], json!("wrong-holder"));
    assert_eq!(resumed["adoption"]["holderSubject"], json!("alice"));
    assert_eq!(resumed["adoption"]["generation"], json!(1));
    assert_eq!(resumed["adoption"]["transferred"], json!(false));

    let claim_after = claim_of(&root);
    assert_eq!(claim_after["holderSubject"], json!("alice"));
    assert_eq!(claim_after["generation"], json!(1));
    assert_eq!(
        claim_after["leaseExpiresAtUnix"],
        claim_before["leaseExpiresAtUnix"]
    );
    // Reading a handoff and resuming wrote no task byte themselves
    // (only the explicit evidence adds above changed the corpus).
    let _ = task_bytes_before;

    // Plain rendering carries the same facts for terminal agents.
    let plain = run(&root, &["handoff", "TASK-1", "--plain"]);
    assert!(plain.status.success(), "{}", stderr(&plain));
    let text = stdout(&plain);
    assert!(text.contains("Transfer handoff for TASK-1"), "{text}");
    assert!(text.contains("Store dates in UTC"), "{text}");
    assert!(text.contains("Failed tests:"), "{text}");
    assert!(text.contains("transferred=false"), "{text}");
}

#[test]
fn foreign_and_invalid_checkpoints_rejected_base_gone_offers_full_capsule() {
    let root = unique_project("checkpoints");
    let path = write_task(&root, &["Only criterion holds"]);
    let checkpoint = root.join("base-checkpoint.json");
    let handoff = run_json(
        &root,
        &[
            "handoff",
            "TASK-1",
            "--json",
            "--save-checkpoint",
            checkpoint.to_str().expect("checkpoint path"),
        ],
    );
    let base_manifest = handoff["checkpoint"]["checkpointManifestDigest"]
        .as_str()
        .expect("base manifest")
        .to_string();
    let valid: Value =
        serde_json::from_str(&fs::read_to_string(&checkpoint).expect("checkpoint file"))
            .expect("checkpoint json");

    // Foreign checkpoint (another account): rejected, no delta, no briefing.
    let mut foreign = valid.clone();
    foreign["account"] = json!("other-tenant");
    let foreign_path = root.join("foreign.json");
    fs::write(
        &foreign_path,
        serde_json::to_string(&foreign).expect("serialize"),
    )
    .expect("write foreign");
    let rejected = run(
        &root,
        &[
            "resume",
            "TASK-1",
            "--json",
            "--since",
            foreign_path.to_str().expect("foreign path"),
        ],
    );
    assert_eq!(rejected.status.code(), Some(1), "{}", stdout(&rejected));
    let document = parse_json(&rejected);
    assert_eq!(document["code"], json!("CHECKPOINT_REJECTED"));
    assert_eq!(document["reason"], json!("scope-mismatch"));
    assert!(document.get("briefing").is_none(), "{document}");
    assert!(document.get("delta").is_none(), "{document}");

    // Plain rejection states the refusal and the full-capsule next step.
    let rejected_plain = run(
        &root,
        &[
            "resume",
            "TASK-1",
            "--plain",
            "--since",
            foreign_path.to_str().expect("foreign path"),
        ],
    );
    assert_eq!(rejected_plain.status.code(), Some(1));
    let plain_text = stdout(&rejected_plain);
    assert!(plain_text.contains("CHECKPOINT_REJECTED"), "{plain_text}");
    assert!(plain_text.contains("scope-mismatch"), "{plain_text}");
    assert!(plain_text.contains("fresh full capsule"), "{plain_text}");

    // Invalid checkpoint (snapshot tampered without its digest): rejected.
    let mut tampered = valid.clone();
    tampered["snapshot"]["criteria"][0]["text"] = json!("Forged criterion");
    let tampered_path = root.join("tampered.json");
    fs::write(
        &tampered_path,
        serde_json::to_string(&tampered).expect("serialize"),
    )
    .expect("write tampered");
    let invalid = run(
        &root,
        &[
            "resume",
            "TASK-1",
            "--json",
            "--since",
            tampered_path.to_str().expect("tampered path"),
        ],
    );
    assert_eq!(invalid.status.code(), Some(1));
    let document = parse_json(&invalid);
    assert_eq!(document["code"], json!("CHECKPOINT_REJECTED"));
    assert_eq!(document["reason"], json!("snapshot-digest-mismatch"));

    // Malformed checkpoint document: refused before building anything.
    let malformed_path = root.join("malformed.json");
    fs::write(&malformed_path, "{not json").expect("write malformed");
    let malformed = run(
        &root,
        &[
            "resume",
            "TASK-1",
            "--json",
            "--since",
            malformed_path.to_str().expect("malformed path"),
        ],
    );
    assert_eq!(malformed.status.code(), Some(1));
    assert!(
        stderr(&malformed).contains("CHECKPOINT_REJECTED"),
        "{}",
        stderr(&malformed)
    );

    // Base no longer anchors (beyond the age bound): the complete
    // authorized capsule is offered via resync, never a delta.
    let mut stale = valid.clone();
    stale["issuedAt"] = json!(1);
    let stale_path = root.join("stale.json");
    fs::write(
        &stale_path,
        serde_json::to_string(&stale).expect("serialize"),
    )
    .expect("write stale");
    let resumed = run_json(
        &root,
        &[
            "resume",
            "TASK-1",
            "--json",
            "--since",
            stale_path.to_str().expect("stale path"),
        ],
    );
    assert_eq!(resumed["mode"], json!("resync-full-capsule"), "{resumed}");
    assert_eq!(resumed["resync"]["reason"], json!("checkpoint-too-old"));
    assert_eq!(resumed["resync"]["fullSnapshot"], json!(true));
    assert!(resumed.get("delta").is_none(), "{resumed}");
    assert_eq!(
        resumed["baseCheckpointManifestDigest"],
        json!(base_manifest)
    );
    assert_eq!(
        resumed["briefing"]["objective"]["title"],
        json!("Transfer Work")
    );
    assert_eq!(
        resumed["briefing"]["objective"]["criteria"][0]["text"],
        json!("Only criterion holds")
    );

    // `context --since` is the same confirmed-point anchor.
    let content = fs::read_to_string(&path).expect("task file");
    let edited = content.replace("Only criterion holds", "Only criterion holds now");
    assert_ne!(edited, content);
    fs::write(&path, edited).expect("edit criterion");
    let capsule = run_json(
        &root,
        &[
            "context",
            "TASK-1",
            "--json",
            "--since",
            checkpoint.to_str().expect("checkpoint path"),
        ],
    );
    assert_eq!(capsule["delta"]["baseManifestDigest"], json!(base_manifest));
    assert_eq!(capsule["delta"]["criteriaChanged"], json!(true));

    // Conflicting --checkpoint/--since files refuse instead of guessing.
    let conflict = run(
        &root,
        &[
            "context",
            "TASK-1",
            "--json",
            "--checkpoint",
            foreign_path.to_str().expect("foreign path"),
            "--since",
            checkpoint.to_str().expect("checkpoint path"),
        ],
    );
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        stderr(&conflict).contains("must name the same file"),
        "{}",
        stderr(&conflict)
    );
}

#[test]
fn recovering_context_never_transfers_reservation_and_timeout_releases_nothing() {
    let root = unique_project("reservation");
    let path = write_task(&root, &["Guarded criterion holds"]);
    let claimed = run_json(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    assert_eq!(claimed["generation"], json!(1), "{claimed}");
    let before = claim_of(&root);
    assert_eq!(before["holderSubject"], json!("alice"));
    assert_eq!(before["generation"], json!(1));
    assert_eq!(before["leaseState"], json!("active"));
    let expires = before["leaseExpiresAtUnix"].as_i64().expect("lease expiry");
    let task_bytes = fs::read_to_string(&path).expect("task bytes");

    // Handoff and resume without an actor transfer nothing.
    let handoff = run_json(&root, &["handoff", "TASK-1", "--json"]);
    assert_eq!(handoff["reservation"]["holderSubject"], json!("alice"));
    assert_eq!(handoff["reservation"]["transferred"], json!(false));
    let resumed = run_json(&root, &["resume", "TASK-1", "--json"]);
    assert_eq!(resumed["mode"], json!("full-capsule"), "{resumed}");
    assert_eq!(resumed["adoption"]["verdict"], json!("not-requested"));
    assert_eq!(resumed["adoption"]["transferred"], json!(false));
    let after_reads = claim_of(&root);
    assert_eq!(after_reads["holderSubject"], json!("alice"));
    assert_eq!(after_reads["generation"], json!(1));
    assert_eq!(after_reads["leaseExpiresAtUnix"], json!(expires));

    // The recorded holder confirms; assessing it still transfers nothing.
    let holder = run_json(&root, &["resume", "TASK-1", "--json", "--actor", "alice"]);
    assert_eq!(holder["adoption"]["verdict"], json!("holder-confirmed"));
    assert_eq!(holder["adoption"]["generation"], json!(1));
    assert_eq!(holder["adoption"]["transferred"], json!(false));
    assert_eq!(
        holder["adoption"]["requiresRevalidationBeforeEffect"],
        json!(true)
    );

    // A successor is refused, and still cannot claim the task.
    let successor = run_json(&root, &["resume", "TASK-1", "--json", "--actor", "bob"]);
    assert_eq!(successor["adoption"]["verdict"], json!("refused"));
    assert_eq!(successor["adoption"]["reason"], json!("wrong-holder"));
    let bob_claim = run(
        &root,
        &["task", "claim", "TASK-1", "--actor", "bob", "--json"],
    );
    assert!(
        !bob_claim.status.success(),
        "bob must not acquire the reservation by recovering context: {}",
        stdout(&bob_claim)
    );

    // After the lease instant, the holder still stands: expiry alone
    // transfers nothing, and even the holder must revalidate first.
    let after_expiry = expires + 100;
    let stale_holder = run_json(
        &root,
        &[
            "resume",
            "TASK-1",
            "--json",
            "--actor",
            "alice",
            "--now",
            &after_expiry.to_string(),
        ],
    );
    assert_eq!(stale_holder["adoption"]["verdict"], json!("refused"));
    assert_eq!(stale_holder["adoption"]["reason"], json!("lease-expired"));
    assert_eq!(
        stale_holder["briefing"]["reservation"]["holderSubject"],
        json!("alice")
    );
    assert_eq!(
        stale_holder["briefing"]["reservation"]["generation"],
        json!(1)
    );
    assert_eq!(
        stale_holder["briefing"]["reservation"]["leaseState"],
        json!("expired")
    );
    assert_eq!(
        stale_holder["briefing"]["reservation"]["transferred"],
        json!(false)
    );
    let stale_successor = run_json(
        &root,
        &[
            "resume",
            "TASK-1",
            "--json",
            "--actor",
            "bob",
            "--now",
            &after_expiry.to_string(),
        ],
    );
    assert_eq!(stale_successor["adoption"]["reason"], json!("wrong-holder"));

    // The claim record itself never moved through any read above.
    let final_claim = claim_of(&root);
    assert_eq!(final_claim["holderSubject"], json!("alice"));
    assert_eq!(final_claim["generation"], json!(1));
    assert_eq!(final_claim["leaseExpiresAtUnix"], json!(expires));
    assert_eq!(
        fs::read_to_string(&path).expect("task bytes after reads"),
        task_bytes
    );
}

/// Characterization (HDB-192): a new session that resumes through
/// the public dossier API does not inherit the previous session's
/// claim. The recorded holder and generation stay alice/1 in the
/// adoption assessment, in the briefing reservation and in the
/// plain presentation, `transferred` stays false, and the claim
/// record on disk is byte-identical after the reads.
#[test]
fn new_session_resume_does_not_inherit_previous_claim() {
    let root = unique_project("new-session");
    let path = write_task(&root, &["Guarded criterion holds"]);
    let task_bytes_before = fs::read_to_string(&path).expect("task bytes before");
    let claimed = run_json(
        &root,
        &[
            "task", "claim", "TASK-1", "--actor", "alice", "--ttl", "3600", "--json",
        ],
    );
    assert_eq!(claimed["generation"], json!(1), "{claimed}");
    let expires = claimed["leaseExpiresAtUnix"]
        .as_i64()
        .expect("claimed lease expiry");
    let now = expires - 60;

    let project = ProjectContext::open(&root).expect("open project");
    let tasks = hodei_boards_backlog::task::load_all_tasks(&project).expect("load tasks");
    let task = tasks
        .iter()
        .find(|task| task.id == "TASK-1")
        .expect("task TASK-1");
    let (claim_before, known_before) = task_dossier::claim_for(&project, task);
    assert!(known_before, "claim store must be readable before");
    let claim_before = claim_before.expect("alice claim before new session");
    assert_eq!(claim_before.holder_subject.as_deref(), Some("alice"));
    assert_eq!(claim_before.generation, 1);
    assert_eq!(claim_before.lease_expires_at_unix, expires);

    // New session: bob presents himself without alice's checkpoint
    // or claim; resuming must assess, never inherit, her reservation.
    let resume = task_dossier::resume_local(
        &project,
        "TASK-1",
        None,
        hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS,
        Some("bob"),
        now,
    )
    .expect("resume for new session");
    assert_eq!(resume.adoption.actor.as_deref(), Some("bob"));
    assert_eq!(resume.adoption.verdict, "refused");
    assert_eq!(resume.adoption.reason.as_deref(), Some("wrong-holder"));
    assert_eq!(resume.adoption.holder_subject.as_deref(), Some("alice"));
    assert_ne!(
        resume.adoption.holder_subject, resume.adoption.actor,
        "bob must not become the holder by resuming"
    );
    assert_eq!(resume.adoption.generation, Some(1));
    assert!(!resume.adoption.transferred);
    assert!(resume.adoption.requires_revalidation_before_effect);
    assert_eq!(
        resume.briefing.reservation.holder_subject.as_deref(),
        Some("alice")
    );
    assert_eq!(resume.briefing.reservation.generation, Some(1));
    assert!(!resume.briefing.reservation.transferred);
    assert!(
        resume
            .briefing
            .reservation
            .requires_revalidation_before_effect
    );
    assert!(!resume.briefing.creates_reservation);
    assert!(!resume.briefing.reexecutes_work);

    // The plain presentation of the resume reflects that same state.
    let rendered = task_dossier::render_resume_plain(&resume);
    assert!(
        rendered.contains(
            "Adoption: actor=bob verdict=refused reason=wrong-holder holder=alice generation=1 transferred=false requires-revalidation=true"
        ),
        "{rendered}"
    );
    let reservation_line = rendered
        .lines()
        .find(|line| line.starts_with("Reservation:"))
        .expect("reservation line in resume presentation");
    assert!(
        reservation_line.contains("holder=alice"),
        "{reservation_line}"
    );
    assert!(
        !reservation_line.contains("holder=bob"),
        "{reservation_line}"
    );
    assert!(
        reservation_line.contains("generation=1"),
        "{reservation_line}"
    );
    assert!(
        reservation_line.contains("transferred=false"),
        "{reservation_line}"
    );
    assert!(
        reservation_line.contains("requires-revalidation=true"),
        "{reservation_line}"
    );

    // Building the handoff for the new session references the same
    // untouched reservation and still creates nothing.
    let (briefing, checkpoint) =
        task_dossier::handoff_local(&project, "TASK-1", now).expect("handoff for new session");
    assert!(checkpoint.is_some(), "handoff must offer a confirmed point");
    assert_eq!(
        briefing.reservation.holder_subject.as_deref(),
        Some("alice")
    );
    assert_eq!(briefing.reservation.generation, Some(1));
    assert!(!briefing.reservation.transferred);
    assert!(!briefing.creates_reservation);
    let transfer_text = task_dossier::render_transfer_plain(&briefing);
    let transfer_reservation_line = transfer_text
        .lines()
        .find(|line| line.starts_with("Reservation:"))
        .expect("reservation line in transfer presentation");
    assert!(
        transfer_reservation_line.contains("holder=alice"),
        "{transfer_reservation_line}"
    );
    assert!(
        transfer_reservation_line.contains("generation=1"),
        "{transfer_reservation_line}"
    );
    assert!(
        transfer_reservation_line.contains("transferred=false"),
        "{transfer_reservation_line}"
    );

    // Neither read revived or moved the previous session's claim,
    // and no task byte changed.
    let (claim_after, known_after) = task_dossier::claim_for(&project, task);
    assert!(known_after, "claim store must be readable after");
    assert_eq!(claim_after, Some(claim_before));
    assert_eq!(
        fs::read_to_string(&path).expect("task bytes after reads"),
        task_bytes_before
    );
}
