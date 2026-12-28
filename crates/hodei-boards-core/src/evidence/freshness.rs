//! Revision freshness exposure and demand (HDB-53): descriptive
//! comparison of recorded provenance against current revisions,
//! plus the optional requirement that gates accreditation.

use serde::{Deserialize, Serialize};

use super::revisions::EvidenceRecord;

/// Descriptive freshness of one support record's recorded
/// provenance against the revisions observed now (HDB-53).
///
/// This is exposure, not derivation: it never changes the derived
/// state by itself. `unknown` means some compared revision is not
/// known (the record declared no provenance for that dimension, or
/// no current revision was supplied), so no currency is claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SupportFreshness {
    /// Both compared dimensions are known and match the current
    /// task and code revisions.
    Current,
    /// At least one compared dimension cannot be compared.
    #[default]
    Unknown,
    /// The recorded task revision differs from the current one:
    /// the task file changed since recording (body edit,
    /// renumbering or any other byte change), while the criterion
    /// identity itself may still be present (HDB-31).
    StaleTaskRevision,
    /// The recorded code revision differs from the current one.
    StaleCodeRevision,
    /// Both dimensions differ from the current revisions.
    StaleRevision,
}

impl SupportFreshness {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Unknown => "unknown",
            Self::StaleTaskRevision => "stale-task-revision",
            Self::StaleCodeRevision => "stale-code-revision",
            Self::StaleRevision => "stale-revision",
        }
    }

    /// Whether freshness is affirmatively current (both dimensions
    /// known and matching). `unknown` is never current.
    #[must_use]
    pub const fn is_current(self) -> bool {
        matches!(self, Self::Current)
    }
}

fn dimension_stale(recorded: &Option<String>, current: Option<&str>) -> Option<bool> {
    match (recorded.as_deref(), current) {
        (Some(recorded), Some(current)) => Some(recorded != current),
        _ => None,
    }
}

/// Compares a record's recorded provenance with the revisions
/// observed now. Either current revision may be `None` (not
/// observed by this caller), which yields `unknown` for that
/// dimension rather than a presumed match.
#[must_use]
pub fn support_freshness(
    record: &EvidenceRecord,
    current_task_revision: Option<&str>,
    current_code_revision: Option<&str>,
) -> SupportFreshness {
    let task = dimension_stale(&record.task_revision, current_task_revision);
    let code = dimension_stale(&record.code_revision, current_code_revision);
    match (task, code) {
        (Some(true), Some(true)) => SupportFreshness::StaleRevision,
        (Some(true), _) => SupportFreshness::StaleTaskRevision,
        (_, Some(true)) => SupportFreshness::StaleCodeRevision,
        (Some(false), Some(false)) => SupportFreshness::Current,
        _ => SupportFreshness::Unknown,
    }
}

/// Optional freshness demanded by the caller of the derivation
/// (HDB-53). Each `Some` dimension demands that the support's
/// recorded provenance equal that current revision to accredit;
/// a `None` dimension is unconstrained. Demanding a dimension the
/// record never declared provenance for cannot be satisfied:
/// unknown provenance never accredits as current (fail closed).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreshnessRequirement {
    /// Demanded current task-file revision, when body freshness
    /// is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Demanded current code revision, when code freshness is
    /// required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_revision: Option<String>,
}

impl FreshnessRequirement {
    /// Demands nothing: every support satisfies it vacuously.
    /// Equivalent to passing no requirement at all.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            task_revision: None,
            code_revision: None,
        }
    }

    /// Whether any dimension is demanded.
    #[must_use]
    pub const fn requires_any(&self) -> bool {
        self.task_revision.is_some() || self.code_revision.is_some()
    }

    /// Whether `record` provenance satisfies every demanded
    /// dimension. A demanded dimension with absent recorded
    /// provenance is not satisfied.
    #[must_use]
    pub fn is_satisfied_by(&self, record: &EvidenceRecord) -> bool {
        let task_ok = self
            .task_revision
            .as_deref()
            .is_none_or(|demanded| record.task_revision.as_deref() == Some(demanded));
        let code_ok = self
            .code_revision
            .as_deref()
            .is_none_or(|demanded| record.code_revision.as_deref() == Some(demanded));
        task_ok && code_ok
    }
}
