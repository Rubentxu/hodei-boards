//! Use cases of the task-reading family (HDB-135).
//!
//! Each function loads the caller-visible corpus from the project
//! store, applies the read's own selection and validation, and
//! returns the owned snapshot the representation layer renders.
//! None of them builds HTTP responses or JSON values, and none
//! reimplements the shared metadata cache of R3-07: list reads
//! consume `service_read_metadata` and detail reads consume
//! `detail_read_metadata`, which funnel into the single
//! `ensure_store_loaded` publication path in the parent module.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::Extension;
use axum::http::StatusCode;
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::claims::{claim_summary_fields, ClaimLookup, FileClaimStore};
use hodei_boards_backlog::documents::Document;
use hodei_boards_backlog::lifecycle;
use hodei_boards_backlog::task::{self, load_archived_tasks, ReadinessIndex, Task, TaskReadiness};

use super::{canonical_status_filters, configured_statuses, ensure_prefix_like, LocalApiState};

/// Failure of one task read, already classified for the HTTP layer.
pub(super) struct TaskReadError {
    status: StatusCode,
    message: String,
}

impl TaskReadError {
    fn http(status: StatusCode, message: String) -> Self {
        Self { status, message }
    }

    /// Renders the failure with the shared JSON error shape.
    pub(super) fn into_response(self) -> axum::response::Response {
        super::error_response(self.status, &self.message)
    }
}

/// Claim dimension of one listed task (HDB-336): the same fields
/// and semantics `GET /api/tasks/{id}/eligibility` reports
/// (`claimState`, `claimHolderSubject`, `claimGeneration`,
/// `leaseExpiresAtUnix`). No record reads as `free` with null
/// holder, generation and lease — never an invented empty holder;
/// an unconsultable provider reads as `unknown` with nulls, the
/// fail-closed eligibility state, never as free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TaskClaimSummary {
    pub(super) claim_state: String,
    pub(super) holder_subject: Option<String>,
    pub(super) generation: Option<u64>,
    pub(super) lease_expires_at_unix: Option<i64>,
    /// Executor principal dimension of the claim record (HDB-402):
    /// the holder kind and verified account beside the subject.
    pub(super) holder_kind: Option<String>,
    pub(super) holder_account: Option<String>,
    /// Work session the holder acquired the claim through, when
    /// the reserving surface bound one; never a name.
    pub(super) session_id: Option<String>,
    /// Quarantine and unresolved-operation counts exactly as the
    /// record carries them; `None` only on the `unknown` summary,
    /// where no record could be consulted.
    pub(super) quarantined: Option<bool>,
    pub(super) unresolved_operations: Option<u64>,
    /// Canonical-source revision observed when the claim was
    /// granted. Presentation input for the remote-lag dimension;
    /// comparing it against the current revision belongs to the
    /// board-card projection, never to this read.
    pub(super) observed_revision: Option<String>,
    /// Record status exactly as persisted (`active` or
    /// `released`); `None` when no record backs the summary
    /// (free or unknown). A released tombstone retains
    /// quarantine, holder and observed revision, so the claim
    /// state alone cannot mirror the eligibility freshness:
    /// only the record status separates a quarantined active
    /// claim from a quarantined released tombstone.
    pub(super) record_status: Option<String>,
    /// Last reservation signal the compatible-file provider
    /// persisted: the claim record file's modification stamp,
    /// never derived from the lease. Any rewrite or touch of
    /// the record file refreshes it (on a released tombstone it
    /// stamps the release), so it must never be rendered as
    /// proof that a holder is alive. `None` on the `unknown`
    /// summary and when no record exists.
    pub(super) last_signal_at_unix: Option<i64>,
}

impl TaskClaimSummary {
    fn unknown() -> Self {
        Self {
            claim_state: "unknown".to_string(),
            holder_subject: None,
            generation: None,
            lease_expires_at_unix: None,
            holder_kind: None,
            holder_account: None,
            session_id: None,
            quarantined: None,
            unresolved_operations: None,
            observed_revision: None,
            record_status: None,
            last_signal_at_unix: None,
        }
    }
}

