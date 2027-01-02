//! Stable cursor pages of light board and history cards (HDB-359,
//! R11 delivery C).
//!
//! Two routes serve one shared page contract without disturbing
//! `/api/tasks` or `/api/search`:
//!
//! - `GET /api/board/cards?statusId=...&limit=20&after=...` — active
//!   tasks of one board column (or all columns when `statusId` is
//!   omitted), ordered by configured-status position, then manual
//!   position (`ordinal`, tasks without one last), then the oracle
//!   task-id order, then file name. The file name is the final
//!   tiebreak so duplicate ids (which the corpus tolerates) still
//!   form a total order: no page can skip or repeat a row when
//!   positions tie. The one exception is a single-column request
//!   for the project's terminal status (the Done column): that
//!   column reads newest completion first (`completed_at`
//!   descending, unstamped rows last, identity tiebreak), because
//!   the board's finished column is a recency view with no manual
//!   reordering. Its cursor fingerprint binds that order, so a
//!   cursor issued for the manual order never paginates it.
//! - `GET /api/history/tasks?scope=all|completed|archived&from=...&until=...&q=...&assignee=...&tag=...&milestone=...&unknownDate=0|1&tzOffsetMinutes=...&limit=20&after=...`
//!   — finished work, newest first (HDB-361 adds the combined
//!   filters the integrated history view needs: case-insensitive
//!   substring `q` over id and title, exact `assignee` and `tag`
//!   matches, exact `milestone` match — the card-light projection
//!   retains the milestone scalar — and `unknownDate=1` for the
//!   Unknown-only universe). `completed` is the set of active
//!   tasks in the project's terminal status (`is_terminal_status`
//!   per project); `archived` is the archived set; `all` (default)
//!   is their union. A task lives in exactly one source directory,
//!   so a closure that is later archived appears once — in the
//!   archived group, dated by its archive stamp. A reopened task
//!   leaves the terminal status (and clears its completion stamp
//!   on the shared write path), so it leaves the history.
//!
//! The event date of a history row comes from
//! `task::history_stamp`: archived tasks date by `archived_at`,
//! completed tasks by `completed_at`. Absence of the stamp is
//! `Unknown`: the row sorts after every dated row (identity
//! tiebreak), carries `eventTime: null`, is excluded whenever a
//! `from`/`until` range is present, and is includable by omitting
//! the range. Contract nuance, inherited from HDB-358 and stated
//! deliberately: a legacy archived task that has `completed_at` but
//! no `archived_at` reads as `Unknown` — there is no fallback to
//! the completion stamp, because the archive transition is the one
//! that dates the archived group. An unparseable stored stamp also
//! reads as `Unknown`.
//!
//! Date bounds accept an ISO date or a UTC instant
//! (`2026-01-31T12:00:00Z`, offsets allowed). `from` is inclusive;
//! `until` as a date expands to the whole natural day — exclusive
//! at the next midnight (semi-open interval) — while as an instant
//! it is inclusive. Bounds compare against the stored instant,
//! never against `updated_date` or file mtimes.
//!
//! Natural days need a zone, and the project configuration carries
//! none (verified on `BacklogConfig` for this delivery): date-only
//! bounds therefore expand in the fixed offset named by
//! `tzOffsetMinutes` (minutes east of UTC, -840..=840, default 0 —
//! the server's UTC). The web sends its browser offset so presets
//! count natural days in the reader's zone and declares that zone
//! in the UI; an instant bound is absolute and ignores the offset.
//! The cursor fingerprint binds the RESOLVED range (microsecond
//! bounds, `until` canonicalized to its exclusive bound), not the
//! raw spelling, so `from=2026-01-01` at offset 0 and
//! `from=2026-01-01T00:00:00Z` — or `until=2026-01-31` and
//! `until=2026-01-31T23:59:59.999999Z` — share one fingerprint,
//! while any bound that resolves differently (other zone, other
//! day, inclusive midnight) stays foreign (400).
//! `unknownDate=1` selects only Unknown rows and cannot combine
//! with `from`/`until` (400).
//!
//! The cursor is opaque hex (JSON inside, no alphabet surprises in
//! a query string) and binds, through a SHA-256 fingerprint, the
//! route, the project identity (workspace key, canonical root and
//! hosted source — never the visible name), the visible scope
//! (verified principal when gated), every filter and the order.
//! It also carries the `snapshotRevision` it was issued under: a
//! SHA-256 over the visible, filtered universe (origin directory,
//! file name and file stamp per row) plus the configured statuses.
//! Three rule outcomes are tested contract, not accidents:
//!
//! - A cursor whose fingerprint does not match this request (other
//!   route, project, principal, filter or order) or that does not
//!   decode is rejected with 400 and never paginates.
//! - When the revision moved but the anchor identity (origin
//!   directory, id, file name) still resolves in the current
//!   universe, the page re-anchors by identity: it returns the
//!   rows after the anchor in the CURRENT snapshot, with the new
//!   `snapshotRevision` and `reanchored: true`. When the anchor no
//!   longer resolves (deleted, moved out of the filter, withheld),
//!   the answer is 409 stale cursor. A page is never assembled
//!   from two snapshots and a `nextCursor` always names the
//!   revision of the page that issued it.
//! - Consumer obligation on `reanchored: true`: the page resumes
//!   in the CURRENT snapshot, so rows inserted, deleted or moved
//!   across the anchor between snapshots can shift the window; a
//!   traversal spanning a revision change can then skip or repeat
//!   rows across the seam. A consumer that needs a walk guaranteed
//!   gapless and repeat-free MUST restart the traversal from the
//!   first page whenever a page answers `reanchored: true` (the
//!   history UI delivery, HDB-360, owns that restart). The notice
//!   is the contract: re-anchoring is announced, never silent.
//!
//! Authorization runs before counting and projecting, through the
//! same `hosted_visible_tasks` cut as the board summary: a gated
//! request without a verified context answers 404 with no counts.
//! `totalVisible` is the size of the authorized, filtered universe,
//! independent of the page downloaded.
//!
//! Paginate before enriching (HDB-349/350 discipline): the shared
//! incremental index (HDB-370, `board_index`) is stamp-validated
//! through the bounded pool, the page is windowed over borrowed
//! indexed rows, and only the rows on the page pay for enrichment
//! — claim summaries read once per distinct page id. The measured
//! split (`TaskCardLoadStats` plus claim reads) is asserted in
//! tests: validation stats every entry but opens Markdown only
//! for files whose stamp moved (or the one cold build per
//! process, in hosted mode too — see the index module contract).
//!
//! Every board card also carries a `workDistribution` block
//! (HDB-402) keeping the work dimensions separate for Studio:
//! `responsible` is the task assignee list, `executor` is the
//! last holder recorded on the claim record (subject, kind,
//! account, session) or null, `status` mirrors the card status,
//! `reservation` carries the claim state with generation, lease,
//! quarantine and unresolved counts, `lastSignalAtUnix` is the
//! compatible-file provider's last persisted reservation signal
//! (its record file stamp, null when no record was consulted),
//! and `remoteFreshness` mirrors the eligibility freshness:
//! `expired` on an expired claim, `stale` when the revision
//! observed at claim time no longer matches the current task
//! revision (equal reads `fresh`), `fresh` on an active record
//! with no revision pair, otherwise `unknown`. The current
//! revision is read only for a page row whose claim observed
//! one, so the paginate-before-enriching split above still
//! holds. The block is null on history rows, which carry no
//! live claim. Rendering and keyboard navigation of these
//! dimensions in Studio are not part of this contract.
//!
//! Two consumer warnings are part of the contract. `executor`
//! names the last recorded holder: it is a live executor only
//! when `reservation.state` backs a live hold
//! (`held-by-you`/`held-by-other`); on `expired` or `released`
//! states it merely retains the last holder (exactly as
//! `claimSummary` retains the holder subject), and on
//! `quarantined` the reservation is blocked pending
//! reconciliation — no consumer may render it as currently
//! executing outside a live hold. `lastSignalAtUnix` is a file
//! modification stamp, never a liveness signal: any rewrite or
//! touch of the record file refreshes it, and on a released
//! tombstone it stamps the release, so no consumer may paint
//! it as proof that a holder is alive.
//!
//! Out of scope, by design and declared in HDB-361: the separate
//! all-events audit view. The lifecycle model carries a `journal`
//! stamp origin, but no writer in this tree produces it (verified:
//! no non-test code stamps `Journal`), and a re-close overwrites
//! the single vigente stamp — without a transition journal there
//! is no honest complete audit to serve, so none is simulated.
//! The history rows themselves carry the vigente stamps only.

use axum::extract::{Extension, RawQuery, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::task::{Task, TaskCardLoadStats};
use serde_json::{json, Value};

use super::task_read::{list_claim_summaries_counted, TaskClaimSummary};
use super::{configured_statuses, error_response, json_response, query_first, query_pairs};
use crate::query_core::{
    checklist_counts, parse_date_range, parse_instant_micros, parse_limit_value,
    parse_tz_offset_minutes, parse_unknown_date, BoardCardsRequest, CorePage, HistoryScope,
    HistoryTasksRequest, QueryError, QueryIdentity,
};

#[allow(unused_imports)]
use crate::query_core::{parse_history_scope};

/// Failure of one card page read, already classified for HTTP.
#[derive(Debug)]
pub(super) struct CardPageError {
    status: StatusCode,
    message: String,
    /// `Retry-After` seconds, on budget-exceeded failures only.
    retry_after_secs: Option<u64>,
    /// Typed budget object, on budget-exceeded failures only.
    budget: Option<Value>,
}

impl CardPageError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
            retry_after_secs: None,
            budget: None,
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
            retry_after_secs: None,
            budget: None,
        }
    }

    /// Typed budget-exceeded failure (HDB-370, AC3): 503 with a
    /// `Retry-After` header and the budget numbers; the client
    /// shows the error and must not claim a page succeeded.
    fn budget(exceeded: super::board_index::BoardBudgetExceeded) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: exceeded.message(),
            retry_after_secs: Some(exceeded.retry_after_secs),
            budget: Some(exceeded.to_json()),
        }
    }

    /// Renders the failure with the shared JSON error shape, or
    /// the typed budget shape when this is a budget failure.
    pub(super) fn into_response(self) -> Response {
        if let (Some(retry_after), Some(budget)) = (self.retry_after_secs, &self.budget) {
            let body = json!({
                "error": self.message,
                "code": "HDB370_BUDGET_EXCEEDED",
                "budget": budget,
            });
            return (
                self.status,
                [
                    (header::CONTENT_TYPE, "application/json;charset=utf-8"),
                    (header::RETRY_AFTER, retry_after.to_string().as_str()),
                ],
                body.to_string(),
            )
                .into_response();
        }
        error_response(self.status, &self.message)
    }
}

