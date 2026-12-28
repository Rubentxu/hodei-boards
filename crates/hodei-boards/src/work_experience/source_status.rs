//! Source and delivery status (HDB-174): per-source sync state
//! the principal may administer, plus the local Git and Boards
//! delivery declarations and per-task session/worktree contexts.
//! Git and Boards states are read independently and never
//! derived from each other.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::git_events::load_git_push_registry;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::FileProposalStore;
use hodei_boards_backlog::task::Task;
use hodei_boards_backlog::workspace::list_task_worktree_manifests;
use hodei_boards_core::{
    BacklogSource, BoardsDeliveryView, ExperienceScope, GitDeliveryView, GitRefView,
    TaskWorkContextView, BOARDS_PENDING, BOARDS_UNKNOWN, GIT_CONFIRMED, GIT_INTEGRATED,
    GIT_REJECTED, GIT_REQUESTED, GIT_UNKNOWN,
};
use serde::Serialize;

use super::local_scope;
use crate::federation::{FederationError, FederationService, IndexState};
use crate::hosted::{HostedAuthorizer, TrustedScope};
use crate::registry::RegistryService;
use crate::task_context;

/// Synchronization state of one visible source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSyncState {
    /// Provider status label (`ok`, `complete`, ...).
    pub status: String,
    /// Last observed source revision, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Observation instant (Unix seconds), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<i64>,
    /// Plain coverage statement (never a server path).
    pub coverage: String,
}

/// One source as the asking principal may see and administer it.
/// Withheld sources never appear here; only their count does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceAdminView {
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Owning source HRN, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hrn: Option<String>,
    /// Scope owning the source.
    pub scope: ExperienceScope,
    /// Whether the principal may read the source.
    pub visible: bool,
    /// Whether the principal may administer (write) the source.
    pub manageable: bool,
    /// Whether the source accepts edits through Boards.
    pub editable: bool,
    /// Synchronization and freshness state.
    pub sync: SourceSyncState,
}

/// The single local source of an opened project.
#[must_use]
pub fn sources_local(project: &ProjectContext) -> Vec<SourceAdminView> {
    let scope = local_scope(project);
    vec![SourceAdminView {
        source_id: scope.source_id.clone(),
        source_hrn: None,
        scope,
        visible: true,
        manageable: true,
        editable: true,
        sync: SourceSyncState {
            status: "complete".to_string(),
            revision: Some(task_context::config_revision(project)),
            observed_at_unix: Some(crate::task_claims::claim_now()),
            coverage: "local source read from the project files at request time".to_string(),
        },
    }]
}

/// Lists the sources the verified principal may see and administer
/// in the hosted federation, with per-source sync state taken
/// from the federation query itself. Sources the principal cannot
/// read are redacted by the query (no id, no HRN) and surface
/// only as an anonymous withheld count.
pub fn visible_sources_hosted(
    federation: &FederationService,
    registry: &RegistryService,
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    now_unix: i64,
) -> Result<(Vec<SourceAdminView>, usize), FederationError> {
    let query = federation.query(context, None, now_unix)?;
    let sources = registry.list_sources(context)?;
    let by_id: BTreeMap<&str, &BacklogSource> = sources
        .iter()
        .map(|source| (source.source_id().as_str(), source))
        .collect();
    let mut views = Vec::new();
    let mut withheld_sources = 0usize;
    for provider in &query.providers {
        let Some(source_id) = &provider.source_id else {
            withheld_sources += 1;
            continue;
        };
        let Some(source) = by_id.get(source_id.as_str()) else {
            continue;
        };
        let project_hrn = registry.find_project_hrn_for_source(context, source.source_id())?;
        let trusted = TrustedScope::new(
            context.account().as_str(),
            project_hrn.clone(),
            source.hrn().clone(),
        )?;
        let manageable = authorizer.can_write_source(context, &trusted);
        let scope = ExperienceScope {
            account: context.account().as_str().to_string(),
            project_id: project_hrn.map(|hrn| hrn.resource_id().to_string()),
            source_id: source_id.clone(),
        };
        views.push(SourceAdminView {
            source_id: source_id.clone(),
            source_hrn: Some(source.hrn().canonical()),
            scope,
            visible: true,
            manageable,
            editable: source.is_editable() && manageable,
            sync: SourceSyncState {
                status: provider.status.as_str().to_string(),
                revision: provider
                    .revision
                    .as_ref()
                    .map(|revision| revision.value().to_string()),
                observed_at_unix: provider.freshness.map(|fresh| fresh.observed_at_unix()),
                coverage: format!(
                    "federation provider {}; withheld items: {}; index: {}",
                    provider.status.as_str(),
                    provider.withheld_items,
                    match provider.index_state {
                        IndexState::Rebuilt => "rebuilt",
                        IndexState::Cached => "cached",
                        IndexState::Unavailable => "unavailable",
                    }
                ),
            },
        });
    }
    views.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    Ok((views, withheld_sources))
}
/// Clone-common Git directory of a checkout, when Git can resolve
/// it. `None` declares the Git surface unobserved, never a state.
fn git_common_dir(root: &Path) -> Option<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .current_dir(root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    }
}

