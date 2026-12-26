//! Work-item identity expressed with the Hodei Resource Name contract.
//!
//! `hodei-hrn` is a pure parsing and canonicalization contract: it performs
//! no IO and knows nothing about Cedar. Keeping it in the core crate gives the
//! domain one canonical resource identity without exposing storage or
//! authorization concerns.

use std::fmt;
use std::str::FromStr;

use hodei_hrn::{Hrn, HrnError};

/// HRN service name for Boards resources.
pub const HRN_SERVICE: &str = "boards";

/// HRN resource type for work items.
pub const HRN_RESOURCE_TYPE: &str = "WorkItem";

/// Canonical HRN identity of a work item.
///
/// The HRN is the only resource identity Boards introduces; the visible work
/// item key (for example `HDB-1`) is the resource path and is not by itself a
/// complete identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkItemRef {
    hrn: Hrn,
}

impl WorkItemRef {
    /// Builds a work-item HRN from its scope and visible item path.
    ///
    /// `resource_path` may contain `/` for nested work items.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        resource_path: &str,
    ) -> Result<Self, HrnError> {
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_RESOURCE_TYPE,
            resource_path,
        )?;
        Ok(Self { hrn })
    }

    /// Parses a canonical HRN and checks that it identifies a Boards work item.
    pub fn parse(input: &str) -> Result<Self, HrnError> {
        let hrn = Hrn::parse(input)?;
        if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_RESOURCE_TYPE {
            return Err(HrnError::InvalidResourcePart);
        }
        Ok(Self { hrn })
    }

    /// Returns the underlying canonical HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the account boundary of the work item.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the visible work-item path inside the account.
    #[must_use]
    pub fn path(&self) -> &str {
        self.hrn.resource_path()
    }
}

impl fmt::Display for WorkItemRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hrn.canonical())
    }
}

impl FromStr for WorkItemRef {
    type Err = HrnError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Maximum bytes accepted for a per-operation identity. Mirrors the
/// journal idempotency-key cap of the store crate (DIST-SYN2): the
/// stable work-item identity is composed from that same operation
/// identity, never from a second invented key.
pub const MAX_OPERATION_KEY_LEN: usize = 512;

/// Failure of a stable/alias assignment or structured-reference rewrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasError {
    /// The operation identity is empty, overlong or contains controls.
    InvalidOperationKey,
    /// The human alias does not have the `PREFIX-body` shape.
    InvalidAlias,
    /// The stable identity already carries a different assignment.
    ConflictingAssignment {
        /// Stable identity (operation key) that conflicts.
        stable: String,
    },
    /// A pre-existing task was presented for renumbering; historical
    /// numbers never move.
    PreExistingImmutable {
        /// Stable identity (operation key) that conflicts.
        stable: String,
    },
    /// The derived final alias is already taken by another task.
    FinalAliasTaken {
        /// Final alias that is occupied.
        alias: String,
    },
    /// A subtask names a parent stable identity with no assignment.
    UnknownParent {
        /// Parent stable identity (operation key) that is missing.
        stable: String,
    },
    /// One provisional alias maps to two different stable identities
    /// in the same publication batch, so references to it are ambiguous.
    AmbiguousProvisional {
        /// Provisional alias that is ambiguous.
        alias: String,
    },
    /// A colliding alias cannot be renumbered (non-numeric root or
    /// numeric overflow).
    CannotRenumber {
        /// Alias that cannot be renumbered.
        alias: String,
    },
}

impl fmt::Display for AliasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOperationKey => f.write_str("invalid operation identity"),
            Self::InvalidAlias => f.write_str("invalid human alias"),
            Self::ConflictingAssignment { stable } => {
                write!(
                    f,
                    "stable identity {stable} already has a different assignment"
                )
            }
            Self::PreExistingImmutable { stable } => {
                write!(f, "pre-existing task {stable} keeps its historical number")
            }
            Self::FinalAliasTaken { alias } => {
                write!(f, "final alias {alias} is already taken")
            }
            Self::UnknownParent { stable } => {
                write!(f, "parent stable identity {stable} has no assignment")
            }
            Self::AmbiguousProvisional { alias } => {
                write!(f, "provisional alias {alias} is ambiguous in this batch")
            }
            Self::CannotRenumber { alias } => {
                write!(f, "alias {alias} cannot be renumbered")
            }
        }
    }
}

