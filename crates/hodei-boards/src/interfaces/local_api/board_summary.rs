//! Board summary read (HDB-357, R11 delivery A).
//!
//! `GET /api/board/summary` answers counters and facets for the
//! caller-visible scope of the served project without downloading
//! whole collections to the client: navigation badges, status
//! columns and actor facets come from this one small document
//! instead of `/api/search`, `/api/tasks` and the four archived
//! collections. The server is the counting authority; the client
//! never derives ids, duplicates or dependencies from a locally
//! held page to paint these numbers.
//!
//! Authorization happens before counting: every corpus passes the
//! same `hosted_visible_*` filters the list/search reads apply, so
//! a withheld record moves no count and appears in no facet. The
//! route itself rides the source-read decision at the host guard,
//! like every other collection route. A gated request without a
//! verified context answers 404 with no counts at all.
//!
//! Partial failures are identified, never silent zeroes: a source
//! whose load fails reports `null` counts plus a `failures` entry
//! naming the source and the error, and `partial` is true. Two
//! sources cannot fail by construction of their loaders (drafts
//! and milestones list infallibly); their counts are therefore
//! always present and are documented as best-effort at the loader.
//!
//! Project identity is never the visible name: the document
//! carries the workspace project key when this state is a
//! workspace project, the canonical root, and the hosted source
//! HRN (or `local`). Two homonymous projects (same name, distinct
//! origins) therefore count separately and key separately in any
//! client cache. Terminal status resolves per project through
//! `is_terminal_status` with that project's own configuration.

use std::collections::HashMap;

use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::Response;
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::decisions::DecisionStore;
use hodei_boards_backlog::documents::DocumentStore;
use hodei_boards_backlog::lifecycle;
use hodei_boards_backlog::milestones;
use hodei_boards_backlog::task::{self, Task};
use serde_json::{json, Map, Value};

use super::{configured_statuses, error_response, hosted_visible_milestones, json_response};

/// Schema version of the summary document.
const SUMMARY_SCHEMA_VERSION: u32 = 1;

/// One named source whose load failed, identified to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SummaryFailure {
    source: &'static str,
    error: String,
}

/// Owned snapshot of one board summary read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BoardSummary {
    /// Workspace project key of this state, when it is one.
    project_id: Option<String>,
    /// Visible project name (display only, never identity).
    project_name: String,
    /// Canonical project root: the local homonym discriminator.
    project_root: String,
    /// Hosted source HRN, or `local` without a gate.
    project_source: String,
    /// Visible active task count, when the load succeeded.
    tasks_active: Option<usize>,
    /// Visible archived task count.
    tasks_archived: Option<usize>,
    /// Visible draft count (infallible loader, best-effort).
    drafts: usize,
    /// Visible active tasks in the project's terminal status.
    tasks_terminal: Option<usize>,
    /// Active minus terminal, when both are known.
    tasks_open: Option<usize>,
    /// Distinct visible active ids occurring more than once.
    duplicate_task_ids: Option<usize>,
    /// Visible active documents.
    documents_active: Option<usize>,
    /// Visible archived documents.
    documents_archived: Option<usize>,
    /// Visible active decisions.
    decisions_active: Option<usize>,
    /// Visible archived decisions.
    decisions_archived: Option<usize>,
    /// Visible active milestones (infallible loader).
    milestones_active: usize,
    /// Visible archived milestones (infallible loader).
    milestones_archived: usize,
    /// Active task counts by configured status, in board order,
    /// with unknown statuses appended alphabetically.
    status_counts: Option<Vec<(String, usize)>>,
    /// Assignee facets over visible active tasks, first-seen order.
    assignee_facets: Option<Vec<(String, usize)>>,
    /// Label facets over visible active tasks, name order.
    label_facets: Option<Vec<(String, usize)>>,
    /// Normalized priority facets over visible active tasks.
    priority_facets: Option<Vec<(String, usize)>>,
    /// Identified source failures, in load order.
    failures: Vec<SummaryFailure>,
    /// Declared budget breach (HDB-370, AC3): when present the
    /// handler answers the typed 503 + `Retry-After` and renders
    /// no counts at all.
    budget_exceeded: Option<super::board_index::BoardBudgetExceeded>,
}

impl BoardSummary {
    /// Sum of the four archived counts, only when all are known:
    /// a partial sum would be a silent false counter.
    fn archived_total(&self) -> Option<usize> {
        Some(
            self.tasks_archived?
                + self.documents_archived?
                + self.decisions_archived?
                + self.milestones_archived,
        )
    }
}

