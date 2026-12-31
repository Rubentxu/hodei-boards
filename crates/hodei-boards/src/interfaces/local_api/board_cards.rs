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
//! Paginate before enriching (HDB-349/350 discipline): the corpus
//! is loaded as card-light keys through the bounded pool, sorted
//! and windowed in memory, and only the rows on the page pay for
//! enrichment — claim summaries read once per distinct page id.
//! The measured split (`TaskCardLoadStats` plus claim reads) is
//! asserted in tests: light-key scans may examine every entry's
//! stamp and cached bytes, but Markdown opens on a warm cache grow
//! with cache misses, not with the corpus. Below the cache
//! threshold (64 entries, pre-existing) — and wherever the cache
//! is disabled (with `HODEI_BOARDS_HOSTED_MODE`, on-disk cache
//! disabled) — the direct light parse still opens each file to read
//! its frontmatter; the deviation is bounded to that key scan and
//! never retains bodies.
//!
//! Out of scope, by design and declared in HDB-361: the separate
//! all-events audit view. The lifecycle model carries a `journal`
//! stamp origin, but no writer in this tree produces it (verified:
//! no non-test code stamps `Journal`), and a re-close overwrites
//! the single vigente stamp — without a transition journal there
//! is no honest complete audit to serve, so none is simulated.
//! The history rows themselves carry the vigente stamps only.

use std::cmp::Ordering;

use axum::extract::{Extension, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::task::{
    self, history_stamp, load_archived_tasks_card_light, load_tasks_card_light, Task,
    TaskCardLoadStats,
};
use serde_json::{json, Value};

use super::task_read::{list_claim_summaries_counted, TaskClaimSummary};
use super::{configured_statuses, error_response, json_response, query_first, query_pairs};

/// Cursor wire version. Bumped to 3 by HDB-361: the fingerprint now
/// binds the resolved date range and the combined history filters,
/// so a version-2 cursor is foreign to this contract (400), never
/// silently reinterpreted.
const CURSOR_VERSION: u32 = 3;
const ROUTE_BOARD_CARDS: &str = "board-cards";
const ROUTE_HISTORY_TASKS: &str = "history-tasks";
const ORDER_BOARD: &str = "status,ordinal,id,origin,file";
const ORDER_BOARD_TERMINAL: &str = "event-desc,id,origin,file";
const ORDER_HISTORY: &str = "event-desc,id,origin,file";
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

/// Failure of one card page read, already classified for HTTP.
#[derive(Debug)]
pub(super) struct CardPageError {
    status: StatusCode,
    message: String,
}

impl CardPageError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: message.into(),
        }
    }

    fn stale_cursor() -> Self {
        Self {
            status: StatusCode::CONFLICT,
            message: "stale cursor: the snapshot changed and its anchor is no longer in this view; restart pagination".to_string(),
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: message.into(),
        }
    }

    /// Renders the failure with the shared JSON error shape.
    fn into_response(self) -> Response {
        error_response(self.status, &self.message)
    }
}

pub(super) type CardPageResult<T> = Result<T, CardPageError>;

/// `GET /api/board/cards` parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BoardCardsRequest {
    pub(super) status_id: Option<String>,
    pub(super) limit: usize,
    pub(super) after: Option<String>,
}

/// History universe selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryScope {
    All,
    Completed,
    Archived,
}

impl HistoryScope {
    fn canonical(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Completed => "completed",
            Self::Archived => "archived",
        }
    }
}

/// `GET /api/history/tasks` parameters (scope and date range from
/// HDB-359; combined text/assignee/tag/milestone filters, the
/// Unknown-only selector and the fixed zone offset from HDB-361).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct HistoryTasksRequest {
    pub(super) scope: HistoryScope,
    pub(super) from: Option<String>,
    pub(super) until: Option<String>,
    /// Case-insensitive substring over task id and title.
    pub(super) q: Option<String>,
    /// Exact assignee match (leading `@` ignored, case-insensitive).
    pub(super) assignee: Option<String>,
    /// Exact label match (case-insensitive).
    pub(super) tag: Option<String>,
    /// Exact milestone match (case-insensitive).
    pub(super) milestone: Option<String>,
    /// `true` selects only rows whose event stamp is Unknown.
    pub(super) unknown_date: bool,
    /// Fixed offset east of UTC, in minutes, for date-only bounds.
    pub(super) tz_offset_minutes: i32,
    pub(super) limit: usize,
    pub(super) after: Option<String>,
}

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
    /// Milestone scalar retained by the card-light projection
    /// (HDB-361); `None` when the task names no milestone.
    pub(super) milestone: Option<String>,
    pub(super) checklist_done: usize,
    pub(super) checklist_total: usize,
    /// Live claim dimension on board cards; `None` (JSON null) on
    /// history rows, which carry no live claim.
    pub(super) claim: Option<TaskClaimSummary>,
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
    /// Light-key scan cost of the underlying loads (AC2 split).
    /// Read by the measurement tests; not serialized.
    #[allow(dead_code)]
    pub(super) load_stats: TaskCardLoadStats,
    /// Claim-record reads spent enriching this page (AC2 split).
    /// Read by the measurement tests; not serialized.
    #[allow(dead_code)]
    pub(super) claim_reads: usize,
}

