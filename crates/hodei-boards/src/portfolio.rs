//! Portfolio use cases shared by CLI and the local API
//! (HDB-41 / UX-03).
//!
//! Every rule (global key, blocker closure without double
//! counting, unknown/stale handling, coverage) lives in the pure
//! `hodei-boards-core::portfolio` module. This adapter only
//! collects already-authorized corpora per source — the local
//! profile reads each project through the same loaders the work
//! experience uses, the hosted gate passes its visibility-filtered
//! corpus — and routes edits back to the single owning source
//! service (`edit_task`, the same confirmed write the task CLI
//! and API use), returning that service's resulting file revision
//! as the receipt. The portfolio keeps no state of its own: no
//! editable copies, no index files, no parallel journal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use hodei_boards_backlog::extension::parse_extension;
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    build_portfolio_view, open_portable_link, receipt_id, ExperienceScope, PortfolioEntry,
    PortfolioError as CorePortfolioError, PortfolioSourceCoverage, PortfolioSourceInput,
    PortfolioSourceState, PortfolioTaskInput, PortfolioView, SourceRevision, WorkFilter,
    DEFAULT_MAX_SOURCE_AGE_SECS, ENTRY_BLOCKED, ENTRY_BLOCKED_UNKNOWN, ENTRY_UNKNOWN,
    PORTFOLIO_SCHEMA_VERSION,
};
use serde::Serialize;

use crate::task_context;
use crate::work_experience::{local_scope, work_inputs};

/// Typed failure of a portfolio request at the application seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortfolioError {
    /// Target absent, withheld, ambiguous or foreign: one
    /// uniform absence, never an existence oracle.
    NotFound,
    /// Caller input is malformed or refused by the owner service.
    Invalid(String),
    /// The task file changed since it was observed (recoverable
    /// by refreshing the portfolio and retrying).
    Conflict(String),
    /// An authorized source could not be read (sanitized).
    Io(String),
}

impl std::fmt::Display for PortfolioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("task not found"),
            Self::Invalid(message) => f.write_str(message),
            Self::Conflict(message) => f.write_str(message),
            Self::Io(message) => write!(f, "portfolio source unavailable: {message}"),
        }
    }
}

impl std::error::Error for PortfolioError {}

impl From<CorePortfolioError> for PortfolioError {
    fn from(error: CorePortfolioError) -> Self {
        match error {
            CorePortfolioError::Invalid => Self::Invalid("portable link is malformed".to_string()),
            CorePortfolioError::NotFound => Self::NotFound,
        }
    }
}

/// Derives a stable coverage identifier for a source root that
/// could not be opened (no project configuration to read).
fn fallback_source_id(root: &Path) -> String {
    let raw = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "source".to_string());
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty()
        || !cleaned
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        "source".to_string()
    } else {
        cleaned
    }
}

fn git_revision(root: &Path) -> Option<SourceRevision> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "HEAD"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    SourceRevision::git_sha(sha, "HEAD").ok()
}

/// Whether the served source path differs from HEAD in the
/// working tree (modified, staged, deleted or untracked
/// content under the backlog directory). Scoped to the
/// source's own backlog path against the repository at
/// `root`, so unrelated dirty paths elsewhere in a larger
/// repository never degrade this source. A root that is not
/// a Git repository (or has no HEAD) is never dirty: there is
/// no declared revision for the served content to diverge
/// from.
///
/// Declaration chosen for this case (documented in the
/// HDB-41 receipt): the revision stays the HEAD SHA and is
/// published with `dirty: true` (coverage `dirty` plus
/// `revision.dirty`), coverage degrades to partial, and the
/// tasks are still served from the working tree. The SHA
/// alone must never be read as claiming the new content:
/// only the pair (SHA, dirty mark) is the served revision.
fn git_working_tree_dirty(root: &Path, backlog_path: &Path) -> bool {
    let scoped = backlog_path
        .strip_prefix(root)
        .ok()
        .filter(|relative| !relative.as_os_str().is_empty())
        .map(|relative| relative.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "--"])
        .arg(&scoped)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output();
    match output {
        Ok(output) => {
            output.status.success() && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
        }
        Err(_) => false,
    }
}

