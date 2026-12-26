//! Synchronization modes and publication policy (HDB-77 / DIST-SYN5).
//!
//! This module is the pure policy layer over the SYN1 fetch staging,
//! the SYN2 offline queue, the SYN3 three-way merge and the SYN4
//! stable identity: it decides, per item and per mode, whether a
//! download may start and whether a converged merge may be
//! published. It performs no IO, consults no clock and grants no
//! authority by itself: callers supply the source policy (derived
//! from the registered [`BacklogSource`]), the specific decision
//! grants and the assisted allow-list, and this module combines
//! them into a plan. Conflicts are never auto-resolved here; an
//! item whose merge did not converge is always retained for an
//! explicit resolution through the SYN3 path.
//!
//! The four modes differ only in trigger and scope:
//!
//! - `Manual` synchronizes only on an explicit order; a background
//!   event never opens a download or a publication.
//! - `Assisted` downloads and publishes exclusively the explicitly
//!   allowed list of tasks.
//! - `Automatic` follows the source policy and the specific
//!   decision grants without a per-run order.
//! - `Offline` never opens the network and never publishes; every
//!   outcome is a provisional preview over already-staged state.
//!
//! Accepting a criterion, deleting a task and changing acceptance
//! criteria are sensitive decisions: each needs its own specific
//! grant in [`DecisionAuthority`]. Holding the general publication
//! permission, being on the assisted list, or running automatic
//! mode never substitutes for that specific grant, so a decision
//! is never published involuntarily.

use std::collections::BTreeSet;
use std::fmt;

use crate::merge::{
    FieldConflict, MergeConflictKind, MergeTask, FIELD_ACCEPTANCE_CRITERIA,
    FIELD_DEFINITION_OF_DONE,
};
use crate::registry::{AuthorityMode, BacklogSource};

/// Schema version of the sync policy value shapes.
pub const SYNC_POLICY_SCHEMA_VERSION: u32 = 1;

/// How a synchronization run is triggered and scoped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncMode {
    /// Only an explicit order starts a download or publication.
    Manual,
    /// Downloads and publishes exclusively the allowed list.
    Assisted,
    /// Follows source policy and specific grants automatically.
    Automatic,
    /// No network, no publication: provisional preview only.
    Offline,
}

impl SyncMode {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Assisted => "assisted",
            Self::Automatic => "automatic",
            Self::Offline => "offline",
        }
    }

    /// Parses a mode label as accepted on surfaces.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "assisted" | "assist" => Some(Self::Assisted),
            "automatic" | "auto" => Some(Self::Automatic),
            "offline" => Some(Self::Offline),
            _ => None,
        }
    }
}

impl fmt::Display for SyncMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What invoked the run: an explicit order or a background event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncInvocation {
    /// A person or agent explicitly ordered this run.
    ExplicitOrder,
    /// A background event (watcher, scheduler) triggered the run.
    BackgroundEvent,
}

impl SyncInvocation {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitOrder => "explicit-order",
            Self::BackgroundEvent => "background-event",
        }
    }

    /// Parses an invocation label as accepted on surfaces.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "explicit-order" | "order" | "explicit" | "manual" => Some(Self::ExplicitOrder),
            "background-event" | "event" | "automatic" | "auto" => {
                Some(Self::BackgroundEvent)
            }
            _ => None,
        }
    }
}

impl fmt::Display for SyncInvocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A decision that must never be published involuntarily: each one
/// needs its own specific grant, never a general permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SensitiveDecision {
    /// Accepting (checking) a criterion, in particular one whose
    /// text the other side modified.
    AcceptCriterion,
    /// Deleting a task (converged remote deletion or a
    /// delete-versus-edit outcome).
    Delete,
    /// Changing acceptance criteria or the definition of done.
    ChangeCriteria,
}

impl SensitiveDecision {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AcceptCriterion => "accept-criteria",
            Self::Delete => "delete",
            Self::ChangeCriteria => "change-criteria",
        }
    }
}

impl fmt::Display for SensitiveDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Specific authority grants for sensitive decisions. Every grant
/// defaults to denied; a caller sets exactly the grants the
/// presenting principal was specifically authorized for.
/// Subordinate to the source policy: a grant never makes a
/// read-only or federated source writable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DecisionAuthority {
    accept_criteria: bool,
    delete: bool,
    change_criteria: bool,
}