/// Identity anchor of one row inside a sorted universe: the cursor
/// resumes after the row carrying this exact identity.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CardAnchor {
    origin: String,
    id: String,
    file_name: String,
}

/// Decoded cursor payload (the wire form is its hex encoding).
#[derive(Debug, Clone, PartialEq, Eq)]
struct CursorPayload {
    route: String,
    fingerprint: String,
    revision: String,
    last: CardAnchor,
}

fn source_of(task: &Task) -> &'static str {
    if task.archived {
        "archived"
    } else {
        "local"
    }
}

/// Origin directory of one row (`local`, `archive` or `legacy`):
/// the identity component that keeps `archive/tasks` and the legacy
/// `completed/` directory apart even when id and file name coincide
/// (M1). The wire `source` above stays the coarse archived/local
/// label; identity is never built from it.
fn origin_of(task: &Task) -> &'static str {
    task.origin.as_str()
}

fn file_name_of(task: &Task) -> String {
    task.file_path
        .as_ref()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn anchor_of(task: &Task) -> CardAnchor {
    CardAnchor {
        origin: origin_of(task).to_string(),
        id: task.id.clone(),
        file_name: file_name_of(task),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let value = |byte: u8| -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        out.push((value(pair[0])? << 4) | value(pair[1])?);
    }
    Some(out)
}

/// Encodes one cursor payload. The encoding is opaque by contract
/// (clients must not parse it); it is not encrypted and carries no
/// secret — the fingerprint inside is a one-way hash.
fn encode_cursor(payload: &CursorPayload) -> String {
    let value = json!({
        "v": CURSOR_VERSION,
        "route": payload.route,
        "fp": payload.fingerprint,
        "rev": payload.revision,
        "id": payload.last.id,
        "file": payload.last.file_name,
        "org": payload.last.origin,
    });
    hex_encode(value.to_string().as_bytes())
}

fn decode_cursor(raw: &str) -> CardPageResult<CursorPayload> {
    let invalid = || CardPageError::bad_request("invalid cursor");
    let bytes = hex_decode(raw.trim()).ok_or_else(invalid)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let field = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    if value.get("v").and_then(Value::as_u64) != Some(u64::from(CURSOR_VERSION)) {
        return Err(invalid());
    }
    Ok(CursorPayload {
        route: field("route").ok_or_else(invalid)?,
        fingerprint: field("fp").ok_or_else(invalid)?,
        revision: field("rev").ok_or_else(invalid)?,
        last: CardAnchor {
            origin: field("org").ok_or_else(invalid)?,
            id: field("id").ok_or_else(invalid)?,
            file_name: field("file").ok_or_else(invalid)?,
        },
    })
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

/// Fingerprint of everything a cursor is bound to: route, project
/// identity, visible principal scope, filters and order. Any change
/// makes a presented cursor foreign (400) rather than merely old.
fn request_fingerprint(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    root: &str,
    source: &str,
    route: &str,
    order: &str,
    filters: &[String],
) -> String {
    let principal = match super::LocalApiState::hosted_context(context) {
        Some(verified) => format!("{:?}", verified.principal()),
        None => "local".to_string(),
    };
    let mut parts = vec![
        route.to_string(),
        state.project_id.clone().unwrap_or_default(),
        root.to_string(),
        source.to_string(),
        principal,
        order.to_string(),
    ];
    parts.extend(filters.iter().cloned());
    sha256_hex(parts.join("\u{0}").as_bytes())
}

/// Snapshot revision of one universe: a hash over its identity
/// rows (origin directory, file name, file stamp) and the configured
/// statuses the universe was filtered with. Rows are the visible,
/// filtered set, so a change to a withheld file does not churn
/// every cursor, while any visible change — content edit (stamp
/// change), add, delete, rename, reorder — moves the revision.
/// The stamp shares the task cache's declared limit: a content
/// change preserving size, mtime, inode and mode at once is not
/// detected until the stamps move.
fn snapshot_revision(universe: &[Task], configured_statuses: &[String]) -> String {
    let mut lines: Vec<String> = universe
        .iter()
        .map(|task| {
            let stamp = task.file_path.as_ref().and_then(|path| {
                std::fs::metadata(path).ok().map(|metadata| {
                    #[cfg(unix)]
                    let (inode, mode) = {
                        use std::os::unix::fs::MetadataExt;
                        (metadata.ino(), metadata.mode())
                    };
                    #[cfg(not(unix))]
                    let (inode, mode) = (0u64, 0u32);
                    let (secs, nanos) = match metadata.modified() {
                        Ok(time) => match time.duration_since(std::time::UNIX_EPOCH) {
                            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
                            Err(e) => (-(e.duration().as_secs() as i64), 0),
                        },
                        Err(_) => (0, 0),
                    };
                    format!(
                        "{}:{}:{}:{}:{}:{}",
                        metadata.len(),
                        secs,
                        nanos,
                        inode,
                        mode,
                        ""
                    )
                })
            });
            format!(
                "{}\u{0}{}\u{0}{}",
                origin_of(task),
                file_name_of(task),
                stamp.unwrap_or_default()
            )
        })
        .collect();
    lines.sort();
    sha256_hex(
        format!(
            "{}\u{0}statuses={}",
            lines.join("\n"),
            configured_statuses.join(",")
        )
        .as_bytes(),
    )
}

/// Days from civil date (Howard Hinnant's algorithm); paired with
/// the local API's `civil_from_days` for roundtrip validation.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn two_digits(bytes: &[u8], at: usize) -> Option<i64> {
    let hi = *bytes.get(at)?;
    let lo = *bytes.get(at + 1)?;
    if !hi.is_ascii_digit() || !lo.is_ascii_digit() {
        return None;
    }
    Some(i64::from(hi - b'0') * 10 + i64::from(lo - b'0'))
}

/// Parses a stored or requested instant to microseconds since the
/// Unix epoch. Accepts `YYYY-MM-DD` (returns midnight UTC and the
/// date-only flag), `YYYY-MM-DDTHH:MM[:SS[.frac]]` with a `Z` or
/// `±HH:MM` zone; a missing zone reads as UTC. Invalid calendar
/// dates (roundtrip through `civil_from_days` fails) are rejected.
fn parse_instant_micros(raw: &str) -> Option<(i128, bool)> {
    let text = raw.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !bytes[0..4].iter().all(u8::is_ascii_digit)
        || !bytes[5..7].iter().all(u8::is_ascii_digit)
        || !bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let year: i64 = text[0..4].parse().ok()?;
    let month: i64 = text[5..7].parse().ok()?;
    let day: i64 = text[8..10].parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    if super::civil_from_days(days) != (year, month, day) {
        return None;
    }
    let day_micros = i128::from(days) * 86_400_000_000;
    if bytes.len() == 10 {
        return Some((day_micros, true));
    }
    if bytes[10] != b'T' && bytes[10] != b' ' {
        return None;
    }
    let hour = two_digits(bytes, 11)?;
    let minute = two_digits(bytes, 14)?;
    if bytes.get(13) != Some(&b':') || hour > 23 || minute > 59 {
        return None;
    }
    let mut pos = 16;
    let mut second: i64 = 0;
    if bytes.get(pos) == Some(&b':') {
        second = two_digits(bytes, pos + 1)?;
        if second > 60 {
            return None;
        }
        pos += 3;
    }
    let mut frac_micros: i128 = 0;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == start {
            return None;
        }
        let digits = &text[start..pos];
        let taken = &digits[..digits.len().min(6)];
        frac_micros = format!("{taken:0<6}").parse().ok()?;
    }
    let offset_micros: i128 = match bytes.get(pos) {
        None => 0,
        Some(b'Z') if pos + 1 == bytes.len() => 0,
        Some(sign @ (b'+' | b'-')) => {
            if bytes.len() != pos + 6 || bytes[pos + 3] != b':' {
                return None;
            }
            let oh = two_digits(bytes, pos + 1)?;
            let om = two_digits(bytes, pos + 4)?;
            if oh > 23 || om > 59 {
                return None;
            }
            let secs = i128::from(oh * 3600 + om * 60) * 1_000_000;
            if *sign == b'+' {
                -secs
            } else {
                secs
            }
        }
        _ => return None,
    };
    let tod = i128::from(hour * 3600 + minute * 60 + second) * 1_000_000;
    Some((day_micros + tod + frac_micros + offset_micros, false))
}

