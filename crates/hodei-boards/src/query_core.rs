//! Shared board/history query core (HDB-362, R11 delivery F).
//!
//! One implementation of the visible universe, normalized filters,
//! order variants and the opaque cursor serves every enabled
//! surface: the GUI HTTP routes (`/api/board/cards`,
//! `/api/history/tasks`), the CLI (`task board-cards`,
//! `task history-tasks`), the local and hosted MCP tools, WebMCP
//! read tools and the Code Mode snapshot order. Surfaces supply an
//! already-authorized universe; this module never decides access,
//! it consumes the caller's cut (`hosted_visible_tasks` on gated
//! surfaces, the local corpus on local ones) and then applies the
//! same filter, sort and paging rules, so the same query over the
//! same corpus and snapshot yields the same ID sequence and the
//! same `nextCursor` page by page wherever the cursor is ported.
//!
//! Order variants are part of query identity: no `statusId` reads
//! manual board order, one terminal column reads completion
//! recency (`completed_at` descending), history reads event time
//! descending (`history_stamp`). A cursor minted under one variant
//! is foreign (400) to another.
//!
//! Per-surface parity profile (declared, not simulated):
//!
//! - GUI HTTP, CLI, local MCP, WebMCP: server cursor v3, portable
//!   between local surfaces (identity = project id slot, canonical
//!   root, source, principal, filters, order). The project slot is
//!   the workspace manifest key when the project is listed in an
//!   enclosing workspace — the same key the GUI workspace mode
//!   marks on its per-project state — and empty for a standalone
//!   project; CLI and local MCP derive it from the manifest found
//!   upwards from the project root (see
//!   `workspace_project_id_for_root`), so every local surface mints
//!   byte-identical cursors in workspace mode too.
//! - Hosted MCP: same sequences over the hosted visible corpus;
//!   the cursor binds the verified principal and source HRN, so it
//!   is not interchangeable with a local cursor.
//! - Code Mode: full-snapshot surface by design. The sandbox input
//!   lists the visible tasks in global manual board order (this
//!   core's sort) as the GLOBAL list: archived tasks ride along,
//!   each marked `archived: true`, so filtering those marks out
//!   yields the GUI global sequence of active tasks while the
//!   unfiltered input also observes archived rows; it carries no
//!   cursor.
//! - Static browser export: surface-specific local pagination
//!   (`local:<offset>` cursor, no filter binding) implemented in
//!   the web bundle to mirror this core; see HDB-362 web patch
//!   0171 for the aligned rules. The parity proven for this
//!   surface is ALGORITHM parity over fixtures carrying the
//!   stamps, source and file paths the algorithm reads. The
//!   real static export as currently emitted degrades against
//!   that proof, as a declared limitation: its serializer
//!   carries no completion/archive stamps, no source and no
//!   file paths, and the exporter publishes active tasks only
//!   (no archived), so over a real export terminal recency and
//!   history dating fall back to Unknown/identity order and
//!   the archived scope is empty.
//! - SDK (TypeScript over the CLI): pages through the CLI commands
//!   above; iteration is explicit per page and never materializes
//!   the corpus (see `sdk/client.ts`).
//!
//! The hosted profile widens nothing here: claim summaries are a
//! board enrichment the calling surface applies after the core
//! page (history rows always carry `claimSummary: null`), and a
//! `CardLight` row is never presented as a complete record. Local
//! surfaces enrich through [`enrich_board_claims_file_store`] with
//! the same mapping the HTTP board applies (HDB-378); the hosted
//! profiles keep their declared gap (HDB-336) and never read the
//! local file claim store. Hosted rows date board terminal events
//! by `completed_at` and history events by `history_stamp`, exactly
//! as local rows do; the pre-existing hosted claims gap (HDB-336)
//! stays declared on the surfaces that surface claims.

use std::cmp::Ordering;

use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::task::{self, history_stamp, Task};
use serde_json::{json, Value};

/// Failure of one core query, classified for every surface: 400
/// for invalid input or a foreign cursor, 409 for a stale cursor
/// whose anchor left the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueryError {
    status: u16,
    message: String,
}

impl QueryError {
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }

    pub(crate) fn stale_cursor() -> Self {
        Self {
            status: 409,
            message: "stale cursor: the snapshot changed and its anchor is no longer in this view; restart pagination".to_string(),
        }
    }

    /// HTTP-shaped status code of this failure.
    pub(crate) fn status(&self) -> u16 {
        self.status
    }

    /// Human-readable failure message (no record content).
    pub(crate) fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for QueryError {}

/// Result of one core query.
pub(crate) type QueryResult<T> = Result<T, QueryError>;