impl DecisionAuthority {
    /// No sensitive decision is granted.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            accept_criteria: false,
            delete: false,
            change_criteria: false,
        }
    }

    /// Grants specifically accepting criteria.
    #[must_use]
    pub const fn grant_accept_criteria(mut self) -> Self {
        self.accept_criteria = true;
        self
    }

    /// Grants specifically deleting tasks.
    #[must_use]
    pub const fn grant_delete(mut self) -> Self {
        self.delete = true;
        self
    }

    /// Grants specifically changing acceptance criteria.
    #[must_use]
    pub const fn grant_change_criteria(mut self) -> Self {
        self.change_criteria = true;
        self
    }

    /// Whether accepting criteria is specifically granted.
    #[must_use]
    pub const fn can_accept_criteria(self) -> bool {
        self.accept_criteria
    }

    /// Whether deleting is specifically granted.
    #[must_use]
    pub const fn can_delete(self) -> bool {
        self.delete
    }

    /// Whether changing criteria is specifically granted.
    #[must_use]
    pub const fn can_change_criteria(self) -> bool {
        self.change_criteria
    }

    /// Whether one sensitive decision is specifically granted.
    #[must_use]
    pub const fn allows(self, decision: SensitiveDecision) -> bool {
        match decision {
            SensitiveDecision::AcceptCriterion => self.accept_criteria,
            SensitiveDecision::Delete => self.delete,
            SensitiveDecision::ChangeCriteria => self.change_criteria,
        }
    }
}

/// Publication policy of the owning source, derived from the
/// registered source by [`SourceSyncPolicy::from_source`]. A
/// source accepts publications only when it is writable and
/// Boards-owned, mirroring the federation edit rule; downloads
/// need only readability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceSyncPolicy {
    can_read: bool,
    can_write: bool,
    owner: bool,
}

impl SourceSyncPolicy {
    /// Builds a source policy from its three facts.
    #[must_use]
    pub const fn new(can_read: bool, can_write: bool, owner: bool) -> Self {
        Self {
            can_read,
            can_write,
            owner,
        }
    }

    /// The owned, readable and writable source of the local profile.
    #[must_use]
    pub const fn owner_writable() -> Self {
        Self {
            can_read: true,
            can_write: true,
            owner: true,
        }
    }

    /// A readable source that accepts no publication.
    #[must_use]
    pub const fn read_only() -> Self {
        Self {
            can_read: true,
            can_write: false,
            owner: false,
        }
    }

    /// Derives the policy from a registered source: capability
    /// flags plus the authority mode, never from client hints.
    #[must_use]
    pub fn from_source(source: &BacklogSource) -> Self {
        Self {
            can_read: source.capabilities().can_read(),
            can_write: source.capabilities().is_editable(),
            owner: source.authority_mode() == AuthorityMode::Owner,
        }
    }

    /// Whether downloads from this source are allowed.
    #[must_use]
    pub const fn can_read(self) -> bool {
        self.can_read
    }

    /// Whether this source accepts edits through Boards.
    #[must_use]
    pub const fn can_write(self) -> bool {
        self.can_write
    }

    /// Whether Boards owns the canonical content of this source.
    #[must_use]
    pub const fn is_owner(self) -> bool {
        self.owner
    }

    /// Whether downloads are allowed.
    #[must_use]
    pub const fn allows_fetch(self) -> bool {
        self.can_read
    }

    /// Whether publications are allowed: writable and owned.
    #[must_use]
    pub const fn allows_publish(self) -> bool {
        self.can_write && self.owner
    }
}

/// Typed failures of sync policy construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncPolicyError {
    /// An assisted allow-list entry is not a visible task id shape.
    InvalidAllowListEntry(String),
}

impl fmt::Display for SyncPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAllowListEntry(entry) => {
                write!(f, "invalid assisted allow-list entry: {entry}")
            }
        }
    }
}

impl std::error::Error for SyncPolicyError {}

fn valid_allow_entry(entry: &str) -> bool {
    !entry.is_empty()
        && entry.len() <= 128
        && entry == entry.trim()
        && !entry.chars().any(|c| c.is_control() || c.is_whitespace())
        && !entry.contains("::")
}

/// One synchronization run policy: mode, trigger, dry-run flag,
/// source policy, specific decision grants and, for assisted
/// mode, the explicit allow-list of task ids that may be
/// published. An empty assisted list publishes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPolicy {
    mode: SyncMode,
    invocation: SyncInvocation,
    dry_run: bool,
    source: SourceSyncPolicy,
    decisions: DecisionAuthority,
    allow_list: BTreeSet<String>,
}

