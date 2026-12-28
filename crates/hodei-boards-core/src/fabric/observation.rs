//! Fabric observed facts (HDB-163): report-published payloads,
//! fact pages and refusals, run-status and custody snapshots, and
//! the cursor ledger with its coverage accounting; nothing here
//! starts a run or judges a publication.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::contract::{
    invalid, is_clean_token, is_optional_clean, FabricError, FabricExternalRef, FabricFactEnvelope,
    FabricFactIdentity, MAX_ID_LEN, MAX_TEXT_LEN,
};
use crate::evidence::is_sha256_hex;

/// Outcome declared by a report step (`ReportPublished.Outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabricReportOutcome {
    /// The step says it published a bundle.
    Published,
    /// The step skipped the report (`bundle` is unset then).
    Skipped,
    /// The step failed to publish.
    Failed,
    /// No outcome stated (`OUTCOME_UNSPECIFIED` on the wire).
    Unspecified,
}

impl FabricReportOutcome {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Unspecified => "unspecified",
        }
    }
}

/// One file of a published bundle as the capture receipt states it
/// (`ReportMember`): `sha256` is bare lowercase hex and `capture_id`
/// is optional — absent stays absent, never invented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricReportMember {
    /// Bundle-relative path.
    pub rel_path: String,
    /// Bare lowercase-hex SHA-256 of the member bytes.
    pub sha256: String,
    /// Member size in bytes as declared.
    pub size_bytes: i64,
    /// Capture receipt identity, when the capture stated one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_id: Option<String>,
}

impl FabricReportMember {
    fn validate(&self) -> Result<(), FabricError> {
        if self.rel_path.is_empty()
            || self.rel_path.len() > MAX_TEXT_LEN
            || self.rel_path.chars().any(char::is_control)
        {
            return Err(invalid("rel_path"));
        }
        if !is_sha256_hex(&self.sha256) {
            return Err(invalid("sha256"));
        }
        if self.size_bytes < 0 {
            return Err(invalid("size_bytes"));
        }
        if !is_optional_clean(&self.capture_id, MAX_ID_LEN) {
            return Err(invalid("capture_id"));
        }
        Ok(())
    }
}

/// Declared bundle manifest (`ReportBundle`). What the step declared
/// is not what Fabric Core can open: this is a manifest, not custody.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricReportBundle {
    /// Publication identity minted for this bundle.
    pub publication_id: String,
    /// Bundle format text as declared.
    pub format: String,
    /// Entry points as declared.
    #[serde(default)]
    pub entry_points: Vec<String>,
    /// Member files as declared.
    #[serde(default)]
    pub members: Vec<FabricReportMember>,
}

impl FabricReportBundle {
    fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.publication_id, MAX_ID_LEN) {
            return Err(invalid("publication_id"));
        }
        if self.format.len() > MAX_TEXT_LEN || self.format.chars().any(char::is_control) {
            return Err(invalid("format"));
        }
        for entry in &self.entry_points {
            if entry.len() > MAX_TEXT_LEN || entry.chars().any(char::is_control) {
                return Err(invalid("entry_points"));
            }
        }
        for member in &self.members {
            member.validate()?;
        }
        Ok(())
    }
}

/// What a report step said it did (`ReportPublished`, fact arm 17).
/// `bundle` is unset for a skip, a failure, and a runtime that
/// published without naming a publication; the reader never
/// invents one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricReportPublished {
    /// Report name as declared by the step.
    pub name: String,
    /// Declared outcome.
    pub outcome: FabricReportOutcome,
    /// Stage that ran the step, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    /// Producer's reason text, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Declared bundle manifest, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<FabricReportBundle>,
}

impl FabricReportPublished {
    fn validate(&self) -> Result<(), FabricError> {
        if self.name.is_empty()
            || self.name.len() > MAX_TEXT_LEN
            || self.name.chars().any(char::is_control)
        {
            return Err(invalid("name"));
        }
        if !is_optional_clean(&self.stage_id, MAX_ID_LEN) {
            return Err(invalid("stage_id"));
        }
        if let Some(reason) = &self.reason {
            if reason.len() > MAX_TEXT_LEN || reason.chars().any(char::is_control) {
                return Err(invalid("reason"));
            }
        }
        if let Some(bundle) = &self.bundle {
            bundle.validate()?;
        }
        Ok(())
    }
}

