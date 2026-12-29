//! Honest presentation of sync and change-apply outcomes (HDB-108).
//!
//! This module is presentation only: it reads the real report produced
//! by a use case ([`crate::task_changes::sync_changes`] or
//! [`crate::task_changes::apply_change`]) and derives the state that
//! may honestly be shown for each item. It never writes, never talks
//! to a service, and never invents a receipt: a state is derived only
//! from evidence already present in the report.
//!
//! The shared vocabulary, used identically by the CLI and by MCP, is:
//!
//! - `prepared`: the item was previewed or planned, but no local
//!   write is confirmed for it in this report.
//! - `applied_local`: a local receipt item confirms the local write
//!   (with receipt identity and resulting revision), but no remote
//!   receipt is presented for the item.
//! - `pending_remote`: publication of the item was planned, but the
//!   local receipt does not confirm it (rejected, failed,
//!   indeterminate, or held by a subset race). Nothing about the item
//!   is confirmed anywhere yet.
//! - `confirmed_by_receipt`: a remote receipt presented in the report
//!   (`remoteReceipt`) confirms the item with receipt identity and
//!   resulting revision. The local surface never produces this field,
//!   so local runs never reach this state.
//!
//! An item in any state other than `confirmed_by_receipt` is still
//! awaiting remote confirmation (`remotePending`), including
//! `applied_local` items: a satisfactory local write does not accredit
//! a satisfactory remote synchronization. Offline and dry runs
//! therefore keep every item prepared and awaiting remote
//! confirmation. Observed, recorded, applied locally, published and
//! confirmed by receipt are different claims and are never merged.
//!
//! # How a state is derived
//!
//! Per item, in this order: a confirming remote receipt yields
//! `confirmed_by_receipt`; otherwise a confirming local receipt
//! yields `applied_local`; otherwise a `publish` disposition yields
//! `pending_remote`; anything else is `prepared`. There is no fifth
//! state for conflicts, holds or errors (see below).
//!
//! # Conflicts and errors
//!
//! A conflicted item (`conflict-retained` disposition in a sync
//! report, or a `conflicts` entry in an apply value) normally carries
//! no confirming receipt, so it derives `prepared`. The presentation
//! schema deliberately does not duplicate the conflict detail: it
//! stays on the underlying report item (`conflicts` with field, kind
//! and base/local/remote values, `fieldDiff`, `disposition` and
//! `reason`, plus `preservedCandidate` when a publishing run kept the
//! candidate in the sidecar store). Resolving a conflict is an
//! explicit operation on the producing surface, never a side effect
//! of presenting it.
//!
//! Errors of the underlying run are likewise not presentation
//! states: a failed run returns an error and produces no report to
//! present, while per-item failures inside a completed report arrive
//! as non-confirmed receipts (rejected, failed or indeterminate) and
//! derive `prepared` or `pending_remote`, never `applied_local` or
//! `confirmed_by_receipt`. Confirmation requires the core receipt
//! invariants (confirmed state, receipt identity and resulting
//! revision): a malformed or absent receipt item confirms nothing,
//! and a malformed report confirms nothing and never panics.
//!
//! # Cancellation
//!
//! There is no cancellation token, parameter or `cancelled` state:
//! these functions are pure, synchronous derivations over a finished
//! report. An interrupted underlying run produces no report, so it
//! has no presentation and must never be read as confirmed; the last
//! complete report, when one exists, remains the only presentable
//! evidence and is unchanged by the interruption.
//!
//! # Retrying
//!
//! Derivation is deterministic and idempotent: the same report always
//! yields the same presentation, `enrich_*` returns a copy and leaves
//! the original untouched, and re-enriching an enriched value yields
//! the same `presentation` object. Retrying the underlying operation
//! does not upgrade the presentation either: confirmed operations are
//! reused by operation identity and never replayed (see
//! [`crate::task_changes::apply_change`] and
//! [`crate::task_changes::sync_changes`]), and a repeated local
//! success still derives `applied_local` — never
//! `confirmed_by_receipt` without a presented remote receipt.
//!
//! # Reading a presentation back (HDB-140)
//!
//! `prepared`, `applied_local` and `confirmed_by_receipt` keep
//! distinct representations in the types and in every serialization:
//! a state token is read back through [`crate::sync_presentation::SyncItemState`]'s
//! `Deserialize` impl (exactly the four machine names above;
//! anything else -- `confirmed`, `published`, `synchronized`, ... --
//! is rejected, never coerced), and a whole presentation is read
//! back through [`crate::sync_presentation::SyncReportPresentation::from_json`], the inverse
//! of [`crate::sync_presentation::SyncReportPresentation::to_json`]. `from_json` validates the
//! derived invariants (receipt flags, `remotePending` and the
//! summary counts must agree with the state of every item) and
//! returns `None` for a malformed or inconsistent value, so a
//! hand-written or previous-version JSON that claims a remote
//! receipt for a merely local success is rejected instead of being
//! upgraded. The presentation structs deliberately do not derive
//! `Deserialize`: their counts and flags are derived, and reading
//! them back unchecked could invent a receipt.
//!
//! # Permissions
//!
//! Derivation never authorizes, filters visibility or grants
//! anything: it trusts the report shape except for the receipt
//! invariants above, and it does not consult the grants or
//! `missingAuthority` values listed in a report. Surfaces must
//! authorize and filter before presenting (hosted surfaces authorize
//! before serializing). A held item — `hold-sensitive`,
//! `hold-not-listed`, `preview-only`, `would-publish`,
//! `skipped-manual-order` or `conflict-retained` — derives `prepared`
//! unless a confirming receipt is present for it; a grant listed in
//! the report never substitutes for receipt evidence.
//!
//! # Example
//!
//! A local publishing report shows `applied_local`, never
//! `confirmed_by_receipt`, because its `published` receipt proves the
//! local file write only:
//!
//! ```
//! use hodei_boards::sync_presentation::present_sync_report;
//! use serde_json::json;
//!
//! let report = json!({
//!     "mode": "automatic",
//!     "published": {
//!         "items": [{
//!             "operationId": "op-0123456789abcdef0123456789abcdef",
//!             "taskId": "TASK-1",
//!             "state": "confirmed",
//!             "receiptId": "rcpt-0123456789abcdef0123456789abcdef",
//!             "resultingRevision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
//!         }]
//!     },
//!     "items": [{ "taskId": "TASK-1", "disposition": "publish" }]
//! });
//!
//! let presentation = present_sync_report(&report);
//! assert_eq!(presentation.items[0].state.as_str(), "applied_local");
//! assert!(presentation.items[0].remote_pending());
//! assert_eq!(presentation.confirmed_by_receipt, 0);
//! ```
//!
//! A report carrying a remote receipt for the item is the only way to
//! reach `confirmed_by_receipt`:
//!
//! ```
//! use hodei_boards::sync_presentation::present_sync_report;
//! use serde_json::json;
//!
//! let report = json!({
//!     "remoteReceipt": {
//!         "items": [{
//!             "operationId": "op-0123456789abcdef0123456789abcdef",
//!             "taskId": "TASK-1",
//!             "state": "confirmed",
//!             "receiptId": "rcpt-0123456789abcdef0123456789abcdef",
//!             "resultingRevision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
//!         }]
//!     },
//!     "items": [{ "taskId": "TASK-1", "disposition": "publish" }]
//! });
//!
//! let presentation = present_sync_report(&report);
//! assert_eq!(presentation.items[0].state.as_str(), "confirmed_by_receipt");
//! assert!(!presentation.items[0].remote_pending());
//! assert_eq!(presentation.confirmed_by_receipt, 1);
//! assert_eq!(presentation.awaiting_remote_confirmation, 0);
//! assert_eq!(presentation.headline_state().as_str(), "confirmed_by_receipt");
//! ```