impl SyncPolicy {
    /// A policy for `mode` with safe defaults: explicit order, no
    /// dry run, owned writable source, no decision grants, empty
    /// allow-list.
    #[must_use]
    pub fn new(mode: SyncMode) -> Self {
        Self {
            mode,
            invocation: SyncInvocation::ExplicitOrder,
            dry_run: false,
            source: SourceSyncPolicy::owner_writable(),
            decisions: DecisionAuthority::none(),
            allow_list: BTreeSet::new(),
        }
    }

    /// Sets how this run was invoked.
    #[must_use]
    pub const fn with_invocation(mut self, invocation: SyncInvocation) -> Self {
        self.invocation = invocation;
        self
    }

    /// Sets the dry-run flag: preview only, nothing is written.
    #[must_use]
    pub const fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    /// Sets the source policy this run must respect.
    #[must_use]
    pub const fn with_source(mut self, source: SourceSyncPolicy) -> Self {
        self.source = source;
        self
    }

    /// Sets the specific decision grants of this run.
    #[must_use]
    pub const fn with_decisions(mut self, decisions: DecisionAuthority) -> Self {
        self.decisions = decisions;
        self
    }

    /// Adds one task id to the assisted allow-list.
    #[must_use]
    pub fn with_allow(mut self, task_id: impl Into<String>) -> Self {
        self.allow_list.insert(task_id.into());
        self
    }

    /// Replaces the assisted allow-list.
    #[must_use]
    pub fn with_allow_list(mut self, allow_list: impl IntoIterator<Item = String>) -> Self {
        self.allow_list = allow_list.into_iter().collect();
        self
    }

    /// The mode of this run.
    #[must_use]
    pub const fn mode(&self) -> SyncMode {
        self.mode
    }

    /// How this run was invoked.
    #[must_use]
    pub const fn invocation(&self) -> SyncInvocation {
        self.invocation
    }

    /// Whether this run only previews.
    #[must_use]
    pub const fn dry_run(&self) -> bool {
        self.dry_run
    }

    /// The source policy of this run.
    #[must_use]
    pub const fn source(&self) -> SourceSyncPolicy {
        self.source
    }

    /// The specific decision grants of this run.
    #[must_use]
    pub const fn decisions(&self) -> DecisionAuthority {
        self.decisions
    }

    /// The assisted allow-list as written.
    #[must_use]
    pub fn allow_list(&self) -> &BTreeSet<String> {
        &self.allow_list
    }

    /// Validates that every allow-list entry has a visible task
    /// id shape. An empty list is valid and publishes nothing.
    pub fn validate(&self) -> Result<(), SyncPolicyError> {
        for entry in &self.allow_list {
            if !valid_allow_entry(entry) {
                return Err(SyncPolicyError::InvalidAllowListEntry(entry.clone()));
            }
        }
        Ok(())
    }

    /// Whether the mode and trigger alone allow opening a
    /// download, before the source policy is consulted. Offline
    /// never downloads; manual downloads only on explicit order.
    #[must_use]
    pub const fn mode_allows_fetch(&self) -> bool {
        match self.mode {
            SyncMode::Offline => false,
            SyncMode::Manual => matches!(self.invocation, SyncInvocation::ExplicitOrder),
            SyncMode::Assisted | SyncMode::Automatic => true,
        }
    }

    /// Whether this run may open a download (mode, trigger and
    /// source readability).
    #[must_use]
    pub const fn allows_fetch(&self) -> bool {
        self.mode_allows_fetch() && self.source.allows_fetch()
    }

    /// Whether this run may publish at all, before the per-item
    /// allow-list and sensitive-decision gates. Dry runs, offline
    /// runs, manual runs without an order and read-only or
    /// federated sources never publish.
    #[must_use]
    pub const fn allows_publish(&self) -> bool {
        !self.dry_run
            && !matches!(self.mode, SyncMode::Offline)
            && !(matches!(self.mode, SyncMode::Manual)
                && matches!(self.invocation, SyncInvocation::BackgroundEvent))
            && self.source.allows_publish()
    }

    /// Whether this run only previews over already-staged state:
    /// offline mode, or a manual run that no order started.
    #[must_use]
    pub const fn is_provisional(&self) -> bool {
        matches!(self.mode, SyncMode::Offline)
            || (matches!(self.mode, SyncMode::Manual)
                && matches!(self.invocation, SyncInvocation::BackgroundEvent))
    }
}