/// Instant at which local sources are observed when loaded:
/// the real clock at load time. View builders take a
/// separate view instant (`now_unix`), so an age over the
/// accepted maximum is a real, degradable property of the
/// observation instead of always zero.
fn load_observed_at_unix() -> i64 {
    crate::task_claims::claim_now()
}

/// Portable incarnation carried by a task file, when its stored
/// identity validates and names this very task.
fn stored_incarnation(task: &Task) -> Option<(String, String, Option<String>)> {
    let bytes = task_context::task_file_bytes(task);
    let content = String::from_utf8_lossy(&bytes);
    let identity = parse_extension(&content)
        .document
        .and_then(|doc| doc.identity)?;
    if identity.validate().is_err() || identity.task_id != task.id {
        return None;
    }
    Some((identity.account, identity.source_id, identity.incarnation))
}

/// Adapts an authorized corpus into portfolio inputs. In the
/// local profile (`identity_override = true`) a valid EXT-01
/// identity supplies the key account/source — that is what makes
/// portable links written in other projects resolve here. In the
/// hosted gate the trusted scope always wins: a file identity can
/// never widen the caller's verified scope, so only an
/// incarnation that belongs to the gate scope is carried.
#[must_use]
pub fn portfolio_task_inputs(
    tasks: &[Task],
    scope: &ExperienceScope,
    identity_override: bool,
) -> Vec<PortfolioTaskInput> {
    let mut inputs = work_inputs(tasks, scope);
    let mut out = Vec::with_capacity(tasks.len());
    for (task, input) in tasks.iter().zip(inputs.iter_mut()) {
        let bytes = task_context::task_file_bytes(task);
        let file_revision = Some(hodei_boards_core::sha256_hex(&bytes));
        let stored = stored_incarnation(task);
        let incarnation = match &stored {
            Some((account, source_id, incarnation)) => {
                if identity_override {
                    input.scope.account = account.clone();
                    input.scope.source_id = source_id.clone();
                    incarnation.clone()
                } else if *account == scope.account && *source_id == scope.source_id {
                    incarnation.clone()
                } else {
                    None
                }
            }
            None => None,
        };
        out.push(PortfolioTaskInput {
            task: input.clone(),
            incarnation,
            file_revision,
        });
    }
    out
}