use hodei_boards_core::{ItemReceipt, PushPublication, PushRefState};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Presentation state of one sync or change-apply item (HDB-108).
///
/// The four states are mutually exclusive per item and are the exact
/// vocabulary shown by the CLI and by MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncItemState {
    /// Previewed or planned; no local write is confirmed for the item.
    Prepared,
    /// A local receipt confirms the local write; no remote receipt is
    /// presented, so the item is still pending remote confirmation.
    AppliedLocal,
    /// Publication was planned but the local receipt does not confirm
    /// the item; nothing is confirmed yet, locally or remotely.
    PendingRemote,
    /// A remote receipt presented in the report confirms the item.
    ConfirmedByReceipt,
}

impl SyncItemState {
    /// Stable machine name of the state (the shared CLI/MCP vocabulary).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::AppliedLocal => "applied_local",
            Self::PendingRemote => "pending_remote",
            Self::ConfirmedByReceipt => "confirmed_by_receipt",
        }
    }

    /// Every state in the shared vocabulary, in lifecycle order.
    #[must_use]
    pub const fn vocabulary() -> [SyncItemState; 4] {
        [
            SyncItemState::Prepared,
            SyncItemState::AppliedLocal,
            SyncItemState::PendingRemote,
            SyncItemState::ConfirmedByReceipt,
        ]
    }
}

/// Presentation of one item of a sync or change-apply report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncItemPresentation {
    /// Task identifier as reported by the use case.
    pub task_id: String,
    /// Honest presentation state derived from the report evidence.
    pub state: SyncItemState,
    /// Disposition reported by the use case, when it reported one.
    pub disposition: Option<String>,
    /// Whether a local receipt item confirms this item's local write.
    pub local_receipt_confirmed: bool,
    /// Whether a remote receipt presented in the report confirms it.
    pub remote_receipt_confirmed: bool,
}

impl SyncItemPresentation {
    /// Whether the item still awaits confirmation by a remote receipt.
    ///
    /// Every state except `confirmed_by_receipt` is pending remote,
    /// including `applied_local`: local success never accredits remote
    /// synchronization.
    #[must_use]
    pub const fn remote_pending(&self) -> bool {
        !matches!(self.state, SyncItemState::ConfirmedByReceipt)
    }
}

/// Presentation of a whole sync or change-apply report: per-item
/// states plus summary counts. `awaiting_remote_confirmation` counts
/// every item not confirmed by a remote receipt, whatever its local
/// state; disconnecting (offline mode) therefore never lowers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReportPresentation {
    /// Per-item presentation, in report order.
    pub items: Vec<SyncItemPresentation>,
    /// Items in state `prepared`.
    pub prepared: usize,
    /// Items in state `applied_local`.
    pub applied_local: usize,
    /// Items in state `pending_remote`.
    pub pending_remote: usize,
    /// Items in state `confirmed_by_receipt`.
    pub confirmed_by_receipt: usize,
    /// Items still awaiting remote confirmation (all non-confirmed).
    pub awaiting_remote_confirmation: usize,
    /// Whether the report presented any remote receipt at all.
    pub remote_receipt_present: bool,
}

impl SyncReportPresentation {
    /// Dominant honest label for a whole run, for one-line summaries:
    /// `confirmed_by_receipt` only when every item is confirmed by a
    /// remote receipt, else the furthest local state present.
    #[must_use]
    pub fn headline_state(&self) -> SyncItemState {
        if !self.items.is_empty() && self.awaiting_remote_confirmation == 0 {
            SyncItemState::ConfirmedByReceipt
        } else if self.applied_local > 0 {
            SyncItemState::AppliedLocal
        } else if self.pending_remote > 0 {
            SyncItemState::PendingRemote
        } else {
            SyncItemState::Prepared
        }
    }