/// One observed projection fact: shared envelope plus the fact arm
/// name from the proto oneof (`run_registered`, `report_published`,
/// …). Only the arms this adapter interprets carry a payload here;
/// every other arm name is preserved verbatim as observed, never
/// folded into run state by Boards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricProjectionFact {
    /// Shared envelope (field 1).
    pub envelope: FabricFactEnvelope,
    /// Fact arm name as observed on the wire.
    pub fact_kind: String,
    /// `ReportPublished` payload; present exactly on that arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_published: Option<FabricReportPublished>,
    /// `RunRegistration.external_refs`, preserved when a
    /// `run_registered` fact carries them. Declared references
    /// only: they are never forwarded into a start request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_refs: Vec<FabricExternalRef>,
}

impl FabricProjectionFact {
    pub(super) fn validate(&self) -> Result<(), FabricError> {
        self.envelope.validate()?;
        if !is_clean_token(&self.fact_kind, 128) {
            return Err(invalid("fact_kind"));
        }
        if let Some(report) = &self.report_published {
            if self.fact_kind != "report_published" {
                return Err(invalid("report_published"));
            }
            report.validate()?;
        }
        for reference in &self.external_refs {
            if reference.system.len() > 256
                || reference.reference.len() > MAX_TEXT_LEN
                || reference
                    .system
                    .chars()
                    .chain(reference.reference.chars())
                    .any(char::is_control)
            {
                return Err(invalid("external_refs"));
            }
        }
        Ok(())
    }
}

/// One `ObserveRun` page (`FactPage`): `complete` distinguishes the
/// last page from the last page so far; a reader without it would
/// poll forever or, worse, call a live stream finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricFactPage {
    /// Fabric run this page belongs to.
    pub run_id: String,
    /// Facts in wire order for this page.
    #[serde(default)]
    pub facts: Vec<FabricProjectionFact>,
    /// Opaque token for the next `ObserveRun` call, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
    /// Whether this is the stream's last page (so far is false).
    pub complete: bool,
    /// Page encoding version as declared by the server.
    #[serde(default)]
    pub version: i32,
}

impl FabricFactPage {
    fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.run_id, MAX_ID_LEN) {
            return Err(invalid("run_id"));
        }
        for fact in &self.facts {
            fact.validate()?;
            if fact.envelope.run_id != self.run_id {
                return Err(FabricError::ForeignRun);
            }
        }
        Ok(())
    }
}

/// The five `FactReadRefused` arms, mirrored one-to-one. A refusal
/// is a body on this surface, never a transport status: the caller
/// can tell "cursor below the start" from "Fabric unreachable".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricFactReadRefusal {
    /// The run is unknown to the server.
    #[serde(rename = "unknown_run")]
    UnknownRun {
        /// Run that was asked about.
        run_id: String,
    },
    /// The cursor precedes the stream start; both bounds travel.
    #[serde(rename = "cursor_before_start")]
    CursorBeforeStart {
        /// Cursor that was asked from.
        after_sequence: i64,
        /// First sequence the stream holds.
        first_sequence: i64,
    },
    /// A limit of zero or less was asked.
    #[serde(rename = "non_positive_limit")]
    NonPositiveLimit {
        /// Limit that was asked.
        limit: i32,
    },
    /// An event kind this build cannot map; resume point travels.
    #[serde(rename = "unmapped_event")]
    UnmappedEvent {
        /// Run whose stream was read.
        run_id: String,
        /// Sequence to resume after.
        after_sequence: i64,
        /// Unmapped event kind text.
        kind: String,
    },
    /// An event version newer than this build reads.
    #[serde(rename = "event_version_too_new")]
    EventVersionTooNew {
        /// Run whose stream was read.
        run_id: String,
        /// Sequence to resume after.
        after_sequence: i64,
        /// Event version that was too new.
        event_version: i32,
        /// Event kind text.
        kind: String,
    },
}

impl FabricFactReadRefusal {
    /// Canonical tag of the refusal arm.
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::UnknownRun { .. } => "unknown_run",
            Self::CursorBeforeStart { .. } => "cursor_before_start",
            Self::NonPositiveLimit { .. } => "non_positive_limit",
            Self::UnmappedEvent { .. } => "unmapped_event",
            Self::EventVersionTooNew { .. } => "event_version_too_new",
        }
    }
}

/// `ObserveRunReply`: a page or a typed refusal, never both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricObserveReply {
    /// One fact page.
    #[serde(rename = "page")]
    Page(FabricFactPage),
    /// Typed refusal body.
    #[serde(rename = "refused")]
    Refused(FabricFactReadRefusal),
}

