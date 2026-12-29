//! Source and delivery status (HDB-174): per-source sync state
//! the principal may administer, plus the local Git and Boards
//! delivery declarations and per-task session/worktree contexts.
//! Git and Boards states are read independently and never
//! derived from each other.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::git_events::load_git_push_registry;
use hodei_boards_backlog::project::{checkout_identity_at, ProjectContext};
use hodei_boards_backlog::proposals::FileProposalStore;
use hodei_boards_backlog::repo_registry::load_repositories;
use hodei_boards_backlog::task::Task;
use hodei_boards_backlog::workspace::{
    inspect_task_worktrees, list_task_worktree_manifests, start_task_worktrees, BoardsDirs,
    TaskWorktreeClassification, TaskWorktreeEntryStatus, TaskWorktreeError,
    TaskWorktreeInspectReport, TaskWorktreeRepoRequest, TaskWorktreeStartReport,
    TaskWorktreeStartRequest,
};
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

/// Explicit phase of a multi-repository session operation (HDB-250).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    /// Read-only inspection: never clones repositories or alters worktrees.
    Inspect,
    /// Explicit preparation: creates missing trees and reuses ready ones.
    Prepare,
    /// Explicit recovery: resumes an interrupted preparation preserving local changes.
    Recover,
}

/// Recommended explicit follow-up action derived from read-only inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRecoveryAction {
    /// All bound worktrees are ready and clean.
    None,
    /// Preparation stopped partway; resume explicitly to reuse ready trees.
    ResumePreparation,
    /// Trees have uncommitted local changes that must be preserved.
    PreserveDirty,
    /// A foreign, missing or identity-mismatched tree requires manual review.
    ManualReview,
}

/// Resolved Git checkout identity for the opened project directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCheckoutContext {
    /// Current branch name, when attached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Whether `HEAD` is detached.
    pub detached: bool,
    /// Worktree root resolved by Git, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    /// Per-worktree Git directory, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<PathBuf>,
    /// Clone-common Git directory distinguishing homonym clones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_dir: Option<PathBuf>,
}

/// Read-only view of one repository linked in the local account registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedRepositoryView {
    /// Canonical HRN of the owning project.
    pub project_hrn: String,
    /// Canonical HRN of the repository binding.
    pub binding_hrn: String,
    /// Canonical registered URL (never contains credentials).
    pub canonical_url: String,
    /// Recorded local checkout hint, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    /// Whether the recorded local path currently resolves as a Git checkout.
    pub present_locally: bool,
    /// Current branch observed at `local_path`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_branch: Option<String>,
    /// Clone-common Git directory observed at `local_path`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub common_dir: Option<PathBuf>,
    /// Whether an explicit preparation would need to clone or attach this repo.
    pub clone_required: bool,
}

/// Read-only view of one repository entry inside a task session manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRepoEntryView {
    /// Source checkout top level recorded in the manifest.
    pub source: PathBuf,
    /// Clone-common Git directory (physical identity separating homonyms).
    pub source_common_dir: PathBuf,
    /// Bound linked-worktree destination path.
    pub worktree: PathBuf,
    /// Branch bound by the manifest.
    pub branch: String,
    /// Branch currently observed at `worktree`, when resolvable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_branch: Option<String>,
    /// Manifest lifecycle status (`pending`, `ready`, `failed`, `removed`).
    pub status: String,
    /// Live inspection classification (`ready`, `dirty`, `moved-or-missing`, ...).
    pub classification: String,
    /// Whether clone-common dir, root and branch match the binding.
    pub identity_ok: bool,
    /// Whether Git registers a worktree at `worktree`.
    pub registered: bool,
    /// Git lock reason, when locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked: Option<String>,
    /// Uncommitted `git status --porcelain` entries found in the worktree.
    pub dirty_entries: Vec<String>,
    /// Human-readable classification detail.
    pub detail: String,
}