/// Loads one local project root as a portfolio source observed
/// at `observed_at_unix`. An unreadable root becomes an
/// unavailable source (partial coverage for the rest), never a
/// failed whole view. Reading never writes.
///
/// Two corpus honesty rules apply here, on real surfaces:
///
/// - An absent or illegible corpus (for example
///   `backlog/tasks` replaced by a regular file, which the
///   task loader would otherwise read as an empty directory)
///   is an unavailable source: it contributes zero items only
///   under declared degraded coverage with
///   `failedSources >= 1`, keeping the HEAD revision when one
///   exists — never a silent complete view with zero items.
/// - A Git working tree dirty against HEAD in the source's
///   backlog path is published with the dirty mark (see
///   `git_working_tree_dirty`): tasks are served, coverage
///   is partial, and the HEAD SHA is never presented alone
///   as the revision of the new content.
#[must_use]
pub fn load_source_input(root: &Path, observed_at_unix: i64) -> PortfolioSourceInput {
    let unavailable = |account: String,
                       source_id: String,
                       project_id: Option<String>,
                       revision: Option<SourceRevision>|
     -> PortfolioSourceInput {
        PortfolioSourceInput {
            account,
            source_id,
            project_id,
            source_hrn: None,
            state: PortfolioSourceState::Unavailable,
            revision,
            working_tree_dirty: false,
            observed_at_unix: Some(observed_at_unix),
            withheld_items: 0,
            configured_statuses: Vec::new(),
            terminal_status: None,
            initial_status: None,
            tasks: Vec::new(),
        }
    };
    let project = match ProjectContext::open(root) {
        Ok(project) => project,
        Err(_) => {
            return unavailable(
                task_context::LOCAL_ACCOUNT.to_string(),
                fallback_source_id(root),
                None,
                None,
            );
        }
    };
    let scope = local_scope(&project);
    let revision = git_revision(&project.root);
    if !project.tasks_dir().is_dir() {
        return unavailable(
            scope.account.clone(),
            scope.source_id.clone(),
            scope.project_id.clone(),
            revision,
        );
    }
    let tasks = match task::load_tasks(&project) {
        Ok(tasks) => tasks,
        Err(_) => {
            return unavailable(
                scope.account.clone(),
                scope.source_id.clone(),
                scope.project_id.clone(),
                revision,
            );
        }
    };
    let inputs = portfolio_task_inputs(&tasks, &scope, true);
    // When every portable identity in the source agrees on one
    // account/source, that identity names the source in coverage
    // (it is what portable links from other projects address);
    // otherwise the local scope names it.
    let mut identity_name: Option<(String, String)> = None;
    let mut identity_conflict = false;
    for task in &tasks {
        if let Some((account, source_id, _)) = stored_incarnation(task) {
            match &identity_name {
                None => identity_name = Some((account, source_id)),
                Some((seen_account, seen_source))
                    if *seen_account != account || *seen_source != source_id =>
                {
                    identity_conflict = true;
                }
                _ => {}
            }
        }
    }
    let (account, source_id) = match (identity_name, identity_conflict) {
        (Some((account, source_id)), false) => (account, source_id),
        _ => (scope.account.clone(), scope.source_id.clone()),
    };
    let working_tree_dirty =
        revision.is_some() && git_working_tree_dirty(&project.root, &project.backlog_path);
    PortfolioSourceInput {
        account,
        source_id,
        project_id: scope.project_id.clone(),
        source_hrn: None,
        state: PortfolioSourceState::Ok,
        revision,
        working_tree_dirty,
        observed_at_unix: Some(observed_at_unix),
        withheld_items: 0,
        configured_statuses: project.config.statuses.clone(),
        terminal_status: task::terminal_status(&project.config).map(str::to_string),
        initial_status: task::initial_status(&project.config).map(str::to_string),
        tasks: inputs,
    }
}