/// What one status read covered (`RunStatusCoverageMessage`):
/// `observed_through`/`uncovered_through` and the two booleans are
/// four different facts and travel distinctly, never merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricStatusCoverage {
    /// Highest sequence the read observed through.
    pub observed_through: i64,
    /// Highest sequence not covered, when the read states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncovered_through: Option<i64>,
    /// Whether the underlying stream ended.
    pub stream_ended: bool,
    /// Whether the read covered the stream completely.
    pub complete: bool,
}

/// `RunStatusSnapshotMessage`: the snapshot a status page renders,
/// with its compound revision (`f<sequence>.<fingerprint>`)
/// preserved verbatim for freshness comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricRunStatusSnapshot {
    /// Fabric run identity.
    pub run_id: String,
    /// Compound revision text as declared by the server.
    pub revision: String,
    /// Human display name.
    pub display_name: String,
    /// Pipeline key.
    pub pipeline_key: String,
    /// Run state arm name as observed (`queued`, `running`, …).
    pub state: String,
    /// Coverage of this read.
    pub coverage: FabricStatusCoverage,
    /// Phase word, worker and producer statements; absent means
    /// nobody reported them yet, never a route fault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Worker identity the run's steps reported, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// Producer identity the run's first signed fact named, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<String>,
}

impl FabricRunStatusSnapshot {
    /// Validates the snapshot's identity and revision fields.
    pub fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.run_id, MAX_ID_LEN) {
            return Err(invalid("run_id"));
        }
        if self.revision.is_empty() || self.revision.len() > MAX_TEXT_LEN {
            return Err(invalid("revision"));
        }
        if !is_clean_token(&self.state, 128) {
            return Err(invalid("state"));
        }
        Ok(())
    }
}

/// `GetRunStatusReply`: snapshot, unchanged (no snapshot travels),
/// or a refused read. Absent-run is not a refusal arm here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricRunStatusReply {
    /// Fresh snapshot.
    #[serde(rename = "snapshot")]
    Snapshot(FabricRunStatusSnapshot),
    /// The held revision is still current; nothing travels.
    #[serde(rename = "unchanged")]
    Unchanged,
    /// The read itself was refused.
    #[serde(rename = "refused")]
    Refused {
        /// Refusal reason text.
        reason: String,
    },
}

/// One sealed custody object (`CustodyObject` from `ReadCustody`):
/// metadata only. Listing custody never downloads bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricCustodyObject {
    /// Sealed object name inside the run.
    pub name: String,
    /// Digest as the custody record states it (`sha256:<hex>` or
    /// bare hex, normalized only for matching).
    pub digest: String,
    /// Sealed size in bytes.
    pub size_bytes: i64,
    /// Declared external reference, when the record carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<FabricExternalRef>,
    /// Stage that sealed it, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
}

/// `CustodySnapshot` from `ReadCustody`: sealed objects, held names,
/// and the `takes_more`/`expired` limitations stated as edges.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricCustodySnapshot {
    /// Sealed objects the custody record holds.
    #[serde(default)]
    pub sealed: Vec<FabricCustodyObject>,
    /// Names held but not sealed, as stated.
    #[serde(default)]
    pub held: Vec<String>,
    /// More sealed objects exist beyond this snapshot.
    #[serde(default)]
    pub takes_more: bool,
    /// The custody record has expired.
    #[serde(default)]
    pub expired: bool,
}

impl FabricCustodySnapshot {
    /// Whether a sealed object matches a member digest. Accepts
    /// both digest spellings (bare hex and `sha256:`-prefixed);
    /// the member's own bare form is never rewritten.
    #[must_use]
    pub fn seals_digest(&self, bare_sha256: &str) -> bool {
        self.sealed.iter().any(|object| {
            let digest = object
                .digest
                .strip_prefix("sha256:")
                .unwrap_or(&object.digest);
            digest == bare_sha256 && !self.expired
        })
    }
}