    /// The presentation as the JSON object embedded in CLI `--json`
    /// and MCP structured content under the `presentation` key.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "vocabulary": SyncItemState::vocabulary().iter().map(|state| state.as_str()).collect::<Vec<_>>(),
            "items": self.items.iter().map(|item| json!({
                "taskId": item.task_id,
                "state": item.state.as_str(),
                "disposition": item.disposition,
                "localReceiptConfirmed": item.local_receipt_confirmed,
                "remoteReceiptConfirmed": item.remote_receipt_confirmed,
                "remotePending": item.remote_pending(),
            })).collect::<Vec<_>>(),
            "summary": {
                "prepared": self.prepared,
                "appliedLocal": self.applied_local,
                "pendingRemote": self.pending_remote,
                "confirmedByReceipt": self.confirmed_by_receipt,
                "awaitingRemoteConfirmation": self.awaiting_remote_confirmation,
            },
            "remoteReceiptPresent": self.remote_receipt_present,
        })
    }

    /// Reads back a presentation previously emitted by
    /// [`Self::to_json`] (HDB-140), including a previous-version
    /// value whose wire shape is unchanged.
    ///
    /// The inverse of `to_json` is validated, not trusted: the
    /// vocabulary must be the current one, each item's receipt
    /// flags and `remotePending` must agree with its state (a
    /// remote receipt is confirmed exactly for
    /// `confirmed_by_receipt`, `applied_local` requires a local
    /// receipt, and `prepared`/`pending_remote` have neither), the
    /// summary counts must match the items, and no item may claim
    /// remote confirmation when no remote receipt is present.
    /// A malformed or inconsistent value yields `None` -- reading
    /// never upgrades a local success into a remote receipt and
    /// never panics.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let vocabulary: Vec<String> = object
            .get("vocabulary")?
            .as_array()?
            .iter()
            .map(|entry| entry.as_str().map(ToString::to_string))
            .collect::<Option<Vec<_>>>()?;
        let current: Vec<String> = SyncItemState::vocabulary()
            .iter()
            .map(|state| state.as_str().to_string())
            .collect();
        if vocabulary != current {
            return None;
        }
        let remote_receipt_present = object.get("remoteReceiptPresent")?.as_bool()?;
        let mut items = Vec::new();
        for entry in object.get("items")?.as_array()? {
            let task_id = entry.get("taskId")?.as_str()?.to_string();
            let state: SyncItemState = serde_json::from_value(entry.get("state")?.clone()).ok()?;
            let disposition = match entry.get("disposition") {
                None | Some(Value::Null) => None,
                Some(other) => Some(other.as_str()?.to_string()),
            };
            let local_receipt_confirmed = entry.get("localReceiptConfirmed")?.as_bool()?;
            let remote_receipt_confirmed = entry.get("remoteReceiptConfirmed")?.as_bool()?;
            let remote_pending = entry.get("remotePending")?.as_bool()?;
            if remote_pending != (state != SyncItemState::ConfirmedByReceipt) {
                return None;
            }
            if remote_receipt_confirmed != matches!(state, SyncItemState::ConfirmedByReceipt) {
                return None;
            }
            match state {
                SyncItemState::AppliedLocal if !local_receipt_confirmed => return None,
                SyncItemState::Prepared | SyncItemState::PendingRemote
                    if local_receipt_confirmed =>
                {
                    return None;
                }
                _ => {}
            }
            items.push(SyncItemPresentation {
                task_id,
                state,
                disposition,
                local_receipt_confirmed,
                remote_receipt_confirmed,
            });
        }
        if !remote_receipt_present && items.iter().any(|item| item.remote_receipt_confirmed) {
            return None;
        }
        let presentation = summarize(items, remote_receipt_present);
        let summary = object.get("summary")?.as_object()?;
        for (key, expected) in [
            ("prepared", presentation.prepared),
            ("appliedLocal", presentation.applied_local),
            ("pendingRemote", presentation.pending_remote),
            ("confirmedByReceipt", presentation.confirmed_by_receipt),
            (
                "awaitingRemoteConfirmation",
                presentation.awaiting_remote_confirmation,
            ),
        ] {
            if summary.get(key)?.as_u64()? != u64::try_from(expected).ok()? {
                return None;
            }
        }
        Some(presentation)
    }
}

/// Receipt items of a batch receipt JSON value that truly confirm
/// their item: deserialized through the core receipt type, so the
/// same invariants (state, receipt identity, resulting revision)
/// decide confirmation here as in the use case. Malformed or absent
/// receipts confirm nothing.
fn confirmed_receipt_task_ids(receipt: &Value) -> Vec<String> {
    let items = receipt
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut confirmed = Vec::new();
    for item in items {
        if let Ok(parsed) = serde_json::from_value::<hodei_boards_core::ItemReceipt>(item) {
            if parsed.is_confirmed_with_receipt() {
                confirmed.push(parsed.task_id);
            }
        }
    }
    confirmed
}

fn summarize(
    items: Vec<SyncItemPresentation>,
    remote_receipt_present: bool,
) -> SyncReportPresentation {
    let mut presentation = SyncReportPresentation {
        items,
        prepared: 0,
        applied_local: 0,
        pending_remote: 0,
        confirmed_by_receipt: 0,
        awaiting_remote_confirmation: 0,
        remote_receipt_present,
    };
    for item in &presentation.items {
        match item.state {
            SyncItemState::Prepared => presentation.prepared += 1,
            SyncItemState::AppliedLocal => presentation.applied_local += 1,
            SyncItemState::PendingRemote => presentation.pending_remote += 1,
            SyncItemState::ConfirmedByReceipt => presentation.confirmed_by_receipt += 1,
        }
        if item.remote_pending() {
            presentation.awaiting_remote_confirmation += 1;
        }
    }
    presentation
}

