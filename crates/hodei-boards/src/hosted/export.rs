//! Hosted export snapshot with its anonymous coverage declaration.
//! Split verbatim from `hosted.rs` (HDB-157).

use std::collections::BTreeMap;

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use serde_json::{json, Map, Value};

use super::authorization::{HostedAuthorizer, TrustedScope};
use super::corpus::{
    filter_owned, scrub_task_references, FilteredOwned, HostedCorpus, WithheldCounts,
};

/// Coverage declaration of a hosted export (AC4). Counts are anonymous
/// by kind; no withheld identifier, title or path is ever included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportCoverage {
    /// Whether any corpus record was withheld from this principal.
    pub partial: bool,
    /// Effective bundle revision the export was decided under.
    pub bundle_revision: String,
    /// Included counts by kind (`tasks`, `documents`, `decisions`, `milestones`).
    pub included: BTreeMap<String, usize>,
    /// Withheld counts by kind, anonymous.
    pub withheld: WithheldCounts,
}

impl ExportCoverage {
    /// Serializes the coverage declaration.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "partial": self.partial,
            "bundleRevision": self.bundle_revision,
            "included": self.included,
            "withheld": self.withheld.to_json(),
        })
    }
}

/// Hosted export snapshot plus its coverage declaration.
#[derive(Debug, Clone)]
pub struct HostedExport {
    /// Snapshot object in the browser-export shape, filtered.
    pub snapshot: Value,
    /// Anonymous coverage declaration.
    pub coverage: ExportCoverage,
}

/// Builds a hosted export containing only authorized records. Task
/// references to withheld records (dependencies, parent) are scrubbed
/// from serialized task objects, and archived dependency stubs are
/// emitted only for visible archived tasks a visible task depends on.
/// When the principal cannot read the source at all, every corpus
/// record counts as withheld and no section carries content.
#[must_use]
pub fn hosted_export(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    project: &ProjectContext,
    corpus: &HostedCorpus,
) -> HostedExport {
    use crate::interfaces::local_api::{
        snapshot_config_json, snapshot_decision_json, snapshot_document_json,
        snapshot_milestone_json, snapshot_task_json,
    };
    let revision = authorizer.revision();
    let source_visible = authorizer.can_read_source(context, scope);
    let filtered = if source_visible {
        filter_owned(authorizer, context, scope, corpus)
    } else {
        let mut none = FilteredOwned::default();
        none.withheld = WithheldCounts {
            tasks: corpus.tasks.len(),
            documents: corpus.documents.len(),
            decisions: corpus.decisions.len(),
        };
        none
    };
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let active_visible: Vec<&Task> = filtered
        .tasks
        .iter()
        .filter(|task| !task.archived && task.status.trim().to_lowercase() != "draft")
        .collect();
    let visible_ids: Vec<String> = filtered.tasks.iter().map(|task| task.id.clone()).collect();
    let mut task_values: Vec<Value> = Vec::new();
    for task in &active_visible {
        let mut value = snapshot_task_json(task);
        scrub_task_references(&mut value, &visible_ids, &filtered.documents, &prefix);
        task_values.push(value);
    }
    let mut archived_stubs: Vec<Value> = Vec::new();
    if source_visible {
        let wanted: Vec<String> = active_visible
            .iter()
            .flat_map(|task| task.dependencies.iter().cloned())
            .collect();
        for archived_task in &filtered.tasks {
            if archived_task.archived
                && wanted
                    .iter()
                    .any(|dep| task::task_ids_equal(dep, &archived_task.id, &prefix))
            {
                archived_stubs.push(json!({
                    "id": archived_task.id,
                    "status": archived_task.status,
                }));
            }
        }
    }
    let milestones: Vec<Value> = if source_visible {
        // Fourth fix wave (P1-2): milestones are listed here
        // directly from the project, outside the corpus
        // retain, so the same shared canonical criterion
        // filters them at this seam — a symlinked milestone
        // file, or one reached through an escaped container,
        // never enters a hosted export.
        let milestones_dir = project.backlog_path.join("milestones");
        hodei_boards_backlog::milestones::list_active_milestones(project)
            .iter()
            .filter(|milestone| {
                crate::hosted_isolation::file_confined_to_root(
                    &project.root,
                    &milestone.file_path,
                    std::slice::from_ref(&milestones_dir),
                )
            })
            .map(snapshot_milestone_json)
            .collect()
    } else {
        Vec::new()
    };
    let included_tasks = task_values.len();
    let included_documents = filtered.documents.len();
    let included_decisions = filtered.decisions.len();
    let included_milestones = milestones.len();
    let withheld = filtered.withheld;
    let coverage = ExportCoverage {
        partial: !withheld.is_empty(),
        bundle_revision: revision,
        included: BTreeMap::from([
            ("tasks".to_string(), included_tasks),
            ("documents".to_string(), included_documents),
            ("decisions".to_string(), included_decisions),
            ("milestones".to_string(), included_milestones),
        ]),
        withheld,
    };
    let mut snapshot = Map::new();
    snapshot.insert("version".to_string(), json!(env!("CARGO_PKG_VERSION")));
    snapshot.insert(
        "config".to_string(),
        snapshot_config_json(project, !filtered.decisions.is_empty()),
    );
    snapshot.insert("tasks".to_string(), Value::Array(task_values));
    snapshot.insert(
        "archivedDependencyStatuses".to_string(),
        Value::Array(archived_stubs),
    );
    snapshot.insert(
        "docs".to_string(),
        Value::Array(
            filtered
                .documents
                .iter()
                .map(snapshot_document_json)
                .collect(),
        ),
    );
    snapshot.insert(
        "decisions".to_string(),
        Value::Array(
            filtered
                .decisions
                .iter()
                .map(snapshot_decision_json)
                .collect(),
        ),
    );
    snapshot.insert("milestones".to_string(), Value::Array(milestones));
    snapshot.insert("coverage".to_string(), coverage.to_json());
    HostedExport {
        snapshot: Value::Object(snapshot),
        coverage,
    }
}