/// Identity a cursor binds to, supplied by the calling surface:
/// project slot, canonical root, source label and principal scope
/// (`"local"` on local surfaces, the verified principal debug form
/// on gated ones — the same string the HTTP fingerprint used).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct QueryIdentity {
    pub(crate) project_id: String,
    pub(crate) root: String,
    pub(crate) source: String,
    pub(crate) principal: String,
}

/// Workspace project key of the project living exactly at `root`:
/// the manifest found upwards from `root` (the discovery the
/// workspace surfaces already use), matched against the readable
/// entry whose checkout `read_workspace_file` resolved to this
/// root. This is the same source the GUI workspace mode marks on
/// its per-project state (`entry.id` in `browser.rs`), so local
/// CLI/MCP cursors bind the same project slot as the GUI workspace
/// route. A standalone project no enclosing manifest lists gets
/// the empty slot, exactly like a single-project GUI state.
pub(crate) fn workspace_project_id_for_root(root: &std::path::Path) -> String {
    let Some(file) = hodei_boards_backlog::workspace::find_workspace_file_upwards(root)
        .ok()
        .flatten()
    else {
        return String::new();
    };
    let Ok(parsed) = hodei_boards_backlog::workspace::read_workspace_file(&file) else {
        return String::new();
    };
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    parsed
        .projects
        .iter()
        .find(|entry| {
            entry.error.is_none()
                && std::fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone())
                    == canonical_root
        })
        .map(|entry| entry.id.clone())
        .unwrap_or_default()
}

impl QueryIdentity {
    fn fingerprint(&self, route: &str, order: &str, filters: &[String]) -> String {
        let mut parts = vec![
            route.to_string(),
            self.project_id.clone(),
            self.root.clone(),
            self.source.clone(),
            self.principal.clone(),
            order.to_string(),
        ];
        parts.extend(filters.iter().cloned());
        sha256_hex(parts.join("\u{0}").as_bytes())
    }
}

/// Live claim dimension of one board card (HDB-378): the same
/// four fields the HTTP board enrichment reports (`claimState`,
/// `claimHolderSubject`, `claimGeneration`, `leaseExpiresAtUnix`).
/// `None` on the card renders `claimSummary: null` (history rows,
/// and board rows a surface did not enrich).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CoreClaimSummary {
    pub(crate) claim_state: String,
    pub(crate) holder_subject: Option<String>,
    pub(crate) generation: Option<u64>,
    pub(crate) lease_expires_at_unix: Option<i64>,
}

/// One row of a core page: the task plus its event instant as
/// stored (`None` = Unknown, JSON null).
#[derive(Debug, Clone)]
pub(crate) struct CoreCard {
    pub(crate) task: Task,
    pub(crate) event_time: Option<String>,
    pub(crate) claim: Option<CoreClaimSummary>,
}

/// One page of a core query plus its snapshot coordinates.
#[derive(Debug)]
pub(crate) struct CorePage {
    pub(crate) items: Vec<CoreCard>,
    pub(crate) total_visible: usize,
    pub(crate) next_cursor: Option<String>,
    pub(crate) snapshot_revision: String,
    pub(crate) reanchored: bool,
}

/// Configured statuses of a project (declared list, or the
/// defaults when none is configured) — the same rule the HTTP
/// surface applies, shared so every surface ranks statuses and
/// hashes snapshot revisions identically.
pub(crate) fn configured_statuses(config: &BacklogConfig) -> Vec<String> {
    if config.statuses.is_empty() {
        hodei_boards_backlog::config::DEFAULT_STATUSES
            .iter()
            .map(|value| (*value).to_string())
            .collect()
    } else {
        config.statuses.clone()
    }
}

/// Parses one `limit` value shared by every surface: absent or
/// blank reads the default (20); anything outside 1..=100 is 400.
pub(crate) fn parse_limit_value(raw: Option<&str>) -> QueryResult<usize> {
    match raw.filter(|v| !v.trim().is_empty()) {
        None => Ok(DEFAULT_LIMIT),
        Some(text) => {
            let value: usize = text.trim().parse().map_err(|_| {
                QueryError::bad_request(format!(
                    "invalid limit: expected an integer between 1 and {MAX_LIMIT}"
                ))
            })?;
            if !(1..=MAX_LIMIT).contains(&value) {
                return Err(QueryError::bad_request(format!(
                    "invalid limit: expected an integer between 1 and {MAX_LIMIT}"
                )));
            }
            Ok(value)
        }
    }
}