fn index_error(error: super::board_index::BoardIndexError) -> CardPageError {
    match error {
        super::board_index::BoardIndexError::Budget(exceeded) => CardPageError::budget(exceeded),
    }
}

impl From<QueryError> for CardPageError {
    fn from(error: QueryError) -> Self {
        Self {
            status: StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            message: error.message().to_string(),
            retry_after_secs: None,
            budget: None,
        }
    }
}

pub(super) type CardPageResult<T> = Result<T, CardPageError>;

/// One light card, projected from a card-light task. Only the page
/// being served pays for this projection plus its claim summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CardSummary {
    pub(super) project: String,
    pub(super) source: String,
    pub(super) id: String,
    pub(super) title: String,
    pub(super) status: String,
    pub(super) assignee: Vec<String>,
    pub(super) tags: Vec<String>,
    /// Milestone scalar retained by the card-light projection;
    /// `None` when the task names no milestone.
    pub(super) milestone: Option<String>,
    pub(super) checklist_done: usize,
    pub(super) checklist_total: usize,
    /// Live claim dimension on board cards; `None` (JSON null) on
    /// history rows, which carry no live claim.
    pub(super) claim: Option<TaskClaimSummary>,
    /// Remote lag of the claim holder against the current task
    /// revision (HDB-402): `fresh`, `stale`, `expired` or
    /// `unknown`, mirroring the eligibility freshness.
    pub(super) remote_freshness: String,
    /// Lifecycle event instant as stored; `null` when unknown.
    pub(super) event_time: Option<String>,
}

/// Owned snapshot of one card page plus its measured cost.
#[derive(Debug)]
pub(super) struct CardPageRead {
    pub(super) items: Vec<CardSummary>,
    pub(super) total_visible: usize,
    pub(super) next_cursor: Option<String>,
    pub(super) snapshot_revision: String,
    pub(super) reanchored: bool,
    /// Measured cost of this read's index freshness pass (AC2
    /// split, HDB-370): entries stat-validated, Markdown opens
    /// spent on moved files, entries served without an open.
    /// Read by the measurement tests; not serialized.
    #[allow(dead_code)]
    pub(super) load_stats: TaskCardLoadStats,
    /// Claim-record reads spent enriching this page (AC2 split).
    /// Read by the measurement tests; not serialized.
    #[allow(dead_code)]
    pub(super) claim_reads: usize,
}

fn source_of(task: &Task) -> &'static str {
    if task.archived {
        "archived"
    } else {
        "local"
    }
}

/// Canonical project identity shared with the board summary:
/// workspace key when present, canonical root and hosted source.
/// The visible name is never identity.
fn project_identity(
    state: &super::LocalApiState,
    project: &hodei_boards_backlog::project::ProjectContext,
) -> (String, String, String) {
    let root = std::fs::canonicalize(&project.root)
        .unwrap_or_else(|_| project.root.clone())
        .to_string_lossy()
        .into_owned();
    let source = state
        .hosted
        .as_ref()
        .map(|gate| gate.scope().source_hrn().to_string())
        .unwrap_or_else(|| "local".to_string());
    let task_ref_project = state.project_id.clone().unwrap_or_else(|| root.clone());
    (task_ref_project, root, source)
}

/// Builds the shared-core identity for this request. The principal
/// spelling matches the pre-extraction HTTP fingerprint exactly
/// (verified principal debug form, `"local"` otherwise), so local
/// cursors stay portable across the GUI, CLI and MCP surfaces.
fn query_identity(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    root: &str,
    source: &str,
) -> QueryIdentity {
    QueryIdentity {
        project_id: state.project_id.clone().unwrap_or_default(),
        root: root.to_string(),
        source: source.to_string(),
        principal: super::LocalApiState::hosted_context(context)
            .map(|verified| format!("{:?}", verified.principal()))
            .unwrap_or_else(|| "local".to_string()),
    }
}

/// Remote lag of one page row (HDB-402), mirroring the
/// eligibility freshness exactly, branch for branch:
///
/// - an expired claim state reads `expired` (eligibility checks
///   this first; quarantined and released outrank expired in
///   the claim state, so they never reach this branch);
/// - a consulted record with both revisions — observed at
///   claim time and current — reads `fresh` when they are equal
///   and `stale` when they moved, whatever the record status
///   (an active claim and a released tombstone alike);
/// - an active record without a revision pair reads `fresh`
///   (including a quarantined active claim, whose state is
///   `quarantined` but whose status is still `active`);
/// - anything else reads `unknown`: a released record without
///   a revision pair (claim state `released`, or `quarantined`
///   when the tombstone retained quarantine — the case the
///   record status alone separates), free, unknown, or no live
///   claim on history rows.
///
/// The task file is read only when the claim observed a
/// revision.
fn remote_freshness(task: &Task, claim: &Option<TaskClaimSummary>) -> String {
    let Some(summary) = claim else {
        return "unknown".to_string();
    };
    if summary.claim_state == "expired" {
        return "expired".to_string();
    }
    if let (Some(observed), Some(current)) = (
        summary.observed_revision.as_deref(),
        summary
            .observed_revision
            .as_ref()
            .and_then(|_| hodei_boards_backlog::claims::task_revision(task)),
    ) {
        return if observed == current {
            "fresh".to_string()
        } else {
            "stale".to_string()
        };
    }
    if summary.record_status.as_deref() == Some("active") {
        "fresh".to_string()
    } else {
        "unknown".to_string()
    }
}

fn card_summary(
    task: &Task,
    project: &str,
    claim: Option<TaskClaimSummary>,
    event_time: Option<String>,
) -> CardSummary {
    let (checklist_done, checklist_total) = checklist_counts(task);
    CardSummary {
        project: project.to_string(),
        source: source_of(task).to_string(),
        id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        assignee: task.assignee.clone(),
        tags: task.labels.clone(),
        milestone: task
            .milestone
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        checklist_done,
        checklist_total,
        remote_freshness: remote_freshness(task, &claim),
        claim,
        event_time,
    }
}

/// Enriches one core page with claim summaries (one claim read
/// per distinct page id) and projects the HTTP card rows.
fn finish_board_page(
    state: &super::LocalApiState,
    project: &hodei_boards_backlog::project::ProjectContext,
    task_ref_project: &str,
    page: CorePage,
    load_stats: TaskCardLoadStats,
) -> CardPageRead {
    let page_tasks: Vec<Task> = page.items.iter().map(|card| card.task.clone()).collect();
    let (claims, counts) = list_claim_summaries_counted(state, project, &page_tasks);
    let items = page
        .items
        .iter()
        .map(|card| {
            card_summary(
                &card.task,
                task_ref_project,
                claims.get(&card.task.id).cloned(),
                card.event_time.clone(),
            )
        })
        .collect();
    CardPageRead {
        items,
        total_visible: page.total_visible,
        next_cursor: page.next_cursor,
        snapshot_revision: page.snapshot_revision,
        reanchored: page.reanchored,
        load_stats,
        claim_reads: counts.claim_reads,
    }
}

/// Reads one board-cards page. The shared incremental index
/// (HDB-370) is validated first; the local profile then pages
/// borrowed indexed rows through the shared query core's ordered
/// path, while the gated profile applies the
/// `hosted_visible_tasks` cut over indexed rows and pages through
/// the core's loading path — identical filters, orders, cursors
/// and revisions either way. Claim enrichment is paid only for
/// the rows on the page.
pub(super) fn read_board_cards(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    request: &BoardCardsRequest,
) -> CardPageResult<CardPageRead> {
    let _latency = state.board_index.metrics().guard("board_cards");
    let project = state.project.read().expect("project lock");
    let (task_ref_project, root, source) = project_identity(state, &project);
    let configured = configured_statuses(&project);
    let identity = query_identity(state, context, &root, &source);

    let outcome = state
        .board_index
        .ensure_fresh(&project, &configured, &project.config)
        .map_err(index_error)?;
    if state.hosted.is_none() {
        let data = state.board_index.read_snapshot();
        if let Some(error) = data.active_error() {
            return Err(CardPageError::internal(error.to_string()));
        }
        let terminal = request
            .status_id
            .as_deref()
            .is_some_and(|status| {
                hodei_boards_backlog::task::is_terminal_status(status, &project.config)
            });
        let universe = data.board_universe(request.status_id.as_deref(), terminal);
        let stamp_of = |task: &Task| data.stamp_of(task);
        let status_key = request
            .status_id
            .as_deref()
            .map(|status| status.trim().to_lowercase())
            .unwrap_or_else(|| "*".to_string());
        let revision_key = format!("board\u{0}{}\u{0}{status_key}", data.generation());
        let cached_revision = state.board_index.cached_revision(&revision_key);
        let page = crate::query_core::board_cards_page_ordered(
            &universe,
            &configured,
            &project.config,
            &identity,
            request,
            &stamp_of,
            cached_revision.as_deref(),
        )
        .map_err(CardPageError::from)?;
        if cached_revision.is_none() {
            state
                .board_index
                .store_revision(revision_key, page.snapshot_revision.clone());
        }
        drop(universe);
        drop(data);
        return Ok(finish_board_page(
            state,
            &project,
            &task_ref_project,
            page,
            outcome.stats,
        ));
    }
    let loaded = {
        let data = state.board_index.read_snapshot();
        if let Some(error) = data.active_error() {
            return Err(CardPageError::internal(error.to_string()));
        }
        data.active_tasks_cloned()
    };
    let visible = state.hosted_visible_tasks(context, loaded);
    let page: CorePage =
        crate::query_core::board_cards_page(visible, &configured, &project.config, &identity, request)
            .map_err(CardPageError::from)?;
    Ok(finish_board_page(
        state,
        &project,
        &task_ref_project,
        page,
        outcome.stats,
    ))
}