/// Inclusive/exclusive upper bound of a history date range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundHi {
    Inclusive(i128),
    Exclusive(i128),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DateRange {
    from: Option<i128>,
    until: Option<BoundHi>,
}

impl DateRange {
    fn is_bounded(&self) -> bool {
        self.from.is_some() || self.until.is_some()
    }

    /// Canonical fingerprint form of the resolved range: the
    /// inclusive `from` microsecond and the EXCLUSIVE `until`
    /// microsecond bound (an inclusive instant `until` at `v`
    /// admits exactly the microseconds `<= v`, i.e. `< v + 1`, so
    /// it canonicalizes to `v + 1`; a date-only `until` is already
    /// exclusive at the next local midnight). Equivalent spellings
    /// of one range — date at offset 0 vs midnight instant, whole
    /// day vs its last microsecond — share this form; ranges that
    /// resolve differently never collide.
    fn canonical_parts(&self) -> (String, String) {
        let from = self
            .from
            .map(|micros| format!("from={micros}"))
            .unwrap_or_else(|| "from=".to_string());
        let until = match self.until {
            None => "until-excl=".to_string(),
            Some(BoundHi::Exclusive(micros)) => format!("until-excl={micros}"),
            Some(BoundHi::Inclusive(micros)) => format!("until-excl={}", micros + 1),
        };
        (from, until)
    }

