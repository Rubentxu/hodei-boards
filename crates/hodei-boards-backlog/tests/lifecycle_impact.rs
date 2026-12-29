//! HDB-239 (S10): Unified lifecycle impact preview and irreversible-delete confirmation.
//!
//! Verifies AC1 (promote/demote draft, archive/restore task, doc, decision and
//! milestone with independent reread of IDs and links) and AC2 (blocking
//! irreversible delete without target/effect confirmation; exposing real policy
//! for reserved and linked tasks before acting).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::decisions::{DecisionCreateInput, DecisionStore};
use hodei_boards_backlog::documents::{DocumentCreateInput, DocumentStore};
use hodei_boards_backlog::lifecycle::{
    archive_task, delete_decision_confirmed, delete_document_confirmed, delete_task_confirmed,
    demote_task, find_task, healthy_drafts, inspect_lifecycle, promote_draft,
    remove_milestone_confirmed, restore_task, DeleteConfirmation, IdPolicy, LifecycleAction,
    LifecycleError, LifecycleKind, LinkPolicy,
};
use hodei_boards_backlog::milestones::{
    add_milestone, archive_milestone, list_active_milestones, list_archived_milestones,
    restore_milestone, TaskHandling,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::claims::{ClaimRequest, VerifiedPrincipal};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Lifecycle Impact Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

fn temp_project(tag: &str) -> (PathBuf, ProjectContext) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-lifecycle-impact-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
        "backlog/milestones",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
        "backlog/archive/docs",
        "backlog/archive/decisions",
        "backlog/archive/milestones",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    let project = ProjectContext::open(&root).expect("open project");
    (root, project)
}

fn write_fixture(root: &Path, relative: &str, content: &str) {
    fs::write(root.join(relative), content).expect("write fixture");
}