impl std::error::Error for AliasError {}

/// Stable identity of a work item, composed from the identity of the
/// per-operation journal entry that created it (DIST-SYN2).
///
/// Two disconnected clones may mint the same provisional human number,
/// but their creation operations carry different idempotency keys, so
/// their stable identities differ and both tasks survive publication.
/// Replaying the same operation key always yields the same stable
/// identity; no second key is invented here.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StableWorkItemId {
    operation_key: String,
}

impl StableWorkItemId {
    /// Composes the stable identity from a journal operation identity.
    pub fn from_operation_key(operation_key: &str) -> Result<Self, AliasError> {
        if operation_key.is_empty()
            || operation_key.len() > MAX_OPERATION_KEY_LEN
            || operation_key.chars().any(char::is_control)
        {
            return Err(AliasError::InvalidOperationKey);
        }
        Ok(Self {
            operation_key: operation_key.to_string(),
        })
    }

    /// Returns the journal operation identity this stable id composes from.
    #[must_use]
    pub fn operation_key(&self) -> &str {
        &self.operation_key
    }

    /// Returns the operation identity as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.operation_key
    }
}

impl fmt::Display for StableWorkItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.operation_key)
    }
}

impl FromStr for StableWorkItemId {
    type Err = AliasError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_operation_key(s)
    }
}

/// Human-visible alias of a work item (for example `TASK-8` or the
/// subtask alias `TASK-8.1`).
///
/// The alias is only a label inside one numbering space: disconnected
/// clones collide on it by design. It is never the stable identity.
/// The canonical form uppercases the alphabetic prefix; the body is
/// kept verbatim (including any zero padding), split into `.`
/// segments whose characters are ASCII alphanumerics, `-` or `_`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HumanAlias {
    canonical: String,
}

impl HumanAlias {
    /// Parses and canonicalizes a human alias.
    pub fn parse(value: &str) -> Result<Self, AliasError> {
        if value.is_empty()
            || value.len() > 128
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(AliasError::InvalidAlias);
        }
        let (prefix, body) = value.split_once('-').ok_or(AliasError::InvalidAlias)?;
        if prefix.is_empty()
            || prefix.len() > 32
            || !prefix.chars().all(|c| c.is_ascii_alphabetic())
        {
            return Err(AliasError::InvalidAlias);
        }
        if body.is_empty()
            || body.split('.').any(|segment| {
                segment.is_empty()
                    || !segment
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
        {
            return Err(AliasError::InvalidAlias);
        }
        Ok(Self {
            canonical: format!("{}-{}", prefix.to_uppercase(), body),
        })
    }

    /// Returns the canonical alias text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    /// Returns the alphabetic prefix (canonical uppercase).
    #[must_use]
    pub fn prefix(&self) -> &str {
        self.canonical.split('-').next().unwrap_or(&self.canonical)
    }

    /// Returns the body after the first `-`.
    #[must_use]
    pub fn body(&self) -> &str {
        self.canonical
            .split_once('-')
            .map_or(&self.canonical, |(_, body)| body)
    }

    /// Returns the `.`-separated body segments.
    #[must_use]
    pub fn segments(&self) -> Vec<&str> {
        self.body().split('.').collect()
    }

    /// Returns the parent alias for a subtask alias, when it has one.
    #[must_use]
    pub fn parent_alias(&self) -> Option<Self> {
        let segments = self.segments();
        if segments.len() < 2 {
            return None;
        }
        Self::parse(&format!(
            "{}-{}",
            self.prefix(),
            segments[..segments.len() - 1].join(".")
        ))
        .ok()
    }

    /// Returns the numeric root segment, when it is all digits and fits.
    #[must_use]
    pub fn root_number(&self) -> Option<u64> {
        let first = self.segments().first().copied()?;
        if first.is_empty() || !first.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        first.parse::<u64>().ok()
    }

    /// Returns this alias with its root number replaced, preserving the
    /// zero-padding width of the original root segment and all suffix
    /// segments.
    pub fn with_root_number(&self, number: u64) -> Result<Self, AliasError> {
        let segments = self.segments();
        let first = segments.first().copied().ok_or(AliasError::InvalidAlias)?;
        if first.is_empty() || !first.chars().all(|c| c.is_ascii_digit()) {
            return Err(AliasError::CannotRenumber {
                alias: self.canonical.clone(),
            });
        }
        let mut rendered = number.to_string();
        if first.len() > 1 && first.starts_with('0') {
            while rendered.len() < first.len() {
                rendered.insert(0, '0');
            }
        }
        let mut body = rendered;
        if segments.len() > 1 {
            body.push('.');
            body.push_str(&segments[1..].join("."));
        }
        Self::parse(&format!("{}-{body}", self.prefix()))
    }
}

impl fmt::Display for HumanAlias {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

impl FromStr for HumanAlias {
    type Err = AliasError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// One task awaiting a final alias at publication time.
///
/// `provisional` is the alias the disconnected clone minted locally;
/// `parent_stable`, when present, names the parent by stable identity,
/// never by provisional text, so a subtask follows its parent even
/// when the parent's number moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingAssignment {
    stable: StableWorkItemId,
    provisional: HumanAlias,
    parent_stable: Option<StableWorkItemId>,
}

impl PendingAssignment {
    /// A top-level task awaiting its final alias.
    #[must_use]
    pub fn new(stable: StableWorkItemId, provisional: HumanAlias) -> Self {
        Self {
            stable,
            provisional,
            parent_stable: None,
        }
    }