    fn contains(&self, micros: i128) -> bool {
        if self.from.is_some_and(|from| micros < from) {
            return false;
        }
        match self.until {
            Some(BoundHi::Inclusive(hi)) => micros <= hi,
            Some(BoundHi::Exclusive(hi)) => micros < hi,
            None => true,
        }
    }
}

/// Resolves `from`/`until` to microsecond bounds. A date-only
/// bound names a natural day in the fixed zone offset
/// `tz_offset_minutes` east of UTC: its local midnight is the UTC
/// midnight minus the offset. An instant bound is absolute and
/// ignores the offset. Callers validate the offset range.
fn parse_date_range(
    from: Option<&str>,
    until: Option<&str>,
    tz_offset_minutes: i32,
) -> CardPageResult<DateRange> {
    let offset_micros = i128::from(tz_offset_minutes) * 60_000_000;
    let mut range = DateRange::default();
    if let Some(raw) = from.filter(|v| !v.trim().is_empty()) {
        let (micros, date_only) = parse_instant_micros(raw)
            .ok_or_else(|| CardPageError::bad_request("invalid from date"))?;
        range.from = Some(if date_only {
            micros - offset_micros
        } else {
            micros
        });
    }
    if let Some(raw) = until.filter(|v| !v.trim().is_empty()) {
        let (micros, date_only) = parse_instant_micros(raw)
            .ok_or_else(|| CardPageError::bad_request("invalid until date"))?;
        range.until = Some(if date_only {
            BoundHi::Exclusive(micros - offset_micros + 86_400_000_000)
        } else {
            BoundHi::Inclusive(micros)
        });
    }
    if let (Some(from_micros), Some(hi)) = (range.from, range.until) {
        let (hi_micros, exclusive) = match hi {
            BoundHi::Inclusive(v) => (v, false),
            BoundHi::Exclusive(v) => (v, true),
        };
        if from_micros > hi_micros || (exclusive && from_micros == hi_micros) {
            return Err(CardPageError::bad_request(
                "invalid date range: from is after until",
            ));
        }
    }
    Ok(range)
}

/// Identity tiebreak shared by both orders: oracle id order, then
/// origin directory, then file name (the last two only matter for
/// duplicate ids; origin plus file name keep every duplicate
/// apart, including the same id and file name living in both
/// `archive/tasks` and the legacy `completed/` directory).
fn compare_identity(left: &Task, right: &Task) -> Ordering {
    task::compare_task_ids(&left.id, &right.id)
        .then_with(|| origin_of(left).cmp(origin_of(right)))
        .then_with(|| file_name_of(left).cmp(&file_name_of(right)))
}

fn status_rank(status: &str, configured: &[String]) -> (usize, String) {
    let trimmed = status.trim();
    match configured
        .iter()
        .position(|known| known.trim().eq_ignore_ascii_case(trimmed))
    {
        Some(index) => (index, String::new()),
        None => (configured.len(), trimmed.to_lowercase()),
    }
}