/// Operation counts of one list projection (HDB-349).
///
/// The list read builds its readiness index once over the visible
/// corpus, reads each distinct selected claim identity once, and
/// performs no task-revision reads and no transitive dependents
/// impact: both belong to the full explanation served on demand
/// by the detail/eligibility reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ListOperationCounts {
    /// `ReadinessIndex` constructions over the visible corpus.
    pub(super) readiness_index_builds: usize,
    /// Claim-record reads (one per distinct selected identity).
    pub(super) claim_reads: usize,
    /// Task-revision file reads performed for claim summaries.
    pub(super) task_revision_reads: usize,
    /// Transitive dependents-impact computations.
    pub(super) dependents_impact_calls: usize,
}

/// Owned snapshot of a filtered task list read.
pub(super) struct TaskListRead {
    /// Selected tasks, in board order.
    pub(super) selected: Vec<Task>,
    /// Readiness verdict per selected task, aligned with
    /// `selected` by position, from the one readiness index this
    /// read built over the visible corpus (HDB-349).
    pub(super) readiness: Vec<TaskReadiness>,
    /// Operation counts of this projection (HDB-349).
    pub(super) operation_counts: ListOperationCounts,
    /// Claim summary per selected task id (HDB-336), from the same
    /// eligibility source as `GET /api/tasks/{id}/eligibility`.
    pub(super) claims: HashMap<String, TaskClaimSummary>,
    /// Cached last-modified stamps of the service read.
    pub(super) metadata: Arc<HashMap<String, String>>,
    /// Visible corpus (active plus archived) readiness resolves over.
    pub(super) corpus: Vec<Task>,
    /// Project configuration snapshot for readiness rendering.
    pub(super) config: hodei_boards_backlog::BacklogConfig,
    /// Source marker of this read (`local`, or none across branches).
    pub(super) source: Option<&'static str>,
    /// Documents the caller may see, for reference scrubbing.
    pub(super) visible_documents: Vec<Document>,
    /// Configured task id prefix.
    pub(super) prefix: String,
}

/// Owned snapshot of one task detail read.
pub(super) struct TaskDetailRead {
    /// The resolved active, archived or draft record.
    pub(super) task: Task,
    /// Visible corpus the detail graph and readiness resolve over.
    pub(super) corpus: Vec<Task>,
    /// Corpus withheld references are scrubbed against; the draft
    /// branch extends the corpus with the visible drafts, exactly
    /// like the pre-extraction handler did.
    pub(super) scrub_corpus: Vec<Task>,
    /// Project configuration snapshot for graph rendering.
    pub(super) config: hodei_boards_backlog::BacklogConfig,
    /// Source marker of the branch that resolved (`local`,
    /// `archived`, or none for drafts).
    pub(super) source: Option<&'static str>,
    /// Cached last-modified stamp included by this read, when the
    /// store was cold at its start.
    pub(super) include_last_modified: Option<String>,
    /// Documents the caller may see, for reference scrubbing.
    pub(super) visible_documents: Vec<Document>,
    /// Configured task id prefix.
    pub(super) prefix: String,
}

/// Owned snapshot of a plain task collection read (archived, drafts).
pub(super) struct TaskCollectionRead {
    /// Tasks of the collection, in board order.
    pub(super) tasks: Vec<Task>,
    /// Corpus withheld references are scrubbed against.
    pub(super) corpus: Vec<Task>,
    /// Documents the caller may see, for reference scrubbing.
    pub(super) visible_documents: Vec<Document>,
    /// Configured task id prefix.
    pub(super) prefix: String,
}

/// Parsed `GET /api/tasks` parameters, as decoded by the handler.
pub(super) struct TaskListRequest {
    pub(super) status: Option<String>,
    pub(super) assignee: Option<String>,
    pub(super) parent: Option<String>,
    pub(super) priority: Option<String>,
    pub(super) cross_branch: bool,
    pub(super) exclude_params: Vec<String>,
    pub(super) labels: Vec<String>,
}