/// Builds the local portfolio over explicit project roots (one
/// source per root) at the view instant `now_unix`. Sources are
/// observed at load time (the real clock, captured once for
/// the whole composition), so the view instant is independent:
/// a view instant more than `max_age_seconds` after loading
/// declares every local source stale for real (exercisable
/// through the CLI `--now`/`--max-age` options), while a view
/// at load time is fresh. A root that fails to open degrades
/// to partial coverage; the rest stays useful.
#[must_use]
pub fn portfolio_local(
    roots: &[PathBuf],
    filter: &WorkFilter,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> PortfolioView {
    let observed_at_unix = load_observed_at_unix();
    let sources: Vec<PortfolioSourceInput> = roots
        .iter()
        .map(|root| load_source_input(root, observed_at_unix))
        .collect();
    build_portfolio_view(&sources, filter, now_unix, max_age_seconds)
}

/// Rebuilds the derived portfolio index from scratch (the
/// returned view comes from a fresh derivation over the
/// canonical sources). Rebuilding writes no canonical byte:
/// the index is in-memory only.
#[must_use]
pub fn rebuild_portfolio_local(
    roots: &[PathBuf],
    filter: &WorkFilter,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> PortfolioView {
    let _ = portfolio_local(roots, filter, now_unix, max_age_seconds);
    portfolio_local(roots, filter, now_unix, max_age_seconds)
}

/// Builds the portfolio over one already-authorized corpus (the
/// hosted gate passes its visibility-filtered tasks and trusted
/// scope; withheld tasks are simply absent, so dependencies on
/// them stay unknown, never resolved).
#[must_use]
pub fn portfolio_authorized(
    authorized: &[Task],
    scope: &ExperienceScope,
    configured_statuses: &[String],
    terminal_status: Option<&str>,
    initial_status: Option<&str>,
    filter: &WorkFilter,
    observed_at_unix: i64,
) -> PortfolioView {
    let source = PortfolioSourceInput {
        account: scope.account.clone(),
        source_id: scope.source_id.clone(),
        project_id: scope.project_id.clone(),
        source_hrn: None,
        state: PortfolioSourceState::Ok,
        revision: None,
        working_tree_dirty: false,
        observed_at_unix: Some(observed_at_unix),
        withheld_items: 0,
        configured_statuses: configured_statuses.to_vec(),
        terminal_status: terminal_status.map(str::to_string),
        initial_status: initial_status.map(str::to_string),
        tasks: portfolio_task_inputs(authorized, scope, false),
    };
    build_portfolio_view(
        &[source],
        filter,
        observed_at_unix,
        Some(DEFAULT_MAX_SOURCE_AGE_SECS),
    )
}

/// Opens a portable link over local sources, authorized again at
/// open time; uniform `NotFound` for every non-malformed miss.
pub fn open_link_local(
    roots: &[PathBuf],
    link: &str,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> Result<PortfolioEntry, PortfolioError> {
    let observed_at_unix = load_observed_at_unix();
    let sources: Vec<PortfolioSourceInput> = roots
        .iter()
        .map(|root| load_source_input(root, observed_at_unix))
        .collect();
    open_portable_link(&sources, link, now_unix, max_age_seconds).map_err(PortfolioError::from)
}

/// Report of an edit routed through the portfolio to its owning
/// source: the receipt is minted from the owner service's own
/// resulting revision, and no portfolio state is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioEditReport {
    /// DTO schema version.
    pub schema_version: u32,
    /// Canonical key of the edited task.
    pub canonical_key: String,
    /// Visible task identifier inside the owning source.
    pub task_id: String,
    /// Owning source identifier.
    pub source_id: String,
    /// Owning project identifier, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Title after the edit.
    pub title: String,
    /// Status after the edit.
    pub status: String,
    /// SHA-256 of the canonical file after the owner write.
    pub file_revision: String,
    /// Deterministic receipt identity for the confirmed effect.
    pub receipt_id: String,
    /// Resulting revision (same digest the owner service wrote).
    pub revision: String,
}

/// Routes an edit to the single owning source resolved from the
/// portable link and applies it through that source's own
/// confirmed edit service (`edit_task`: locked, preserving,
/// revision-checked). The portfolio writes nothing itself and
/// keeps no copy: the returned receipt and revision come from
/// the owner write. A link that does not resolve inside exactly
/// one requested source is the uniform `NotFound`.
#[allow(clippy::too_many_arguments)]
pub fn edit_via_portfolio_local(
    roots: &[PathBuf],
    link: &str,
    title: Option<String>,
    status: Option<String>,
    expected_file_revision: Option<String>,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> Result<PortfolioEditReport, PortfolioError> {
    if title.is_none() && status.is_none() {
        return Err(PortfolioError::Invalid(
            "portfolio edit requires a title or status change".to_string(),
        ));
    }
    // Resolve against the whole authorized slice first (uniform
    // absence), then find the single owning root: the entry
    // must resolve inside exactly that root's own source.
    // Sources are observed at load time; `now_unix` remains
    // the view instant for the freshness check, exactly as in
    // `portfolio_local`.
    let observed_at_unix = load_observed_at_unix();
    let sources: Vec<PortfolioSourceInput> = roots
        .iter()
        .map(|root| load_source_input(root, observed_at_unix))
        .collect();
    let entry = open_portable_link(&sources, link, now_unix, max_age_seconds)
        .map_err(PortfolioError::from)?;
    let mut owner_root: Option<PathBuf> = None;
    for (root, source) in roots.iter().zip(sources.iter()) {
        if open_portable_link(
            std::slice::from_ref(source),
            link,
            now_unix,
            max_age_seconds,
        )
        .is_ok()
        {
            if owner_root.is_some() {
                return Err(PortfolioError::NotFound);
            }
            owner_root = Some(root.clone());
        }
    }
    let owner_root = owner_root.ok_or(PortfolioError::NotFound)?;
    let expected = expected_file_revision
        .clone()
        .or_else(|| entry.file_revision.clone());
    if expected_file_revision.is_some()
        && expected_file_revision != entry.file_revision
        && entry.file_revision.is_some()
    {
        return Err(PortfolioError::Conflict(
            "task file changed since it was observed; refresh the portfolio and retry".to_string(),
        ));
    }
    let project = ProjectContext::open(&owner_root)
        .map_err(|_| PortfolioError::Io("owning source unavailable".to_string()))?;
    let input = EditTaskInput {
        title,
        status,
        expected_revision: expected,
        ..EditTaskInput::default()
    };
    let mutated = match edit_task(&project, &entry.task_id, input) {
        Ok(mutated) => mutated,
        Err(MutationError::NotFound { .. }) | Err(MutationError::InvalidId { .. }) => {
            return Err(PortfolioError::NotFound);
        }
        Err(MutationError::TaskChanged { .. }) => {
            return Err(PortfolioError::Conflict(
                "task file changed since it was observed; refresh the portfolio and retry"
                    .to_string(),
            ));
        }
        Err(MutationError::Validation(message)) => return Err(PortfolioError::Invalid(message)),
        Err(MutationError::Ambiguous { .. }) => {
            return Err(PortfolioError::Invalid(
                "task identifier is ambiguous in its owning source; nothing was written"
                    .to_string(),
            ));
        }
        Err(error) => return Err(PortfolioError::Io(error.to_string())),
    };
    let bytes = std::fs::read(&mutated.file_path)
        .map_err(|_| PortfolioError::Io("owning source unavailable".to_string()))?;
    let file_revision = hodei_boards_core::sha256_hex(&bytes);
    let report = PortfolioEditReport {
        schema_version: PORTFOLIO_SCHEMA_VERSION,
        canonical_key: entry.canonical_key.clone(),
        task_id: mutated.task.id.clone(),
        source_id: entry.source_id.clone(),
        project_id: entry.project_id.clone(),
        title: mutated.task.title.clone(),
        status: mutated.task.status.clone(),
        receipt_id: receipt_id("portfolio-edit", &entry.canonical_key, &file_revision),
        revision: file_revision.clone(),
        file_revision,
    };
    drop(mutated);
    Ok(report)
}

/// Plain-text form of a portfolio view: a list/table over the
/// same DTO the JSON surface returns.
#[must_use]
pub fn render_portfolio_plain(view: &PortfolioView) -> String {
    let mut out = format!(
        "Portfolio coverage={} partial={} items={} blocked={} blockedUnknown={} open={} ready={} completed={} uniqueBlockers={} unlockable={}\n",
        view.coverage_status,
        view.partial,
        view.total_items,
        view.blocked_count,
        view.blocked_unknown_count,
        view.open_count,
        view.ready_count,
        view.completed_count,
        view.unique_blocker_count,
        view.unlockable_count
    );
    for source in &view.sources {
        out.push_str(&format!(
            "source {} state={} stale={} dirty={} visible={} withheld={}",
            source.source_id.as_deref().unwrap_or("(redacted)"),
            source.state,
            source.stale,
            source.dirty,
            source.visible_items,
            source.withheld_items
        ));
        if let Some(revision) = &source.revision {
            out.push_str(&format!(" revision={}({})", revision.value, revision.kind));
            if revision.dirty {
                out.push_str("+dirty");
            }
        }
        out.push('\n');
    }
    if view.entries.is_empty() {
        out.push_str("No portfolio items are visible under this coverage.\n");
        return out;
    }
    for entry in &view.entries {
        out.push_str(&format!(
            "- {} [{}] {} ({})\n  link: {}\n",
            entry.canonical_key, entry.state, entry.title, entry.status, entry.deep_link
        ));
        if !entry.transitive_blocker_keys.is_empty() {
            out.push_str(&format!(
                "  blockers: {}\n",
                entry.transitive_blocker_keys.join(", ")
            ));
        }
        if entry.transitive_unknown_count > 0 {
            out.push_str(&format!(
                "  unknownDependencies: {}\n",
                entry.transitive_unknown_count
            ));
        }
        if !entry.unlocks.is_empty() {
            out.push_str(&format!("  unlocks: {}\n", entry.unlocks.join(", ")));
        }
    }
    out
}

/// Plain-text form of one opened portfolio entry.
#[must_use]
pub fn render_portfolio_entry_plain(entry: &PortfolioEntry) -> String {
    format!(
        "{} [{}] {}\nstatus: {}\nlink: {}\ndeepLink: {}\n",
        entry.canonical_key,
        entry.state,
        entry.title,
        entry.status,
        entry.canonical_key,
        entry.deep_link
    )
}

/// Plain-text form of a portfolio edit receipt.
#[must_use]
pub fn render_portfolio_edit_plain(report: &PortfolioEditReport) -> String {
    format!(
        "{} edited={} [{} -> {}]\nreceipt: {}\nrevision: {}\nfileRevision: {}\n",
        report.canonical_key,
        report.task_id,
        report.title,
        report.status,
        report.receipt_id,
        report.revision,
        report.file_revision
    )
}

/// DTO schema version emitted by navigable portfolio statistics (HDB-251 / S21).
pub const STATISTICS_SCHEMA_VERSION: u32 = 1;

/// One navigable indicator bucket inside [`PortfolioStatistics`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatisticsBucket {
    /// Canonical dimension value (status, assignee, team, priority or impediment kind).
    pub key: String,
    /// Human-readable label matching the indicator card.
    pub label: String,
    /// Number of visible items matching this bucket.
    pub count: usize,
    /// Authorized query path that opens the exact items behind this indicator.
    pub query: String,
}

/// One active impediment derived from the authorized portfolio view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatisticsImpediment {
    /// Complete canonical key of the impeded task.
    pub canonical_key: String,
    /// Visible task identifier inside its owning source.
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Current status as written.
    pub status: String,
    /// Impediment class: `blocked`, `blocked-unknown` or `unknown`.
    pub kind: String,
    /// Unique visible unresolved blocker canonical keys.
    pub blocker_keys: Vec<String>,
    /// Number of unresolved, withheld or unreadable dependencies in the closure.
    pub unknown_dependency_count: usize,
    /// Authorized query path to inspect this task's source entry.
    pub query: String,
}

/// Single-aggregate navigable statistics projection over an authorized
/// [`PortfolioView`] (HDB-251 / S21). Always produced in one pass per scope
/// with explicit coverage and review timestamp so partial or failed sources
/// are never misinterpreted as zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioStatistics {
    /// DTO schema version.
    pub schema_version: u32,
    /// Coverage status (`complete`, `partial` or `unknown`).
    pub coverage_status: String,
    /// True whenever any source is unavailable, stale, dirty, limited or denied.
    pub partial: bool,
    /// Sources that failed to read or hit a limit.
    pub failed_sources: usize,
    /// Sources withheld from the caller by authorization.
    pub withheld_sources: usize,
    /// Review instant (Unix seconds) when this aggregate was computed.
    pub reviewed_at_unix: i64,
    /// Review instant formatted in UTC RFC-3339 (`YYYY-MM-DDTHH:MM:SSZ`).
    pub reviewed_at: String,
    /// True when the caller may retry after a partial or failed read.
    pub retryable: bool,
    /// Number of backend aggregates read for this scope (always 1).
    pub aggregate_requests: usize,
    /// Base authorized query path to reopen the full collection.
    pub base_query: String,
    /// Breakdown by status in configured order (plus any extra observed statuses).
    pub status_breakdown: Vec<StatisticsBucket>,
    /// Breakdown by assignee (sorted; `unassigned` included when present).
    pub assignee_breakdown: Vec<StatisticsBucket>,
    /// Breakdown by planning team (sorted; `unassigned` included when present).
    pub team_breakdown: Vec<StatisticsBucket>,
    /// Breakdown by impediment class (`blocked`, `blocked-unknown`, `unknown`).
    pub impediment_breakdown: Vec<StatisticsBucket>,
    /// Active impediments requiring attention (no double counting).
    pub impediments: Vec<StatisticsImpediment>,
    /// Per-source coverage metadata inherited from the portfolio view.
    pub sources: Vec<PortfolioSourceCoverage>,
}