/// Parses the history scope value shared by every surface.
pub(crate) fn parse_history_scope(raw: Option<&str>) -> QueryResult<HistoryScope> {
    match raw
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim().to_lowercase())
        .as_deref()
    {
        None | Some("all") => Ok(HistoryScope::All),
        Some("completed") => Ok(HistoryScope::Completed),
        Some("archived") => Ok(HistoryScope::Archived),
        Some(_) => Err(QueryError::bad_request(
            "invalid scope: expected all, completed or archived",
        )),
    }
}

/// Parses the `unknownDate` flag value shared by every surface.
pub(crate) fn parse_unknown_date(raw: Option<&str>) -> QueryResult<bool> {
    match raw
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim().to_lowercase())
        .as_deref()
    {
        None | Some("0") | Some("false") => Ok(false),
        Some("1") | Some("true") => Ok(true),
        Some(_) => Err(QueryError::bad_request(
            "invalid unknownDate: expected 1 or 0",
        )),
    }
}

/// Parses the `tzOffsetMinutes` value shared by every surface:
/// minutes east of UTC in -840..=840, default 0.
pub(crate) fn parse_tz_offset_minutes(raw: Option<&str>) -> QueryResult<i32> {
    match raw {
        None => Ok(0),
        Some(raw) => {
            let value: i32 = raw.trim().parse().map_err(|_| {
                QueryError::bad_request(
                    "invalid tzOffsetMinutes: expected an integer between -840 and 840",
                )
            })?;
            if !(-840..=840).contains(&value) {
                return Err(QueryError::bad_request(
                    "invalid tzOffsetMinutes: expected an integer between -840 and 840",
                ));
            }
            Ok(value)
        }
    }
}

const CURSOR_VERSION: u32 = 3;
const ROUTE_BOARD_CARDS: &str = "board-cards";
const ROUTE_HISTORY_TASKS: &str = "history-tasks";
const ORDER_BOARD: &str = "status,ordinal,id,origin,file";
const ORDER_BOARD_TERMINAL: &str = "event-desc,id,origin,file";
const ORDER_HISTORY: &str = "event-desc,id,origin,file";
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoardCardsRequest {
    pub(crate) status_id: Option<String>,
    pub(crate) limit: usize,
    pub(crate) after: Option<String>,
}

/// History universe selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryScope {
    All,
    Completed,
    Archived,
}