/// Derives the presentation of a `sync_changes` report (HDB-108).
///
/// Reads only the report: `published` is the local batch receipt and
/// can at most produce `applied_local`; only a `remoteReceipt` field
/// presented by the producing surface can produce
/// `confirmed_by_receipt`. Per item the derivation is: confirming
/// remote receipt, else confirming local receipt, else a `publish`
/// disposition (`pending_remote`), else `prepared` — so held items
/// (`hold-sensitive`, `hold-not-listed`, `preview-only`,
/// `would-publish`, `skipped-manual-order`) and conflict-retained
/// items derive `prepared` unless a confirming receipt is present,
/// and their `conflicts`, `missingAuthority` and
/// `preservedCandidate` detail stays on the report item. Missing or
/// malformed fields confirm nothing and never panic. The derivation
/// performs no authorization or visibility check and grants nothing;
/// see the module documentation for cancellation and retry.
#[must_use]
pub fn present_sync_report(report: &Value) -> SyncReportPresentation {
    let local_confirmed =
        confirmed_receipt_task_ids(report.get("published").unwrap_or(&Value::Null));
    let remote = report.get("remoteReceipt").cloned().unwrap_or(Value::Null);
    let remote_receipt_present = !remote.is_null();
    let remote_confirmed = if remote_receipt_present {
        confirmed_receipt_task_ids(&remote)
    } else {
        Vec::new()
    };
    let deletions_applied: Vec<String> = report
        .get("deletionsApplied")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let mut items = Vec::new();
    if let Some(entries) = report.get("items").and_then(Value::as_array) {
        for entry in entries {
            let task_id = entry
                .get("taskId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let disposition = entry
                .get("disposition")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let remote_receipt_confirmed = remote_confirmed.iter().any(|id| id == &task_id);
            let local_receipt_confirmed = local_confirmed.iter().any(|id| id == &task_id)
                || deletions_applied.iter().any(|id| id == &task_id);
            let state = if remote_receipt_confirmed {
                SyncItemState::ConfirmedByReceipt
            } else if local_receipt_confirmed {
                SyncItemState::AppliedLocal
            } else if disposition.as_deref() == Some("publish") {
                SyncItemState::PendingRemote
            } else {
                SyncItemState::Prepared
            };
            items.push(SyncItemPresentation {
                task_id,
                state,
                disposition,
                local_receipt_confirmed,
                remote_receipt_confirmed,
            });
        }
    }
    summarize(items, remote_receipt_present)
}

/// Derives the presentation of an `apply_change` result (HDB-108),
/// the value behind both the CLI `task change apply` and the MCP
/// `task_change_apply` surfaces.
///
/// The apply receipt proves the local write only: confirmed items
/// are `applied_local` and still pending remote confirmation; items
/// the receipt does not confirm stay `prepared` with their receipt
/// state visible in the counts. An apply result never carries a
/// remote receipt, so `confirmed_by_receipt` is unreachable here by
/// construction. Conflicted items (a `conflicts` entry beside a
/// rejected receipt, for example claim or revision changed) likewise
/// stay `prepared`; the conflict detail stays in the value.
/// Retrying the apply with the same batch reuses the confirmed
/// receipt by operation identity, so the presentation is unchanged.
/// No authorization or visibility check happens here; see the module
/// documentation.
#[must_use]
pub fn present_apply_value(value: &Value) -> SyncReportPresentation {
    let local_confirmed = confirmed_receipt_task_ids(value.get("receipt").unwrap_or(&Value::Null));
    let mut seen: Vec<String> = Vec::new();
    let mut items = Vec::new();
    let receipt_items = value
        .get("receipt")
        .and_then(|receipt| receipt.get("items"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for entry in &receipt_items {
        let task_id = entry
            .get("taskId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let confirmed = local_confirmed.iter().any(|id| id == &task_id);
        seen.push(task_id.clone());
        items.push(SyncItemPresentation {
            task_id,
            state: if confirmed {
                SyncItemState::AppliedLocal
            } else {
                SyncItemState::Prepared
            },
            disposition: None,
            local_receipt_confirmed: confirmed,
            remote_receipt_confirmed: false,
        });
    }
    // A bare preview value (no receipt yet) still presents honestly:
    // every previewed item is `prepared`.
    if receipt_items.is_empty() {
        if let Some(entries) = value.get("items").and_then(Value::as_array) {
            for entry in entries {
                let task_id = entry
                    .get("taskId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if seen.contains(&task_id) {
                    continue;
                }
                seen.push(task_id.clone());
                items.push(SyncItemPresentation {
                    task_id,
                    state: SyncItemState::Prepared,
                    disposition: None,
                    local_receipt_confirmed: false,
                    remote_receipt_confirmed: false,
                });
            }
        }
    }
    summarize(items, false)
}

/// Returns a copy of a `sync_changes` report with the `presentation`
/// object embedded, for `--json` and MCP structured content. The
/// original fields are preserved untouched, and enriching an already
/// enriched value replaces `presentation` with the same object
/// (idempotent).
#[must_use]
pub fn enrich_sync_report(report: &Value) -> Value {
    let mut enriched = report.clone();
    if let Some(object) = enriched.as_object_mut() {
        object.insert(
            "presentation".to_string(),
            present_sync_report(report).to_json(),
        );
    }
    enriched
}

/// Returns a copy of an `apply_change` (or preview) value with the
/// `presentation` object embedded. The original fields are preserved
/// untouched, and enriching is idempotent as in
/// [`enrich_sync_report`].
#[must_use]
pub fn enrich_apply_value(value: &Value) -> Value {
    let mut enriched = value.clone();
    if let Some(object) = enriched.as_object_mut() {
        object.insert(
            "presentation".to_string(),
            present_apply_value(value).to_json(),
        );
    }
    enriched
}

/// Policy summary extracted honestly from a `sync_changes` report
/// (HDB-249 / S17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPolicyView {
    /// Mode name (`manual`, `assisted`, `automatic`, `offline`, etc.).
    pub mode: String,
    /// Invocation kind when reported (`explicit`, `automatic`, etc.).
    pub invocation: Option<String>,
    /// Whether this run was a dry run (no writes).
    pub dry_run: bool,
    /// Whether outcomes are provisional (for example offline mode).
    pub provisional: bool,
    /// Whether the source policy allowed publishing.
    pub source_allows_publish: bool,
    /// Explicit allow-list entries for assisted mode.
    pub allow_list: Vec<String>,
    /// Whether accepting criteria was explicitly authorized.
    pub accept_criteria_authorized: bool,
    /// Whether deleting tasks was explicitly authorized.
    pub delete_authorized: bool,
    /// Whether changing acceptance criteria was explicitly authorized.
    pub change_criteria_authorized: bool,
}

impl SyncPolicyView {
    /// Derives the policy view from a `sync_changes` report JSON value.
    #[must_use]
    pub fn from_report(report: &Value) -> Self {
        let mode = report
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        let invocation = report
            .get("invocation")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let dry_run = report
            .get("dryRun")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let provisional = report
            .get("provisional")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let source_allows_publish = report
            .get("sourceAllowsPublish")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let allow_list = report
            .get("allowList")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let decisions = report.get("decisions");
        let decision_flag = |key: &str| {
            decisions
                .and_then(|d| d.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        Self {
            mode,
            invocation,
            dry_run,
            provisional,
            source_allows_publish,
            allow_list,
            accept_criteria_authorized: decision_flag("acceptCriteria"),
            delete_authorized: decision_flag("delete"),
            change_criteria_authorized: decision_flag("changeCriteria"),
        }
    }

    /// Whether the policy permits automatic local publication.
    ///
    /// Even when this returns `true`, a local write never confirms
    /// remotely without an explicit remote receipt.
    #[must_use]
    pub fn allows_automatic_confirmation(&self) -> bool {
        !self.dry_run
            && !self.provisional
            && self.source_allows_publish
            && !matches!(self.mode.as_str(), "offline" | "manual" | "unknown")
    }
}

/// Per-field conflict detail preserving both local and remote
/// versions alongside the common base (HDB-249 / S17).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldConflictView {
    /// Conflicting field name.
    pub field: String,
    /// Conflict classification (`value-diverged`, etc.).
    pub kind: String,
    /// Common base value, if present.
    pub base: Option<Value>,
    /// Local candidate value preserved during conflict.
    pub local: Option<Value>,
    /// Remote/current value preserved during conflict.
    pub remote: Option<Value>,
}

/// Real queue entry for one task combining presentation state,
/// revision, local/remote receipt evidence, and per-field conflicts
/// (HDB-249 / S17).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncQueueEntry {
    /// Task identifier.
    pub task_id: String,
    /// Honest four-state presentation state.
    pub state: SyncItemState,
    /// Use-case outcome (`applied`, `converged`, `conflicted`, etc.).
    pub outcome: Option<String>,
    /// Sync disposition (`publish`, `conflict-retained`, etc.).
    pub disposition: Option<String>,
    /// Human/machine reason reported by the use case.
    pub reason: Option<String>,
    /// Current revision reported for the task, when known.
    pub current_revision: Option<String>,
    /// Staged sequence number from the replica, when known.
    pub staged_sequence: Option<u64>,
    /// Confirming local receipt identifier, if any.
    pub local_receipt_id: Option<String>,
    /// Resulting revision from the confirming local receipt, if any.
    pub local_resulting_revision: Option<String>,
    /// Confirming remote receipt identifier, if any.
    pub remote_receipt_id: Option<String>,
    /// Resulting revision from the confirming remote receipt, if any.
    pub remote_resulting_revision: Option<String>,
    /// Whether the conflicting candidate was preserved in the sidecar store.
    pub preserved_candidate: bool,
    /// Specific grants missing for this item.
    pub missing_authority: Vec<String>,
    /// Sensitive decisions detected in this item.
    pub sensitive_decisions: Vec<String>,
    /// Per-field conflicts retaining both versions.
    pub conflicts: Vec<FieldConflictView>,
    /// Whether remote confirmation is still pending.
    pub remote_pending: bool,
}

/// Read-only view of one Git push ref publication (HDB-249 / S17),
/// distinguishing `requested`, `confirmed`, `integrated`, `rejected`,
/// and `unknown` without ever promoting one state to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPushRefView {
    /// Stable push publication identifier.
    pub publication_id: String,
    /// Optional task associated with this push.
    pub task_id: Option<String>,
    /// Git remote name, when known.
    pub remote_name: Option<String>,
    /// Remote ref name (for example `refs/heads/main`).
    pub remote_ref: String,
    /// Expected commit SHA for the ref update.
    pub expected_commit: String,
    /// Exact ref state recorded by the Git push tracker.
    pub state: PushRefState,
    /// Principal or mechanism that confirmed the push, if confirmed.
    pub confirmed_by: Option<String>,
    /// Diagnostics attached to the ref or publication.
    pub diagnostics: Vec<String>,
}

impl GitPushRefView {
    /// Returns `true` only when the ref reached `integrated`.
    #[must_use]
    pub const fn is_integrated(&self) -> bool {
        matches!(self.state, PushRefState::Integrated)
    }

    /// Returns `true` when the push is confirmed on the remote but not
    /// yet integrated.
    #[must_use]
    pub const fn is_confirmed_not_integrated(&self) -> bool {
        matches!(self.state, PushRefState::Confirmed)
    }
}

/// Summary of recorded Git push publications deduplicated by
/// `(publication_id, remote_ref)` so retries never duplicate entries
/// (HDB-249 / S17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPushSummary {
    /// Deduplicated per-ref push entries.
    pub refs: Vec<GitPushRefView>,
    /// Refs in state `requested`.
    pub requested: usize,
    /// Refs in state `confirmed`.
    pub confirmed: usize,
    /// Refs in state `integrated`.
    pub integrated: usize,
    /// Refs in state `rejected`.
    pub rejected: usize,
    /// Refs in state `unknown`.
    pub unknown: usize,
}

impl GitPushSummary {
    /// Whether any recorded push ref is not yet integrated.
    #[must_use]
    pub const fn has_unintegrated_pushes(&self) -> bool {
        self.requested > 0 || self.confirmed > 0 || self.rejected > 0 || self.unknown > 0
    }
}

/// Call and retry budget metrics for sync presentation surfaces
/// (HDB-249 / S17): disables idle polling while an event stream is
/// active and counts read-without-sync calls separately from sync
/// runs and retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReadMetrics {
    /// Read-only calls performed without running sync.
    pub read_calls: u64,
    /// Explicit sync invocations executed.
    pub sync_calls: u64,
    /// Retry attempts observed.
    pub retries: u64,
    /// Whether an active event subscription is currently delivering updates.
    pub event_stream_active: bool,
}