#[test]
fn ac1_promote_demote_archive_restore_all_kinds_with_independent_reread() {
    let (root, project) = temp_project("ac1-all-kinds");

    // 1. Draft promote -> demote
    write_fixture(
        &root,
        "backlog/drafts/draft-1 - Initial.md",
        "---\nid: DRAFT-1\ntitle: Initial\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: [s10]\ndependencies: []\n---\n\n## Description\n\nBody.\n",
    );
    let promoted = promote_draft(&project, "1").expect("promote draft");
    assert_eq!(promoted.id, "TASK-1");
    let reread = ProjectContext::open(&root).expect("reopen project");
    assert_eq!(find_task(&reread, "1").expect("find promoted task").title, "Initial");

    // Add a dependent task before demoting.
    write_fixture(
        &root,
        "backlog/tasks/task-2 - Dependent.md",
        "---\nid: TASK-2\ntitle: Dependent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDep.\n",
    );
    let demote_impact = inspect_lifecycle(&reread, LifecycleKind::Task, "TASK-1", LifecycleAction::Demote)
        .expect("inspect demote");
    assert_eq!(demote_impact.id_policy, IdPolicy::Reassigned);
    assert_eq!(demote_impact.link_policy, LinkPolicy::Cleaned);
    assert_eq!(demote_impact.affected_links, vec!["TASK-2"]);
    let demoted = demote_task(&reread, "TASK-1").expect("demote task");
    assert_eq!(demoted.cleaned_task_ids, vec!["TASK-2"]);
    let reread2 = ProjectContext::open(&root).expect("reopen after demote");
    assert!(find_task(&reread2, "TASK-1").is_err());
    assert!(find_task(&reread2, "TASK-2").expect("find TASK-2").dependencies.is_empty());
    assert_eq!(healthy_drafts(&reread2).expect("drafts").len(), 1);

    // 2. Task archive -> restore
    let arch_impact = inspect_lifecycle(&reread2, LifecycleKind::Task, "TASK-2", LifecycleAction::Archive)
        .expect("inspect task archive");
    assert_eq!(arch_impact.id_policy, IdPolicy::Reserved);
    assert_eq!(arch_impact.link_policy, LinkPolicy::Preserved);
    archive_task(&reread2, "TASK-2").expect("archive TASK-2");
    let reread3 = ProjectContext::open(&root).expect("reopen after task archive");
    assert!(find_task(&reread3, "TASK-2").expect("archived task").archived);
    restore_task(&reread3, "TASK-2").expect("restore TASK-2");
    let reread4 = ProjectContext::open(&root).expect("reopen after task restore");
    assert!(!find_task(&reread4, "TASK-2").expect("restored task").archived);

    // 3. Doc archive -> restore
    let doc_store = DocumentStore::from_project(&reread4);
    let doc = doc_store
        .create_document(DocumentCreateInput {
            title: "Architecture Guide".to_string(),
            path: None,
            doc_type: Some("guide".to_string()),
            tags: Some(vec!["s10".to_string()]),
            content: Some("Guide body.".to_string()),
        })
        .expect("create doc");
    let doc_rel = doc_store.content_record_project_path(&doc);
    write_fixture(
        &root,
        "backlog/tasks/task-3 - Doc User.md",
        &format!(
            "---\nid: TASK-3\ntitle: Doc User\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\ndocumentation: [{doc_rel}]\n---\n\n## Description\n\nUses doc.\n"
        ),
    );
    let doc_impact = inspect_lifecycle(&reread4, LifecycleKind::Doc, &doc.id, LifecycleAction::Archive)
        .expect("inspect doc archive");
    assert_eq!(doc_impact.affected_links, vec!["TASK-3"]);
    doc_store.archive_document(&doc.id).expect("archive doc");
    let doc_reread = DocumentStore::from_project(&ProjectContext::open(&root).expect("reopen"));
    assert!(doc_reread.get_document(&doc.id, None).expect("get").expect("some").archived);
    doc_reread.restore_document(&doc.id).expect("restore doc");
    let doc_restored = DocumentStore::from_project(&ProjectContext::open(&root).expect("reopen"))
        .get_document(&doc.id, None)
        .expect("get")
        .expect("some");
    assert!(!doc_restored.archived);
    assert_eq!(doc_restored.id, doc.id);

    // 4. Decision archive -> restore
    let dec_store = DecisionStore::from_project(&reread4);
    let decision = dec_store
        .create_decision(DecisionCreateInput {
            title: "Use S10 Confirmation".to_string(),
            status: Some("accepted".to_string()),
            context: Some("Need safe deletes.".to_string()),
            decision: Some("Require target and effect.".to_string()),
            consequences: Some("No accidental deletes.".to_string()),
            alternatives: None,
        })
        .expect("create decision");
    dec_store.archive_decision(&decision.id).expect("archive decision");
    let dec_reread = DecisionStore::from_project(&ProjectContext::open(&root).expect("reopen"));
    assert!(dec_reread.get_decision(&decision.id).expect("get").expect("some").archived);
    dec_reread.restore_decision(&decision.id).expect("restore decision");
    let dec_restored = DecisionStore::from_project(&ProjectContext::open(&root).expect("reopen"))
        .get_decision(&decision.id)
        .expect("get")
        .expect("some");
    assert!(!dec_restored.archived);
    assert_eq!(dec_restored.id, decision.id);

    // 5. Milestone archive -> restore
    let ms = add_milestone(&reread4, "Release 1", Some("First release"), None).expect("add milestone");
    write_fixture(
        &root,
        "backlog/tasks/task-4 - MS Task.md",
        &format!(
            "---\nid: TASK-4\ntitle: MS Task\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nmilestone: {}\n---\n\n## Description\n\nIn milestone.\n",
            ms.title
        ),
    );
    let ms_impact = inspect_lifecycle(&reread4, LifecycleKind::Milestone, &ms.id, LifecycleAction::Archive)
        .expect("inspect ms archive");
    assert_eq!(ms_impact.affected_links, vec!["TASK-4"]);
    archive_milestone(&reread4, &ms.id).expect("archive milestone");
    assert_eq!(list_archived_milestones(&ProjectContext::open(&root).expect("reopen")).len(), 1);
    restore_milestone(&ProjectContext::open(&root).expect("reopen"), &ms.id).expect("restore milestone");
    let reread5 = ProjectContext::open(&root).expect("reopen");
    assert_eq!(list_active_milestones(&reread5).len(), 1);
    assert_eq!(
        find_task(&reread5, "TASK-4").expect("task 4").milestone.as_deref(),
        Some("Release 1")
    );
}