    /// A subtask awaiting its final alias under `parent_stable`.
    #[must_use]
    pub fn child(
        stable: StableWorkItemId,
        provisional: HumanAlias,
        parent_stable: StableWorkItemId,
    ) -> Self {
        Self {
            stable,
            provisional,
            parent_stable: Some(parent_stable),
        }
    }

    /// Returns the stable identity of the pending task.
    #[must_use]
    pub fn stable(&self) -> &StableWorkItemId {
        &self.stable
    }

    /// Returns the locally minted provisional alias.
    #[must_use]
    pub fn provisional(&self) -> &HumanAlias {
        &self.provisional
    }

    /// Returns the parent stable identity, when this is a subtask.
    #[must_use]
    pub fn parent_stable(&self) -> Option<&StableWorkItemId> {
        self.parent_stable.as_ref()
    }
}

/// Durable binding of one stable identity to its final human alias.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasAssignment {
    stable: StableWorkItemId,
    provisional: HumanAlias,
    final_alias: HumanAlias,
    parent_stable: Option<StableWorkItemId>,
    pre_existing: bool,
}

impl AliasAssignment {
    /// Builds an assignment for a newly published task.
    #[must_use]
    pub fn new(
        stable: StableWorkItemId,
        provisional: HumanAlias,
        final_alias: HumanAlias,
        parent_stable: Option<StableWorkItemId>,
    ) -> Self {
        Self {
            stable,
            provisional,
            final_alias,
            parent_stable,
            pre_existing: false,
        }
    }

    /// Builds the assignment of a pre-existing task: provisional and
    /// final are the historical alias, which never moves.
    #[must_use]
    pub fn pre_existing(stable: StableWorkItemId, alias: HumanAlias) -> Self {
        Self {
            stable,
            provisional: alias.clone(),
            final_alias: alias,
            parent_stable: None,
            pre_existing: true,
        }
    }

    /// Returns the stable identity bound by this assignment.
    #[must_use]
    pub fn stable(&self) -> &StableWorkItemId {
        &self.stable
    }

    /// Returns the provisional alias minted by the creating clone.
    #[must_use]
    pub fn provisional(&self) -> &HumanAlias {
        &self.provisional
    }

    /// Returns the final, unique human alias.
    #[must_use]
    pub fn final_alias(&self) -> &HumanAlias {
        &self.final_alias
    }

    /// Returns the parent stable identity, when this task is a subtask.
    #[must_use]
    pub fn parent_stable(&self) -> Option<&StableWorkItemId> {
        self.parent_stable.as_ref()
    }