/// Coverage verdict over everything observed for one run. Gaps are
/// declared sequence numbers between the lowest and highest
/// observed sequences that no fact filled; they are computed only
/// to be shown, never filled in (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricCoverageReport {
    /// Whether observation is complete: last page complete, no
    /// gaps, and the status read (when held) complete.
    pub complete: bool,
    /// Whether anything about the observation is partial.
    pub partial: bool,
    /// Human-readable partial reasons, each naming its edge.
    pub reasons: Vec<String>,
    /// Missing sequence numbers inside the observed range.
    pub gaps: Vec<i64>,
    /// Whether the observed range was too wide to enumerate gaps;
    /// coverage then stays partial with the range bounds stated.
    pub gaps_truncated: bool,
    /// Lowest observed sequence, when any fact was observed.
    pub observed_from: Option<i64>,
    /// Highest observed sequence, when any fact was observed.
    pub observed_until: Option<i64>,
    /// Observed sequence numbers, sorted and unique.
    pub observed_sequences: Vec<i64>,
    /// Fact count per typed origin stable key.
    pub per_origin: BTreeMap<String, u64>,
    /// Re-deliveries skipped as duplicates.
    pub duplicates_skipped: u64,
    /// `complete` flag of the last ingested page, when any.
    pub last_page_complete: Option<bool>,
    /// Status coverage facts, when a snapshot is held.
    pub status_observed_through: Option<i64>,
    /// Status uncovered bound, when stated.
    pub status_uncovered_through: Option<i64>,
    /// Status stream-ended flag, when a snapshot is held.
    pub status_stream_ended: Option<bool>,
    /// Status completeness, when a snapshot is held.
    pub status_complete: Option<bool>,
}

/// Missing sequence numbers strictly between min and max observed.
/// Pure display arithmetic: nothing is synthesized for a gap.
#[must_use]
pub fn sequence_gaps(observed: &BTreeSet<i64>) -> Vec<i64> {
    let (Some(min), Some(max)) = (observed.iter().next(), observed.iter().next_back()) else {
        return Vec::new();
    };
    if max.saturating_sub(*min) > 100_000 {
        // Refuse to materialize an unbounded range; the caller
        // still sees partial coverage via the range bounds.
        return Vec::new();
    }
    (*min..=*max)
        .filter(|value| !observed.contains(value))
        .collect()
}

/// Boards' observation ledger for one mapped run: the persisted
/// cursor (`next_page_token`), pages ingested, every fact identity
/// seen (for `(origin, sequence)` dedup) and whether the last page
/// declared the stream complete. This is the resumable state:
/// a fresh adapter instance reloads it and the next `ObserveRun`
/// call continues after the stored token (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricCursorLedger {
    /// Mapping request this ledger belongs to.
    pub request_id: String,
    /// Fabric run being observed, once linked.
    pub fabric_run_id: Option<String>,
    /// Token for the next `ObserveRun` call; `None` before the
    /// first page (from the start) and after a tokenless page.
    pub next_page_token: Option<String>,
    /// Pages ingested so far.
    pub pages_ingested: u64,
    /// `complete` flag of the most recently ingested page.
    pub complete: bool,
    /// Every fact identity ingested, in arrival order.
    pub fact_identities: Vec<FabricFactIdentity>,
    /// Re-delivered facts skipped as duplicates.
    pub duplicates_skipped: u64,
}