/// Loads and counts the caller-visible summary of the served
/// project. Runs on the bounded list-read pool like the task list
/// (HDB-350): the corpus scan is synchronous file IO.
pub(super) async fn get_board_summary(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    // Fail closed before counting, exactly like the statistics
    // read: a gated state without a verified context must not
    // learn even that the project is empty.
    if state.hosted.is_some() && super::LocalApiState::hosted_context(&context).is_none() {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let blocking_state = state.clone();
    let read = state
        .list_read_pool
        .run(move || read_board_summary(&blocking_state, &context))
        .await;
    match read {
        Ok(summary) => {
            if let Some(exceeded) = &summary.budget_exceeded {
                super::board_index::budget_exceeded_response(exceeded)
            } else {
                json_response(StatusCode::OK, summary_json(&summary))
            }
        }
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "board summary read failed",
        ),
    }
}

/// Counts one visible corpus. Task counts come from the shared
/// incremental index (HDB-370): counters materialized per
/// snapshot in the local profile, the visibility cut applied to
/// indexed rows before counting in the gated one — never a Full
/// load. A budget breach short-circuits to a typed failure with
/// no counts (the handler renders 503 + `Retry-After`). The
/// remaining collections keep their loaders; visibility filtering
/// still happens before any number exists, and the summary
/// carries no per-task verdicts (no claim reads).
pub(super) fn read_board_summary(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
) -> BoardSummary {
    let _latency = state.board_index.metrics().guard("board_summary");
    let project = state.project.read().expect("project lock");
    let mut failures: Vec<SummaryFailure> = Vec::new();
    let configured = configured_statuses(&project);

    let project_root = std::fs::canonicalize(&project.root)
        .unwrap_or_else(|_| project.root.clone())
        .to_string_lossy()
        .into_owned();
    let project_source = state
        .hosted
        .as_ref()
        .map(|gate| gate.scope().source_hrn().to_string())
        .unwrap_or_else(|| "local".to_string());

    if let Err(error) = state
        .board_index
        .ensure_fresh(&project, &configured, &project.config)
    {
        let exceeded = match error {
            super::board_index::BoardIndexError::Budget(exceeded) => exceeded,
        };
        return BoardSummary {
            project_id: state.project_id.clone(),
            project_name: project.config.project_name.clone(),
            project_root,
            project_source,
            tasks_active: None,
            tasks_archived: None,
            drafts: 0,
            tasks_terminal: None,
            tasks_open: None,
            duplicate_task_ids: None,
            documents_active: None,
            documents_archived: None,
            decisions_active: None,
            decisions_archived: None,
            milestones_active: 0,
            milestones_archived: 0,
            status_counts: None,
            assignee_facets: None,
            label_facets: None,
            priority_facets: None,
            failures,
            budget_exceeded: Some(exceeded),
        };
    }

    let data = state.board_index.read_snapshot();
    let gated = state.hosted.is_some();
    let (counted, tasks_active, tasks_archived) = if gated {
        let counted = match data.active_error() {
            Some(error) => {
                failures.push(SummaryFailure {
                    source: "tasks",
                    error: error.to_string(),
                });
                None
            }
            None => {
                let visible =
                    state.hosted_visible_tasks(context, data.active_tasks_cloned());
                let active_count = visible.len();
                let counted = count_active_tasks(&visible, &project);
                Some((counted, active_count))
            }
        };
        let archived_count = match data.archived_error() {
            Some(error) => {
                failures.push(SummaryFailure {
                    source: "archivedTasks",
                    error: error.to_string(),
                });
                None
            }
            None => Some(
                state
                    .hosted_visible_tasks(context, data.archived_tasks_cloned())
                    .len(),
            ),
        };
        let active_count = counted.as_ref().map(|(_, count)| *count);
        (counted.map(|(counted, _)| counted), active_count, archived_count)
    } else {
        let counted = match data.active_error() {
            Some(error) => {
                failures.push(SummaryFailure {
                    source: "tasks",
                    error: error.to_string(),
                });
                None
            }
            None => Some(counts_from_index(data.counters())),
        };
        let archived_count = match data.archived_error() {
            Some(error) => {
                failures.push(SummaryFailure {
                    source: "archivedTasks",
                    error: error.to_string(),
                });
                None
            }
            None => Some(data.archived_count()),
        };
        let active_count = counted.as_ref().map(|_| data.counters().active_count);
        (counted, active_count, archived_count)
    };
    drop(data);

    let drafts = state.hosted_visible_tasks(context, lifecycle::list_drafts(&project));

    let document_store = DocumentStore::from_project(&project);
    let documents_active = match document_store.list_documents() {
        Ok(documents) => Some(
            state
                .hosted_visible_documents(context, &project, documents)
                .len(),
        ),
        Err(error) => {
            failures.push(SummaryFailure {
                source: "documents",
                error: error.to_string(),
            });
            None
        }
    };
    let documents_archived = match document_store.list_archived_documents() {
        Ok(documents) => Some(
            state
                .hosted_visible_documents(context, &project, documents)
                .len(),
        ),
        Err(error) => {
            failures.push(SummaryFailure {
                source: "archivedDocuments",
                error: error.to_string(),
            });
            None
        }
    };

    let decision_store = DecisionStore::from_project(&project);
    let decisions_active = match decision_store.list_decisions() {
        Ok(decisions) => Some(
            state
                .hosted_visible_decisions(context, &project, decisions)
                .len(),
        ),
        Err(error) => {
            failures.push(SummaryFailure {
                source: "decisions",
                error: error.to_string(),
            });
            None
        }
    };
    let decisions_archived = match decision_store.list_archived_decisions() {
        Ok(decisions) => Some(
            state
                .hosted_visible_decisions(context, &project, decisions)
                .len(),
        ),
        Err(error) => {
            failures.push(SummaryFailure {
                source: "archivedDecisions",
                error: error.to_string(),
            });
            None
        }
    };

    let milestones_active = hosted_visible_milestones(
        state,
        &project,
        milestones::list_active_milestones(&project),
    )
    .len();
    let milestones_archived = hosted_visible_milestones(
        state,
        &project,
        milestones::list_archived_milestones(&project),
    )
    .len();

    let (status_counts, assignee_facets, label_facets, priority_facets, terminal, duplicates) =
        match &counted {
            Some(counted) => (
                Some(counted.status_counts.clone()),
                Some(counted.assignee_facets.clone()),
                Some(counted.label_facets.clone()),
                Some(counted.priority_facets.clone()),
                Some(counted.terminal),
                Some(counted.duplicate_ids),
            ),
            None => (None, None, None, None, None, None),
        };

    let tasks_open = match (tasks_active, terminal) {
        (Some(active), Some(terminal)) => Some(active.saturating_sub(terminal)),
        _ => None,
    };

    BoardSummary {
        project_id: state.project_id.clone(),
        project_name: project.config.project_name.clone(),
        project_root,
        project_source,
        tasks_active,
        tasks_archived,
        drafts: drafts.len(),
        tasks_terminal: terminal,
        tasks_open,
        duplicate_task_ids: duplicates,
        documents_active,
        documents_archived,
        decisions_active,
        decisions_archived,
        milestones_active,
        milestones_archived,
        status_counts,
        assignee_facets,
        label_facets,
        priority_facets,
        failures,
        budget_exceeded: None,
    }
}