/// Read-only inspection view of one bound task session (HDB-250).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInspectionView {
    /// Always [`SessionPhase::Inspect`].
    pub phase: SessionPhase,
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor owning the session binding.
    pub actor: String,
    /// Primary project root owning the reservation.
    pub primary_root: PathBuf,
    /// Current reservation holder, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_holder: Option<String>,
    /// Current reservation generation, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim_generation: Option<u64>,
    /// Whether the reservation lease is active at inspection time.
    pub claim_active: bool,
    /// Whether the live reservation matches this manifest.
    pub claim_matches_manifest: bool,
    /// Whether the matching lease expired without confirmed session stop.
    pub expired_unconfirmed: bool,
    /// Recommended explicit follow-up action.
    pub recovery_action: SessionRecoveryAction,
    /// Per-repository inspected entries in manifest order.
    pub entries: Vec<SessionRepoEntryView>,
}

/// Outcome for one repository after explicit preparation or recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPreparationEntry {
    /// Source checkout top level.
    pub source: PathBuf,
    /// Clone-common Git directory (physical identity).
    pub source_common_dir: PathBuf,
    /// Prepared linked-worktree path.
    pub worktree: PathBuf,
    /// Bound branch name.
    pub branch: String,
    /// Entry lifecycle status after preparation/recovery.
    pub status: String,
    /// Whether an existing prepared tree was reused without re-cloning.
    pub reused: bool,
    /// Whether checkout identity verified against clone, root and branch.
    pub identity_ok: bool,
    /// Failure detail when preparation stopped on this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Result of an explicit session preparation or recovery (HDB-250).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPreparationOutcome {
    /// [`SessionPhase::Prepare`] for a fresh start, [`SessionPhase::Recover`] when resumed.
    pub phase: SessionPhase,
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor owning the reservation.
    pub actor: String,
    /// Claim scope reserved in the primary project.
    pub claim_scope: String,
    /// Reservation generation confirmed by this call.
    pub claim_generation: u64,
    /// Whether an existing manifest was resumed.
    pub resumed: bool,
    /// Whether every bound repository ended in `ready` state.
    pub complete: bool,
    /// Per-repository preparation/recovery outcomes.
    pub entries: Vec<SessionPreparationEntry>,
}

/// Read-only multi-repository session overview (HDB-250).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiRepoSessionOverview {
    /// Always [`SessionPhase::Inspect`].
    pub phase: SessionPhase,
    /// Resolved checkout identity for the project root, when inside Git.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout: Option<SessionCheckoutContext>,
    /// Linked repositories from the account registry (read-only).
    pub linked_repositories: Vec<LinkedRepositoryView>,
    /// Inspected DIST-WT1 task sessions for the requested tasks.
    pub sessions: Vec<SessionInspectionView>,
    /// Read-only guarantee: inspection never initiates repository clones.
    pub clones_initiated: bool,
}

fn derive_recovery_action(report: &TaskWorktreeInspectReport) -> SessionRecoveryAction {
    if report.entries.iter().any(|item| {
        matches!(
            item.entry.status,
            TaskWorktreeEntryStatus::Pending | TaskWorktreeEntryStatus::Failed
        )
    }) {
        return SessionRecoveryAction::ResumePreparation;
    }
    if report.entries.iter().any(|item| {
        matches!(
            item.classification,
            TaskWorktreeClassification::Foreign
                | TaskWorktreeClassification::IdentityMismatch
                | TaskWorktreeClassification::MovedOrMissing
        )
    }) {
        return SessionRecoveryAction::ManualReview;
    }
    if report
        .entries
        .iter()
        .any(|item| item.classification == TaskWorktreeClassification::Dirty)
    {
        return SessionRecoveryAction::PreserveDirty;
    }
    SessionRecoveryAction::None
}