impl FabricCursorLedger {
    /// Empty ledger for one request (from the start).
    #[must_use]
    pub fn new(request_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            fabric_run_id: None,
            next_page_token: None,
            pages_ingested: 0,
            complete: false,
            fact_identities: Vec::new(),
            duplicates_skipped: 0,
        }
    }

    /// Ingests one page: validates run ownership, deduplicates by
    /// `(origin, sequence)`, advances the cursor to the page token
    /// and reports coverage after ingestion. Facts keep arrival
    /// order here; projections sort by sequence for display, and
    /// gaps stay visible either way (AC2). A foreign page is
    /// refused whole: no fact and no cursor movement is recorded.
    pub fn ingest_page(
        &mut self,
        page: &FabricFactPage,
        expected_run_id: Option<&str>,
    ) -> Result<FabricPageIngestReport, FabricError> {
        page.validate()?;
        if let Some(expected) = expected_run_id {
            if page.run_id != expected {
                return Err(FabricError::ForeignRun);
            }
        }
        if let Some(ledger_run) = &self.fabric_run_id {
            if ledger_run != &page.run_id {
                return Err(FabricError::ForeignRun);
            }
        }
        let mut seen: BTreeSet<FabricFactIdentity> = self.fact_identities.iter().cloned().collect();
        let mut new_facts = Vec::new();
        let mut duplicates = 0u64;
        for fact in &page.facts {
            let identity = fact.envelope.identity();
            if seen.insert(identity.clone()) {
                new_facts.push(identity);
            } else {
                duplicates += 1;
            }
        }
        self.fabric_run_id = Some(page.run_id.clone());
        self.fact_identities.extend(new_facts.iter().cloned());
        self.duplicates_skipped += duplicates;
        self.pages_ingested += 1;
        self.next_page_token = page.next_page_token.clone();
        self.complete = page.complete;
        Ok(FabricPageIngestReport {
            new_identities: new_facts,
            duplicate_count: duplicates,
            coverage: self.coverage(None),
        })
    }

    /// Facts that a page delivery would add, without mutating the
    /// ledger. Used by the durable service to write fact records
    /// exactly once per identity.
    #[must_use]
    pub fn pending_identities(&self, page: &FabricFactPage) -> Vec<FabricFactIdentity> {
        let seen: BTreeSet<&FabricFactIdentity> = self.fact_identities.iter().collect();
        let mut fresh: BTreeSet<FabricFactIdentity> = BTreeSet::new();
        let mut out = Vec::new();
        for fact in &page.facts {
            let identity = fact.envelope.identity();
            if !seen.contains(&identity) && fresh.insert(identity.clone()) {
                out.push(identity);
            }
        }
        out
    }

    /// Coverage over the ledger plus an optional held status
    /// snapshot. Complete only when the last page said complete,
    /// no sequence gap exists, and a held status (if any) also
    /// says complete with nothing uncovered.
    #[must_use]
    pub fn coverage(&self, status: Option<&FabricRunStatusSnapshot>) -> FabricCoverageReport {
        let observed: BTreeSet<i64> = self
            .fact_identities
            .iter()
            .map(|identity| identity.sequence)
            .collect();
        let gaps_truncated = observed
            .iter()
            .next_back()
            .and_then(|max| observed.iter().next().map(|min| (*max, *min)))
            .is_some_and(|(max, min)| max.saturating_sub(min) > 100_000);
        let gaps = if gaps_truncated {
            Vec::new()
        } else {
            sequence_gaps(&observed)
        };
        let mut per_origin: BTreeMap<String, u64> = BTreeMap::new();
        for identity in &self.fact_identities {
            *per_origin.entry(identity.origin_key.clone()).or_insert(0) += 1;
        }
        let last_page_complete = (self.pages_ingested > 0).then_some(self.complete);
        let mut reasons = Vec::new();
        if self.pages_ingested == 0 {
            reasons.push("no-pages-ingested".to_string());
        } else if !self.complete {
            reasons.push("last-page-incomplete".to_string());
        }
        if !gaps.is_empty() {
            reasons.push(format!("sequence-gaps:{}", gaps.len()));
        }
        if gaps_truncated {
            reasons.push("sequence-gaps:truncated-range".to_string());
        }
        let (status_observed, status_uncovered, status_ended, status_complete) = match status {
            Some(snapshot) => {
                if !snapshot.coverage.complete {
                    reasons.push("status-incomplete".to_string());
                }
                if snapshot.coverage.uncovered_through.is_some() {
                    reasons.push("status-uncovered-through".to_string());
                }
                (
                    Some(snapshot.coverage.observed_through),
                    snapshot.coverage.uncovered_through,
                    Some(snapshot.coverage.stream_ended),
                    Some(snapshot.coverage.complete),
                )
            }
            None => (None, None, None, None),
        };
        let complete = self.pages_ingested > 0
            && self.complete
            && gaps.is_empty()
            && !gaps_truncated
            && status_complete.unwrap_or(true)
            && status_uncovered.is_none();
        FabricCoverageReport {
            complete,
            partial: !complete,
            reasons,
            gaps,
            gaps_truncated,
            observed_from: observed.iter().next().copied(),
            observed_until: observed.iter().next_back().copied(),
            observed_sequences: observed.into_iter().collect(),
            per_origin,
            duplicates_skipped: self.duplicates_skipped,
            last_page_complete,
            status_observed_through: status_observed,
            status_uncovered_through: status_uncovered,
            status_stream_ended: status_ended,
            status_complete,
        }
    }
}

/// Outcome of ingesting one page into the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FabricPageIngestReport {
    /// Fact identities newly recorded by this page.
    pub new_identities: Vec<FabricFactIdentity>,
    /// Facts skipped as `(origin, sequence)` duplicates.
    pub duplicate_count: u64,
    /// Coverage after ingestion.
    pub coverage: FabricCoverageReport,
}