    /// Returns whether this assignment froze a historical alias.
    #[must_use]
    pub const fn is_pre_existing(&self) -> bool {
        self.pre_existing
    }
}

/// Pure alias-allocation state: the durable assignments plus any
/// externally occupied finals (historical tasks whose stable identity
/// is not recorded here).
///
/// Allocation is deterministic in call order: a pending task keeps its
/// provisional alias when free, otherwise the next free root number
/// (same prefix, suffix segments preserved) is assigned. Parents must
/// be assigned before their subtasks. Re-assigning an already bound
/// stable identity with the same provisional alias replays the stored
/// final alias, which is what makes an interrupted publication
/// resumable with the same map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AliasState {
    assignments: Vec<AliasAssignment>,
    occupied: std::collections::BTreeSet<HumanAlias>,
}

impl AliasState {
    /// Creates an empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Rebuilds a state from stored assignments, rejecting duplicate
    /// stable identities and duplicate finals.
    pub fn from_assignments(assignments: Vec<AliasAssignment>) -> Result<Self, AliasError> {
        let mut state = Self::new();
        for assignment in assignments {
            if state.assignment_for(assignment.stable()).is_some() {
                return Err(AliasError::ConflictingAssignment {
                    stable: assignment.stable().as_str().to_string(),
                });
            }
            if state.occupied.contains(assignment.final_alias()) {
                return Err(AliasError::FinalAliasTaken {
                    alias: assignment.final_alias().as_str().to_string(),
                });
            }
            state.occupied.insert(assignment.final_alias().clone());
            state.assignments.push(assignment);
        }
        Ok(state)
    }

    /// Marks an alias as occupied by a task with no recorded stable
    /// identity (for example a historical task predating this map).
    pub fn occupy_external(&mut self, alias: HumanAlias) {
        self.occupied.insert(alias);
    }

    /// Returns every recorded assignment in insertion order.
    #[must_use]
    pub fn assignments(&self) -> &[AliasAssignment] {
        &self.assignments
    }

    /// Returns the assignment of one stable identity, when recorded.
    #[must_use]
    pub fn assignment_for(&self, stable: &StableWorkItemId) -> Option<&AliasAssignment> {
        self.assignments.iter().find(|item| item.stable() == stable)
    }

    /// Returns the final alias of one stable identity, when recorded.
    #[must_use]
    pub fn final_for(&self, stable: &StableWorkItemId) -> Option<&HumanAlias> {
        self.assignment_for(stable)
            .map(AliasAssignment::final_alias)
    }

    /// Returns whether a final alias is already taken.
    #[must_use]
    pub fn is_occupied(&self, alias: &HumanAlias) -> bool {
        self.occupied.contains(alias)
    }

    /// Freezes a pre-existing task at its historical alias. Replaying
    /// the same stable identity and alias returns the stored
    /// assignment; any other presentation is rejected.
    pub fn record_pre_existing(
        &mut self,
        stable: StableWorkItemId,
        alias: HumanAlias,
    ) -> Result<AliasAssignment, AliasError> {
        if let Some(existing) = self.assignment_for(&stable) {
            if existing.is_pre_existing() && existing.final_alias() == &alias {
                return Ok(existing.clone());
            }
            return Err(AliasError::PreExistingImmutable {
                stable: stable.as_str().to_string(),
            });
        }
        if self.occupied.contains(&alias) {
            return Err(AliasError::FinalAliasTaken {
                alias: alias.as_str().to_string(),
            });
        }
        let assignment = AliasAssignment::pre_existing(stable, alias);
        self.occupied.insert(assignment.final_alias().clone());
        self.assignments.push(assignment.clone());
        Ok(assignment)
    }