/// Converged state of one item before policy is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncItemOutcome {
    /// Base, local and remote converged into one merged task.
    Converged,
    /// The converged state is a remote deletion.
    Deleted,
    /// Fields diverged (including delete-versus-edit, a modified
    /// criterion, a dependency cycle or unparsable evidence).
    Conflicted,
}

impl SyncItemOutcome {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Converged => "converged",
            Self::Deleted => "deleted",
            Self::Conflicted => "conflicted",
        }
    }
}

/// What a run may do with one item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncItemDisposition {
    /// Publish the converged merge (or apply the deletion).
    Publish,
    /// Would publish, but this run only previews (dry run).
    WouldPublish,
    /// Preview only: offline, or the source accepts no publication.
    PreviewOnly,
    /// Manual mode without an explicit order: nothing happened.
    SkippedManualOrder,
    /// Assisted mode: the task is not on the allowed list.
    HoldNotListed,
    /// A sensitive decision lacks its specific grant.
    HoldSensitive,
    /// The merge did not converge; the candidate is retained.
    ConflictRetained,
}

impl SyncItemDisposition {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Publish => "publish",
            Self::WouldPublish => "would-publish",
            Self::PreviewOnly => "preview-only",
            Self::SkippedManualOrder => "skipped-manual-order",
            Self::HoldNotListed => "hold-not-listed",
            Self::HoldSensitive => "hold-sensitive",
            Self::ConflictRetained => "conflict-retained",
        }
    }
}

/// Plan for one item: disposition, a stable reason label and the
/// sensitive decisions that lack their specific grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncItemPlan {
    /// What the run may do with the item.
    pub disposition: SyncItemDisposition,
    /// Stable reason label explaining the disposition.
    pub reason: &'static str,
    /// Sensitive decisions without their specific grant.
    pub missing_authority: Vec<SensitiveDecision>,
}

fn missing_grants(
    policy: &SyncPolicy,
    sensitive: &[SensitiveDecision],
) -> Vec<SensitiveDecision> {
    sensitive
        .iter()
        .copied()
        .filter(|decision| !policy.decisions().allows(*decision))
        .collect()
}

/// Decides one item under `policy`. `allow_listed` is precomputed
/// by the caller with the project's canonical task identity, so
/// this pure decision never depends on display spellings. Gate
/// order is fixed: conflicts are always retained, manual runs
/// need an order, offline never publishes, assisted publishes
/// only the listed, sensitive decisions need their specific
/// grant, and only then do source writability and the dry-run
/// flag choose between publishing and previewing.
#[must_use]
pub fn plan_sync_item(
    policy: &SyncPolicy,
    outcome: SyncItemOutcome,
    sensitive: &[SensitiveDecision],
    allow_listed: bool,
) -> SyncItemPlan {
    let missing = missing_grants(policy, sensitive);
    if matches!(outcome, SyncItemOutcome::Conflicted) {
        return SyncItemPlan {
            disposition: SyncItemDisposition::ConflictRetained,
            reason: "conflict-retained",
            missing_authority: missing,
        };
    }
    if matches!(policy.mode(), SyncMode::Manual)
        && matches!(policy.invocation(), SyncInvocation::BackgroundEvent)
    {
        return SyncItemPlan {
            disposition: SyncItemDisposition::SkippedManualOrder,
            reason: "manual-requires-explicit-order",
            missing_authority: missing,
        };
    }
    if matches!(policy.mode(), SyncMode::Offline) {
        return SyncItemPlan {
            disposition: SyncItemDisposition::PreviewOnly,
            reason: "offline",
            missing_authority: missing,
        };
    }
    if matches!(policy.mode(), SyncMode::Assisted) && !allow_listed {
        return SyncItemPlan {
            disposition: SyncItemDisposition::HoldNotListed,
            reason: "assisted-not-listed",
            missing_authority: missing,
        };
    }
    if !missing.is_empty() {
        return SyncItemPlan {
            disposition: SyncItemDisposition::HoldSensitive,
            reason: "sensitive-decision-requires-specific-authority",
            missing_authority: missing,
        };
    }
    if !policy.source().allows_publish() {
        return SyncItemPlan {
            disposition: SyncItemDisposition::PreviewOnly,
            reason: "source-read-only",
            missing_authority: missing,
        };
    }
    if policy.dry_run() {
        return SyncItemPlan {
            disposition: SyncItemDisposition::WouldPublish,
            reason: "dry-run",
            missing_authority: missing,
        };
    }
    SyncItemPlan {
        disposition: SyncItemDisposition::Publish,
        reason: "publish",
        missing_authority: missing,
    }
}