/// Board order: configured-status position, manual position
/// (`ordinal` ascending, tasks without one last), identity.
fn sort_board_tasks(tasks: &mut Vec<Task>, configured: &[String]) {
    tasks.sort_by(|left, right| {
        status_rank(&left.status, configured)
            .cmp(&status_rank(&right.status, configured))
            .then_with(|| match (left.ordinal, right.ordinal) {
                (Some(a), Some(b)) => a.cmp(&b),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            })
            .then_with(|| compare_identity(left, right))
    });
}

/// Terminal-column board order: completion instant descending,
/// unstamped rows last, identity tiebreak. The `ordinal` plays no
/// part here by design — the finished column admits no manual
/// reordering, so recency is the only order a reader can act on.
fn sort_terminal_board_tasks(tasks: &mut Vec<Task>) {
    let mut keyed: Vec<(Option<i128>, Task)> = tasks
        .drain(..)
        .map(|task| (history_event(&task).0, task))
        .collect();
    keyed.sort_by(|left, right| {
        let primary = match (left.0, right.0) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        primary.then_with(|| compare_identity(&left.1, &right.1))
    });
    *tasks = keyed.into_iter().map(|(_, task)| task).collect();
}

/// One history row with its precomputed event key.
#[derive(Debug)]
struct HistoryRow {
    task: Task,
    event_micros: Option<i128>,
    event_at: Option<String>,
}

/// Event key of one task through the shared `history_stamp` rule:
/// archived reads `archived_at` (a legacy archived task carrying
/// only `completed_at` is therefore Unknown, with no fallback),
/// otherwise `completed_at`; an absent or unparseable stamp is
/// Unknown (`None`, `eventTime: null`).
fn history_event(task: &Task) -> (Option<i128>, Option<String>) {
    match history_stamp(task) {
        Some(stamp) => match parse_instant_micros(&stamp.at) {
            Some((micros, _)) => (Some(micros), Some(stamp.at.clone())),
            None => (None, None),
        },
        None => (None, None),
    }
}

/// History order: event instant descending, Unknown last, identity
/// tiebreak — total even when every stamp ties.
fn sort_history_rows(rows: &mut Vec<HistoryRow>) {
    rows.sort_by(|left, right| {
        let primary = match (left.event_micros, right.event_micros) {
            (Some(a), Some(b)) => b.cmp(&a),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        primary.then_with(|| compare_identity(&left.task, &right.task))
    });
}

/// Start index of the requested page inside one sorted universe.
/// A missing anchor is a stale cursor (409): it either moved out
/// of the view or vanished, and resuming would silently skip or
/// repeat rows.
fn page_window<T>(
    rows: &[T],
    anchor: Option<&CardAnchor>,
    identity_of: impl Fn(&T) -> CardAnchor,
) -> CardPageResult<usize> {
    match anchor {
        None => Ok(0),
        Some(anchor) => rows
            .iter()
            .position(|row| identity_of(row) == *anchor)
            .map(|index| index + 1)
            .ok_or_else(CardPageError::stale_cursor),
    }
}

/// Builds the next cursor after a page, or `None` at the end of
/// the universe. The cursor always names the revision of the
/// snapshot that produced this page, never a later one.
fn next_cursor_for<T>(
    rows: &[T],
    start: usize,
    page_len: usize,
    route: &str,
    fingerprint: &str,
    revision: &str,
    identity_of: impl Fn(&T) -> CardAnchor,
) -> Option<String> {
    let end = start + page_len;
    if page_len == 0 || end >= rows.len() {
        return None;
    }
    Some(encode_cursor(&CursorPayload {
        route: route.to_string(),
        fingerprint: fingerprint.to_string(),
        revision: revision.to_string(),
        last: identity_of(&rows[end - 1]),
    }))
}

/// Validates a presented cursor against this request. Malformed
/// cursors and fingerprint/route mismatches are foreign (400);
/// revision drift alone is not an error here — the caller reports
/// it through re-anchoring or the stale-cursor path.
fn check_cursor(
    raw_after: Option<&str>,
    route: &str,
    fingerprint: &str,
) -> CardPageResult<Option<CursorPayload>> {
    let Some(raw) = raw_after.filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    let payload = decode_cursor(raw)?;
    if payload.route != route || payload.fingerprint != fingerprint {
        return Err(CardPageError::bad_request(
            "cursor does not belong to this request",
        ));
    }
    Ok(Some(payload))
}

/// Normalized form of one exact-match filter value (assignee, tag,
/// milestone): trimmed and lowercased. `None` when the request
/// carries no usable value. The same normalization feeds both the
/// row match and the cursor fingerprint, so spellings that differ
/// only in case or padding share one cursor identity.
fn normalized_exact(raw: Option<&str>, strip_at: bool) -> Option<String> {
    let text = raw?.trim();
    let text = if strip_at {
        text.trim_start_matches('@').trim()
    } else {
        text
    };
    if text.is_empty() {
        None
    } else {
        Some(text.to_lowercase())
    }
}

/// Normalized `q` substring: trimmed and lowercased; `None` when
/// absent or blank.
fn normalized_query(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_lowercase())
    }
}