/// Git delivery of one local project from its DIST-GIT3 push
/// registry. The headline is the least-resolved ref state
/// (rejected, then unknown, requested, confirmed, integrated):
/// a lane never reads as published while any recorded ref is
/// unresolved, and every ref keeps its own state alongside.
#[must_use]
pub fn git_delivery_local(project: &ProjectContext) -> GitDeliveryView {
    let Some(common) = git_common_dir(&project.root) else {
        return GitDeliveryView::not_recorded(
            "no Git repository observed for this project; nothing recorded as published",
        );
    };
    match load_git_push_registry(&common) {
        Ok(pushes) if pushes.is_empty() => GitDeliveryView::not_recorded(
            "no Git push recorded for this project; publication is not claimed",
        ),
        Ok(pushes) => {
            let mut refs: Vec<GitRefView> = Vec::new();
            for push in &pushes {
                for record in &push.refs {
                    refs.push(GitRefView {
                        remote_ref: record.remote_ref.clone(),
                        state: record.state.as_str().to_string(),
                        expected_commit: Some(record.expected_commit.clone()),
                    });
                }
            }
            refs.sort_by(|left, right| {
                left.remote_ref
                    .cmp(&right.remote_ref)
                    .then_with(|| left.state.cmp(&right.state))
            });
            refs.dedup();
            let headline = [
                GIT_REJECTED,
                GIT_UNKNOWN,
                GIT_REQUESTED,
                GIT_CONFIRMED,
                GIT_INTEGRATED,
            ]
            .into_iter()
            .find(|candidate| refs.iter().any(|record| record.state == *candidate))
            .unwrap_or(GIT_UNKNOWN)
            .to_string();
            GitDeliveryView {
                state: headline,
                detail: Some(format!(
                    "{} push attempt(s) and {} ref(s) recorded in the Git push registry",
                    pushes.len(),
                    refs.len()
                )),
                refs,
            }
        }
        Err(_) => GitDeliveryView {
            state: GIT_UNKNOWN.to_string(),
            refs: Vec::new(),
            detail: Some("Git push registry could not be read; publication is unknown".to_string()),
        },
    }
}

/// Boards delivery of one local project: preserved drafts and
/// prepared (receipt-less) operations in the proposal sidecar
/// that target this lane's visible tasks are pending in Boards.
/// Anything unreadable declares `unknown` instead of inventing a
/// synced state; a symlink in the sidecar fails closed the same
/// way the store itself refuses it.
#[must_use]
pub fn boards_delivery_local(
    project: &ProjectContext,
    visible_task_ids: &BTreeSet<String>,
) -> BoardsDeliveryView {
    let store = FileProposalStore::for_project(project);
    let root = store.proposals_dir_path();
    let mut pending = 0usize;
    let mut unreadable = false;
    for sub in ["drafts", "operations"] {
        let dir = root.join(sub);
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                        unreadable = true;
                        continue;
                    };
                    if metadata.file_type().is_symlink() || !metadata.is_file() {
                        unreadable = true;
                        continue;
                    }
                    if path.extension().is_none_or(|ext| ext != "json") {
                        continue;
                    }
                    let Ok(content) = std::fs::read_to_string(&path) else {
                        unreadable = true;
                        continue;
                    };
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
                        unreadable = true;
                        continue;
                    };
                    let Some(task_id) = value.get("taskId").and_then(serde_json::Value::as_str)
                    else {
                        continue;
                    };
                    if !visible_task_ids.contains(task_id) {
                        continue;
                    }
                    if sub == "operations"
                        && value.get("state").and_then(serde_json::Value::as_str)
                            != Some("prepared")
                    {
                        continue;
                    }
                    pending += 1;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => unreadable = true,
        }
    }
    if unreadable {
        BoardsDeliveryView {
            state: BOARDS_UNKNOWN.to_string(),
            pending_items: pending,
            detail: Some(
                "Boards pending work could not be fully read; the count shown is partial"
                    .to_string(),
            ),
        }
    } else if pending > 0 {
        BoardsDeliveryView {
            state: BOARDS_PENDING.to_string(),
            pending_items: pending,
            detail: Some(format!(
                "{pending} preserved draft(s) or prepared operation(s) wait in Boards"
            )),
        }
    } else {
        BoardsDeliveryView::synced(
            "no preserved draft or prepared operation pending in Boards for this project",
        )
    }
}

/// Session and worktree context per task from the DIST-WT1
/// manifests of the project's clone-common Git directory. The
/// latest manifest per task wins; its entries are joined into one
/// label (`branch @ worktree (status)` per repository).
#[must_use]
pub fn task_contexts_local(
    project: &ProjectContext,
    tasks: &[Task],
) -> BTreeMap<String, TaskWorkContextView> {
    let mut contexts = BTreeMap::new();
    let Some(common) = git_common_dir(&project.root) else {
        return contexts;
    };
    for task in tasks {
        let Ok(manifests) = list_task_worktree_manifests(&common, &task.id) else {
            continue;
        };
        let Some(manifest) = manifests.last() else {
            continue;
        };
        let worktree = manifest
            .entries
            .iter()
            .map(|entry| {
                format!(
                    "{} @ {} ({})",
                    entry.branch,
                    entry.worktree.display(),
                    entry.status.as_str()
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        contexts.insert(
            task.id.clone(),
            TaskWorkContextView {
                session: Some(manifest.session_id.clone()),
                worktree: Some(worktree),
            },
        );
    }
    contexts
}