    /// Assigns the final alias of one pending task, or replays the
    /// assignment already recorded for its stable identity.
    pub fn assign(&mut self, pending: &PendingAssignment) -> Result<AliasAssignment, AliasError> {
        if let Some(existing) = self.assignment_for(pending.stable()) {
            let same = existing.provisional() == pending.provisional()
                && existing.parent_stable() == pending.parent_stable();
            if same {
                return Ok(existing.clone());
            }
            return Err(if existing.is_pre_existing() {
                AliasError::PreExistingImmutable {
                    stable: pending.stable().as_str().to_string(),
                }
            } else {
                AliasError::ConflictingAssignment {
                    stable: pending.stable().as_str().to_string(),
                }
            });
        }
        let final_alias = match pending.parent_stable() {
            Some(parent_stable) => self.assign_child(pending, parent_stable)?,
            None => self.assign_top_level(pending.provisional())?,
        };
        let assignment = AliasAssignment::new(
            pending.stable().clone(),
            pending.provisional().clone(),
            final_alias.clone(),
            pending.parent_stable().cloned(),
        );
        self.occupied.insert(final_alias);
        self.assignments.push(assignment.clone());
        Ok(assignment)
    }

    fn assign_child(
        &self,
        pending: &PendingAssignment,
        parent_stable: &StableWorkItemId,
    ) -> Result<HumanAlias, AliasError> {
        let parent =
            self.assignment_for(parent_stable)
                .ok_or_else(|| AliasError::UnknownParent {
                    stable: parent_stable.as_str().to_string(),
                })?;
        let segments = pending.provisional().segments();
        let parent_segments = parent.provisional().segments();
        let conflict = || AliasError::ConflictingAssignment {
            stable: pending.stable().as_str().to_string(),
        };
        if pending.provisional().prefix() != parent.provisional().prefix()
            || segments.len() <= parent_segments.len()
            || segments[..parent_segments.len()] != parent_segments[..]
        {
            return Err(conflict());
        }
        let derived = HumanAlias::parse(&format!(
            "{}-{}.{}",
            parent.final_alias().prefix(),
            parent.final_alias().body(),
            segments[parent_segments.len()..].join(".")
        ))?;
        if self.occupied.contains(&derived) {
            return Err(AliasError::FinalAliasTaken {
                alias: derived.as_str().to_string(),
            });
        }
        Ok(derived)
    }

    fn assign_top_level(&self, provisional: &HumanAlias) -> Result<HumanAlias, AliasError> {
        if !self.occupied.contains(provisional) {
            return Ok(provisional.clone());
        }
        let mut number = provisional
            .root_number()
            .ok_or_else(|| AliasError::CannotRenumber {
                alias: provisional.as_str().to_string(),
            })?;
        loop {
            number = number
                .checked_add(1)
                .ok_or_else(|| AliasError::CannotRenumber {
                    alias: provisional.as_str().to_string(),
                })?;
            let candidate = provisional.with_root_number(number)?;
            if !self.occupied.contains(&candidate) {
                return Ok(candidate);
            }
        }
    }
}

/// Provisional-to-final map of one publication batch.
///
/// It must be built from the assignments of the publishing clone's own
/// batch only: across clones the same provisional alias legitimately
/// names different tasks, so a merged map is ambiguous and building
/// one fails. References are rewritten only when they were authored
/// inside this batch, where a provisional alias has exactly one owner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PublicationMap {
    by_provisional: std::collections::BTreeMap<HumanAlias, HumanAlias>,
    finals: std::collections::BTreeSet<HumanAlias>,
}

impl PublicationMap {
    /// Builds the map from one batch of assignments.
    pub fn from_assignments(assignments: &[AliasAssignment]) -> Result<Self, AliasError> {
        let mut map = Self::default();
        for assignment in assignments {
            let provisional = assignment.provisional().clone();
            if let Some(existing) = map.by_provisional.get(&provisional) {
                if existing != assignment.final_alias() {
                    return Err(AliasError::AmbiguousProvisional {
                        alias: provisional.as_str().to_string(),
                    });
                }
                continue;
            }
            map.by_provisional
                .insert(provisional, assignment.final_alias().clone());
            map.finals.insert(assignment.final_alias().clone());
        }
        Ok(map)
    }

    /// Returns the final alias a provisional alias resolves to, when
    /// this batch owns that provisional alias.
    #[must_use]
    pub fn resolve(&self, provisional: &HumanAlias) -> Option<&HumanAlias> {
        self.by_provisional.get(provisional)
    }

    /// Returns whether an alias is a final alias of this batch.
    #[must_use]
    pub fn is_final(&self, alias: &HumanAlias) -> bool {
        self.finals.contains(alias)
    }
}