impl SyncReadMetrics {
    /// Creates metrics with the given event-stream activity flag.
    #[must_use]
    pub const fn new(event_stream_active: bool) -> Self {
        Self {
            read_calls: 0,
            sync_calls: 0,
            retries: 0,
            event_stream_active,
        }
    }

    /// Idle polling is disabled whenever live events are active.
    #[must_use]
    pub const fn should_poll_idle(&self) -> bool {
        !self.event_stream_active
    }

    /// Records a read-only query that does not execute sync.
    pub fn record_read(&mut self) {
        self.read_calls = self.read_calls.saturating_add(1);
    }

    /// Records a sync invocation.
    pub fn record_sync(&mut self) {
        self.sync_calls = self.sync_calls.saturating_add(1);
    }

    /// Records a retry attempt.
    pub fn record_retry(&mut self) {
        self.retries = self.retries.saturating_add(1);
    }
}

/// Combined honest snapshot for CLI and GUI sync views (HDB-249 / S17),
/// separating local work, sync queue/policy/revisions/conflicts, Git
/// push states, and call/retry metrics.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncWorkspaceSnapshot {
    /// Core four-state report presentation.
    pub presentation: SyncReportPresentation,
    /// Policy under which the sync report was produced.
    pub policy: SyncPolicyView,
    /// Real queue entries with revisions, receipts, and conflicts.
    pub queue: Vec<SyncQueueEntry>,
    /// Deduplicated Git push states (`requested`, `confirmed`, `integrated`, etc.).
    pub git_pushes: GitPushSummary,
    /// Call, retry, and idle-polling metrics.
    pub metrics: SyncReadMetrics,
}

