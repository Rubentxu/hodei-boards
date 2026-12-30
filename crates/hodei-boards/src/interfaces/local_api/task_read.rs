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
use hodei_boards_backlog::documents::Document;
use hodei_boards_backlog::lifecycle;
use hodei_boards_backlog::task::{self, load_archived_tasks, Task};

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
}

impl TaskClaimSummary {
    fn unknown() -> Self {
        Self {
            claim_state: "unknown".to_string(),
            holder_subject: None,
            generation: None,
            lease_expires_at_unix: None,
        }
    }
}

/// Owned snapshot of a filtered task list read.
pub(super) struct TaskListRead {
    /// Selected tasks, in board order.
    pub(super) selected: Vec<Task>,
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
    let claims = list_claim_summaries(state, &project, &selected, &corpus);
    Ok(TaskListRead {
        selected,
        claims,
        metadata,
        corpus,
        config: project.config.clone(),
        source,
        visible_documents,
        prefix,
    })
}

/// Claim summary of every selected task (HDB-336), read through
/// the same local eligibility source as the per-task eligibility
/// endpoint (`explain_task` over the visible corpus, no actor:
/// the list carries no requesting principal, so a live record
/// reads `held-by-other` here exactly as eligibility without an
/// `actor` parameter reports it). One read per selected identity;
/// a failed read degrades that task to `unknown`, never to
/// `free`. The hosted profile composes its claims through the
/// asynchronous journal service, which this synchronous read
/// cannot consult per task, so hosted lists declare `unknown`
/// with nulls instead of guessing or leaking a holder.
pub(super) fn list_claim_summaries(
    state: &LocalApiState,
    project: &hodei_boards_backlog::project::ProjectContext,
    selected: &[Task],
    corpus: &[Task],
) -> HashMap<String, TaskClaimSummary> {
    if state.hosted_gate().is_some() {
        return selected
            .iter()
            .map(|task| (task.id.clone(), TaskClaimSummary::unknown()))
            .collect();
    }
    let now = crate::task_claims::claim_now();
    selected
        .iter()
        .map(|task| {
            let summary = crate::task_claims::explain_task(project, task, corpus, None, now)
                .map(|report| TaskClaimSummary {
                    claim_state: report.claim_state,
                    holder_subject: report.claim_holder_subject,
                    generation: report.claim_generation,
                    lease_expires_at_unix: report.lease_expires_at_unix,
                })
                .unwrap_or_else(|_| TaskClaimSummary::unknown());
            (task.id.clone(), summary)
        })
        .collect()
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