/// Structured references of one task: dependencies, parent, subtasks
/// and typed evidence/work-item links.
///
/// Free text (title, description, comments) is deliberately not part
/// of this view, so rewriting it can never touch prose mentions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskStructuredRefs {
    /// Direct dependency aliases.
    pub dependencies: Vec<HumanAlias>,
    /// Parent task alias, when present.
    pub parent_task_id: Option<HumanAlias>,
    /// Subtask aliases.
    pub subtasks: Vec<HumanAlias>,
    /// Typed links whose target may be a work-item HRN.
    pub evidence_links: Vec<crate::extension::TypedLink>,
}

/// Outcome of rewriting structured references against a publication map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewriteReport {
    rewritten: usize,
    unresolved: Vec<HumanAlias>,
}

impl RewriteReport {
    /// Returns how many references changed.
    #[must_use]
    pub const fn rewritten(&self) -> usize {
        self.rewritten
    }

    /// Returns aliases the batch map did not resolve (left unchanged,
    /// in first-seen order without duplicates).
    #[must_use]
    pub fn unresolved(&self) -> &[HumanAlias] {
        &self.unresolved
    }
}

fn rewrite_alias(alias: &mut HumanAlias, map: &PublicationMap, report: &mut RewriteReport) {
    if let Some(final_alias) = map.resolve(alias) {
        if final_alias != alias {
            *alias = final_alias.clone();
            report.rewritten += 1;
        }
        return;
    }
    if !map.is_final(alias) && !report.unresolved.contains(alias) {
        report.unresolved.push(alias.clone());
    }
}

fn rewrite_link_target(target: &mut String, map: &PublicationMap, report: &mut RewriteReport) {
    let Ok(work_item) = WorkItemRef::parse(target) else {
        return;
    };
    let Ok(mut alias) = HumanAlias::parse(work_item.path()) else {
        return;
    };
    let before = report.rewritten;
    rewrite_alias(&mut alias, map, report);
    if report.rewritten == before {
        return;
    }
    let canonical = work_item.hrn().canonical();
    let marker = format!("{HRN_RESOURCE_TYPE}/");
    let Some(start) = canonical.rfind(&marker) else {
        return;
    };
    let rewritten = format!("{}{}", &canonical[..start + marker.len()], alias);
    if WorkItemRef::parse(&rewritten).is_ok() {
        *target = rewritten;
    }
}