impl SyncWorkspaceSnapshot {
    /// Whether any queue item currently carries a conflict.
    #[must_use]
    pub fn has_local_conflicts(&self) -> bool {
        self.queue
            .iter()
            .any(|entry| !entry.conflicts.is_empty() || entry.disposition.as_deref() == Some("conflict-retained"))
    }

    /// Whether any queue item is still awaiting remote confirmation.
    #[must_use]
    pub const fn has_pending_remote_items(&self) -> bool {
        self.presentation.awaiting_remote_confirmation > 0
    }

    /// Whether local items, remote receipts, and recorded Git pushes
    /// are all reconciled with zero conflicts and zero pending items.
    #[must_use]
    pub fn is_fully_reconciled(&self) -> bool {
        !self.has_local_conflicts()
            && !self.has_pending_remote_items()
            && !self.git_pushes.has_unintegrated_pushes()
    }

    /// Serializes the snapshot as JSON for CLI `--json` and GUI views,
    /// preserving the core `presentation` wire format verbatim.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "presentation": self.presentation.to_json(),
            "policy": self.policy,
            "queue": self.queue,
            "gitPushes": self.git_pushes,
            "metrics": {
                "readCalls": self.metrics.read_calls,
                "syncCalls": self.metrics.sync_calls,
                "retries": self.metrics.retries,
                "eventStreamActive": self.metrics.event_stream_active,
                "shouldPollIdle": self.metrics.should_poll_idle(),
            },
            "hasLocalConflicts": self.has_local_conflicts(),
            "hasPendingRemoteItems": self.has_pending_remote_items(),
            "isFullyReconciled": self.is_fully_reconciled(),
        })
    }
}

fn confirmed_receipt_map(receipt: &Value) -> std::collections::BTreeMap<String, ItemReceipt> {
    let mut confirmed = std::collections::BTreeMap::new();
    let items = receipt
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in items {
        if let Ok(parsed) = serde_json::from_value::<ItemReceipt>(item) {
            if parsed.is_confirmed_with_receipt() {
                confirmed.insert(parsed.task_id.clone(), parsed);
            }
        }
    }
    confirmed
}

fn parse_field_conflicts(entry: &Value) -> Vec<FieldConflictView> {
    let Some(conflicts) = entry.get("conflicts").and_then(Value::as_array) else {
        return Vec::new();
    };
    conflicts
        .iter()
        .map(|conflict| FieldConflictView {
            field: conflict
                .get("field")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            kind: conflict
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            base: conflict.get("base").cloned(),
            local: conflict.get("local").cloned(),
            remote: conflict.get("remote").cloned(),
        })
        .collect()
}

