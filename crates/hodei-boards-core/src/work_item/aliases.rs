use std::fmt;
use std::str::FromStr;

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