/// Converts the index's materialized counters into the summary's
/// counting shape (identical fields by construction).
fn counts_from_index(
    counters: &super::board_index::ActiveTaskCounters,
) -> ActiveTaskCounts {
    ActiveTaskCounts {
        status_counts: counters.status_counts.clone(),
        assignee_facets: counters.assignee_facets.clone(),
        label_facets: counters.label_facets.clone(),
        priority_facets: counters.priority_facets.clone(),
        terminal: counters.terminal,
        duplicate_ids: counters.duplicate_ids,
    }
}

/// Counted facets of the visible active tasks.
struct ActiveTaskCounts {
    status_counts: Vec<(String, usize)>,
    assignee_facets: Vec<(String, usize)>,
    label_facets: Vec<(String, usize)>,
    priority_facets: Vec<(String, usize)>,
    terminal: usize,
    duplicate_ids: usize,
}

/// Single-pass counting over the visible active corpus.
///
/// Status buckets follow the configured board order with the
/// project's own spellings (case-insensitive match, like the
/// statistics read); unknown non-empty statuses follow
/// alphabetically and an empty status is not bucketed. Assignee
/// facets mirror the navigation's former client rule: a name is
/// offered even when it only carries draft-status tasks, but its
/// count excludes those tasks. Terminal resolution uses the
/// project's own configuration via `is_terminal_status`.
fn count_active_tasks(
    tasks: &[Task],
    project: &hodei_boards_backlog::project::ProjectContext,
) -> ActiveTaskCounts {
    let configured = configured_statuses(project);
    let mut status_buckets: Vec<(String, usize)> = configured
        .iter()
        .map(|status| (status.clone(), 0))
        .collect();
    let mut unknown_statuses: Vec<(String, usize)> = Vec::new();
    let mut assignees: Vec<(String, usize)> = Vec::new();
    let mut labels: HashMap<String, usize> = HashMap::new();
    let mut priorities: HashMap<String, usize> = HashMap::new();
    let mut terminal = 0usize;
    let mut id_counts: HashMap<&str, usize> = HashMap::new();

    let mut ordered: Vec<&Task> = tasks.iter().collect();
    ordered.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));

    for task in ordered {
        *id_counts.entry(task.id.as_str()).or_default() += 1;
        let status = task.status.trim();
        if !status.is_empty() {
            match status_buckets
                .iter_mut()
                .find(|(configured, _)| configured.trim().eq_ignore_ascii_case(status))
            {
                Some((_, count)) => *count += 1,
                None => match unknown_statuses
                    .iter_mut()
                    .find(|(known, _)| known == status)
                {
                    Some((_, count)) => *count += 1,
                    None => unknown_statuses.push((status.to_string(), 1)),
                },
            }
        }
        if task::is_terminal_status(&task.status, &project.config) {
            terminal += 1;
        }
        let is_draft_status = status.eq_ignore_ascii_case("draft");
        for raw in &task.assignee {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            match assignees.iter_mut().find(|(known, _)| known == name) {
                Some((_, count)) => {
                    if !is_draft_status {
                        *count += 1;
                    }
                }
                None => assignees.push((name.to_string(), usize::from(!is_draft_status))),
            }
        }
        for label in &task.labels {
            let label = label.trim();
            if !label.is_empty() {
                *labels.entry(label.to_string()).or_default() += 1;
            }
        }
        if let Some(priority) = task.priority.as_deref().map(super::normalize_priority) {
            if !priority.is_empty() {
                *priorities.entry(priority).or_default() += 1;
            }
        }
    }

    unknown_statuses.sort_by(|left, right| left.0.cmp(&right.0));
    let mut status_counts = status_buckets;
    status_counts.extend(unknown_statuses);
    let mut label_facets: Vec<(String, usize)> = labels.into_iter().collect();
    label_facets.sort_by(|left, right| left.0.cmp(&right.0));
    let mut priority_facets: Vec<(String, usize)> = priorities.into_iter().collect();
    priority_facets.sort_by(|left, right| left.0.cmp(&right.0));
    let duplicate_ids = id_counts.values().filter(|count| **count > 1).count();

    ActiveTaskCounts {
        status_counts,
        assignee_facets: assignees,
        label_facets,
        priority_facets,
        terminal,
        duplicate_ids,
    }
}