fn parse_string_list(entry: &Value, key: &str) -> Vec<String> {
    entry
        .get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Derives a deduplicated [`GitPushSummary`] from recorded
/// [`PushPublication`] values (HDB-249 / S17).
///
/// Repeated entries for the same `(publication_id, remote_ref)` are
/// merged without duplicating counts and without promoting a
/// `requested` push to `confirmed` or `integrated`.
#[must_use]
pub fn present_git_pushes(pushes: &[PushPublication]) -> GitPushSummary {
    let mut by_key: std::collections::BTreeMap<(String, String), GitPushRefView> =
        std::collections::BTreeMap::new();
    for push in pushes {
        for record in &push.refs {
            let mut diagnostics = record.diagnostics.clone();
            for diag in &push.diagnostics {
                if !diagnostics.contains(diag) {
                    diagnostics.push(diag.clone());
                }
            }
            let key = (push.id.clone(), record.remote_ref.clone());
            match by_key.get_mut(&key) {
                Some(existing) => {
                    for diag in diagnostics {
                        if !existing.diagnostics.contains(&diag) {
                            existing.diagnostics.push(diag);
                        }
                    }
                    if existing.task_id.is_none() {
                        existing.task_id.clone_from(&push.task_id);
                    }
                    if existing.confirmed_by.is_none() {
                        existing.confirmed_by.clone_from(&record.confirmed_by);
                    }
                }
                None => {
                    by_key.insert(
                        key,
                        GitPushRefView {
                            publication_id: push.id.clone(),
                            task_id: push.task_id.clone(),
                            remote_name: push.remote_name.clone(),
                            remote_ref: record.remote_ref.clone(),
                            expected_commit: record.expected_commit.clone(),
                            state: record.state,
                            confirmed_by: record.confirmed_by.clone(),
                            diagnostics,
                        },
                    );
                }
            }
        }
    }
    let refs: Vec<GitPushRefView> = by_key.into_values().collect();
    let mut requested = 0;
    let mut confirmed = 0;
    let mut integrated = 0;
    let mut rejected = 0;
    let mut unknown = 0;
    for r in &refs {
        match r.state {
            PushRefState::Requested => requested += 1,
            PushRefState::Confirmed => confirmed += 1,
            PushRefState::Integrated => integrated += 1,
            PushRefState::Rejected => rejected += 1,
            PushRefState::Unknown => unknown += 1,
        }
    }
    GitPushSummary {
        refs,
        requested,
        confirmed,
        integrated,
        rejected,
        unknown,
    }
}

/// Builds the combined honest [`SyncWorkspaceSnapshot`] for CLI and
/// GUI consumers (HDB-249 / S17).
#[must_use]
pub fn build_sync_workspace_snapshot(
    report: &Value,
    pushes: &[PushPublication],
    metrics: SyncReadMetrics,
) -> SyncWorkspaceSnapshot {
    let presentation = present_sync_report(report);
    let policy = SyncPolicyView::from_report(report);
    let local_receipts = confirmed_receipt_map(report.get("published").unwrap_or(&Value::Null));
    let remote_receipts =
        confirmed_receipt_map(report.get("remoteReceipt").unwrap_or(&Value::Null));
    let entries = report
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut queue = Vec::with_capacity(entries.len());
    for (entry, item_presentation) in entries.iter().zip(presentation.items.iter()) {
        let local_receipt = local_receipts.get(&item_presentation.task_id);
        let remote_receipt = remote_receipts.get(&item_presentation.task_id);
        queue.push(SyncQueueEntry {
            task_id: item_presentation.task_id.clone(),
            state: item_presentation.state,
            outcome: entry
                .get("outcome")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            disposition: item_presentation.disposition.clone(),
            reason: entry
                .get("reason")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            current_revision: entry
                .get("currentRevision")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            staged_sequence: entry.get("stagedSequence").and_then(Value::as_u64),
            local_receipt_id: local_receipt.and_then(|r| r.receipt_id.clone()),
            local_resulting_revision: local_receipt.and_then(|r| r.resulting_revision.clone()),
            remote_receipt_id: remote_receipt.and_then(|r| r.receipt_id.clone()),
            remote_resulting_revision: remote_receipt.and_then(|r| r.resulting_revision.clone()),
            preserved_candidate: entry
                .get("preservedCandidate")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            missing_authority: parse_string_list(entry, "missingAuthority"),
            sensitive_decisions: parse_string_list(entry, "sensitiveDecisions"),
            conflicts: parse_field_conflicts(entry),
            remote_pending: item_presentation.remote_pending(),
        });
    }
    SyncWorkspaceSnapshot {
        presentation,
        policy,
        queue,
        git_pushes: present_git_pushes(pushes),
        metrics,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_receipt_never_becomes_remote_confirmation() {
        let report = json!({
            "published": {"items": [{
                "operationId": "op-0123456789abcdef0123456789abcdef",
                "taskId": "TASK-1", "state": "confirmed",
                "receiptId": "rcpt-0123456789abcdef0123456789abcdef",
                "resultingRevision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }]},
            "items": [{"taskId": "TASK-1", "disposition": "publish"}]
        });
        let presentation = present_sync_report(&report);
        assert_eq!(presentation.items[0].state, SyncItemState::AppliedLocal);
        assert_eq!(presentation.confirmed_by_receipt, 0);
        assert_eq!(presentation.awaiting_remote_confirmation, 1);
        assert!(!presentation.remote_receipt_present);
    }

    #[test]
    fn unconfirmed_receipt_shape_confirms_nothing() {
        // State alone never confirms: missing receipt identity or
        // resulting revision keeps the item merely planned.
        let report = json!({
            "published": {"items": [{
                "taskId": "TASK-1", "state": "confirmed"
            }]},
            "items": [{"taskId": "TASK-1", "disposition": "publish"}]
        });
        let presentation = present_sync_report(&report);
        assert_eq!(presentation.items[0].state, SyncItemState::PendingRemote);
        assert!(presentation.items[0].remote_pending());
    }

    #[test]
    fn held_and_conflicted_dispositions_derive_prepared() {
        // HDB-127: no fifth state exists for conflicts or holds; only
        // a `publish` disposition without a confirming receipt is
        // `pending_remote`, every other disposition is `prepared`.
        for disposition in [
            "conflict-retained",
            "hold-sensitive",
            "hold-not-listed",
            "preview-only",
            "would-publish",
            "skipped-manual-order",
        ] {
            let report = json!({
                "items": [{"taskId": "TASK-1", "disposition": disposition}]
            });
            let presentation = present_sync_report(&report);
            assert_eq!(
                presentation.items[0].state,
                SyncItemState::Prepared,
                "{disposition}"
            );
            assert!(presentation.items[0].remote_pending(), "{disposition}");
            assert_eq!(presentation.awaiting_remote_confirmation, 1);
        }
        let report = json!({
            "items": [{"taskId": "TASK-1", "disposition": "publish"}]
        });
        let presentation = present_sync_report(&report);
        assert_eq!(presentation.items[0].state, SyncItemState::PendingRemote);
    }

    #[test]
    fn state_tokens_round_trip_and_stay_distinct() {
        // HDB-140: each state serializes to its own machine name and
        // reads back as itself; a local success never reads as a
        // remote confirmation, and invented vocabulary is rejected.
        let mut names = Vec::new();
        for state in SyncItemState::vocabulary() {
            let serialized = serde_json::to_string(&state).expect("serialize state");
            assert_eq!(serialized, json!(state.as_str()).to_string());
            let read_back: SyncItemState =
                serde_json::from_str(&serialized).expect("read state back");
            assert_eq!(read_back, state, "{serialized}");
            names.push(state.as_str());
        }
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 4, "{names:?}");
        for invented in [
            "confirmed",
            "published",
            "synchronized",
            "verified",
            "accepted",
            "ok",
            "",
            "applied-local",
            "APPLIED_LOCAL",
            "remote_confirmed",
        ] {
            let token = json!(invented).to_string();
            assert!(
                serde_json::from_str::<SyncItemState>(&token).is_err(),
                "{invented}"
            );
        }
        let local: SyncItemState = serde_json::from_str("\"applied_local\"").expect("local token");
        assert_ne!(local, SyncItemState::ConfirmedByReceipt);
        assert_eq!(local, SyncItemState::AppliedLocal);
    }

    #[test]
    fn presentation_json_round_trips_each_state() {
        // HDB-140: to_json -> from_json preserves prepared,
        // applied_local, pending_remote and confirmed_by_receipt.
        let reports = [
            json!({"items": [{"taskId": "TASK-1"}]}),
            json!({
                "published": {"items": [{
                    "operationId": "op-0123456789abcdef0123456789abcdef",
                    "taskId": "TASK-1", "state": "confirmed",
                    "receiptId": "rcpt-0123456789abcdef0123456789abcdef",
                    "resultingRevision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                }]},
                "items": [{"taskId": "TASK-1", "disposition": "publish"}]
            }),
            json!({"items": [{"taskId": "TASK-1", "disposition": "publish"}]}),
            json!({
                "remoteReceipt": {"items": [{
                    "operationId": "op-0123456789abcdef0123456789abcdef",
                    "taskId": "TASK-1", "state": "confirmed",
                    "receiptId": "rcpt-0123456789abcdef0123456789abcdef",
                    "resultingRevision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                }]},
                "items": [{"taskId": "TASK-1", "disposition": "publish"}]
            }),
        ];
        for report in reports {
            let presentation = present_sync_report(&report);
            let read_back = SyncReportPresentation::from_json(&presentation.to_json())
                .expect("previous-shape presentation reads back");
            assert_eq!(read_back, presentation, "{report}");
        }
    }

    #[test]
    fn presentation_json_reading_rejects_invented_remote_receipt() {
        // HDB-140: a written value that tries to upgrade a local
        // success into a remote confirmation is rejected whole.
        let local = present_sync_report(&json!({
            "published": {"items": [{
                "operationId": "op-0123456789abcdef0123456789abcdef",
                "taskId": "TASK-1", "state": "confirmed",
                "receiptId": "rcpt-0123456789abcdef0123456789abcdef",
                "resultingRevision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }]},
            "items": [{"taskId": "TASK-1", "disposition": "publish"}]
        }));
        let mut upgraded = local.to_json();
        upgraded["items"][0]["remoteReceiptConfirmed"] = json!(true);
        upgraded["items"][0]["remotePending"] = json!(false);
        assert_eq!(SyncReportPresentation::from_json(&upgraded), None);

        let mut without_local_flag = local.to_json();
        without_local_flag["items"][0]["localReceiptConfirmed"] = json!(false);
        assert_eq!(SyncReportPresentation::from_json(&without_local_flag), None);

        let mut wrong_summary = local.to_json();
        wrong_summary["summary"]["confirmedByReceipt"] = json!(1);
        assert_eq!(SyncReportPresentation::from_json(&wrong_summary), None);

        let mut wrong_vocabulary = local.to_json();
        wrong_vocabulary["vocabulary"] = json!(["prepared"]);
        assert_eq!(SyncReportPresentation::from_json(&wrong_vocabulary), None);

        assert_eq!(SyncReportPresentation::from_json(&Value::Null), None);
        assert_eq!(SyncReportPresentation::from_json(&json!({})), None);
    }

    #[test]
    fn malformed_report_confirms_nothing_and_never_panics() {
        for report in [
            Value::Null,
            json!([]),
            json!({"items": "nope", "published": 42}),
            json!({"remoteReceipt": {"items": [{"taskId": 7}]}}),
        ] {
            let presentation = present_sync_report(&report);
            assert_eq!(presentation.confirmed_by_receipt, 0, "{report}");
            assert_eq!(presentation.applied_local, 0, "{report}");
        }
    }
}