fn checklist_texts(task: &MergeTask) -> Vec<&str> {
    task.acceptance_criteria
        .iter()
        .map(|item| item.text.as_str())
        .chain(
            task.definition_of_done
                .iter()
                .map(|item| item.text.as_str()),
        )
        .collect()
}

fn newly_accepted(current: &MergeTask, merged: &MergeTask) -> bool {
    let was_checked = |text: &str| {
        current
            .acceptance_criteria
            .iter()
            .chain(current.definition_of_done.iter())
            .any(|item| item.text == text && item.checked)
    };
    merged
        .acceptance_criteria
        .iter()
        .chain(merged.definition_of_done.iter())
        .any(|item| item.checked && !was_checked(&item.text))
}

/// Classifies the sensitive decisions one assessed item would
/// involve, in the fixed order accept, delete, change. A remote
/// deletion and a delete-versus-edit conflict are `Delete`; a
/// criterion-modified conflict is both accepting and changing
/// criteria; any conflict on a criteria field changes criteria;
/// comparing the current snapshot with the merged one, a changed
/// criterion text (or membership) is `ChangeCriteria` and a newly
/// checked criterion is `AcceptCriterion`. Pure comparison of the
/// snapshots the caller already observed: no winner is picked.
#[must_use]
pub fn classify_sensitive(
    current: Option<&MergeTask>,
    merged: Option<&MergeTask>,
    conflicts: &[FieldConflict],
    deleted: bool,
) -> Vec<SensitiveDecision> {
    let (mut accept, mut delete, mut change) = (false, deleted, false);
    for conflict in conflicts {
        match conflict.kind {
            MergeConflictKind::CriterionModified => {
                accept = true;
                change = true;
            }
            MergeConflictKind::DeleteVsEdit => delete = true,
            MergeConflictKind::ValueDiverged | MergeConflictKind::DependencyCycle => {}
        }
        if conflict.field == FIELD_ACCEPTANCE_CRITERIA
            || conflict.field == FIELD_DEFINITION_OF_DONE
        {
            change = true;
        }
    }
    if let (Some(current), Some(merged)) = (current, merged) {
        if checklist_texts(current) != checklist_texts(merged) {
            change = true;
        }
        if newly_accepted(current, merged) {
            accept = true;
        }
    }
    let mut out = Vec::new();
    if accept {
        out.push(SensitiveDecision::AcceptCriterion);
    }
    if delete {
        out.push(SensitiveDecision::Delete);
    }
    if change {
        out.push(SensitiveDecision::ChangeCriteria);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge::MergeChecklistItem;

    fn item(text: &str, checked: bool) -> MergeChecklistItem {
        MergeChecklistItem {
            text: text.to_string(),
            checked,
        }
    }

    fn task(criteria: Vec<MergeChecklistItem>) -> MergeTask {
        MergeTask {
            title: "T".to_string(),
            status: "To Do".to_string(),
            acceptance_criteria: criteria,
            ..MergeTask::default()
        }
    }

    fn conflict(field: &str, kind: MergeConflictKind) -> FieldConflict {
        FieldConflict {
            field: field.to_string(),
            kind,
            base: "b".to_string(),
            local: "l".to_string(),
            remote: "r".to_string(),
        }
    }

    #[test]
    fn manual_background_is_skipped_and_offline_never_fetches_or_publishes() {
        let manual_bg = SyncPolicy::new(SyncMode::Manual)
            .with_invocation(SyncInvocation::BackgroundEvent);
        assert!(!manual_bg.allows_fetch());
        assert!(!manual_bg.allows_publish());
        let plan = plan_sync_item(&manual_bg, SyncItemOutcome::Converged, &[], true);
        assert_eq!(plan.disposition, SyncItemDisposition::SkippedManualOrder);

        let manual_order = SyncPolicy::new(SyncMode::Manual);
        assert!(manual_order.allows_fetch());
        assert!(manual_order.allows_publish());

        let offline = SyncPolicy::new(SyncMode::Offline);
        assert!(!offline.allows_fetch());
        assert!(!offline.allows_publish());
        assert!(offline.is_provisional());
        let plan = plan_sync_item(&offline, SyncItemOutcome::Converged, &[], true);
        assert_eq!(plan.disposition, SyncItemDisposition::PreviewOnly);
        assert_eq!(plan.reason, "offline");
    }

    #[test]
    fn assisted_publishes_only_the_listed_and_sensitive_needs_its_grant() {
        let policy = SyncPolicy::new(SyncMode::Assisted).with_allow("TASK-1");
        let listed = plan_sync_item(&policy, SyncItemOutcome::Converged, &[], true);
        assert_eq!(listed.disposition, SyncItemDisposition::Publish);
        let unlisted = plan_sync_item(&policy, SyncItemOutcome::Converged, &[], false);
        assert_eq!(unlisted.disposition, SyncItemDisposition::HoldNotListed);

        let sensitive = vec![SensitiveDecision::Delete];
        let held = plan_sync_item(&policy, SyncItemOutcome::Converged, &sensitive, true);
        assert_eq!(held.disposition, SyncItemDisposition::HoldSensitive);
        assert_eq!(held.missing_authority, sensitive);
        // Being listed never substitutes for the specific grant.
        let granted = policy
            .clone()
            .with_decisions(DecisionAuthority::none().grant_delete());
        let plan = plan_sync_item(&granted, SyncItemOutcome::Deleted, &sensitive, true);
        assert_eq!(plan.disposition, SyncItemDisposition::Publish);
    }

    #[test]
    fn automatic_respects_source_and_dry_run_and_retains_conflicts() {
        let read_only = SyncPolicy::new(SyncMode::Automatic)
            .with_source(SourceSyncPolicy::read_only())
            .with_decisions(DecisionAuthority::none().grant_delete());
        let plan = plan_sync_item(
            &read_only,
            SyncItemOutcome::Deleted,
            &[SensitiveDecision::Delete],
            true,
        );
        assert_eq!(plan.disposition, SyncItemDisposition::PreviewOnly);
        assert_eq!(plan.reason, "source-read-only");

        let dry = SyncPolicy::new(SyncMode::Automatic).with_dry_run(true);
        assert!(!dry.allows_publish());
        let plan = plan_sync_item(&dry, SyncItemOutcome::Converged, &[], true);
        assert_eq!(plan.disposition, SyncItemDisposition::WouldPublish);

        let conflict = plan_sync_item(
            &dry,
            SyncItemOutcome::Conflicted,
            &[SensitiveDecision::AcceptCriterion],
            true,
        );
        assert_eq!(conflict.disposition, SyncItemDisposition::ConflictRetained);
        assert_eq!(
            conflict.missing_authority,
            vec![SensitiveDecision::AcceptCriterion]
        );
    }

    #[test]
    fn classify_marks_accept_delete_and_change_from_snapshots_and_conflicts() {
        let current = task(vec![item("one", false)]);
        let checked = task(vec![item("one", true)]);
        assert_eq!(
            classify_sensitive(Some(&current), Some(&checked), &[], false),
            vec![SensitiveDecision::AcceptCriterion],
            "checking an existing criterion accepts it, without changing texts"
        );

        let rewritten = task(vec![item("one revised", false)]);
        assert_eq!(
            classify_sensitive(Some(&current), Some(&rewritten), &[], false),
            vec![SensitiveDecision::ChangeCriteria]
        );

        let conflicts = vec![conflict(
            FIELD_ACCEPTANCE_CRITERIA,
            MergeConflictKind::CriterionModified,
        )];
        assert_eq!(
            classify_sensitive(Some(&current), None, &conflicts, false),
            vec![
                SensitiveDecision::AcceptCriterion,
                SensitiveDecision::ChangeCriteria
            ]
        );

        let conflicts = vec![conflict("task", MergeConflictKind::DeleteVsEdit)];
        assert_eq!(
            classify_sensitive(Some(&current), None, &conflicts, false),
            vec![SensitiveDecision::Delete]
        );
        assert_eq!(
            classify_sensitive(Some(&current), None, &[], true),
            vec![SensitiveDecision::Delete]
        );

        let unchanged = task(vec![item("one", false)]);
        assert!(classify_sensitive(Some(&current), Some(&unchanged), &[], false).is_empty());
    }

    #[test]
    fn allow_list_validation_rejects_non_task_shapes() {
        let bad = SyncPolicy::new(SyncMode::Assisted).with_allow("has space");
        assert!(matches!(
            bad.validate(),
            Err(SyncPolicyError::InvalidAllowListEntry(_))
        ));
        let good = SyncPolicy::new(SyncMode::Assisted).with_allow("TASK-1");
        assert!(good.validate().is_ok());
    }
}