fn session_inspection_from_report(report: &TaskWorktreeInspectReport) -> SessionInspectionView {
    let entries = report
        .entries
        .iter()
        .map(|item| SessionRepoEntryView {
            source: item.entry.source.clone(),
            source_common_dir: item.entry.source_common_dir.clone(),
            worktree: item.entry.worktree.clone(),
            branch: item.entry.branch.clone(),
            observed_branch: item
                .identity
                .as_ref()
                .and_then(|identity| identity.branch.clone()),
            status: item.entry.status.as_str().to_string(),
            classification: item.classification.as_str().to_string(),
            identity_ok: item.identity_ok,
            registered: item.registered,
            locked: item.locked.clone(),
            dirty_entries: item.dirty_entries.clone(),
            detail: item.detail.clone(),
        })
        .collect();
    SessionInspectionView {
        phase: SessionPhase::Inspect,
        task_id: report.task_id.clone(),
        session_id: report.session_id.clone(),
        actor: report.actor.clone(),
        primary_root: report.primary_root.clone(),
        claim_holder: report.claim.holder.clone(),
        claim_generation: report.claim.generation,
        claim_active: report.claim.active,
        claim_matches_manifest: report.claim.matches_manifest,
        expired_unconfirmed: report.claim.expired_unconfirmed,
        recovery_action: derive_recovery_action(report),
        entries,
    }
}

fn session_outcome_from_report(report: &TaskWorktreeStartReport) -> SessionPreparationOutcome {
    let complete = report
        .entries
        .iter()
        .all(|entry| entry.status == TaskWorktreeEntryStatus::Ready);
    SessionPreparationOutcome {
        phase: if report.resumed {
            SessionPhase::Recover
        } else {
            SessionPhase::Prepare
        },
        task_id: report.task_id.clone(),
        session_id: report.session_id.clone(),
        actor: report.actor.clone(),
        claim_scope: report.claim_scope.clone(),
        claim_generation: report.claim_generation,
        resumed: report.resumed,
        complete,
        entries: report
            .entries
            .iter()
            .map(|entry| SessionPreparationEntry {
                source: entry.source.clone(),
                source_common_dir: entry.source_common_dir.clone(),
                worktree: entry.worktree.clone(),
                branch: entry.branch.clone(),
                status: entry.status.as_str().to_string(),
                reused: entry.reused,
                identity_ok: entry.identity_ok,
                error: entry.error.clone(),
            })
            .collect(),
    }
}

/// Read-only inspection of repositories linked in the local account
/// registry. Never clones repositories or modifies local checkouts.
pub fn inspect_linked_repositories_local(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
) -> Result<Vec<LinkedRepositoryView>, String> {
    let file = load_repositories(dirs, instance, tenant).map_err(|error| error.to_string())?;
    let views = file
        .records()
        .iter()
        .map(|record| {
            let identity = record
                .local_path
                .as_deref()
                .map(Path::new)
                .and_then(checkout_identity_at);
            let present_locally = identity.is_some();
            LinkedRepositoryView {
                project_hrn: record.project_hrn.clone(),
                binding_hrn: record.binding_hrn.clone(),
                canonical_url: record.canonical_url.clone(),
                local_path: record.local_path.clone(),
                present_locally,
                observed_branch: identity.as_ref().and_then(|id| id.branch.clone()),
                common_dir: identity.and_then(|id| id.common_dir),
                clone_required: !present_locally,
            }
        })
        .collect();
    Ok(views)
}

/// Read-only inspection of one task session binding discovered from
/// `project`'s clone-common Git directory. Never clones repositories
/// or modifies any worktree.
pub fn inspect_task_session_local(
    project: &ProjectContext,
    task_id: &str,
    session_id: Option<&str>,
    now_unix: i64,
) -> Result<SessionInspectionView, TaskWorktreeError> {
    let report = inspect_task_worktrees(project, task_id, session_id, now_unix)?;
    Ok(session_inspection_from_report(&report))
}