/// Lists the tasks matching one parsed request.
///
/// Validation failures keep the pre-extraction order: priority and
/// exclude-status filters are rejected before the parent lookup,
/// and the metadata cache is only touched by a read that passes
/// validation, through the shared service-read path.
pub(super) fn read_task_list(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    request: &TaskListRequest,
) -> Result<TaskListRead, TaskReadError> {
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).map_err(|error| {
        TaskReadError::http(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    })?;
    let mut tasks = tasks;
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let tasks = state.hosted_visible_tasks(context, tasks);

    let priority_options = hodei_boards_backlog::config::priority_options(&project.config);
    let valid_priority_labels = priority_options
        .iter()
        .map(|(label, _)| label.clone())
        .collect::<Vec<_>>()
        .join(", ");
    let priority = match &request.priority {
        Some(raw) => {
            let normalized = super::normalize_priority(raw);
            let resolved = priority_options
                .iter()
                .find(|(_, value)| *value == normalized)
                .map(|(_, value)| value.clone());
            match resolved {
                Some(value) => Some(value),
                None => {
                    return Err(TaskReadError::http(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "Invalid priority filter. Valid values are: {valid_priority_labels}"
                        ),
                    ));
                }
            }
        }
        None => None,
    };

    let statuses = configured_statuses(&project);
    let exclude_status = if request.exclude_params.is_empty() {
        Vec::new()
    } else {
        let (values, invalid, valid) = canonical_status_filters(&request.exclude_params, &statuses);
        if !invalid.is_empty() {
            return Err(TaskReadError::http(
                StatusCode::BAD_REQUEST,
                format!(
                    "Invalid excludeStatus filter: {}. Valid statuses are: {}",
                    invalid.join(", "),
                    valid.join(", ")
                ),
            ));
        }
        values
    };

    let parent_task_id = match request.parent.as_deref() {
        Some(raw) => {
            let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
            match tasks
                .iter()
                .find(|task| task::task_ids_equal(&task.id, raw, prefix))
            {
                Some(task) => Some(task.id.clone()),
                None => {
                    return Err(TaskReadError::http(
                        StatusCode::NOT_FOUND,
                        format!("Parent task {} not found", ensure_prefix_like(raw)),
                    ));
                }
            }
        }
        None => None,
    };

    let status = &request.status;
    let assignee = &request.assignee;
    let labels = &request.labels;
    let selected: Vec<Task> = tasks
        .iter()
        .filter(|task| {
            status
                .as_deref()
                .is_none_or(|value| task.status.trim().eq_ignore_ascii_case(value.trim()))
        })
        .filter(|task| {
            exclude_status.is_empty()
                || !exclude_status
                    .iter()
                    .any(|value| task.status.trim().eq_ignore_ascii_case(value.trim()))
        })
        .filter(|task| {
            assignee.as_deref().is_none_or(|value| {
                task.assignee
                    .iter()
                    .any(|entry| entry.trim().eq_ignore_ascii_case(value.trim()))
            })
        })
        .filter(|task| {
            priority.as_deref().is_none_or(|value| {
                task.priority
                    .as_deref()
                    .is_some_and(|candidate| super::normalize_priority(candidate) == value)
            })
        })
        .filter(|task| {
            if labels.is_empty() {
                return true;
            }
            let task_labels: Vec<String> = task
                .labels
                .iter()
                .map(|label| label.trim().to_lowercase())
                .collect();
            labels
                .iter()
                .any(|label| task_labels.contains(&label.trim().to_lowercase()))
        })
        .filter(|task| {
            parent_task_id.as_deref().is_none_or(|parent| {
                task.parent_task_id.as_deref().is_some_and(|value| {
                    task::task_ids_equal(
                        value,
                        parent,
                        project.config.task_prefix.as_deref().unwrap_or("task"),
                    )
                })
            })
        })
        .cloned()
        .collect();
    let metadata = state.service_read_metadata(&tasks);
    let source = if request.cross_branch {
        Some("local")
    } else {
        None
    };
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let visible_documents = state.hosted_visible_documents_in(context, &project);
    // Readiness resolves dependencies against the same visible
    // corpus as the detail read (active plus archived tasks), so a
    // task reports the same verdict in the list and in its detail.
    let archived =
        state.hosted_visible_tasks(context, load_archived_tasks(&project).unwrap_or_default());
    let mut corpus = tasks;
    corpus.extend(archived);
    // One readiness index per request over the visible corpus
    // (HDB-349): every selected verdict comes from this single
    // construction instead of a linear corpus scan per row.
    let readiness_index = ReadinessIndex::new(&corpus, &project.config);
    let readiness: Vec<TaskReadiness> = selected
        .iter()
        .map(|task| readiness_index.readiness(task, &project.config))
        .collect();
    let (claims, mut operation_counts) = list_claim_summaries_counted(state, &project, &selected);
    operation_counts.readiness_index_builds = 1;
    Ok(TaskListRead {
        selected,
        readiness,
        operation_counts,
        claims,
        metadata,
        corpus,
        config: project.config.clone(),
        source,
        visible_documents,
        prefix,
    })
}