/// Applies the combined text filters (HDB-361) to one history row:
/// `q` is a case-insensitive substring over id and title; assignee,
/// tag and milestone are exact normalized matches. `None` filters
/// admit every row.
fn history_text_filters_match(
    task: &Task,
    query: &Option<String>,
    assignee: &Option<String>,
    tag: &Option<String>,
    milestone: &Option<String>,
) -> bool {
    if let Some(needle) = query {
        if !task.id.to_lowercase().contains(needle.as_str())
            && !task.title.to_lowercase().contains(needle.as_str())
        {
            return false;
        }
    }
    if let Some(want) = assignee {
        if !task
            .assignee
            .iter()
            .any(|value| normalized_exact(Some(value), true).as_deref() == Some(want.as_str()))
        {
            return false;
        }
    }
    if let Some(want) = tag {
        if !task
            .labels
            .iter()
            .any(|value| normalized_exact(Some(value), false).as_deref() == Some(want.as_str()))
        {
            return false;
        }
    }
    if let Some(want) = milestone {
        let matches = task
            .milestone
            .as_deref()
            .and_then(|value| normalized_exact(Some(value), false))
            .as_deref()
            == Some(want.as_str());
        if !matches {
            return false;
        }
    }
    true
}

fn checklist_counts(task: &Task) -> (usize, usize) {
    let done = task
        .acceptance_criteria_items
        .iter()
        .chain(task.definition_of_done_items.iter())
        .filter(|item| item.checked)
        .count();
    let total = task.acceptance_criteria_items.len() + task.definition_of_done_items.len();
    (done, total)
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
        claim,
        event_time,
    }
}

/// Reads one board-cards page. Authorization (the shared
/// `hosted_visible_tasks` cut) runs before counting or projecting;
/// sorting and windowing happen over card-light keys, and claim
/// enrichment is paid only for the rows on the returned page.
pub(super) fn read_board_cards(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    request: &BoardCardsRequest,
) -> CardPageResult<CardPageRead> {
    let project = state.project.read().expect("project lock");
    let (task_ref_project, root, source) = project_identity(state, &project);
    let configured = configured_statuses(&project);
    let status_filter = format!(
        "status={}",
        request
            .status_id
            .as_deref()
            .map(|v| v.trim().to_lowercase())
            .unwrap_or_else(|| "*".to_string())
    );
    // A single-column request for the terminal status reads by
    // completion recency, never by manual position (see the module
    // contract); the fingerprint binds that order.
    let terminal_requested = request.status_id.as_deref().is_some_and(|status| {
        task::is_terminal_status(status, &project.config)
    });
    let order = if terminal_requested {
        ORDER_BOARD_TERMINAL
    } else {
        ORDER_BOARD
    };
    let fingerprint = request_fingerprint(
        state,
        context,
        &root,
        &source,
        ROUTE_BOARD_CARDS,
        order,
        &[status_filter],
    );
    let cursor = check_cursor(request.after.as_deref(), ROUTE_BOARD_CARDS, &fingerprint)?;

    let (loaded, load_stats) = load_tasks_card_light(&project)
        .map_err(|error| CardPageError::internal(error.to_string()))?;
    let visible = state.hosted_visible_tasks(context, loaded);
    let mut universe: Vec<Task> = visible
        .into_iter()
        .filter(|task| {
            request
                .status_id
                .as_deref()
                .is_none_or(|want| task.status.trim().eq_ignore_ascii_case(want.trim()))
        })
        .collect();
    if terminal_requested {
        sort_terminal_board_tasks(&mut universe);
    } else {
        sort_board_tasks(&mut universe, &configured);
    }
    let revision = snapshot_revision(&universe, &configured);
    let reanchored = cursor
        .as_ref()
        .is_some_and(|payload| payload.revision != revision);
    let start = page_window(
        &universe,
        cursor.as_ref().map(|payload| &payload.last),
        anchor_of,
    )?;
    let page: Vec<Task> = universe
        .iter()
        .skip(start)
        .take(request.limit)
        .cloned()
        .collect();
    let next_cursor = next_cursor_for(
        &universe,
        start,
        page.len(),
        ROUTE_BOARD_CARDS,
        &fingerprint,
        &revision,
        anchor_of,
    );
    // Enrichment, paged: one claim read per distinct page id.
    let (claims, counts) = list_claim_summaries_counted(state, &project, &page);
    let items = page
        .iter()
        .map(|task| {
            let event_time = match &task.completed_at {
                Some(stamp) => parse_instant_micros(&stamp.at).map(|_| stamp.at.clone()),
                None => None,
            };
            card_summary(
                task,
                &task_ref_project,
                claims.get(&task.id).cloned(),
                event_time,
            )
        })
        .collect();
    Ok(CardPageRead {
        items,
        total_visible: universe.len(),
        next_cursor,
        snapshot_revision: revision,
        reanchored,
        load_stats,
        claim_reads: counts.claim_reads,
    })
}