fn pct_encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Formats a Unix timestamp in seconds as UTC `YYYY-MM-DDTHH:MM:SSZ`
/// without external date crates.
#[must_use]
pub fn format_unix_rfc3339(unix_secs: i64) -> String {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn append_query_param(base: &str, key: &str, value: &str) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}{key}={}", pct_encode_query_value(value))
}

/// Builds a single-aggregate navigable statistics projection over an already
/// authorized [`PortfolioView`].
///
/// `assignee_index` maps `(task_id)` or `(source_id, task_id)` to the task's
/// assignees so assignee counts match the visible corpus in one pass without
/// re-reading files or issuing per-card queries.
/// `extra_failed_sources` captures partial read failures outside the portfolio
/// loader (for example, an unreadable archive directory).
#[must_use]
pub fn build_portfolio_statistics(
    view: &PortfolioView,
    configured_statuses: &[String],
    tasks: &[Task],
    base_query: &str,
    reviewed_at_unix: i64,
    extra_failed_sources: usize,
) -> PortfolioStatistics {
    let failed_sources = view.failed_sources + extra_failed_sources;
    let partial = view.partial || extra_failed_sources > 0;
    let coverage_status = if extra_failed_sources > 0 && view.coverage_status == "complete" {
        "partial".to_string()
    } else {
        view.coverage_status.clone()
    };
    let retryable = partial || coverage_status != "complete";

    // Build status breakdown preserving configured statuses first.
    let mut status_counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &view.entries {
        let canonical = configured_statuses
            .iter()
            .find(|status| status.trim().eq_ignore_ascii_case(entry.status.trim()))
            .cloned()
            .unwrap_or_else(|| entry.status.clone());
        *status_counts.entry(canonical).or_insert(0) += 1;
    }
    let mut status_breakdown = Vec::new();
    for status in configured_statuses {
        let count = status_counts.remove(status).unwrap_or(0);
        status_breakdown.push(StatisticsBucket {
            key: status.clone(),
            label: status.clone(),
            count,
            query: append_query_param(base_query, "status", status),
        });
    }
    for (status, count) in status_counts {
        status_breakdown.push(StatisticsBucket {
            key: status.clone(),
            label: status.clone(),
            count,
            query: append_query_param(base_query, "status", &status),
        });
    }

    // Build assignee breakdown from the visible corpus matching portfolio entries.
    let mut task_assignees: BTreeMap<&str, &[String]> = BTreeMap::new();
    for task in tasks {
        task_assignees.insert(task.id.as_str(), task.assignee.as_slice());
    }
    let mut assignee_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut unassigned_count = 0usize;
    for entry in &view.entries {
        match task_assignees.get(entry.task_id.as_str()) {
            Some(assignees) if !assignees.is_empty() => {
                for raw in *assignees {
                    let trimmed = raw.trim();
                    if !trimmed.is_empty() {
                        *assignee_counts.entry(trimmed.to_string()).or_insert(0) += 1;
                    }
                }
            }
            _ => unassigned_count += 1,
        }
    }
    let mut assignee_breakdown: Vec<StatisticsBucket> = assignee_counts
        .into_iter()
        .map(|(assignee, count)| StatisticsBucket {
            query: append_query_param(base_query, "assignee", &assignee),
            label: assignee.clone(),
            key: assignee,
            count,
        })
        .collect();
    if unassigned_count > 0 {
        assignee_breakdown.push(StatisticsBucket {
            key: "unassigned".to_string(),
            label: "Unassigned".to_string(),
            count: unassigned_count,
            query: append_query_param(base_query, "unassignedAssignee", "true"),
        });
    }

    // Build team breakdown from planning metadata carried by PortfolioEntry.
    let mut team_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut no_team_count = 0usize;
    for entry in &view.entries {
        match entry.team.as_deref().map(str::trim) {
            Some(team) if !team.is_empty() => {
                *team_counts.entry(team.to_string()).or_insert(0) += 1;
            }
            _ => no_team_count += 1,
        }
    }
    let mut team_breakdown: Vec<StatisticsBucket> = team_counts
        .into_iter()
        .map(|(team, count)| StatisticsBucket {
            query: append_query_param(base_query, "team", &team),
            label: team.clone(),
            key: team,
            count,
        })
        .collect();
    if no_team_count > 0 && !team_breakdown.is_empty() {
        team_breakdown.push(StatisticsBucket {
            key: "unassigned".to_string(),
            label: "Unassigned".to_string(),
            count: no_team_count,
            query: append_query_param(base_query, "unassignedTeam", "true"),
        });
    }

    // Build impediment breakdown and list directly from PortfolioView entries.
    let mut blocked_count = 0usize;
    let mut blocked_unknown_count = 0usize;
    let mut unknown_count = 0usize;
    let mut impediments = Vec::new();
    for entry in &view.entries {
        let is_impediment = matches!(
            entry.state.as_str(),
            ENTRY_BLOCKED | ENTRY_BLOCKED_UNKNOWN | ENTRY_UNKNOWN
        );
        if !is_impediment {
            continue;
        }
        match entry.state.as_str() {
            ENTRY_BLOCKED => blocked_count += 1,
            ENTRY_BLOCKED_UNKNOWN => blocked_unknown_count += 1,
            ENTRY_UNKNOWN => unknown_count += 1,
            _ => {}
        }
        impediments.push(StatisticsImpediment {
            canonical_key: entry.canonical_key.clone(),
            task_id: entry.task_id.clone(),
            title: entry.title.clone(),
            status: entry.status.clone(),
            kind: entry.state.clone(),
            blocker_keys: entry.transitive_blocker_keys.clone(),
            unknown_dependency_count: entry.transitive_unknown_count,
            query: append_query_param(base_query, "key", &entry.canonical_key),
        });
    }
    let impediment_breakdown = vec![
        StatisticsBucket {
            key: ENTRY_BLOCKED.to_string(),
            label: "Blocked".to_string(),
            count: blocked_count,
            query: append_query_param(base_query, "impediment", ENTRY_BLOCKED),
        },
        StatisticsBucket {
            key: ENTRY_BLOCKED_UNKNOWN.to_string(),
            label: "Blocked (unknown dependency)".to_string(),
            count: blocked_unknown_count,
            query: append_query_param(base_query, "impediment", ENTRY_BLOCKED_UNKNOWN),
        },
        StatisticsBucket {
            key: ENTRY_UNKNOWN.to_string(),
            label: "Unknown dependency state".to_string(),
            count: unknown_count,
            query: append_query_param(base_query, "impediment", ENTRY_UNKNOWN),
        },
    ];

    PortfolioStatistics {
        schema_version: STATISTICS_SCHEMA_VERSION,
        coverage_status,
        partial,
        failed_sources,
        withheld_sources: view.withheld_sources,
        reviewed_at_unix,
        reviewed_at: format_unix_rfc3339(reviewed_at_unix),
        retryable,
        aggregate_requests: 1,
        base_query: base_query.to_string(),
        status_breakdown,
        assignee_breakdown,
        team_breakdown,
        impediment_breakdown,
        impediments,
        sources: view.sources.clone(),
    }
}