/// Claim summaries of the listed tasks (HDB-336), discarding the
/// operation counts. See [`list_claim_summaries_counted`].
pub(super) fn list_claim_summaries(
    state: &LocalApiState,
    project: &hodei_boards_backlog::project::ProjectContext,
    selected: &[Task],
) -> HashMap<String, TaskClaimSummary> {
    list_claim_summaries_counted(state, project, selected).0
}

/// Batch claim summary of every selected task (HDB-336, HDB-349),
/// with the operation counts of the batch.
///
/// The four summary fields come from the claim records alone,
/// through the same [`claim_summary_fields`] mapping the full
/// eligibility explanation applies (no actor: the list carries
/// no requesting principal, so a live record reads
/// `held-by-other` here exactly as eligibility without an
/// `actor` parameter reports it). Unlike the previous per-row
/// `explain_task` calls, the batch performs no task-revision
/// reads, no dependency resolution and no transitive dependents
/// impact — those belong to the full explanation served on
/// demand by the eligibility endpoint — and it reads each
/// distinct selected identity once, however many rows carry it.
/// A failed read degrades that identity to `unknown`, never to
/// `free`. The hosted profile composes its claims through the
/// asynchronous journal service, which this synchronous read
/// cannot consult, so hosted lists declare `unknown` with nulls
/// instead of guessing or leaking a holder. Claim acquisition
/// is untouched: writes still revalidate the live record under
/// the store mutex.
pub(super) fn list_claim_summaries_counted(
    state: &LocalApiState,
    project: &hodei_boards_backlog::project::ProjectContext,
    selected: &[Task],
) -> (HashMap<String, TaskClaimSummary>, ListOperationCounts) {
    let mut counts = ListOperationCounts::default();
    if state.hosted_gate().is_some() {
        return (
            selected
                .iter()
                .map(|task| (task.id.clone(), TaskClaimSummary::unknown()))
                .collect(),
            counts,
        );
    }
    let store = FileClaimStore::for_project(project);
    let now = crate::task_claims::claim_now();
    let mut summaries: HashMap<String, TaskClaimSummary> = HashMap::new();
    for task in selected {
        if summaries.contains_key(&task.id) {
            continue;
        }
        counts.claim_reads += 1;
        let summary = match store.current(&task.id) {
            Ok(record) => {
                // Executor, quarantine and signal dimensions ride
                // the same single record read (HDB-402); no extra
                // file or revision read is spent here.
                let (
                    holder_kind,
                    holder_account,
                    session_id,
                    quarantined,
                    unresolved,
                    observed,
                    record_status,
                ) = match &record {
                    Some(record) => (
                        record.holder_kind.clone(),
                        record.holder_account.clone(),
                        record.session_id.clone(),
                        Some(record.quarantined),
                        Some(record.unresolved_operations),
                        record.observed_revision.clone(),
                        Some(record.status.clone()),
                    ),
                    None => (None, None, None, Some(false), Some(0), None, None),
                };
                let last_signal_at_unix = if record.is_some() {
                    store.record_last_signal_unix(&task.id)
                } else {
                    None
                };
                let (claim_state, holder_subject, generation, lease_expires_at_unix) =
                    claim_summary_fields(&ClaimLookup::Known(record), None, true, now);
                TaskClaimSummary {
                    claim_state,
                    holder_subject,
                    generation,
                    lease_expires_at_unix,
                    holder_kind,
                    holder_account,
                    session_id,
                    quarantined,
                    unresolved_operations: unresolved,
                    observed_revision: observed,
                    record_status,
                    last_signal_at_unix,
                }
            }
            Err(_) => TaskClaimSummary::unknown(),
        };
        summaries.insert(task.id.clone(), summary);
    }
    (summaries, counts)
}