/// Reads one history-tasks page (see the module contract for the
/// scope, stamp and Unknown rules). History rows carry no live
/// claim enrichment, so claim reads stay at zero here.
pub(super) fn read_history_tasks(
    state: &super::LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    request: &HistoryTasksRequest,
) -> CardPageResult<CardPageRead> {
    let project = state.project.read().expect("project lock");
    let (task_ref_project, root, source) = project_identity(state, &project);
    let configured = configured_statuses(&project);
    let range = parse_date_range(
        request.from.as_deref(),
        request.until.as_deref(),
        request.tz_offset_minutes,
    )?;
    if request.unknown_date && range.is_bounded() {
        return Err(CardPageError::bad_request(
            "unknownDate cannot be combined with from/until",
        ));
    }
    let query = normalized_query(request.q.as_deref());
    let assignee = normalized_exact(request.assignee.as_deref(), true);
    let tag = normalized_exact(request.tag.as_deref(), false);
    let milestone = normalized_exact(request.milestone.as_deref(), false);
    let (from_part, until_part) = range.canonical_parts();
    let fingerprint = request_fingerprint(
        state,
        context,
        &root,
        &source,
        ROUTE_HISTORY_TASKS,
        ORDER_HISTORY,
        &[
            format!("scope={}", request.scope.canonical()),
            from_part,
            until_part,
            format!("unknown={}", u8::from(request.unknown_date)),
            format!("q={}", query.as_deref().unwrap_or("")),
            format!("assignee={}", assignee.as_deref().unwrap_or("")),
            format!("tag={}", tag.as_deref().unwrap_or("")),
            format!("milestone={}", milestone.as_deref().unwrap_or("")),
        ],
    );
    let cursor = check_cursor(request.after.as_deref(), ROUTE_HISTORY_TASKS, &fingerprint)?;

    let mut load_stats = TaskCardLoadStats::default();
    let mut rows: Vec<HistoryRow> = Vec::new();
    if matches!(request.scope, HistoryScope::Completed | HistoryScope::All) {
        let (loaded, stats) = load_tasks_card_light(&project)
            .map_err(|error| CardPageError::internal(error.to_string()))?;
        load_stats.absorb(stats);
        for task in state.hosted_visible_tasks(context, loaded) {
            if task::is_terminal_status(&task.status, &project.config) {
                let (event_micros, event_at) = history_event(&task);
                rows.push(HistoryRow {
                    task,
                    event_micros,
                    event_at,
                });
            }
        }
    }
    if matches!(request.scope, HistoryScope::Archived | HistoryScope::All) {
        let (loaded, stats) = load_archived_tasks_card_light(&project)
            .map_err(|error| CardPageError::internal(error.to_string()))?;
        load_stats.absorb(stats);
        for task in state.hosted_visible_tasks(context, loaded) {
            let (event_micros, event_at) = history_event(&task);
            rows.push(HistoryRow {
                task,
                event_micros,
                event_at,
            });
        }
    }
    rows.retain(|row| {
        history_text_filters_match(&row.task, &query, &assignee, &tag, &milestone)
    });
    if request.unknown_date {
        rows.retain(|row| row.event_micros.is_none());
    } else if range.is_bounded() {
        rows.retain(|row| {
            row.event_micros
                .is_some_and(|micros| range.contains(micros))
        });
    }
    sort_history_rows(&mut rows);
    let universe_tasks: Vec<Task> = rows.iter().map(|row| row.task.clone()).collect();
    let revision = snapshot_revision(&universe_tasks, &configured);
    let reanchored = cursor
        .as_ref()
        .is_some_and(|payload| payload.revision != revision);
    let identity_of = |row: &HistoryRow| anchor_of(&row.task);
    let start = page_window(
        &rows,
        cursor.as_ref().map(|payload| &payload.last),
        identity_of,
    )?;
    let page_rows: Vec<&HistoryRow> = rows.iter().skip(start).take(request.limit).collect();
    let next_cursor = next_cursor_for(
        &rows,
        start,
        page_rows.len(),
        ROUTE_HISTORY_TASKS,
        &fingerprint,
        &revision,
        identity_of,
    );
    let items = page_rows
        .iter()
        .map(|row| card_summary(&row.task, &task_ref_project, None, row.event_at.clone()))
        .collect();
    Ok(CardPageRead {
        items,
        total_visible: rows.len(),
        next_cursor,
        snapshot_revision: revision,
        reanchored,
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
        "eventTime": card.event_time,
    })
}