/// Read-only multi-repository overview combining checkout identity,
/// linked account repositories (when provided) and all DIST-WT1 task
/// sessions for `tasks`. Never clones repositories or alters trees.
#[must_use]
pub fn inspect_multirepo_sessions_local(
    project: &ProjectContext,
    tasks: &[Task],
    account: Option<(&BoardsDirs, &str, &str)>,
    now_unix: i64,
) -> MultiRepoSessionOverview {
    let checkout = checkout_identity_at(&project.root).map(|identity| SessionCheckoutContext {
        branch: identity.branch,
        detached: identity.detached,
        worktree_root: identity.worktree_root,
        git_dir: identity.git_dir,
        common_dir: identity.common_dir,
    });
    let linked_repositories = account
        .and_then(|(dirs, instance, tenant)| {
            inspect_linked_repositories_local(dirs, instance, tenant).ok()
        })
        .unwrap_or_default();
    let mut sessions = Vec::new();
    if let Some(common) = git_common_dir(&project.root) {
        for task in tasks {
            let Ok(manifests) = list_task_worktree_manifests(&common, &task.id) else {
                continue;
            };
            for manifest in &manifests {
                if let Ok(report) = inspect_task_worktrees(
                    project,
                    &manifest.task_id,
                    Some(&manifest.session_id),
                    now_unix,
                ) {
                    sessions.push(session_inspection_from_report(&report));
                }
            }
        }
    }
    MultiRepoSessionOverview {
        phase: SessionPhase::Inspect,
        checkout,
        linked_repositories,
        sessions,
        clones_initiated: false,
    }
}

/// Explicitly prepares (or resumes) worktrees for a multi-repository
/// task session. Already-prepared trees matching the binding are reused
/// without re-cloning or overwriting local changes.
pub fn prepare_task_session_local(
    project: &ProjectContext,
    request: &TaskWorktreeStartRequest,
) -> Result<SessionPreparationOutcome, TaskWorktreeError> {
    let report = start_task_worktrees(project, request)?;
    Ok(session_outcome_from_report(&report))
}

/// Explicitly recovers an interrupted task session binding from its
/// existing manifest, preserving local changes in already-prepared
/// worktrees and reusing the exact bound repositories and branches.
/// Refuses without changes when the caller is not the owning actor.
pub fn recover_task_session_local(
    project: &ProjectContext,
    task_id: &str,
    session_id: &str,
    actor: &str,
    ttl_secs: i64,
    now_unix: i64,
) -> Result<SessionPreparationOutcome, TaskWorktreeError> {
    let Some(common) = git_common_dir(&project.root) else {
        return Err(TaskWorktreeError::Invalid(
            "project root is not inside a Git repository".to_string(),
        ));
    };
    let manifest = list_task_worktree_manifests(&common, task_id)?
        .into_iter()
        .find(|candidate| candidate.session_id == session_id)
        .ok_or_else(|| TaskWorktreeError::ManifestNotFound {
            task_id: task_id.to_string(),
            session_id: Some(session_id.to_string()),
        })?;
    let actor_trimmed = actor.trim();
    if manifest.actor != actor_trimmed {
        return Err(TaskWorktreeError::SessionMismatch(format!(
            "task {} session {} is bound to actor {}; refusing to recover another agent's session",
            manifest.task_id, manifest.session_id, manifest.actor
        )));
    }
    let worktrees_dir = manifest
        .entries
        .first()
        .and_then(|entry| entry.worktree.parent())
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let request = TaskWorktreeStartRequest {
        task_id: manifest.task_id,
        session_id: manifest.session_id,
        actor: actor_trimmed.to_string(),
        repos: manifest
            .entries
            .into_iter()
            .map(|entry| TaskWorktreeRepoRequest {
                source: entry.source,
                branch: Some(entry.branch),
            })
            .collect(),
        worktrees_dir,
        branch: None,
        ttl_secs,
        now_unix,
    };
    let report = start_task_worktrees(project, &request)?;
    Ok(session_outcome_from_report(&report))
}