/// Reads one history-tasks page (see the module contract for the
/// scope, stamp and Unknown rules). History rows carry no live
/// claim enrichment, so claim reads stay at zero here. The local
/// profile pages borrowed indexed rows (already in history order
/// per group); the gated profile applies the visibility cut over
/// indexed clones and uses the core's loading path. Group load
/// failures keep the loaders' precedence: the active group is
/// judged first when the scope needs it.
pub(super) fn read_history_tasks(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    request: &HistoryTasksRequest,
) -> CardPageResult<CardPageRead> {
    let _latency = state.board_index.metrics().guard("history_tasks");
    let project = state.project.read().expect("project lock");
    let (task_ref_project, root, source) = project_identity(state, &project);
    let configured = configured_statuses(&project);
    let identity = query_identity(state, context, &root, &source);

    let outcome = state
        .board_index
        .ensure_fresh(&project, &configured, &project.config)
        .map_err(index_error)?;
    let load_stats = outcome.stats;
    let page: CorePage = if state.hosted.is_none() {
        let data = state.board_index.read_snapshot();
        if matches!(request.scope, HistoryScope::Completed | HistoryScope::All) {
            if let Some(error) = data.active_error() {
                return Err(CardPageError::internal(error.to_string()));
            }
        }
        if matches!(request.scope, HistoryScope::Archived | HistoryScope::All) {
            if let Some(error) = data.archived_error() {
                return Err(CardPageError::internal(error.to_string()));
            }
        }
        let (active, active_events, archived, archived_events) = data.history_slices();
        let stamp_of = |task: &Task| data.stamp_of(task);
        let revision_key = format!(
            "history\u{0}{}\u{0}{:?}\u{0}{:?}\u{0}{:?}\u{0}{:?}\u{0}{:?}\u{0}{:?}\u{0}{:?}\u{0}{}\u{0}{}",
            data.generation(),
            request.scope,
            request.from,
            request.until,
            request.q,
            request.assignee,
            request.tag,
            request.milestone,
            request.unknown_date,
            request.tz_offset_minutes,
        );
        let cached_revision = state.board_index.cached_revision(&revision_key);
        let page = crate::query_core::history_tasks_page_indexed(
            &active,
            &active_events,
            &archived,
            &archived_events,
            &configured,
            &project.config,
            &identity,
            request,
            &stamp_of,
            cached_revision.as_deref(),
        )
        .map_err(CardPageError::from)?;
        if cached_revision.is_none() {
            state
                .board_index
                .store_revision(revision_key, page.snapshot_revision.clone());
        }
        page
    } else {
        let (active_cloned, archived_cloned) = {
            let data = state.board_index.read_snapshot();
            if matches!(request.scope, HistoryScope::Completed | HistoryScope::All) {
                if let Some(error) = data.active_error() {
                    return Err(CardPageError::internal(error.to_string()));
                }
            }
            if matches!(request.scope, HistoryScope::Archived | HistoryScope::All) {
                if let Some(error) = data.archived_error() {
                    return Err(CardPageError::internal(error.to_string()));
                }
            }
            (
                data.active_tasks_cloned(),
                data.archived_tasks_cloned(),
            )
        };
        let active_visible = if matches!(request.scope, HistoryScope::Completed | HistoryScope::All) {
            state.hosted_visible_tasks(context, active_cloned)
        } else {
            Vec::new()
        };
        let archived_visible = if matches!(request.scope, HistoryScope::Archived | HistoryScope::All) {
            state.hosted_visible_tasks(context, archived_cloned)
        } else {
            Vec::new()
        };
        crate::query_core::history_tasks_page(
            active_visible,
            archived_visible,
            &configured,
            &project.config,
            &identity,
            request,
        )
        .map_err(CardPageError::from)?
    };
    let items = page
        .items
        .iter()
        .map(|card| card_summary(&card.task, &task_ref_project, None, card.event_time.clone()))
        .collect();
    Ok(CardPageRead {
        items,
        total_visible: page.total_visible,
        next_cursor: page.next_cursor,
        snapshot_revision: page.snapshot_revision,
        reanchored: page.reanchored,
        load_stats,
        claim_reads: 0,
    })
}

fn claim_json(claim: &Option<TaskClaimSummary>) -> Value {
    match claim {
        Some(summary) => json!({
            "claimState": summary.claim_state,
            "claimHolderSubject": summary.holder_subject,
            "claimGeneration": summary.generation,
            "leaseExpiresAtUnix": summary.lease_expires_at_unix,
        }),
        None => Value::Null,
    }
}

/// The separated work-distribution dimensions of one board card
/// (HDB-402): responsible, executor, status, reservation, last
/// signal and remote freshness as distinct fields. Null on
/// history rows, which carry no live claim; the executor is null
/// whenever the record names no holder (free or unknown).
///
/// `executor` names the last holder recorded on the claim
/// record, retained on expired and released records exactly as
/// `claimSummary` retains the holder subject: it is a live
/// executor only when `reservation.state` backs a live hold
/// (`held-by-you`/`held-by-other`), and a Studio render must
/// not paint it as currently executing on `expired`,
/// `released` or `quarantined` states. `lastSignalAtUnix` is
/// the record file's modification stamp — any record rewrite
/// or touch refreshes it and a released tombstone stamps the
/// release — never a liveness signal.
fn work_distribution_json(card: &CardSummary) -> Value {
    match &card.claim {
        Some(summary) => {
            let executor = summary.holder_subject.as_ref().map(|subject| {
                json!({
                    "subject": subject,
                    "kind": summary.holder_kind,
                    "account": summary.holder_account,
                    "sessionId": summary.session_id,
                })
            });
            json!({
                "responsible": card.assignee,
                "executor": executor,
                "status": card.status,
                "reservation": {
                    "state": summary.claim_state,
                    "generation": summary.generation,
                    "leaseExpiresAtUnix": summary.lease_expires_at_unix,
                    "quarantined": summary.quarantined,
                    "unresolvedOperations": summary.unresolved_operations,
                },
                "lastSignalAtUnix": summary.last_signal_at_unix,
                "remoteFreshness": card.remote_freshness,
            })
        }
        None => Value::Null,
    }
}

fn card_summary_json(card: &CardSummary) -> Value {
    json!({
        "taskRef": {
            "project": card.project,
            "source": card.source,
            "id": card.id,
        },
        "title": card.title,
        "status": card.status,
        "assignee": card.assignee,
        "tags": card.tags,
        "milestone": card.milestone,
        "checklistCounts": {
            "done": card.checklist_done,
            "total": card.checklist_total,
        },
        "claimSummary": claim_json(&card.claim),
        "workDistribution": work_distribution_json(card),
        "eventTime": card.event_time,
    })
}

/// Renders the shared page document: `items`, `totalVisible`,
/// `nextCursor` (null at the end of the universe),
/// `snapshotRevision` and the `reanchored` notice.
pub(super) fn card_page_json(read: &CardPageRead) -> Value {
    json!({
        "items": read.items.iter().map(card_summary_json).collect::<Vec<_>>(),
        "totalVisible": read.total_visible,
        "nextCursor": read.next_cursor,
        "snapshotRevision": read.snapshot_revision,
        "reanchored": read.reanchored,
    })
}

fn parse_board_cards_request(raw_query: Option<&str>) -> CardPageResult<BoardCardsRequest> {
    let pairs = query_pairs(raw_query);
    let status_raw = query_first(&pairs, "statusId");
    if status_raw.as_deref().is_some_and(|v| v.trim().is_empty()) {
        return Err(CardPageError::bad_request("invalid statusId"));
    }
    let status_id = status_raw.filter(|v| !v.trim().is_empty());
    Ok(BoardCardsRequest {
        status_id,
        limit: parse_limit_value(query_first(&pairs, "limit").as_deref())
            .map_err(CardPageError::from)?,
        after: query_first(&pairs, "after"),
    })
}

fn parse_history_tasks_request(raw_query: Option<&str>) -> CardPageResult<HistoryTasksRequest> {
    let pairs = query_pairs(raw_query);
    Ok(HistoryTasksRequest {
        scope: parse_history_scope(query_first(&pairs, "scope").as_deref())
            .map_err(CardPageError::from)?,
        from: query_first(&pairs, "from").filter(|v| !v.trim().is_empty()),
        until: query_first(&pairs, "until").filter(|v| !v.trim().is_empty()),
        q: query_first(&pairs, "q").filter(|v| !v.trim().is_empty()),
        assignee: query_first(&pairs, "assignee").filter(|v| !v.trim().is_empty()),
        tag: query_first(&pairs, "tag").filter(|v| !v.trim().is_empty()),
        milestone: query_first(&pairs, "milestone").filter(|v| !v.trim().is_empty()),
        unknown_date: parse_unknown_date(query_first(&pairs, "unknownDate").as_deref())
            .map_err(CardPageError::from)?,
        tz_offset_minutes: parse_tz_offset_minutes(
            query_first(&pairs, "tzOffsetMinutes").as_deref(),
        )
        .map_err(CardPageError::from)?,
        limit: parse_limit_value(query_first(&pairs, "limit").as_deref())
            .map_err(CardPageError::from)?,
        after: query_first(&pairs, "after"),
    })
}

/// Fails closed before counting, exactly like the board summary: a
/// gated state without a verified context must not learn even that
/// the project is empty.
fn gated_without_context(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
) -> bool {
    state.hosted.is_some() && super::LocalApiState::hosted_context(context).is_none()
}