/// Rewrites every structured reference of `refs` in place against one
/// publication batch map and reports what changed and what the batch
/// could not resolve. Unresolved references are left byte-identical:
/// ambiguous or foreign aliases are never guessed at. Free text is
/// not reachable through this function.
pub fn rewrite_structured_refs(
    refs: &mut TaskStructuredRefs,
    map: &PublicationMap,
) -> RewriteReport {
    let mut report = RewriteReport::default();
    for dependency in &mut refs.dependencies {
        rewrite_alias(dependency, map, &mut report);
    }
    if let Some(parent) = &mut refs.parent_task_id {
        rewrite_alias(parent, map, &mut report);
    }
    for subtask in &mut refs.subtasks {
        rewrite_alias(subtask, map, &mut report);
    }
    for link in &mut refs.evidence_links {
        rewrite_link_target(&mut link.target, map, &mut report);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructs_canonical_work_item_hrn() {
        let item = WorkItemRef::new("hodei", "global", "acme", "HDB-1").expect("valid HRN");
        assert_eq!(
            item.to_string(),
            "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
        );
        assert_eq!(item.account(), "acme");
        assert_eq!(item.path(), "HDB-1");
    }

    #[test]
    fn round_trips_through_parser() {
        let raw = "hrn:hodei:boards:eu:acme:WorkItem/HDB-42/subtask";
        let item: WorkItemRef = raw.parse().expect("valid work item ref");
        assert_eq!(item.hrn().canonical(), raw);
        assert_eq!(item.hrn().service(), HRN_SERVICE);
    }

    #[test]
    fn rejects_hrn_of_another_resource_type_or_service() {
        let other_type = "hrn:hodei:boards:global:acme:Repository/repo";
        assert!(WorkItemRef::parse(other_type).is_err());
        let other_service = "hrn:hodei:artifacts:global:acme:WorkItem/HDB-1";
        assert!(WorkItemRef::parse(other_service).is_err());
    }

    #[test]
    fn canonicalizes_service_case_from_contract() {
        let raw = "hrn:hodei:Boards:global:acme:WorkItem/HDB-1";
        let item = WorkItemRef::parse(raw).expect("service is lowercased by hodei-hrn");
        assert_eq!(
            item.to_string(),
            "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
        );
    }

    fn stable(key: &str) -> StableWorkItemId {
        StableWorkItemId::from_operation_key(key).expect("valid operation key")
    }

    fn alias(value: &str) -> HumanAlias {
        HumanAlias::parse(value).expect("valid alias")
    }

    #[test]
    fn stable_identity_composes_from_operation_identity() {
        assert_eq!(stable("op-create-a"), stable("op-create-a"));
        assert_ne!(stable("op-create-a"), stable("op-create-b"));
        assert_eq!(stable("op-create-a").operation_key(), "op-create-a");
        assert!(StableWorkItemId::from_operation_key("").is_err());
        assert!(StableWorkItemId::from_operation_key("bad\nkey").is_err());
        assert!(StableWorkItemId::from_operation_key(&"x".repeat(513)).is_err());
    }

    #[test]
    fn human_alias_canonicalizes_prefix_and_rejects_bad_shapes() {
        assert_eq!(alias("task-8").as_str(), "TASK-8");
        assert_eq!(alias("TASK-008.1").as_str(), "TASK-008.1");
        assert_eq!(alias("TASK-8.1").parent_alias(), Some(alias("TASK-8")));
        assert_eq!(alias("TASK-8").parent_alias(), None);
        assert_eq!(
            alias("TASK-008").with_root_number(9).expect("renumber"),
            alias("TASK-009")
        );
        for bad in [
            "",
            "TASK",
            "TASK-",
            "-8",
            "TA SK-8",
            "TASK-8.",
            "TASK-8..1",
            "TASK-8 ",
        ] {
            assert!(HumanAlias::parse(bad).is_err(), "must reject {bad:?}");
        }
    }

    #[test]
    fn first_publisher_keeps_provisional_second_moves_to_next_free() {
        let mut state = AliasState::new();
        state
            .record_pre_existing(stable("op-seed"), alias("TASK-7"))
            .expect("seed");
        let b = state
            .assign(&PendingAssignment::new(stable("op-b"), alias("TASK-8")))
            .expect("assign b");
        assert_eq!(b.final_alias(), &alias("TASK-8"));
        let a = state
            .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
            .expect("assign a");
        assert_eq!(
            a.final_alias(),
            &alias("TASK-9"),
            "collision moves to next free"
        );
        // Replay: same stable identity and provisional returns the same final.
        let replay = state
            .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
            .expect("replay a");
        assert_eq!(replay, a);
        assert_eq!(state.assignments().len(), 3, "replay mints nothing");
        // Same stable identity with a different provisional is a conflict.
        assert!(matches!(
            state.assign(&PendingAssignment::new(stable("op-a"), alias("TASK-9"))),
            Err(AliasError::ConflictingAssignment { .. })
        ));
    }

    #[test]
    fn reverse_publication_order_swaps_who_keeps_the_number() {
        let mut state = AliasState::new();
        state
            .record_pre_existing(stable("op-seed"), alias("TASK-7"))
            .expect("seed");
        let a = state
            .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
            .expect("assign a");
        let b = state
            .assign(&PendingAssignment::new(stable("op-b"), alias("TASK-8")))
            .expect("assign b");
        assert_eq!(
            (a.final_alias().as_str(), b.final_alias().as_str()),
            ("TASK-8", "TASK-9")
        );
    }

    #[test]
    fn subtask_follows_parent_final_and_keeps_its_suffix() {
        let mut state = AliasState::new();
        state.occupy_external(alias("TASK-8"));
        let parent = state
            .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
            .expect("assign parent");
        assert_eq!(parent.final_alias(), &alias("TASK-9"));
        let child = state
            .assign(&PendingAssignment::child(
                stable("op-a1"),
                alias("TASK-8.1"),
                stable("op-a"),
            ))
            .expect("assign child");
        assert_eq!(child.final_alias(), &alias("TASK-9.1"));
        let grandchild = state
            .assign(&PendingAssignment::child(
                stable("op-a11"),
                alias("TASK-8.1.1"),
                stable("op-a1"),
            ))
            .expect("assign grandchild");
        assert_eq!(grandchild.final_alias(), &alias("TASK-9.1.1"));
        assert!(matches!(
            state.assign(&PendingAssignment::child(
                stable("op-orphan"),
                alias("TASK-8.9"),
                stable("op-missing"),
            )),
            Err(AliasError::UnknownParent { .. })
        ));
    }

    #[test]
    fn pre_existing_number_never_moves() {
        let mut state = AliasState::new();
        let seed = state
            .record_pre_existing(stable("op-seed"), alias("TASK-7"))
            .expect("seed");
        assert_eq!(
            state
                .record_pre_existing(stable("op-seed"), alias("TASK-7"))
                .expect("seed replay"),
            seed
        );
        assert!(matches!(
            state.record_pre_existing(stable("op-seed"), alias("TASK-70")),
            Err(AliasError::PreExistingImmutable { .. })
        ));
        assert!(matches!(
            state.assign(&PendingAssignment::new(stable("op-seed"), alias("TASK-70"))),
            Err(AliasError::PreExistingImmutable { .. })
        ));
        // A different task proposing the historical number moves instead.
        let newcomer = state
            .assign(&PendingAssignment::new(stable("op-new"), alias("TASK-7")))
            .expect("newcomer");
        assert_eq!(newcomer.final_alias(), &alias("TASK-8"));
        assert_eq!(state.final_for(&stable("op-seed")), Some(&alias("TASK-7")));
    }

    #[test]
    fn rewrite_touches_only_structured_refs_of_the_batch() {
        // Batch of clone A after B already took TASK-8: A's parent
        // moved TASK-8 -> TASK-9 and its child followed.
        let moved = AliasAssignment::new(stable("op-a"), alias("TASK-8"), alias("TASK-9"), None);
        let moved_child = AliasAssignment::new(
            stable("op-a1"),
            alias("TASK-8.1"),
            alias("TASK-9.1"),
            Some(stable("op-a")),
        );
        let map = PublicationMap::from_assignments(&[moved, moved_child]).expect("map");
        let mut refs = TaskStructuredRefs {
            dependencies: vec![alias("TASK-8"), alias("TASK-99")],
            parent_task_id: Some(alias("TASK-8")),
            subtasks: vec![alias("TASK-8.1")],
            evidence_links: vec![crate::extension::TypedLink {
                relation: crate::extension::LinkRelation::Evidence,
                target: "hrn:hodei:boards:global:acme:WorkItem/TASK-8".to_string(),
                provenance: "https://example.invalid/run/1".to_string(),
                revision: Some("sha256:abc123".to_string()),
            }],
        };
        let report = rewrite_structured_refs(&mut refs, &map);
        assert_eq!(refs.dependencies, vec![alias("TASK-9"), alias("TASK-99")]);
        assert_eq!(refs.parent_task_id, Some(alias("TASK-9")));
        assert_eq!(refs.subtasks, vec![alias("TASK-9.1")]);
        assert_eq!(
            refs.evidence_links[0].target,
            "hrn:hodei:boards:global:acme:WorkItem/TASK-9"
        );
        assert_eq!(report.rewritten(), 4);
        assert_eq!(report.unresolved(), &[alias("TASK-99")]);

        // The same provisional owned by two stables in one map is ambiguous.
        let clash_a = AliasAssignment::new(stable("op-a"), alias("TASK-8"), alias("TASK-9"), None);
        let clash_b = AliasAssignment::new(stable("op-b"), alias("TASK-8"), alias("TASK-8"), None);
        assert!(matches!(
            PublicationMap::from_assignments(&[clash_a, clash_b]),
            Err(AliasError::AmbiguousProvisional { .. })
        ));
    }
}