#[test]
fn ac2_blocks_unconfirmed_delete_and_exposes_reserved_and_linked_task_policy() {
    let (root, project) = temp_project("ac2-policy");
    write_fixture(
        &root,
        "backlog/archive/tasks/task-10 - Archived Target.md",
        "---\nid: TASK-10\ntitle: Archived Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n",
    );
    write_fixture(
        &root,
        "backlog/tasks/task-11 - Linked.md",
        "---\nid: TASK-11\ntitle: Linked\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-10]\n---\n\n## Description\n\nLinked.\n",
    );

    // Reserve TASK-10 with an active claim.
    let claims = FileClaimStore::for_project(&project);
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1_700_000_000);
    let record = claims
        .claim(ClaimRequest {
            scope: "TASK-10".to_string(),
            provider: "compatible-file".to_string(),
            principal: VerifiedPrincipal {
                subject: "agent-alpha".to_string(),
                kind: "local".to_string(),
                account: None,
            },
            lease_ttl_secs: 600,
            now_unix,
            observed_revision: None,
            delegation: None,
            delegator_may: false,
        })
        .expect("claim TASK-10");

    // Inspect exposes real policy: reservation, affected_links, irreversible, blocking reason.
    let impact = inspect_lifecycle(&project, LifecycleKind::Task, "TASK-10", LifecycleAction::Delete)
        .expect("inspect delete");
    assert!(!impact.reversible);
    assert_eq!(impact.id_policy, IdPolicy::Released);
    assert_eq!(impact.link_policy, LinkPolicy::Cleaned);
    assert_eq!(impact.affected_links, vec!["TASK-11"]);
    assert!(impact.reservation.is_some());
    assert_eq!(
        impact.reservation.as_ref().unwrap().holder.as_deref(),
        Some("agent-alpha")
    );
    assert!(!impact.blocking_reasons.is_empty());
    assert!(impact.policy_summary.contains("Active reservation"));

    // Blocked without confirm_effect
    let err = delete_task_confirmed(
        &project,
        "TASK-10",
        &DeleteConfirmation {
            target_id: "TASK-10".to_string(),
            confirm_effect: false,
        },
    )
    .expect_err("must block without confirm_effect");
    assert!(matches!(err, LifecycleError::ConfirmationRequired { .. }));

    // Blocked with wrong target_id
    let err = delete_task_confirmed(
        &project,
        "TASK-10",
        &DeleteConfirmation {
            target_id: "TASK-999".to_string(),
            confirm_effect: true,
        },
    )
    .expect_err("must block mismatched target_id");
    assert!(matches!(err, LifecycleError::ConfirmationRequired { .. }));

    // Blocked while claim reservation is active even if confirmed
    let err = delete_task_confirmed(
        &project,
        "TASK-10",
        &DeleteConfirmation {
            target_id: "TASK-10".to_string(),
            confirm_effect: true,
        },
    )
    .expect_err("must block while reserved");
    assert!(matches!(err, LifecycleError::ConfirmationRequired { .. }));
    assert!(find_task(&project, "TASK-10").is_ok());

    // Release reservation -> confirmed delete succeeds and cleans link
    claims
        .release(&record.token().expect("claim token"))
        .expect("release claim");
    let outcome = delete_task_confirmed(
        &project,
        "TASK-10",
        &DeleteConfirmation {
            target_id: "TASK-10".to_string(),
            confirm_effect: true,
        },
    )
    .expect("confirmed delete succeeds");
    assert_eq!(outcome.task_id, "TASK-10");
    assert_eq!(outcome.cleaned_task_ids, vec!["TASK-11"]);
    assert!(find_task(&project, "TASK-10").is_err());
    assert!(find_task(&project, "TASK-11").expect("TASK-11").dependencies.is_empty());

    // Doc, decision, milestone confirmed deletes block without confirmation
    let doc_store = DocumentStore::from_project(&project);
    let doc = doc_store
        .create_document(DocumentCreateInput {
            title: "Temp Doc".to_string(),
            path: None,
            doc_type: None,
            tags: None,
            content: Some("Body".to_string()),
        })
        .expect("doc");
    doc_store.archive_document(&doc.id).expect("archive doc");
    assert!(delete_document_confirmed(
        &project,
        &doc.id,
        &DeleteConfirmation {
            target_id: doc.id.clone(),
            confirm_effect: false,
        },
    )
    .is_err());
    assert!(delete_document_confirmed(
        &project,
        &doc.id,
        &DeleteConfirmation {
            target_id: doc.id.clone(),
            confirm_effect: true,
        },
    )
    .expect("confirmed doc delete")
    .is_some());

    let dec_store = DecisionStore::from_project(&project);
    let dec = dec_store
        .create_decision(DecisionCreateInput {
            title: "Temp Dec".to_string(),
            status: Some("accepted".to_string()),
            context: None,
            decision: None,
            consequences: None,
            alternatives: None,
        })
        .expect("decision");
    dec_store.archive_decision(&dec.id).expect("archive decision");
    assert!(delete_decision_confirmed(
        &project,
        &dec.id,
        &DeleteConfirmation {
            target_id: "DEC-999".to_string(),
            confirm_effect: true,
        },
    )
    .is_err());
    assert!(delete_decision_confirmed(
        &project,
        &dec.id,
        &DeleteConfirmation {
            target_id: dec.id.clone(),
            confirm_effect: true,
        },
    )
    .expect("confirmed dec delete")
    .is_some());

    let ms = add_milestone(&project, "Temp MS", None, None).expect("ms");
    assert!(remove_milestone_confirmed(
        &project,
        &ms.id,
        TaskHandling::Clear,
        None,
        &DeleteConfirmation {
            target_id: ms.id.clone(),
            confirm_effect: false,
        },
    )
    .is_err());
    remove_milestone_confirmed(
        &project,
        &ms.id,
        TaskHandling::Clear,
        None,
        &DeleteConfirmation {
            target_id: ms.id.clone(),
            confirm_effect: true,
        },
    )
    .expect("confirmed ms remove");
}