impl HistoryScope {
    pub(crate) fn canonical(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Completed => "completed",
            Self::Archived => "archived",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HistoryTasksRequest {
    pub(crate) scope: HistoryScope,
    pub(crate) from: Option<String>,
    pub(crate) until: Option<String>,
    /// Case-insensitive substring over task id and title.
    pub(crate) q: Option<String>,
    /// Exact assignee match (leading `@` ignored, case-insensitive).
    pub(crate) assignee: Option<String>,
    /// Exact label match (case-insensitive).
    pub(crate) tag: Option<String>,
    /// Exact milestone match (case-insensitive).
    pub(crate) milestone: Option<String>,
    /// `true` selects only rows whose event stamp is Unknown.
    pub(crate) unknown_date: bool,
    /// Fixed offset east of UTC, in minutes, for date-only bounds.
    pub(crate) tz_offset_minutes: i32,
    pub(crate) limit: usize,
    pub(crate) after: Option<String>,
}

/// One light card, projected from a card-light task. Only the page
/// being served pays for this projection plus its claim summary.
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundHi {
    Inclusive(i128),
    Exclusive(i128),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DateRange {
    from: Option<i128>,
    until: Option<BoundHi>,
}

impl DateRange {
    pub(crate) fn is_bounded(&self) -> bool {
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
    pub(crate) fn canonical_parts(&self) -> (String, String) {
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

    pub(crate) fn contains(&self, micros: i128) -> bool {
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

fn decode_cursor(raw: &str) -> QueryResult<CursorPayload> {
    let invalid = || QueryError::bad_request("invalid cursor");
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
    snapshot_revision_with_stamp_of(universe.iter(), configured_statuses, &fresh_stamp_string)
}

/// Fresh metadata stamp of one row, formatted exactly as the
/// snapshot revision has always embedded it: `len:secs:nanos:inode:
/// mode:` (the trailing empty field is historic), or the empty
/// string when the file has no path or no readable metadata. The
/// indexed path (HDB-370) supplies the same string from the index's
/// captured stamps, so a revision minted over indexed rows is
/// byte-identical to one minted over freshly statted rows.
fn fresh_stamp_string(task: &Task) -> String {
    task.file_path
        .as_ref()
        .and_then(|path| {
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
        })
        .unwrap_or_default()
}

/// Snapshot revision over an iterator of rows whose per-row stamp
/// string comes from `stamp_of` (fresh metadata, or the board
/// index's captured stamps). Lines are sorted before hashing, so
/// the result depends only on the row set, never on iteration
/// order — the same contract the original implementation had.
pub(crate) fn snapshot_revision_with_stamp_of<'a>(
    tasks: impl Iterator<Item = &'a Task>,
    configured_statuses: &[String],
    stamp_of: &dyn Fn(&Task) -> String,
) -> String {
    let mut lines: Vec<String> = tasks
        .map(|task| {
            format!(
                "{}\u{0}{}\u{0}{}",
                origin_of(task),
                file_name_of(task),
                stamp_of(task)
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
pub(crate) fn parse_instant_micros(raw: &str) -> Option<(i128, bool)> {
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
    if crate::interfaces::local_api::civil_from_days(days) != (year, month, day) {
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

/// Resolves `from`/`until` to microsecond bounds. A date-only
/// bound names a natural day in the fixed zone offset
/// `tz_offset_minutes` east of UTC: its local midnight is the UTC
/// midnight minus the offset. An instant bound is absolute and
/// ignores the offset. Callers validate the offset range.
pub(crate) fn parse_date_range(
    from: Option<&str>,
    until: Option<&str>,
    tz_offset_minutes: i32,
) -> QueryResult<DateRange> {
    let offset_micros = i128::from(tz_offset_minutes) * 60_000_000;
    let mut range = DateRange::default();
    if let Some(raw) = from.filter(|v| !v.trim().is_empty()) {
        let (micros, date_only) = parse_instant_micros(raw)
            .ok_or_else(|| QueryError::bad_request("invalid from date"))?;
        range.from = Some(if date_only {
            micros - offset_micros
        } else {
            micros
        });
    }
    if let Some(raw) = until.filter(|v| !v.trim().is_empty()) {
        let (micros, date_only) = parse_instant_micros(raw)
            .ok_or_else(|| QueryError::bad_request("invalid until date"))?;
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
            return Err(QueryError::bad_request(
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
pub(crate) fn compare_identity(left: &Task, right: &Task) -> Ordering {
    task::compare_task_ids(&left.id, &right.id)
        .then_with(|| origin_of(left).cmp(origin_of(right)))
        .then_with(|| file_name_of(left).cmp(&file_name_of(right)))
}

pub(crate) fn status_rank(status: &str, configured: &[String]) -> (usize, String) {
    let trimmed = status.trim();
    match configured
        .iter()
        .position(|known| known.trim().eq_ignore_ascii_case(trimmed))
    {
        Some(index) => (index, String::new()),
        None => (configured.len(), trimmed.to_lowercase()),
    }
}

/// Board-order comparison of two rows (HDB-370 shares this single
/// definition with the board index, which materializes the same
/// order once per snapshot instead of per request).
pub(crate) fn board_order_cmp(left: &Task, right: &Task, configured: &[String]) -> Ordering {
    status_rank(&left.status, configured)
        .cmp(&status_rank(&right.status, configured))
        .then_with(|| match (left.ordinal, right.ordinal) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| compare_identity(left, right))
}

/// Board order: configured-status position, manual position
/// (`ordinal` ascending, tasks without one last), identity.
pub(crate) fn sort_board_tasks(tasks: &mut Vec<Task>, configured: &[String]) {
    tasks.sort_by(|left, right| board_order_cmp(left, right, configured));
}

/// Event-descending comparison shared by the terminal board order
/// and the history order: newest first, Unknown (`None`) last.
pub(crate) fn event_desc_cmp(left: Option<i128>, right: Option<i128>) -> Ordering {
    match (left, right) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Terminal-column comparison of two rows with their event keys
/// (HDB-370 shares this definition with the board index).
pub(crate) fn terminal_order_cmp(
    left_event: Option<i128>,
    left: &Task,
    right_event: Option<i128>,
    right: &Task,
) -> Ordering {
    event_desc_cmp(left_event, right_event).then_with(|| compare_identity(left, right))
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
    keyed.sort_by(|left, right| terminal_order_cmp(left.0, &left.1, right.0, &right.1));
    *tasks = keyed.into_iter().map(|(_, task)| task).collect();
}

/// Event key of one task through the shared `history_stamp` rule:
/// archived reads `archived_at` (a legacy archived task carrying
/// only `completed_at` is therefore Unknown, with no fallback),
/// otherwise `completed_at`; an absent or unparseable stamp is
/// Unknown (`None`, `eventTime: null`).
pub(crate) fn history_event(task: &Task) -> (Option<i128>, Option<String>) {
    match history_stamp(task) {
        Some(stamp) => match parse_instant_micros(&stamp.at) {
            Some((micros, _)) => (Some(micros), Some(stamp.at.clone())),
            None => (None, None),
        },
        None => (None, None),
    }
}

/// History-order comparison of two rows with their event keys
/// (HDB-370 shares this definition with the board index, which
/// materializes the same order once per snapshot).
pub(crate) fn history_order_cmp(
    left_event: Option<i128>,
    left: &Task,
    right_event: Option<i128>,
    right: &Task,
) -> Ordering {
    event_desc_cmp(left_event, right_event).then_with(|| compare_identity(left, right))
}

/// History order: event instant descending, Unknown last, identity
/// tiebreak — total even when every stamp ties.
fn sort_history_rows(rows: &mut Vec<HistoryRow>) {
    rows.sort_by(|left, right| {
        history_order_cmp(left.event_micros, &left.task, right.event_micros, &right.task)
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
) -> QueryResult<usize> {
    match anchor {
        None => Ok(0),
        Some(anchor) => rows
            .iter()
            .position(|row| identity_of(row) == *anchor)
            .map(|index| index + 1)
            .ok_or_else(QueryError::stale_cursor),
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
) -> QueryResult<Option<CursorPayload>> {
    let Some(raw) = raw_after.filter(|v| !v.trim().is_empty()) else {
        return Ok(None);
    };
    let payload = decode_cursor(raw)?;
    if payload.route != route || payload.fingerprint != fingerprint {
        return Err(QueryError::bad_request(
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
pub(crate) fn normalized_exact(raw: Option<&str>, strip_at: bool) -> Option<String> {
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
pub(crate) fn normalized_query(raw: Option<&str>) -> Option<String> {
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
pub(crate) fn history_text_filters_match(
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

pub(crate) fn checklist_counts(task: &Task) -> (usize, usize) {
    let done = task
        .acceptance_criteria_items
        .iter()
        .chain(task.definition_of_done_items.iter())
        .filter(|item| item.checked)
        .count();
    let total = task.acceptance_criteria_items.len() + task.definition_of_done_items.len();
    (done, total)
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

/// Renders one core page as the shared JSON page document used by
/// the CLI and MCP surfaces (the HTTP surface renders the same
/// shape with its own claim enrichment). `claimSummary` comes
/// from the card: board pages a local surface enriched through
/// [`enrich_board_claims_file_store`] carry the live summary;
/// history rows and unenriched board rows render null, exactly
/// as before (HDB-378).
pub(crate) fn page_json(page: &CorePage, project: &str) -> Value {
    let items: Vec<Value> = page
        .items
        .iter()
        .map(|card| {
            let task = &card.task;
            let (done, total) = checklist_counts(task);
            json!({
                "taskRef": {
                    "project": project,
                    "source": if task.archived { "archived" } else { "local" },
                    "id": task.id,
                },
                "title": task.title,
                "status": task.status,
                "assignee": task.assignee,
                "tags": task.labels,
                "milestone": task.milestone.as_deref().map(str::trim).filter(|v| !v.is_empty()),
                "checklistCounts": { "done": done, "total": total },
                "claimSummary": claim_summary_json(card.claim.as_ref()),
                "eventTime": card.event_time,
            })
        })
        .collect();
    json!({
        "items": items,
        "totalVisible": page.total_visible,
        "nextCursor": page.next_cursor,
        "snapshotRevision": page.snapshot_revision,
        "reanchored": page.reanchored,
    })
}

fn claim_summary_json(claim: Option<&CoreClaimSummary>) -> Value {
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

/// Enriches one board page with live claim summaries from the
/// local file claim store (HDB-378), with exactly the mapping the
/// HTTP board applies on the local profile (HDB-336): one record
/// read per distinct page id, `claim_summary_fields` with no
/// requesting principal (a live record reads `held-by-other`
/// here), and a failed read degrading to fail-closed `unknown`,
/// never to `free`. Only page rows are read; task bodies are
/// never opened. Callers must apply this only on local surfaces:
/// hosted profiles keep their declared `null` gap instead of
/// reading a local store.
pub(crate) fn enrich_board_claims_file_store(
    project: &hodei_boards_backlog::project::ProjectContext,
    page: &mut CorePage,
) {
    use hodei_boards_backlog::claims::{claim_summary_fields, ClaimLookup, FileClaimStore};
    let store = FileClaimStore::for_project(project);
    let now = crate::task_claims::claim_now();
    let mut by_id: std::collections::HashMap<String, CoreClaimSummary> =
        std::collections::HashMap::new();
    for card in &mut page.items {
        let summary = match by_id.get(&card.task.id) {
            Some(summary) => summary.clone(),
            None => {
                let summary = match store.current(&card.task.id) {
                    Ok(record) => {
                        let (claim_state, holder_subject, generation, lease_expires_at_unix) =
                            claim_summary_fields(&ClaimLookup::Known(record), None, true, now);
                        CoreClaimSummary {
                            claim_state,
                            holder_subject,
                            generation,
                            lease_expires_at_unix,
                        }
                    }
                    Err(_) => CoreClaimSummary {
                        claim_state: "unknown".to_string(),
                        holder_subject: None,
                        generation: None,
                        lease_expires_at_unix: None,
                    },
                };
                by_id.insert(card.task.id.clone(), summary.clone());
                summary
            }
        };
        card.claim = Some(summary);
    }
}

/// Shared board-request preparation: the terminal-variant
/// decision, the cursor fingerprint and foreign-cursor validation,
/// in the same order (and with the same error precedence) the
/// original page read applied. Both the loading entry point and
/// the indexed one (HDB-370) go through here, so a cursor minted
/// by one is judged by the other identically.
fn board_request_context(
    request: &BoardCardsRequest,
    config: &BacklogConfig,
    identity: &QueryIdentity,
) -> QueryResult<(bool, String, Option<CursorPayload>)> {
    let status_filter = format!(
        "status={}",
        request
            .status_id
            .as_deref()
            .map(|v| v.trim().to_lowercase())
            .unwrap_or_else(|| "*".to_string())
    );
    let terminal_requested = request
        .status_id
        .as_deref()
        .is_some_and(|status| task::is_terminal_status(status, config));
    let order = if terminal_requested {
        ORDER_BOARD_TERMINAL
    } else {
        ORDER_BOARD
    };
    let fingerprint = identity.fingerprint(ROUTE_BOARD_CARDS, order, &[status_filter]);
    let cursor = check_cursor(request.after.as_deref(), ROUTE_BOARD_CARDS, &fingerprint)?;
    Ok((terminal_requested, fingerprint, cursor))
}

/// Shared board-page tail over a universe that is already filtered
/// by status and sorted in the request's order variant: snapshot
/// revision (over `stamp_of` strings), re-anchor flag, cursor
/// window, next cursor and the page's event times. Only the page
/// rows are cloned into the result. Generic over the row handle
/// (`Task` on the loading path, `&Task` on the indexed path) so
/// neither path clones the universe to serve a page.
fn board_page_tail<T>(
    universe: &[T],
    configured: &[String],
    fingerprint: &str,
    cursor: &Option<CursorPayload>,
    limit: usize,
    stamp_of: &dyn Fn(&Task) -> String,
    task_of: impl Fn(&T) -> &Task,
    identity_of: impl Fn(&T) -> CardAnchor,
    cached_revision: Option<&str>,
) -> QueryResult<CorePage> {
    let revision = match cached_revision {
        Some(revision) => revision.to_string(),
        None => snapshot_revision_with_stamp_of(
            universe.iter().map(&task_of),
            configured,
            stamp_of,
        ),
    };
    let reanchored = cursor
        .as_ref()
        .is_some_and(|payload| payload.revision != revision);
    let start = page_window(
        universe,
        cursor.as_ref().map(|payload| &payload.last),
        &identity_of,
    )?;
    let page_len = limit.min(universe.len().saturating_sub(start));
    let next_cursor = next_cursor_for(
        universe,
        start,
        page_len,
        ROUTE_BOARD_CARDS,
        fingerprint,
        &revision,
        &identity_of,
    );
    let items = universe[start..start + page_len]
        .iter()
        .map(|row| {
            let task = task_of(row).clone();
            let event_time = match &task.completed_at {
                Some(stamp) => parse_instant_micros(&stamp.at).map(|_| stamp.at.clone()),
                None => None,
            };
            CoreCard {
                task,
                event_time,
                claim: None,
            }
        })
        .collect();
    Ok(CorePage {
        items,
        total_visible: universe.len(),
        next_cursor,
        snapshot_revision: revision,
        reanchored,
    })
}

/// Reads one board-cards page over an already-authorized active
/// universe. Order variant: manual board order, or completion
/// recency when the request names the project's terminal status.
pub(crate) fn board_cards_page(
    visible: Vec<Task>,
    configured: &[String],
    config: &BacklogConfig,
    identity: &QueryIdentity,
    request: &BoardCardsRequest,
) -> QueryResult<CorePage> {
    let (terminal_requested, fingerprint, cursor) =
        board_request_context(request, config, identity)?;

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
        sort_board_tasks(&mut universe, configured);
    }
    board_page_tail(
        &universe,
        configured,
        &fingerprint,
        &cursor,
        request.limit,
        &fresh_stamp_string,
        |task: &Task| task,
        anchor_of,
        None,
    )
}

/// Reads one board-cards page over an already-filtered,
/// already-ordered universe (HDB-370 indexed path).
///
/// The caller guarantees `universe` is exactly the rows
/// [`board_cards_page`] would keep after its status filter, in the
/// variant order its sort would produce (subsequences of a total
/// order keep their relative order, so an index may materialize
/// the global/manual and terminal orders once and slice them).
/// Everything else — fingerprint, foreign/stale cursor rules,
/// snapshot revision, re-anchoring, next cursor, event times —
/// is this module's own logic, shared with the loading path, and
/// `stamp_of` supplies the per-row stamp strings the revision
/// hashes (the board index's captured stamps; byte-identical to
/// fresh metadata for unchanged files). `cached_revision` may
/// carry the revision already computed for this exact universe
/// at this snapshot generation (the index caches it per
/// generation), skipping the re-hash; `None` computes it over
/// `stamp_of`. Equivalence with [`board_cards_page`] over the
/// same universe is pinned by tests.
pub(crate) fn board_cards_page_ordered(
    universe: &[&Task],
    configured: &[String],
    config: &BacklogConfig,
    identity: &QueryIdentity,
    request: &BoardCardsRequest,
    stamp_of: &dyn Fn(&Task) -> String,
    cached_revision: Option<&str>,
) -> QueryResult<CorePage> {
    let (_terminal_requested, fingerprint, cursor) =
        board_request_context(request, config, identity)?;
    board_page_tail(
        universe,
        configured,
        &fingerprint,
        &cursor,
        request.limit,
        stamp_of,
        |task: &&Task| task,
        |task: &&Task| anchor_of(task),
        cached_revision,
    )
}

/// Shared history-request preparation: resolved date range, the
/// unknownDate/range conflict, normalized text filters, the cursor
/// fingerprint and foreign-cursor validation — in the same order
/// (and with the same error precedence) the original page read
/// applied. Both the loading entry point and the indexed one
/// (HDB-370) go through here.
fn history_request_context(
    request: &HistoryTasksRequest,
    identity: &QueryIdentity,
) -> QueryResult<(
    DateRange,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    String,
    Option<CursorPayload>,
)> {
    let range = parse_date_range(
        request.from.as_deref(),
        request.until.as_deref(),
        request.tz_offset_minutes,
    )?;
    if request.unknown_date && range.is_bounded() {
        return Err(QueryError::bad_request(
            "unknownDate cannot be combined with from/until",
        ));
    }
    let query = normalized_query(request.q.as_deref());
    let assignee = normalized_exact(request.assignee.as_deref(), true);
    let tag = normalized_exact(request.tag.as_deref(), false);
    let milestone = normalized_exact(request.milestone.as_deref(), false);
    let (from_part, until_part) = range.canonical_parts();
    let fingerprint = identity.fingerprint(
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
    Ok((
        range, query, assignee, tag, milestone, fingerprint, cursor,
    ))
}

/// Reads one history-tasks page over already-authorized active and
/// archived universes (see the module contract for scope, stamp,
/// Unknown and combined-filter rules).
pub(crate) fn history_tasks_page(
    active_visible: Vec<Task>,
    archived_visible: Vec<Task>,
    configured: &[String],
    config: &BacklogConfig,
    identity: &QueryIdentity,
    request: &HistoryTasksRequest,
) -> QueryResult<CorePage> {
    let (range, query, assignee, tag, milestone, fingerprint, cursor) =
        history_request_context(request, identity)?;

    let mut rows: Vec<HistoryRow> = Vec::new();
    if matches!(request.scope, HistoryScope::Completed | HistoryScope::All) {
        for task in active_visible {
            if task::is_terminal_status(&task.status, config) {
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
        for task in archived_visible {
            let (event_micros, event_at) = history_event(&task);
            rows.push(HistoryRow {
                task,
                event_micros,
                event_at,
            });
        }
    }
    rows.retain(|row| history_text_filters_match(&row.task, &query, &assignee, &tag, &milestone));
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
    let revision = snapshot_revision(&universe_tasks, configured);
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
        .into_iter()
        .map(|row| CoreCard {
            task: row.task.clone(),
            event_time: row.event_at.clone(),
            claim: None,
        })
        .collect();
    Ok(CorePage {
        items,
        total_visible: rows.len(),
        next_cursor,
        snapshot_revision: revision,
        reanchored,
    })
}

/// Reads one history-tasks page over already-ordered active and
/// archived universes borrowed from the board index (HDB-370
/// indexed path).
///
/// The caller guarantees: `active` holds every active row and
/// `archived` every archived row, each sorted by
/// [`history_order_cmp`] with the parallel `*_events` slice giving
/// each row's `history_event` micros (computed once per snapshot
/// by the caller). This function owns all remaining semantics —
/// scope and terminal selection, text/date/Unknown filters,
/// fingerprint, cursor rules, snapshot revision (over `stamp_of`
/// strings) and paging — by merging the two ordered inputs (a
/// subsequence of a total order keeps its relative order, exactly
/// as filtering does in [`history_tasks_page`]) and retaining in
/// place, so no row is cloned except the page's. Equivalence with
/// [`history_tasks_page`] over the same universes is pinned by
/// tests.
#[allow(clippy::too_many_arguments)]
pub(crate) fn history_tasks_page_indexed(
    active: &[&Task],
    active_events: &[Option<i128>],
    archived: &[&Task],
    archived_events: &[Option<i128>],
    configured: &[String],
    config: &BacklogConfig,
    identity: &QueryIdentity,
    request: &HistoryTasksRequest,
    stamp_of: &dyn Fn(&Task) -> String,
    cached_revision: Option<&str>,
) -> QueryResult<CorePage> {
    debug_assert_eq!(active.len(), active_events.len());
    debug_assert_eq!(archived.len(), archived_events.len());
    let (range, query, assignee, tag, milestone, fingerprint, cursor) =
        history_request_context(request, identity)?;

    // Merge the scope-selected, terminal-filtered subsequences of
    // the two ordered inputs. Each input stays sorted after the
    // terminal retain (a subsequence of a total order), so the
    // merge by the shared history comparison yields exactly the
    // order sort_history_rows would produce over the union.
    let include_active = matches!(request.scope, HistoryScope::Completed | HistoryScope::All);
    let include_archived = matches!(request.scope, HistoryScope::Archived | HistoryScope::All);
    let active_rows: Vec<(&Task, Option<i128>)> = if include_active {
        active
            .iter()
            .zip(active_events.iter())
            .filter(|(task, _)| task::is_terminal_status(&task.status, config))
            .map(|(task, event)| (*task, *event))
            .collect()
    } else {
        Vec::new()
    };
    let archived_rows: Vec<(&Task, Option<i128>)> = if include_archived {
        archived
            .iter()
            .zip(archived_events.iter())
            .map(|(task, event)| (*task, *event))
            .collect()
    } else {
        Vec::new()
    };
    let mut rows: Vec<(&Task, Option<i128>)> = Vec::with_capacity(
        active_rows.len() + archived_rows.len(),
    );
    let (mut ai, mut bi) = (0usize, 0usize);
    while ai < active_rows.len() && bi < archived_rows.len() {
        let (atask, aevent) = active_rows[ai];
        let (btask, bevent) = archived_rows[bi];
        if history_order_cmp(aevent, atask, bevent, btask) == Ordering::Greater {
            rows.push(archived_rows[bi]);
            bi += 1;
        } else {
            rows.push(active_rows[ai]);
            ai += 1;
        }
    }
    rows.extend_from_slice(&active_rows[ai..]);
    rows.extend_from_slice(&archived_rows[bi..]);

    rows.retain(|(task, _)| history_text_filters_match(task, &query, &assignee, &tag, &milestone));
    if request.unknown_date {
        rows.retain(|(_, event)| event.is_none());
    } else if range.is_bounded() {
        rows.retain(|(_, event)| {
            event.is_some_and(|micros| range.contains(micros))
        });
    }
    let revision = match cached_revision {
        Some(revision) => revision.to_string(),
        None => snapshot_revision_with_stamp_of(
            rows.iter().map(|(task, _)| *task),
            configured,
            stamp_of,
        ),
    };
    let reanchored = cursor
        .as_ref()
        .is_some_and(|payload| payload.revision != revision);
    let identity_of = |row: &(&Task, Option<i128>)| anchor_of(row.0);
    let start = page_window(
        &rows,
        cursor.as_ref().map(|payload| &payload.last),
        identity_of,
    )?;
    let page_len = request.limit.min(rows.len().saturating_sub(start));
    let next_cursor = next_cursor_for(
        &rows,
        start,
        page_len,
        ROUTE_HISTORY_TASKS,
        &fingerprint,
        &revision,
        identity_of,
    );
    let items = rows[start..start + page_len]
        .iter()
        .map(|(task, _)| CoreCard {
            task: (*task).clone(),
            event_time: history_event(task).1,
            claim: None,
        })
        .collect();
    Ok(CorePage {
        items,
        total_visible: rows.len(),
        next_cursor,
        snapshot_revision: revision,
        reanchored,
    })
}