/// `GET /api/board/cards` on the bounded list-read pool (HDB-350).
pub(super) async fn get_board_cards(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    if gated_without_context(&state, &context) {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let request = match parse_board_cards_request(raw_query.as_deref()) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    let blocking_state = state.clone();
    let read = state
        .list_read_pool
        .run(move || read_board_cards(&blocking_state, &context, &request))
        .await;
    match read {
        Ok(Ok(read)) => json_response(StatusCode::OK, card_page_json(&read)),
        Ok(Err(error)) => error.into_response(),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "board cards read failed"),
    }
}

/// `GET /api/history/tasks` on the bounded list-read pool (HDB-350).
pub(super) async fn get_history_tasks(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    if gated_without_context(&state, &context) {
        return error_response(StatusCode::NOT_FOUND, "task not found");
    }
    let request = match parse_history_tasks_request(raw_query.as_deref()) {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    let blocking_state = state.clone();
    let read = state
        .list_read_pool
        .run(move || read_history_tasks(&blocking_state, &context, &request))
        .await;
    match read {
        Ok(Ok(read)) => json_response(StatusCode::OK, card_page_json(&read)),
        Ok(Err(error)) => error.into_response(),
        Err(_) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "history tasks read failed",
        ),
    }
}

mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::path::{Path, PathBuf};
    use std::sync::Once;

    use axum::extract::Extension;
    use hodei_authz::VerifiedContext;
    use hodei_boards_backlog::project::ProjectContext;

    use super::{
        parse_date_range, parse_instant_micros, read_board_cards, read_history_tasks,
        BoardCardsRequest, CardPageError, CardPageRead, HistoryScope, HistoryTasksRequest,
    };
    use crate::interfaces::local_api::{LocalApiState, DEFAULT_HOSTNAME};

    const CONFIG: &str = "project_name: \"Cards Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

    const BODY_MARKER: &str = "CARD-BODY-MARKER-DO-NOT-SHIP";

    fn fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb359-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let backlog = root.join("backlog");
        for dir in ["tasks", "drafts", "archive/tasks", ".locks"] {
            std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
        }
        std::fs::write(backlog.join("config.yml"), CONFIG).expect("config");
        root
    }

    #[derive(Default)]
    struct TaskSpec {
        id: String,
        title: String,
        status: String,
        ordinal: Option<i64>,
        completed_at: Option<String>,
        archived_at: Option<String>,
        assignee: Option<Vec<String>>,
        labels: Option<Vec<String>>,
        milestone: Option<String>,
    }

    fn write_task(root: &Path, archived_dir: bool, file_name: &str, spec: &TaskSpec) {
        let dir = if archived_dir {
            root.join("backlog/archive/tasks")
        } else {
            root.join("backlog/tasks")
        };
        write_task_file(&dir, file_name, spec);
    }

    fn write_task_file(dir: &Path, file_name: &str, spec: &TaskSpec) {
        let assignees = spec
            .assignee
            .clone()
            .unwrap_or_else(|| vec!["ana".to_string()]);
        let labels = spec
            .labels
            .clone()
            .unwrap_or_else(|| vec!["backend".to_string()]);
        let mut front = format!(
            "---\nid: {}\ntitle: {}\nstatus: {}\nassignee: [{}]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [{}]\ndependencies: []\npriority: medium\n",
            spec.id,
            spec.title,
            spec.status,
            assignees.join(", "),
            labels.join(", ")
        );
        if let Some(milestone) = &spec.milestone {
            front.push_str(&format!("milestone: {milestone}\n"));
        }
        if let Some(ordinal) = spec.ordinal {
            front.push_str(&format!("ordinal: {ordinal}\n"));
        }
        if let Some(at) = &spec.completed_at {
            front.push_str(&format!(
                "completed_at: '{at}'\ncompleted_at_origin: shared-write\n"
            ));
        }
        if let Some(at) = &spec.archived_at {
            front.push_str(&format!(
                "archived_at: '{at}'\narchived_at_origin: shared-write\n"
            ));
        }
        let content = format!(
            "{front}---\n\n## Description\n\n{BODY_MARKER} {}\n\n## Acceptance Criteria\n\n- [x] first\n- [ ] second\n",
            spec.title
        );
        std::fs::create_dir_all(dir).expect("task dir");
        std::fs::write(dir.join(file_name), content).expect("task file");
    }

    fn spec(id: &str, title: &str, status: &str, ordinal: Option<i64>) -> TaskSpec {
        TaskSpec {
            id: id.to_string(),
            title: title.to_string(),
            status: status.to_string(),
            ordinal,
            ..TaskSpec::default()
        }
    }

    fn state_for(root: &Path) -> LocalApiState {
        let project = ProjectContext::open(root).expect("project");
        LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST))
    }

    fn no_context() -> Option<Extension<VerifiedContext>> {
        None
    }

    fn board_request(
        status: Option<&str>,
        limit: usize,
        after: Option<String>,
    ) -> BoardCardsRequest {
        BoardCardsRequest {
            status_id: status.map(str::to_string),
            limit,
            after,
        }
    }

    fn history_request(
        scope: HistoryScope,
        from: Option<&str>,
        until: Option<&str>,
        limit: usize,
        after: Option<String>,
    ) -> HistoryTasksRequest {
        HistoryTasksRequest {
            scope,
            from: from.map(str::to_string),
            until: until.map(str::to_string),
            q: None,
            assignee: None,
            tag: None,
            milestone: None,
            unknown_date: false,
            tz_offset_minutes: 0,
            limit,
            after,
        }
    }

    /// Walks every board page and returns the reads in order.
    fn walk_board(state: &LocalApiState, status: Option<&str>, limit: usize) -> Vec<CardPageRead> {
        let mut pages = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let read = read_board_cards(state, &no_context(), &board_request(status, limit, after))
                .expect("board page");
            after = read.next_cursor.clone();
            pages.push(read);
            if after.is_none() {
                return pages;
            }
            assert!(pages.len() < 50, "pagination must terminate");
        }
    }

    fn walk_history(state: &LocalApiState, request: &HistoryTasksRequest) -> Vec<CardPageRead> {
        let mut pages = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut req = request.clone();
            req.after = after;
            let read = read_history_tasks(state, &no_context(), &req).expect("history page");
            after = read.next_cursor.clone();
            pages.push(read);
            if after.is_none() {
                return pages;
            }
            assert!(pages.len() < 50, "pagination must terminate");
        }
    }

    fn titles(pages: &[CardPageRead]) -> Vec<String> {
        pages
            .iter()
            .flat_map(|page| page.items.iter().map(|item| item.title.clone()))
            .collect()
    }

    fn ids(pages: &[CardPageRead]) -> Vec<String> {
        pages
            .iter()
            .flat_map(|page| page.items.iter().map(|item| item.id.clone()))
            .collect()
    }

    /// AC1 (board): walking every page with tied ordinals, a missing
    /// ordinal and a duplicated id yields each row exactly once, in
    /// position-then-identity order, with a constant total and one
    /// snapshot revision across the walk.
    #[test]
    fn board_traversal_with_position_ties_neither_skips_nor_repeats() {
        let root = fixture("board-ties");
        write_task(
            &root,
            false,
            "task-1 - One.md",
            &spec("TASK-1", "One", "To Do", Some(5)),
        );
        write_task(
            &root,
            false,
            "task-2 - Two.md",
            &spec("TASK-2", "Two", "To Do", Some(5)),
        );
        write_task(
            &root,
            false,
            "task-3 - Three.md",
            &spec("TASK-3", "Three", "To Do", Some(5)),
        );
        write_task(
            &root,
            false,
            "task-9 - DupA.md",
            &spec("TASK-9", "DupA", "To Do", Some(5)),
        );
        write_task(
            &root,
            false,
            "task-9 - DupB.md",
            &spec("TASK-9", "DupB", "To Do", Some(5)),
        );
        write_task(
            &root,
            false,
            "task-5 - Five.md",
            &spec("TASK-5", "Five", "To Do", Some(2)),
        );
        write_task(
            &root,
            false,
            "task-4 - Four.md",
            &spec("TASK-4", "Four", "To Do", None),
        );
        write_task(
            &root,
            false,
            "task-6 - Six.md",
            &spec("TASK-6", "Six", "In Progress", Some(1)),
        );

        let state = state_for(&root);
        let pages = walk_board(&state, Some("To Do"), 2);
        assert_eq!(
            titles(&pages),
            ["Five", "One", "Two", "Three", "DupA", "DupB", "Four"],
            "position, then id, then file; ordinal-less last"
        );
        for page in &pages {
            assert_eq!(page.total_visible, 7, "total independent of page: {page:?}");
            assert_eq!(page.snapshot_revision, pages[0].snapshot_revision);
            assert!(!page.reanchored);
            for item in &page.items {
                assert_eq!(item.source, "local");
                assert_eq!(item.checklist_done, 1);
                assert_eq!(item.checklist_total, 2);
                assert!(item.claim.is_some(), "board cards carry a claim summary");
            }
        }
        assert!(pages.last().expect("pages").next_cursor.is_none());
        let last = pages.last().expect("pages");
        assert_eq!(last.items.len(), 1);

        // Without statusId every column follows in board order.
        let all = walk_board(&state, None, 3);
        assert_eq!(all[0].total_visible, 8);
        assert_eq!(titles(&all).last().map(String::as_str), Some("Six"));

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    fn history_fixture(name: &str) -> PathBuf {
        let root = fixture(name);
        let done = |id: &str, title: &str, at: Option<&str>| TaskSpec {
            completed_at: at.map(str::to_string),
            ..spec(id, title, "Done", None)
        };
        write_task(
            &root,
            false,
            "task-101 - A.md",
            &done("TASK-101", "A", Some("2026-03-01T10:00:00Z")),
        );
        write_task(
            &root,
            false,
            "task-102 - B.md",
            &done("TASK-102", "B", Some("2026-03-01T10:00:00Z")),
        );
        write_task(
            &root,
            false,
            "task-103 - C.md",
            &done("TASK-103", "C", Some("2026-03-01T10:00:00Z")),
        );
        write_task(
            &root,
            false,
            "task-104 - D.md",
            &done("TASK-104", "D", None),
        );
        // Reopened by hand: a stale completion stamp on a non-terminal
        // status must not enter the history.
        write_task(
            &root,
            false,
            "task-105 - E.md",
            &TaskSpec {
                completed_at: Some("2026-03-01T10:00:00Z".to_string()),
                ..spec("TASK-105", "E", "To Do", None)
            },
        );
        write_task(
            &root,
            false,
            "task-106 - F.md",
            &done("TASK-106", "F", Some("2026-01-15T00:00:00Z")),
        );
        let archived =
            |id: &str, title: &str, at: Option<&str>, completed: Option<&str>| TaskSpec {
                archived_at: at.map(str::to_string),
                completed_at: completed.map(str::to_string),
                ..spec(id, title, "Done", None)
            };
        write_task(
            &root,
            true,
            "task-201 - G.md",
            &archived("TASK-201", "G", Some("2026-03-01T10:00:00Z"), None),
        );
        write_task(
            &root,
            true,
            "task-202 - H.md",
            &archived("TASK-202", "H", Some("2026-04-01T00:00:00Z"), None),
        );
        // Legacy archived: completion stamp only. Unknown by contract,
        // with no fallback to completed_at.
        write_task(
            &root,
            true,
            "task-203 - I.md",
            &archived("TASK-203", "I", None, Some("2026-02-01T00:00:00Z")),
        );
        write_task(
            &root,
            true,
            "task-204 - J.md",
            &archived("TASK-204", "J", None, None),
        );
        root
    }

    /// AC1/AC3 (history): equal stamps tie-break by identity with no
    /// skip or repeat; Unknown sorts last; a closed-then-archived
    /// task appears once (archived group, archive stamp); a reopened
    /// task is out; totals are scope-true and page-independent.
    #[test]
    fn history_traversal_ties_unknowns_and_scopes() {
        let root = history_fixture("history-ties");
        let state = state_for(&root);

        let all = walk_history(
            &state,
            &history_request(HistoryScope::All, None, None, 3, None),
        );
        assert_eq!(
            ids(&all),
            [
                "TASK-202", "TASK-101", "TASK-102", "TASK-103", "TASK-201", "TASK-106", "TASK-104",
                "TASK-203", "TASK-204"
            ]
        );
        for page in &all {
            assert_eq!(page.total_visible, 9);
            assert_eq!(page.claim_reads, 0, "history rows pay no claim enrichment");
        }
        let flat: Vec<_> = all.iter().flat_map(|p| p.items.iter()).collect();
        assert_eq!(
            flat.iter().filter(|i| i.id == "TASK-201").count(),
            1,
            "archived once"
        );
        let g = flat.iter().find(|i| i.id == "TASK-201").expect("G");
        assert_eq!(g.source, "archived");
        assert_eq!(g.event_time.as_deref(), Some("2026-03-01T10:00:00Z"));
        assert!(g.claim.is_none(), "history claimSummary is null");
        for unknown in ["TASK-104", "TASK-203", "TASK-204"] {
            let row = flat.iter().find(|i| i.id == unknown).expect("unknown row");
            assert_eq!(row.event_time, None, "{unknown} must read Unknown");
        }
        assert!(!flat.iter().any(|i| i.id == "TASK-105"), "reopened is out");

        let completed = walk_history(
            &state,
            &history_request(HistoryScope::Completed, None, None, 2, None),
        );
        assert_eq!(completed[0].total_visible, 5);
        assert_eq!(
            ids(&completed),
            ["TASK-101", "TASK-102", "TASK-103", "TASK-106", "TASK-104"]
        );

        let archived = walk_history(
            &state,
            &history_request(HistoryScope::Archived, None, None, 2, None),
        );
        assert_eq!(archived[0].total_visible, 4);
        assert_eq!(
            ids(&archived),
            ["TASK-202", "TASK-201", "TASK-203", "TASK-204"]
        );

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// M1 regression (HDB-359 goldfish): the same task id and file
    /// name in `archive/tasks` and in the legacy `completed/`
    /// directory must not fuse into one cursor identity. Walking
    /// with limit=1 must terminate, yield every row exactly once,
    /// newest first; with the fused (archived, id, file name)
    /// identity the anchor matched the first duplicate forever, the
    /// same page repeated, and the tail row never appeared.
    #[test]
    fn history_traversal_distinguishes_archive_and_legacy_duplicates() {
        let root = fixture("history-archive-legacy-dup");
        // Newest: TASK-9 in archive/tasks.
        write_task(
            &root,
            true,
            "task-9 - Dup.md",
            &TaskSpec {
                archived_at: Some("2026-03-03T00:00:00Z".to_string()),
                ..spec("TASK-9", "ArchivedDup", "Done", None)
            },
        );
        // Older: same id and file name in the legacy completed/ dir.
        write_task_file(
            &root.join("backlog/completed"),
            "task-9 - Dup.md",
            &TaskSpec {
                archived_at: Some("2026-02-02T00:00:00Z".to_string()),
                ..spec("TASK-9", "LegacyDup", "Done", None)
            },
        );
        // Oldest: a third task behind both duplicates.
        write_task(
            &root,
            false,
            "task-10 - Tail.md",
            &TaskSpec {
                completed_at: Some("2026-01-01T00:00:00Z".to_string()),
                ..spec("TASK-10", "Tail", "Done", None)
            },
        );

        let state = state_for(&root);
        let mut seen: Vec<String> = Vec::new();
        let mut after: Option<String> = None;
        // Safety cap: a looping anchor must fail here, not hang.
        for _ in 0..10 {
            let read = read_history_tasks(
                &state,
                &no_context(),
                &history_request(HistoryScope::All, None, None, 1, after.clone()),
            )
            .expect("history page");
            assert_eq!(read.total_visible, 3);
            seen.extend(read.items.iter().map(|item| item.title.clone()));
            after = read.next_cursor.clone();
            if after.is_none() {
                break;
            }
        }
        assert!(after.is_none(), "traversal must terminate, saw: {seen:?}");
        assert_eq!(seen, ["ArchivedDup", "LegacyDup", "Tail"]);

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// AC3 (ranges): date bounds are whole UTC days (semi-open);
    /// instant bounds are inclusive; Unknown rows drop out of any
    /// bounded range; an inverted range is a 400.
    #[test]
    fn history_date_ranges_are_semi_open_by_day() {
        let root = history_fixture("history-ranges");
        let state = state_for(&root);

        let day = walk_history(
            &state,
            &history_request(
                HistoryScope::All,
                Some("2026-03-01"),
                Some("2026-03-01"),
                10,
                None,
            ),
        );
        assert_eq!(day[0].total_visible, 4);
        assert_eq!(ids(&day), ["TASK-101", "TASK-102", "TASK-103", "TASK-201"]);

        let up_to = read_history_tasks(
            &state,
            &no_context(),
            &history_request(
                HistoryScope::All,
                None,
                Some("2026-01-15T00:00:00Z"),
                10,
                None,
            ),
        )
        .expect("inclusive instant bound");
        assert_eq!(up_to.total_visible, 1);
        assert_eq!(up_to.items[0].id, "TASK-106");

        let error: CardPageError = read_history_tasks(
            &state,
            &no_context(),
            &history_request(
                HistoryScope::All,
                Some("2026-03-02"),
                Some("2026-03-01"),
                10,
                None,
            ),
        )
        .expect_err("inverted range");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// AC1 (cursors): a cursor presented under another filter, route
    /// or project, or one that does not decode, is rejected (400)
    /// instead of paginating a foreign view. A cursor whose anchor
    /// vanished from the view is stale (409).
    #[test]
    fn foreign_and_stale_cursors_are_rejected() {
        let root = fixture("cursors");
        for index in 1..=4 {
            write_task(
                &root,
                false,
                &format!("task-{index} - T{index}.md"),
                &spec(
                    &format!("TASK-{index}"),
                    &format!("T{index}"),
                    "To Do",
                    Some(index),
                ),
            );
        }
        let state = state_for(&root);
        let page1 = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 2, None),
        )
        .expect("page 1");
        let cursor = page1.next_cursor.clone().expect("next cursor");

        // Another filter: foreign.
        let error = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("In Progress"), 2, Some(cursor.clone())),
        )
        .expect_err("foreign filter");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
        assert!(error.message.contains("does not belong"), "{error:?}");

        // Another route: foreign.
        let error = read_history_tasks(
            &state,
            &no_context(),
            &history_request(HistoryScope::All, None, None, 2, Some(cursor.clone())),
        )
        .expect_err("foreign route");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);

        // Another project: foreign.
        let other_root = fixture("cursors-other");
        write_task(
            &other_root,
            false,
            "task-1 - X.md",
            &spec("TASK-1", "X", "To Do", Some(1)),
        );
        let other_state = state_for(&other_root);
        let error = read_board_cards(
            &other_state,
            &no_context(),
            &board_request(Some("To Do"), 2, Some(cursor.clone())),
        )
        .expect_err("foreign project");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
        drop(other_state);
        std::fs::remove_dir_all(&other_root).ok();

        // Undecodable cursors.
        for garbage in ["zzzz", "00", "abc"] {
            let error = read_board_cards(
                &state,
                &no_context(),
                &board_request(Some("To Do"), 2, Some(garbage.to_string())),
            )
            .expect_err("garbage cursor");
            assert_eq!(
                error.status,
                axum::http::StatusCode::BAD_REQUEST,
                "{garbage}"
            );
        }

        // Anchor deleted between pages: stale, never a silent skip.
        std::fs::remove_file(root.join("backlog/tasks/task-2 - T2.md")).expect("delete anchor");
        let error = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 2, Some(cursor)),
        )
        .expect_err("stale cursor");
        assert_eq!(error.status, axum::http::StatusCode::CONFLICT);
        assert!(error.message.contains("stale cursor"), "{error:?}");

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// AC1 (re-anchor): when the revision moved but the anchor
    /// identity still resolves, the page re-anchors by identity in
    /// the current snapshot, announces itself, and continues with
    /// no skip or repeat over the surviving rows.
    #[test]
    fn revision_change_reanchors_by_identity() {
        let root = fixture("reanchor");
        for index in 1..=6 {
            write_task(
                &root,
                false,
                &format!("task-{index} - T{index}.md"),
                &spec(
                    &format!("TASK-{index}"),
                    &format!("T{index}"),
                    "To Do",
                    Some(index),
                ),
            );
        }
        let state = state_for(&root);
        let page1 = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 2, None),
        )
        .expect("page 1");
        assert_eq!(titles(std::slice::from_ref(&page1)), ["T1", "T2"]);
        let cursor = page1.next_cursor.clone().expect("next cursor");

        // Edit a later row: the revision moves (stamp change), the
        // anchor (TASK-2) survives untouched.
        write_task(
            &root,
            false,
            "task-5 - T5.md",
            &spec("TASK-5", "T5 edited longer title", "To Do", Some(5)),
        );
        let page2 = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 2, Some(cursor.clone())),
        )
        .expect("reanchored page 2");
        assert!(page2.reanchored, "revision drift must be announced");
        assert_ne!(page2.snapshot_revision, page1.snapshot_revision);
        assert_eq!(titles(std::slice::from_ref(&page2)), ["T3", "T4"]);
        assert_eq!(page2.total_visible, 6);

        let page3 = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 2, page2.next_cursor.clone()),
        )
        .expect("page 3");
        assert!(
            !page3.reanchored,
            "page 3 was issued under the current revision"
        );
        assert_eq!(
            titles(std::slice::from_ref(&page3)),
            ["T5 edited longer title", "T6"]
        );
        assert!(page3.next_cursor.is_none());

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// M2 (documented contract, HDB-359 goldfish): when the
    /// anchor's own order key moves between pages, the next page
    /// re-anchors by identity in the current snapshot and announces
    /// it with `reanchored: true` — never a silent continuation.
    /// A consumer needing a gapless walk must restart from page 1
    /// on that notice (module doc; the restart UX belongs to
    /// HDB-360). No behaviour change: this pins the announcement.
    #[test]
    fn anchor_order_key_move_between_pages_announces_reanchored() {
        let root = fixture("reanchor-moved-anchor");
        for index in 1..=6 {
            write_task(
                &root,
                false,
                &format!("task-{index} - T{index}.md"),
                &spec(
                    &format!("TASK-{index}"),
                    &format!("T{index}"),
                    "To Do",
                    Some(index),
                ),
            );
        }
        let state = state_for(&root);
        let page1 = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 2, None),
        )
        .expect("page 1");
        assert_eq!(titles(std::slice::from_ref(&page1)), ["T1", "T2"]);
        assert!(!page1.reanchored);
        let cursor = page1.next_cursor.clone().expect("next cursor");

        // Move the anchor itself between pages: TASK-2 ordinal
        // 2 -> 4 places it behind TASK-3 (and, on the ordinal tie
        // with TASK-4, ahead of it by id). Current order becomes
        // T1, T3, T2, T4, T5, T6, so rows after the anchor differ
        // from the snapshot page 1 was issued under.
        write_task(
            &root,
            false,
            "task-2 - T2.md",
            &spec("TASK-2", "T2", "To Do", Some(4)),
        );
        let page2 = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 2, Some(cursor)),
        )
        .expect("reanchored page 2");
        assert!(
            page2.reanchored,
            "anchor moved between snapshots; the re-anchor must be announced, not silent"
        );
        assert_eq!(titles(std::slice::from_ref(&page2)), ["T4", "T5"]);
        assert_eq!(page2.total_visible, 6);

        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// AC2 (measurement): with a warm rebuildable cache, Markdown
    /// opens per page stay at cache misses (zero untouched) while
    /// the light-key scan still examines every entry; claim reads
    /// grow with the page, not the corpus. Corpus sizes 150 and 30
    /// bound the claim: below the cache threshold the direct light
    /// parse opens each file once (declared deviation, no bodies
    /// retained), and the numbers are printed for the focal log.
    #[test]
    fn measurement_enrichment_grows_with_page_not_corpus() {
        static CACHE_ENV: Once = Once::new();
        CACHE_ENV.call_once(|| {
            let dir = std::env::temp_dir()
                .join(format!("hodei-boards-hdb359-cache-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("cache dir");
            std::env::set_var("HODEI_BOARDS_CACHE_DIR", &dir);
        });

        // Large corpus: engages the rebuildable cache (>= 64 entries).
        let big = fixture("measure-big");
        for index in 1..=150 {
            write_task(
                &big,
                false,
                &format!("task-{index} - B{index}.md"),
                &spec(
                    &format!("TASK-{index}"),
                    &format!("Big {index}"),
                    "To Do",
                    Some(index),
                ),
            );
        }
        let state = state_for(&big);
        let cold = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 20, None),
        )
        .expect("cold page");
        eprintln!(
            "hdb359-measure corpus=150 cold entries_scanned={} markdown_opens={} cache_hits={} claim_reads={}",
            cold.load_stats.entries_scanned,
            cold.load_stats.markdown_opens,
            cold.load_stats.cache_hits,
            cold.claim_reads
        );
        assert_eq!(cold.load_stats.entries_scanned, 150);
        assert_eq!(
            cold.load_stats.markdown_opens, 150,
            "cold build parses once"
        );
        assert_eq!(cold.claim_reads, 20);

        let warm = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 20, None),
        )
        .expect("warm page 1");
        eprintln!(
            "hdb359-measure corpus=150 page=1 entries_scanned={} markdown_opens={} cache_hits={} claim_reads={}",
            warm.load_stats.entries_scanned,
            warm.load_stats.markdown_opens,
            warm.load_stats.cache_hits,
            warm.claim_reads
        );
        assert_eq!(
            warm.load_stats.entries_scanned, 150,
            "light-key scan sees the corpus"
        );
        assert_eq!(
            warm.load_stats.markdown_opens, 0,
            "warm cache opens no Markdown"
        );
        assert_eq!(warm.load_stats.cache_hits, 150);
        assert_eq!(warm.claim_reads, 20, "enrichment grows with the page");

        let warm2 = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 20, warm.next_cursor.clone()),
        )
        .expect("warm page 2");
        eprintln!(
            "hdb359-measure corpus=150 page=2 entries_scanned={} markdown_opens={} cache_hits={} claim_reads={}",
            warm2.load_stats.entries_scanned,
            warm2.load_stats.markdown_opens,
            warm2.load_stats.cache_hits,
            warm2.claim_reads
        );
        assert_eq!(warm2.load_stats.markdown_opens, 0);
        assert_eq!(warm2.claim_reads, 20);
        drop(state);
        std::fs::remove_dir_all(&big).ok();

        // Small corpus: below the cache threshold the direct light
        // parse opens every file (frontmatter read, bodies dropped).
        // The page enrichment half is unchanged: claims stay at the
        // page size, which is the part AC2 bounds.
        let small = fixture("measure-small");
        for index in 1..=30 {
            write_task(
                &small,
                false,
                &format!("task-{index} - S{index}.md"),
                &spec(
                    &format!("TASK-{index}"),
                    &format!("Small {index}"),
                    "To Do",
                    Some(index),
                ),
            );
        }
        let state = state_for(&small);
        let read = read_board_cards(
            &state,
            &no_context(),
            &board_request(Some("To Do"), 20, None),
        )
        .expect("small page");
        eprintln!(
            "hdb359-measure corpus=30 page=1 entries_scanned={} markdown_opens={} cache_hits={} claim_reads={}",
            read.load_stats.entries_scanned,
            read.load_stats.markdown_opens,
            read.load_stats.cache_hits,
            read.claim_reads
        );
        assert_eq!(read.load_stats.entries_scanned, 30);
        assert_eq!(
            read.load_stats.markdown_opens, 30,
            "direct light parse below cache threshold"
        );
        assert_eq!(read.claim_reads, 20);
        drop(state);
        std::fs::remove_dir_all(&small).ok();
    }

    /// Instant parsing: dates, zones, fractions and rejection of
    /// impossible calendar dates; day bounds are semi-open.
    #[test]
    fn instant_parsing_and_day_bounds() {
        let (day, date_only) = parse_instant_micros("2026-01-31").expect("date");
        assert!(date_only);
        let (zoned, _) = parse_instant_micros("2026-01-31T12:00:00+02:00").expect("offset");
        let (utc, _) = parse_instant_micros("2026-01-31T10:00:00Z").expect("utc");
        assert_eq!(zoned, utc);
        let (frac, _) = parse_instant_micros("2026-01-31T10:00:00.5Z").expect("frac");
        assert_eq!(frac, utc + 500_000);
        assert_eq!(parse_instant_micros("2026-02-31"), None);
        assert_eq!(parse_instant_micros("2026-13-01"), None);
        assert_eq!(parse_instant_micros("not-a-date"), None);
        assert_eq!(parse_instant_micros("2026-01-31T25:00:00Z"), None);

        let range =
            parse_date_range(Some("2026-01-31"), Some("2026-01-31"), 0).expect("range");
        let (last_second, _) = parse_instant_micros("2026-01-31T23:59:59Z").expect("bound");
        let (next_day, _) = parse_instant_micros("2026-02-01T00:00:00Z").expect("bound");
        assert!(range.contains(day));
        assert!(range.contains(last_second));
        assert!(
            !range.contains(next_day),
            "until date is exclusive at next midnight"
        );
    }

    /// HDB-361: a stamp near midnight falls on different natural
    /// days under different fixed offsets, and the resolved range
    /// reflects the requested zone; equivalent spellings of one
    /// range canonicalize to the same fingerprint parts.
    #[test]
    fn tz_offset_moves_natural_day_bounds_and_canonicalizes() {
        let (stamp, _) = parse_instant_micros("2026-01-31T23:30:00Z").expect("stamp");
        let feb_west = parse_date_range(Some("2026-02-01"), Some("2026-02-01"), 0).expect("feb0");
        let feb_east =
            parse_date_range(Some("2026-02-01"), Some("2026-02-01"), 120).expect("feb+2");
        let jan_west =
            parse_date_range(Some("2026-01-31"), Some("2026-01-31"), 0).expect("jan0");
        let jan_east =
            parse_date_range(Some("2026-01-31"), Some("2026-01-31"), 120).expect("jan+2");
        assert!(!feb_west.contains(stamp), "23:30Z is still Jan 31 in UTC");
        assert!(feb_east.contains(stamp), "23:30Z is Feb 1 at UTC+2");
        assert!(jan_west.contains(stamp));
        assert!(!jan_east.contains(stamp));

        // Semi-open boundary at the exact local midnight (UTC+2):
        // Feb 1 starts at Jan 31 22:00Z.
        let (midnight, _) = parse_instant_micros("2026-01-31T22:00:00Z").expect("midnight");
        assert!(!jan_east.contains(midnight), "until day excludes next midnight");
        assert!(feb_east.contains(midnight), "from day includes its midnight");

        // Fingerprint normalization: date at offset 0 and the
        // midnight instant are one range; the whole day and its
        // last microsecond are one range; an inclusive midnight
        // instant is one microsecond wider and stays distinct.
        let date_from = parse_date_range(Some("2026-02-01"), None, 0).expect("date from");
        let instant_from =
            parse_date_range(Some("2026-02-01T00:00:00Z"), None, 0).expect("instant from");
        assert_eq!(date_from.canonical_parts(), instant_from.canonical_parts());
        let date_until = parse_date_range(None, Some("2026-01-31"), 0).expect("date until");
        let last_micro_until =
            parse_date_range(None, Some("2026-01-31T23:59:59.999999Z"), 0).expect("last micro");
        assert_eq!(date_until.canonical_parts(), last_micro_until.canonical_parts());
        let inclusive_midnight =
            parse_date_range(None, Some("2026-02-01T00:00:00Z"), 0).expect("incl midnight");
        assert_ne!(date_until.canonical_parts(), inclusive_midnight.canonical_parts());
        // A different zone resolves the same calendar dates elsewhere.
        let east_from = parse_date_range(Some("2026-02-01"), None, 120).expect("east from");
        assert_ne!(date_from.canonical_parts(), east_from.canonical_parts());
    }

    /// HDB-361: combined text filters, zone-shifted day ranges, the
    /// Unknown-only selector and cross-filter cursor rejection.
    #[test]
    fn history_combined_filters_unknown_and_cross_cursor() {
        let root = fixture("history-filters");
        let mut one = spec("TASK-1", "Alpha fix", "Done", None);
        one.completed_at = Some("2026-01-31T23:30:00Z".to_string());
        one.milestone = Some("launch".to_string());
        write_task(&root, false, "task-1 - Alpha fix.md", &one);
        let mut two = spec("TASK-2", "Beta fix", "Done", None);
        two.completed_at = Some("2026-02-01T00:30:00Z".to_string());
        two.assignee = Some(vec!["bob".to_string()]);
        two.labels = Some(vec!["frontend".to_string()]);
        two.milestone = Some("Launch".to_string());
        write_task(&root, false, "task-2 - Beta fix.md", &two);
        let mut three = spec("TASK-3", "Gamma alpha", "Done", None);
        three.completed_at = Some("2026-01-15T10:00:00Z".to_string());
        write_task(&root, false, "task-3 - Gamma alpha.md", &three);
        let mut four = spec("TASK-4", "Delta hidden", "Done", None);
        four.milestone = Some("launch".to_string());
        write_task(&root, false, "task-4 - Delta hidden.md", &four);
        let mut five = spec("TASK-5", "Epsilon alpha", "Done", None);
        five.archived_at = Some("2026-01-31T23:45:00Z".to_string());
        five.labels = Some(vec!["ops".to_string()]);
        five.milestone = Some("launch".to_string());
        write_task(&root, true, "task-5 - Epsilon alpha.md", &five);
        let state = state_for(&root);

        // Every filter at once: only TASK-1 satisfies q + assignee
        // + tag + milestone (case and `@` normalized away).
        let mut combined = history_request(HistoryScope::All, None, None, 10, None);
        combined.q = Some("alpha".to_string());
        combined.assignee = Some("@ANA".to_string());
        combined.tag = Some("Backend".to_string());
        combined.milestone = Some("LAUNCH".to_string());
        let pages = walk_history(&state, &combined);
        assert_eq!(ids(&pages), vec!["TASK-1".to_string()]);
        assert_eq!(
            pages[0].items[0].milestone.as_deref(),
            Some("launch"),
            "the card exposes the retained milestone scalar"
        );

        // `q` matches the id as well as the title.
        let mut by_id = history_request(HistoryScope::All, None, None, 10, None);
        by_id.q = Some("task-3".to_string());
        assert_eq!(ids(&walk_history(&state, &by_id)), vec!["TASK-3".to_string()]);

        // Zone shift: Feb 1 at UTC+2 admits the Jan-31-evening UTC
        // stamps; at UTC only the Feb-1T00:30Z stamp qualifies.
        let mut feb_east =
            history_request(HistoryScope::All, Some("2026-02-01"), Some("2026-02-01"), 10, None);
        feb_east.tz_offset_minutes = 120;
        let east_ids = ids(&walk_history(&state, &feb_east));
        assert!(east_ids.contains(&"TASK-1".to_string()), "{east_ids:?}");
        assert!(east_ids.contains(&"TASK-5".to_string()), "{east_ids:?}");
        let feb_west =
            history_request(HistoryScope::All, Some("2026-02-01"), Some("2026-02-01"), 10, None);
        assert_eq!(ids(&walk_history(&state, &feb_west)), vec!["TASK-2".to_string()]);

        // Unknown-only: the unstamped completion (TASK-4) alone;
        // combined with a range it is a bad request.
        let mut unknown = history_request(HistoryScope::All, None, None, 10, None);
        unknown.unknown_date = true;
        assert_eq!(ids(&walk_history(&state, &unknown)), vec!["TASK-4".to_string()]);
        let mut unknown_ranged =
            history_request(HistoryScope::All, Some("2026-01-01"), None, 10, None);
        unknown_ranged.unknown_date = true;
        let error = read_history_tasks(&state, &no_context(), &unknown_ranged)
            .expect_err("unknownDate with a range must be rejected");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);

        // Cross-filter cursors are foreign (400); the same filter
        // set paginates, and an equivalently spelled range too.
        let mut first = history_request(HistoryScope::All, None, None, 1, None);
        first.q = Some("alpha".to_string());
        let page = read_history_tasks(&state, &no_context(), &first).expect("first page");
        let cursor = page.next_cursor.clone().expect("more alpha rows");
        let mut foreign = first.clone();
        foreign.q = Some("beta".to_string());
        foreign.after = Some(cursor.clone());
        let error = read_history_tasks(&state, &no_context(), &foreign)
            .expect_err("cursor of another q must not paginate");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
        let mut same = first.clone();
        same.after = Some(cursor.clone());
        assert!(read_history_tasks(&state, &no_context(), &same).is_ok());

        let ranged = history_request(
            HistoryScope::All,
            Some("2026-01-01"),
            Some("2026-01-31"),
            1,
            None,
        );
        let page = read_history_tasks(&state, &no_context(), &ranged).expect("ranged page");
        let cursor = page.next_cursor.clone().expect("more january rows");
        let mut respelled = history_request(
            HistoryScope::All,
            Some("2026-01-01T00:00:00Z"),
            Some("2026-01-31T23:59:59.999999Z"),
            1,
            Some(cursor.clone()),
        );
        assert!(
            read_history_tasks(&state, &no_context(), &respelled).is_ok(),
            "an equivalently spelled range shares the fingerprint"
        );
        // Instant bounds are absolute: the offset never enters their
        // resolution, so it cannot make this cursor foreign either.
        respelled.tz_offset_minutes = 120;
        assert!(read_history_tasks(&state, &no_context(), &respelled).is_ok());
        // The genuinely foreign case: date bounds in another zone
        // resolve to different microseconds.
        let mut zoned = ranged.clone();
        zoned.tz_offset_minutes = 120;
        zoned.after = Some(cursor);
        let error = read_history_tasks(&state, &no_context(), &zoned)
            .expect_err("date bounds in another zone must not paginate");
        assert_eq!(error.status, axum::http::StatusCode::BAD_REQUEST);
        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    fn state_with_budgets(
        root: &Path,
        budgets: crate::interfaces::local_api::board_index::BoardBudgets,
    ) -> LocalApiState {
        let mut state = state_for(root);
        state.board_index = std::sync::Arc::new(
            crate::interfaces::local_api::board_index::BoardIndex::with_budgets(
                budgets,
                std::sync::Arc::new(
                    crate::interfaces::local_api::board_index::BoardMetrics::default(),
                ),
            ),
        );
        state
    }

    fn budget_request() -> BoardCardsRequest {
        BoardCardsRequest {
            status_id: None,
            limit: 20,
            after: None,
        }
    }

    /// AC3 corpus budget: over the declared cap the read answers
    /// the typed 503 with `Retry-After` and the budget numbers —
    /// never a page, never a success claim.
    #[test]
    fn budget_corpus_exceeded_is_typed_503_with_retry_after() {
        let root = fixture("budget-corpus");
        for index in 1..=3 {
            write_task(
                &root,
                false,
                &format!("task-{index} - Budget {index}.md"),
                &spec(&format!("TASK-{index}"), &format!("Budget {index}"), "To Do", Some(index)),
            );
        }
        let state = state_with_budgets(
            &root,
            crate::interfaces::local_api::board_index::BoardBudgets {
                max_entries: 2,
                warm_validation_ms: 250,
                retry_after_secs: 7,
            },
        );
        let error = read_board_cards(&state, &no_context(), &budget_request())
            .expect_err("over-cap corpus must refuse the read");
        assert_eq!(error.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(error.retry_after_secs, Some(7));
        let budget = error.budget.clone().expect("typed budget object");
        assert_eq!(budget["kind"], "corpus_entries");
        assert_eq!(budget["corpusEntries"], 3);
        assert_eq!(budget["maxEntries"], 2);
        let response = error.into_response();
        assert_eq!(response.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers().get("retry-after").unwrap(), "7");
        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// AC3 latency budget: the cold build is exempt (the first
    /// read pays it), a warm validation over budget refuses with
    /// the typed 503 instead of serving slowly.
    #[test]
    fn budget_warm_latency_exceeded_after_cold_build() {
        let root = fixture("budget-latency");
        write_task(
            &root,
            false,
            "task-1 - Slow.md",
            &spec("TASK-1", "Slow", "To Do", Some(1)),
        );
        let state = state_with_budgets(
            &root,
            crate::interfaces::local_api::board_index::BoardBudgets {
                max_entries: 300_000,
                warm_validation_ms: 0,
                retry_after_secs: 5,
            },
        );
        let cold = read_board_cards(&state, &no_context(), &budget_request())
            .expect("cold build is exempt from the warm latency budget");
        assert_eq!(cold.total_visible, 1);
        let error = read_board_cards(&state, &no_context(), &budget_request())
            .expect_err("zero warm budget must refuse the warm read");
        assert_eq!(error.status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        let budget = error.budget.clone().expect("typed budget object");
        assert_eq!(budget["kind"], "warm_validation_latency");
        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// HDB-402 goldfish: `remote_freshness` mirrors the
    /// eligibility freshness in every constructible class. A
    /// released tombstone retains quarantine, holder and the
    /// observed revision, so a released+quarantined record
    /// reads `quarantined` as claim state while eligibility
    /// answers `unknown` without a revision pair (or `stale` /
    /// `fresh` with one): only the record status separates it
    /// from a quarantined active claim, which stays `fresh`
    /// without a pair. Each row pins both sides to the same
    /// literal, so the mirror cannot drift on either side.
    #[test]
    fn remote_freshness_mirrors_eligibility_in_every_constructible_class() {
        use hodei_boards_backlog::claims::{
            claim_summary_fields, explain_eligibility, task_revision, AuthorizationVerdict,
            ClaimLookup, EligibilityInput,
        };
        use hodei_boards_backlog::task::Task;
        use hodei_boards_core::ClaimRecord;

        use super::remote_freshness;
        use crate::interfaces::local_api::task_read::TaskClaimSummary;

        const NOW: i64 = 10_000;
        const LIVE: i64 = NOW + 3600;
        const PAST: i64 = NOW - 3600;

        let dir = std::env::temp_dir().join(format!(
            "hodei-boards-hdb402-freshness-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        std::fs::create_dir_all(&dir).expect("freshness dir");
        let task_file = dir.join("task-1.md");
        std::fs::write(&task_file, "task body\n").expect("task file");
        let task_with_current = Task {
            id: "TASK-1".to_string(),
            title: "One".to_string(),
            status: "To Do".to_string(),
            file_path: Some(task_file),
            ..Task::default()
        };
        let current = task_revision(&task_with_current).expect("current revision");
        let task_without_current = Task {
            file_path: None,
            ..task_with_current.clone()
        };
        let config = hodei_boards_backlog::BacklogConfig {
            statuses: vec!["To Do".to_string(), "Done".to_string()],
            task_prefix: Some("TASK".to_string()),
            ..hodei_boards_backlog::BacklogConfig::default()
        };
        let record = |status: &str,
                      lease_expires_at_unix: i64,
                      quarantined: bool,
                      unresolved_operations: u64,
                      observed_revision: Option<String>| {
            ClaimRecord {
                scope: "TASK-1".to_string(),
                provider: "compatible-file".to_string(),
                status: status.to_string(),
                holder_subject: Some("alice".to_string()),
                holder_kind: Some("local".to_string()),
                holder_account: None,
                generation: 3,
                lease_expires_at_unix,
                observed_revision,
                quarantined,
                unresolved_operations,
                session_id: None,
            }
        };
        let moved = || Some("moved-revision".to_string());
        // (name, lookup, current revision available, expected)
        let cases: Vec<(&str, ClaimLookup, bool, &str)> = vec![
            ("free", ClaimLookup::Known(None), true, "unknown"),
            ("unconsultable", ClaimLookup::Unknown, true, "unknown"),
            (
                "active live, no observed",
                ClaimLookup::Known(Some(record("active", LIVE, false, 0, None))),
                true,
                "fresh",
            ),
            (
                "active live, observed equal",
                ClaimLookup::Known(Some(record(
                    "active",
                    LIVE,
                    false,
                    0,
                    Some(current.clone()),
                ))),
                true,
                "fresh",
            ),
            (
                "active live, observed moved",
                ClaimLookup::Known(Some(record("active", LIVE, false, 0, moved()))),
                true,
                "stale",
            ),
            (
                "active live, observed but no current",
                ClaimLookup::Known(Some(record("active", LIVE, false, 0, moved()))),
                false,
                "fresh",
            ),
            (
                "active live, no observed, no current",
                ClaimLookup::Known(Some(record("active", LIVE, false, 0, None))),
                false,
                "fresh",
            ),
            (
                "active expired lease, no observed",
                ClaimLookup::Known(Some(record("active", PAST, false, 0, None))),
                true,
                "expired",
            ),
            (
                "active expired lease, observed moved",
                ClaimLookup::Known(Some(record("active", PAST, false, 0, moved()))),
                true,
                "expired",
            ),
            (
                "active quarantined, live, no observed",
                ClaimLookup::Known(Some(record("active", LIVE, true, 0, None))),
                true,
                "fresh",
            ),
            (
                "active unresolved, expired lease, no observed",
                ClaimLookup::Known(Some(record("active", PAST, false, 2, None))),
                true,
                "fresh",
            ),
            (
                "active quarantined, observed moved",
                ClaimLookup::Known(Some(record("active", LIVE, true, 0, moved()))),
                true,
                "stale",
            ),
            (
                "released, live lease, no observed",
                ClaimLookup::Known(Some(record("released", LIVE, false, 0, None))),
                true,
                "unknown",
            ),
            (
                "released, expired lease, no observed",
                ClaimLookup::Known(Some(record("released", PAST, false, 0, None))),
                true,
                "unknown",
            ),
            (
                "released, observed equal",
                ClaimLookup::Known(Some(record(
                    "released",
                    LIVE,
                    false,
                    0,
                    Some(current.clone()),
                ))),
                true,
                "fresh",
            ),
            (
                "released, observed moved",
                ClaimLookup::Known(Some(record("released", LIVE, false, 0, moved()))),
                true,
                "stale",
            ),
            (
                "released, observed but no current",
                ClaimLookup::Known(Some(record("released", LIVE, false, 0, moved()))),
                false,
                "unknown",
            ),
            (
                "released+quarantined tombstone, live, no observed",
                ClaimLookup::Known(Some(record("released", LIVE, true, 2, None))),
                true,
                "unknown",
            ),
            (
                "released+quarantined tombstone, expired lease, no observed",
                ClaimLookup::Known(Some(record("released", PAST, true, 0, None))),
                true,
                "unknown",
            ),
            (
                "released+unresolved tombstone, live, no observed",
                ClaimLookup::Known(Some(record("released", LIVE, false, 2, None))),
                true,
                "unknown",
            ),
            (
                "released+quarantined tombstone, observed moved",
                ClaimLookup::Known(Some(record("released", LIVE, true, 0, moved()))),
                true,
                "stale",
            ),
            (
                "released+quarantined tombstone, observed equal",
                ClaimLookup::Known(Some(record(
                    "released",
                    LIVE,
                    true,
                    0,
                    Some(current.clone()),
                ))),
                true,
                "fresh",
            ),
            (
                "released+quarantined tombstone, observed but no current",
                ClaimLookup::Known(Some(record("released", LIVE, true, 0, moved()))),
                false,
                "unknown",
            ),
        ];
        for (name, claim, with_current, expected) in &cases {
            let task = if *with_current {
                &task_with_current
            } else {
                &task_without_current
            };
            let report = explain_eligibility(EligibilityInput {
                task,
                visible_tasks: std::slice::from_ref(task),
                config: &config,
                claim: claim.clone(),
                provider: "compatible-file".to_string(),
                claim_scope_visibility: "local".to_string(),
                authorization: AuthorizationVerdict::Allowed,
                requesting_principal: None,
                now_unix: NOW,
                current_revision: with_current.then(|| current.clone()),
                expose_holder: true,
            });
            assert_eq!(report.freshness, *expected, "{name}: eligibility");
            // The summary the list read builds from the same
            // lookup, field for field (task_read mapping).
            let summary = match claim {
                ClaimLookup::Unknown => TaskClaimSummary {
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
                },
                ClaimLookup::Known(record) => {
                    let (claim_state, holder_subject, generation, lease_expires_at_unix) =
                        claim_summary_fields(claim, None, true, NOW);
                    TaskClaimSummary {
                        claim_state,
                        holder_subject,
                        generation,
                        lease_expires_at_unix,
                        holder_kind: record.as_ref().and_then(|r| r.holder_kind.clone()),
                        holder_account: record.as_ref().and_then(|r| r.holder_account.clone()),
                        session_id: record.as_ref().and_then(|r| r.session_id.clone()),
                        quarantined: Some(record.as_ref().is_some_and(|r| r.quarantined)),
                        unresolved_operations: Some(
                            record.as_ref().map_or(0, |r| r.unresolved_operations),
                        ),
                        observed_revision: record
                            .as_ref()
                            .and_then(|r| r.observed_revision.clone()),
                        record_status: record.as_ref().map(|r| r.status.clone()),
                        last_signal_at_unix: None,
                    }
                }
            };
            assert_eq!(
                remote_freshness(task, &Some(summary)),
                *expected,
                "{name}: board mirror"
            );
        }
        // History rows carry no live claim summary at all.
        assert_eq!(remote_freshness(&task_with_current, &None), "unknown");
        std::fs::remove_dir_all(&dir).ok();
    }
}