/// Reads one visible task, archived task or draft by id.
///
/// The branch order, the id equality prefixes and the metadata
/// argument of every branch are the pre-extraction handler's: each
/// branch consumes the detail-read metadata path over the active
/// visible tasks, exactly as before.
pub(super) fn read_task_detail(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    id: &str,
) -> Result<TaskDetailRead, TaskReadError> {
    let project = state.project.read().expect("project lock");
    let tasks = task::load_tasks(&project).map_err(|error| {
        TaskReadError::http(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
    })?;
    let drafts = lifecycle::list_drafts(&project);
    let archived = load_archived_tasks(&project).unwrap_or_default();
    let tasks = state.hosted_visible_tasks(context, tasks);
    let archived = state.hosted_visible_tasks(context, archived);
    let drafts = state.hosted_visible_tasks(context, drafts);
    let mut corpus = tasks.clone();
    corpus.extend(archived.clone());
    let visible_documents = state.hosted_visible_documents_in(context, &project);
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let config = project.config.clone();
    if let Some(task) = tasks
        .iter()
        .find(|task| task::task_ids_equal(&task.id, id, "task"))
    {
        let include_last_modified = state.detail_read_metadata(&tasks, &task.id);
        return Ok(TaskDetailRead {
            task: task.clone(),
            scrub_corpus: corpus.clone(),
            corpus,
            config,
            source: Some("local"),
            include_last_modified,
            visible_documents,
            prefix,
        });
    }
    if let Some(task) = archived
        .iter()
        .find(|task| task::task_ids_equal(&task.id, id, "task"))
    {
        let include_last_modified = state.detail_read_metadata(&tasks, &task.id);
        return Ok(TaskDetailRead {
            task: task.clone(),
            scrub_corpus: corpus.clone(),
            corpus,
            config,
            source: Some("archived"),
            include_last_modified,
            visible_documents,
            prefix,
        });
    }
    if let Some(task) = drafts
        .iter()
        .find(|task| task::task_ids_equal(&task.id, id, "draft"))
    {
        let include_last_modified = state.detail_read_metadata(&tasks, &task.id);
        let mut draft_corpus = corpus.clone();
        draft_corpus.extend(drafts.iter().cloned());
        return Ok(TaskDetailRead {
            task: task.clone(),
            scrub_corpus: draft_corpus,
            corpus,
            config,
            source: None,
            include_last_modified,
            visible_documents,
            prefix,
        });
    }
    Err(TaskReadError::http(
        StatusCode::NOT_FOUND,
        format!("Task {id} not found"),
    ))
}

/// Lists the archived tasks visible to the caller.
pub(super) fn read_archived_tasks(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
) -> TaskCollectionRead {
    let project = state.project.read().expect("project lock");
    let archived = load_archived_tasks(&project).unwrap_or_default();
    let mut tasks = state.hosted_visible_tasks(context, archived);
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut corpus =
        state.hosted_visible_tasks(context, task::load_tasks(&project).unwrap_or_default());
    corpus.extend(tasks.clone());
    let visible_documents = state.hosted_visible_documents_in(context, &project);
    TaskCollectionRead {
        tasks,
        corpus,
        visible_documents,
        prefix,
    }
}

/// Lists the drafts visible to the caller.
pub(super) fn read_drafts(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
) -> TaskCollectionRead {
    let project = state.project.read().expect("project lock");
    let mut drafts = lifecycle::list_drafts(&project);
    drafts.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    let drafts = state.hosted_visible_tasks(context, drafts);
    let mut corpus =
        state.hosted_visible_tasks(context, task::load_tasks(&project).unwrap_or_default());
    corpus.extend(drafts.iter().cloned());
    let visible_documents = state.hosted_visible_documents_in(context, &project);
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    TaskCollectionRead {
        tasks: drafts,
        corpus,
        visible_documents,
        prefix,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use axum::extract::Extension;
    use hodei_authz::VerifiedContext;
    use hodei_boards_backlog::project::ProjectContext;

    use super::{read_task_list, TaskClaimSummary, TaskListRequest};
    use crate::interfaces::local_api::{LocalApiState, DEFAULT_HOSTNAME};

    const CONFIG: &str = "project_name: \"HDB-349 unit\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

    fn task_file(id: &str, title: &str, dependencies: &str) -> String {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\npriority: medium\ndependencies: {dependencies}\n---\n\n## Description\n\nBody.\n"
        )
    }

    fn claim_json(scope: &str, holder: &str, generation: u64, lease: i64) -> String {
        format!(
            "{{\"scope\":\"{scope}\",\"provider\":\"compatible-file\",\
             \"status\":\"active\",\"holder_subject\":\"{holder}\",\
             \"holder_kind\":\"local\",\"holder_account\":null,\
             \"generation\":{generation},\"lease_expires_at_unix\":{lease},\
             \"quarantined\":false,\"unresolved_operations\":0}}"
        )
    }

    /// HDB-349: one list projection builds exactly one readiness
    /// index, reads each distinct claim identity once (including
    /// a duplicated id), and performs no task-revision reads and
    /// no dependents impact. The verdicts and the four claim
    /// fields match the previous per-row computation: readiness
    /// against the linear scan, claims against the values the
    /// full eligibility explanation reports for the same records
    /// (live, expired, corrupt -> unknown, absent -> free).
    #[test]
    fn list_projection_counts_one_index_and_one_read_per_claim_identity() {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb349-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let backlog = root.join("backlog");
        for dir in [
            "tasks",
            "drafts",
            "docs",
            "decisions",
            "milestones",
            "archive/tasks",
            ".locks",
        ] {
            std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
        }
        std::fs::write(backlog.join("config.yml"), CONFIG).expect("config");
        let write_task = |name: &str, content: &str| {
            std::fs::write(backlog.join("tasks").join(name), content).expect("task file");
        };
        // Cycle TASK-1 <-> TASK-2, missing dep, bare alias, and a
        // duplicated TASK-1 id (ambiguous resolution).
        write_task("task-1 - One.md", &task_file("TASK-1", "One", "[TASK-2]"));
        write_task("task-1 - Dup.md", &task_file("TASK-1", "Dup", "[]"));
        write_task("task-2 - Two.md", &task_file("TASK-2", "Two", "[TASK-1]"));
        write_task(
            "task-3 - Three.md",
            &task_file("TASK-3", "Three", "[TASK-9999]"),
        );
        write_task("task-4 - Four.md", &task_file("TASK-4", "Four", "[\"1\"]"));
        let now = crate::task_claims::claim_now();
        let locks = backlog.join(".locks");
        std::fs::write(
            locks.join("claim-task-1.json"),
            claim_json("TASK-1", "Ada", 3, now + 3600),
        )
        .expect("live claim");
        std::fs::write(
            locks.join("claim-task-4.json"),
            claim_json("TASK-4", "Bob", 5, now - 3600),
        )
        .expect("expired claim");
        std::fs::write(locks.join("claim-task-3.json"), "{not json").expect("corrupt claim");

        let project = ProjectContext::open(&root).expect("project");
        let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
        let context: Option<Extension<VerifiedContext>> = None;
        let request = TaskListRequest {
            status: None,
            assignee: None,
            parent: None,
            priority: None,
            cross_branch: true,
            exclude_params: Vec::new(),
            labels: Vec::new(),
        };
        let read = read_task_list(&state, &context, &request)
            .unwrap_or_else(|error| panic!("list read failed: {}", error.message));

        // Five rows, four distinct identities (TASK-1 twice).
        assert_eq!(
            read.selected.len(),
            5,
            "{:?}",
            read.selected.iter().map(|t| &t.id).collect::<Vec<_>>()
        );
        assert_eq!(read.operation_counts.readiness_index_builds, 1);
        assert_eq!(read.operation_counts.claim_reads, 4);
        assert_eq!(read.operation_counts.task_revision_reads, 0);
        assert_eq!(read.operation_counts.dependents_impact_calls, 0);

        // Index verdicts equal the linear-scan verdicts row by row.
        for (task, verdict) in read.selected.iter().zip(&read.readiness) {
            let expected =
                hodei_boards_backlog::task::task_readiness(task, &read.corpus, &read.config);
            assert_eq!(*verdict, expected, "readiness of {}", task.id);
        }

        let summary = |id: &str| -> &TaskClaimSummary {
            read.claims
                .get(id)
                .unwrap_or_else(|| panic!("{id} summary"))
        };
        let live = summary("TASK-1");
        assert_eq!(live.claim_state, "held-by-other");
        assert_eq!(live.holder_subject.as_deref(), Some("Ada"));
        assert_eq!(live.generation, Some(3));
        assert_eq!(live.lease_expires_at_unix, Some(now + 3600));
        // HDB-402 dimensions ride the same one read per identity:
        // holder kind from the record, quarantine counts as stored,
        // and the record-file stamp as the last persisted signal.
        assert_eq!(live.holder_kind.as_deref(), Some("local"));
        assert_eq!(live.holder_account, None);
        assert_eq!(live.session_id, None);
        assert_eq!(live.quarantined, Some(false));
        assert_eq!(live.unresolved_operations, Some(0));
        assert_eq!(live.observed_revision, None);
        assert_eq!(live.record_status.as_deref(), Some("active"));
        assert!(
            live.last_signal_at_unix
                .is_some_and(|stamp| stamp <= now && stamp > now - 3600),
            "live last signal {live:?}"
        );
        let corrupt = summary("TASK-3");
        assert_eq!(corrupt.claim_state, "unknown");
        assert_eq!(corrupt.record_status, None);
        assert_eq!(corrupt.holder_subject, None);
        assert_eq!(corrupt.generation, None);
        assert_eq!(corrupt.lease_expires_at_unix, None);
        let expired = summary("TASK-4");
        assert_eq!(expired.claim_state, "expired");
        assert_eq!(expired.holder_subject.as_deref(), Some("Bob"));
        assert_eq!(expired.generation, Some(5));
        let absent = summary("TASK-2");
        assert_eq!(absent.claim_state, "free");
        assert_eq!(absent.holder_subject, None);
        assert_eq!(absent.generation, None);
        assert_eq!(absent.lease_expires_at_unix, None);
        assert_eq!(absent.holder_kind, None);
        assert_eq!(absent.record_status, None);
        assert_eq!(absent.quarantined, Some(false));
        assert_eq!(absent.unresolved_operations, Some(0));
        assert_eq!(absent.last_signal_at_unix, None);

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// The task-reading family must consume the shared R3-07
    /// metadata publication, never a private copy of the cache.
    #[test]
    fn task_reads_consume_the_shared_metadata_cache() {
        let use_case = include_str!("task_read.rs");
        let handlers = include_str!("routes_tasks.rs");
        // Needles are assembled at runtime so this test's own source
        // does not trip the scan.
        let store_field = ["task", "_metadata"].concat();
        let store_state = ["Task", "MetadataState"].concat();
        for source in [use_case, handlers] {
            assert!(
                !source.contains(&store_field),
                "task reads must not touch the metadata store directly"
            );
            assert!(
                !source.contains(&store_state),
                "task reads must not reimplement the metadata cache"
            );
        }
        assert!(use_case.contains("service_read_metadata"));
        assert!(use_case.contains("detail_read_metadata"));
    }
}