/// Renders the shared page document: `items`, `totalVisible`,
/// `nextCursor` (null at the end of the universe),
/// `snapshotRevision` and the `reanchored` notice.
fn card_page_json(read: &CardPageRead) -> Value {
    json!({
        "items": read.items.iter().map(card_summary_json).collect::<Vec<_>>(),
        "totalVisible": read.total_visible,
        "nextCursor": read.next_cursor,
        "snapshotRevision": read.snapshot_revision,
        "reanchored": read.reanchored,
    })
}

fn parse_limit(raw: Option<String>) -> CardPageResult<usize> {
    match raw.filter(|v| !v.trim().is_empty()) {
        None => Ok(DEFAULT_LIMIT),
        Some(text) => {
            let value: usize = text.trim().parse().map_err(|_| {
                CardPageError::bad_request(format!(
                    "invalid limit: expected an integer between 1 and {MAX_LIMIT}"
                ))
            })?;
            if !(1..=MAX_LIMIT).contains(&value) {
                return Err(CardPageError::bad_request(format!(
                    "invalid limit: expected an integer between 1 and {MAX_LIMIT}"
                )));
            }
            Ok(value)
        }
    }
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
        limit: parse_limit(query_first(&pairs, "limit"))?,
        after: query_first(&pairs, "after"),
    })
}

fn parse_history_tasks_request(raw_query: Option<&str>) -> CardPageResult<HistoryTasksRequest> {
    let pairs = query_pairs(raw_query);
    let scope = match query_first(&pairs, "scope")
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim().to_lowercase())
        .as_deref()
    {
        None | Some("all") => HistoryScope::All,
        Some("completed") => HistoryScope::Completed,
        Some("archived") => HistoryScope::Archived,
        Some(_) => {
            return Err(CardPageError::bad_request(
                "invalid scope: expected all, completed or archived",
            ));
        }
    };
    let unknown_date = match query_first(&pairs, "unknownDate")
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim().to_lowercase())
        .as_deref()
    {
        None | Some("0") | Some("false") => false,
        Some("1") | Some("true") => true,
        Some(_) => {
            return Err(CardPageError::bad_request(
                "invalid unknownDate: expected 1 or 0",
            ));
        }
    };
    let tz_offset_minutes = match query_first(&pairs, "tzOffsetMinutes") {
        None => 0,
        Some(raw) => {
            let value: i32 = raw.trim().parse().map_err(|_| {
                CardPageError::bad_request(
                    "invalid tzOffsetMinutes: expected an integer between -840 and 840",
                )
            })?;
            if !(-840..=840).contains(&value) {
                return Err(CardPageError::bad_request(
                    "invalid tzOffsetMinutes: expected an integer between -840 and 840",
                ));
            }
            value
        }
    };
    Ok(HistoryTasksRequest {
        scope,
        from: query_first(&pairs, "from").filter(|v| !v.trim().is_empty()),
        until: query_first(&pairs, "until").filter(|v| !v.trim().is_empty()),
        q: query_first(&pairs, "q").filter(|v| !v.trim().is_empty()),
        assignee: query_first(&pairs, "assignee").filter(|v| !v.trim().is_empty()),
        tag: query_first(&pairs, "tag").filter(|v| !v.trim().is_empty()),
        milestone: query_first(&pairs, "milestone").filter(|v| !v.trim().is_empty()),
        unknown_date,
        tz_offset_minutes,
        limit: parse_limit(query_first(&pairs, "limit"))?,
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

#[cfg(test)]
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
}