fn facet_json(facets: &Option<Vec<(String, usize)>>, key: &str) -> Value {
    match facets {
        Some(entries) => Value::Array(
            entries
                .iter()
                .map(|(name, count)| json!({ key: name, "count": count }))
                .collect(),
        ),
        None => Value::Null,
    }
}

/// Renders the summary document. `null` always means "source
/// failed, see `failures`", never a measured zero.
fn summary_json(summary: &BoardSummary) -> Value {
    let mut counts = Map::new();
    counts.insert(
        "tasks".to_string(),
        json!({
            "active": summary.tasks_active,
            "archived": summary.tasks_archived,
            "drafts": summary.drafts,
            "terminal": summary.tasks_terminal,
            "open": summary.tasks_open,
            "duplicateIds": summary.duplicate_task_ids,
        }),
    );
    counts.insert(
        "documents".to_string(),
        json!({
            "active": summary.documents_active,
            "archived": summary.documents_archived,
        }),
    );
    counts.insert(
        "decisions".to_string(),
        json!({
            "active": summary.decisions_active,
            "archived": summary.decisions_archived,
        }),
    );
    counts.insert(
        "milestones".to_string(),
        json!({
            "active": summary.milestones_active,
            "archived": summary.milestones_archived,
        }),
    );
    counts.insert("archivedTotal".to_string(), json!(summary.archived_total()));

    let status_counts = match &summary.status_counts {
        Some(entries) => Value::Array(
            entries
                .iter()
                .map(|(status, count)| json!({ "status": status, "count": count }))
                .collect(),
        ),
        None => Value::Null,
    };

    json!({
        "schemaVersion": SUMMARY_SCHEMA_VERSION,
        "project": {
            "id": summary.project_id,
            "name": summary.project_name,
            "root": summary.project_root,
            "source": summary.project_source,
        },
        "counts": Value::Object(counts),
        "statusCounts": status_counts,
        "facets": {
            "assignees": facet_json(&summary.assignee_facets, "name"),
            "labels": facet_json(&summary.label_facets, "label"),
            "priorities": facet_json(&summary.priority_facets, "priority"),
        },
        "partial": !summary.failures.is_empty(),
        "failures": summary.failures.iter().map(|failure| json!({
            "source": failure.source,
            "error": failure.error,
        })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use axum::extract::Extension;
    use hodei_boards_backlog::project::ProjectContext;

    use super::{count_active_tasks, read_board_summary, summary_json};
    use crate::interfaces::local_api::{LocalApiState, DEFAULT_HOSTNAME};

    const CONFIG: &str = "project_name: \"Same Name\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

    fn task_file(id: &str, title: &str, status: &str, assignee: &str, labels: &str) -> String {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: {assignee}\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: {labels}\npriority: High\ndependencies: []\n---\n\n## Description\n\nBody for {title}.\n"
        )
    }

    fn fixture(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb357-{name}-{}-{}",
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
            "archive/docs",
            "archive/decisions",
            "archive/milestones",
            ".locks",
        ] {
            std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
        }
        std::fs::write(backlog.join("config.yml"), CONFIG).expect("config");
        root
    }

    /// Counts, facets, terminal resolution, duplicates and drafts
    /// over a visible corpus with a draft-status task, a duplicated
    /// id and an archived task.
    #[test]
    fn summary_counts_visible_corpus_with_facets_and_duplicates() {
        let root = fixture("counts");
        let backlog = root.join("backlog");
        let write = |dir: &str, name: &str, content: &str| {
            std::fs::write(backlog.join(dir).join(name), content).expect("task file");
        };
        write(
            "tasks",
            "task-1 - One.md",
            &task_file("TASK-1", "One", "To Do", "[Ada]", "[\"backend\"]"),
        );
        write(
            "tasks",
            "task-1 - Dup.md",
            &task_file("TASK-1", "Dup", "done", "[Ada, Bob]", "[]"),
        );
        write(
            "tasks",
            "task-2 - Two.md",
            &task_file("TASK-2", "Two", "In Progress", "[Bob]", "[backend]"),
        );
        write(
            "tasks",
            "task-3 - Drafty.md",
            &task_file("TASK-3", "Drafty", "Draft", "[Carol]", "[]"),
        );
        write(
            "archive/tasks",
            "task-9 - Old.md",
            &task_file("TASK-9", "Old", "Done", "[]", "[]"),
        );

        let project = ProjectContext::open(&root).expect("project");
        let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
        let context: Option<Extension<hodei_authz::VerifiedContext>> = None;
        let summary = read_board_summary(&state, &context);
        let body = summary_json(&summary);

        assert_eq!(body["partial"], false, "{body}");
        assert_eq!(body["counts"]["tasks"]["active"], 4, "{body}");
        assert_eq!(body["counts"]["tasks"]["archived"], 1, "{body}");
        assert_eq!(body["counts"]["tasks"]["terminal"], 1, "{body}");
        assert_eq!(body["counts"]["tasks"]["open"], 3, "{body}");
        assert_eq!(body["counts"]["tasks"]["duplicateIds"], 1, "{body}");
        assert_eq!(body["counts"]["archivedTotal"], 1, "{body}");
        // Configured order with zero buckets, canonical spelling
        // for the lowercase `done` row.
        assert_eq!(
            body["statusCounts"],
            serde_json::json!([
                {"status": "To Do", "count": 1},
                {"status": "In Progress", "count": 1},
                {"status": "Done", "count": 1},
                {"status": "Draft", "count": 1},
            ]),
            "{body}"
        );
        // Carol is offered (draft-status carrier) with count 0.
        assert_eq!(
            body["facets"]["assignees"],
            serde_json::json!([
                {"name": "Ada", "count": 2},
                {"name": "Bob", "count": 2},
                {"name": "Carol", "count": 0},
            ]),
            "{body}"
        );
        assert_eq!(
            body["facets"]["labels"],
            serde_json::json!([{"label": "backend", "count": 2}]),
            "{body}"
        );
        assert_eq!(
            body["facets"]["priorities"],
            serde_json::json!([{"priority": "high", "count": 4}]),
            "{body}"
        );

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Two homonymous projects (same visible name, distinct roots)
    /// carry distinct identities and separate counts.
    #[test]
    fn homonymous_projects_carry_distinct_identity_and_counts() {
        let first_root = fixture("same-a");
        let second_root = fixture("same-b");
        std::fs::write(
            first_root.join("backlog/tasks/task-1 - A.md"),
            task_file("TASK-1", "A", "To Do", "[]", "[]"),
        )
        .expect("task");
        for index in 1..=3 {
            std::fs::write(
                second_root
                    .join("backlog/tasks")
                    .join(format!("task-{index} - B{index}.md")),
                task_file(&format!("TASK-{index}"), "B", "To Do", "[]", "[]"),
            )
            .expect("task");
        }

        let summary_for = |root: &std::path::Path| {
            let project = ProjectContext::open(root).expect("project");
            let state =
                LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
            let context: Option<Extension<hodei_authz::VerifiedContext>> = None;
            summary_json(&read_board_summary(&state, &context))
        };
        let first = summary_for(&first_root);
        let second = summary_for(&second_root);

        assert_eq!(first["project"]["name"], "Same Name");
        assert_eq!(second["project"]["name"], "Same Name");
        assert_ne!(first["project"]["root"], second["project"]["root"]);
        assert_eq!(first["counts"]["tasks"]["active"], 1, "{first}");
        assert_eq!(second["counts"]["tasks"]["active"], 3, "{second}");

        std::fs::remove_dir_all(&first_root).ok();
        std::fs::remove_dir_all(&second_root).ok();
    }

    /// The pure counting half: an empty status is not bucketed and
    /// unknown statuses sort after the configured ones.
    #[test]
    fn counting_skips_empty_status_and_appends_unknowns() {
        let root = fixture("counting");
        let project = ProjectContext::open(&root).expect("project");
        let mut blank = hodei_boards_backlog::task::Task::default();
        blank.id = "TASK-1".to_string();
        blank.status = String::new();
        let mut custom = hodei_boards_backlog::task::Task::default();
        custom.id = "TASK-2".to_string();
        custom.status = "Review".to_string();
        let counted = count_active_tasks(&[blank, custom], &project);
        assert_eq!(counted.status_counts[2], ("Done".to_string(), 0));
        assert_eq!(counted.status_counts[3], ("Review".to_string(), 1));
        assert_eq!(counted.status_counts.len(), 4);
        std::fs::remove_dir_all(&root).ok();
    }

    /// AC3: over the declared corpus budget the summary carries
    /// the typed breach and no counts (the handler renders 503 +
    /// `Retry-After`, never a partial success).
    #[test]
    fn summary_budget_breach_carries_no_counts() {
        let root = fixture("budget");
        let backlog = root.join("backlog");
        for index in 1..=2 {
            std::fs::write(
                backlog
                    .join("tasks")
                    .join(format!("task-{index} - Budget{index}.md")),
                task_file(
                    &format!("TASK-{index}"),
                    &format!("Budget {index}"),
                    "To Do",
                    "[Ada]",
                    "[]",
                ),
            )
            .expect("task file");
        }
        let project = ProjectContext::open(&root).expect("project");
        let mut state =
            LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
        state.board_index = std::sync::Arc::new(
            crate::interfaces::local_api::board_index::BoardIndex::with_budgets(
                crate::interfaces::local_api::board_index::BoardBudgets {
                    max_entries: 1,
                    warm_validation_ms: 250,
                    retry_after_secs: 9,
                },
                std::sync::Arc::new(
                    crate::interfaces::local_api::board_index::BoardMetrics::default(),
                ),
            ),
        );
        let context: Option<Extension<hodei_authz::VerifiedContext>> = None;
        let summary = read_board_summary(&state, &context);
        let exceeded = summary.budget_exceeded.expect("typed budget breach");
        assert_eq!(exceeded.kind, "corpus_entries");
        assert_eq!(exceeded.corpus_entries, 2);
        assert_eq!(exceeded.retry_after_secs, 9);
        assert_eq!(summary.tasks_active, None);
        assert_eq!(summary.tasks_archived, None);
        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }
}
