//! Rehearsal comparison (HDB-191): the plan against the
//! bytes actually present in a destination. Extracted
//! verbatim from `rehearsal`; the destination inventory it
//! reads lives in [`super::inventory`].

use std::collections::BTreeSet;
use std::path::Path;

use super::inventory::{collect_destination_files, file_fingerprint, join_relative};
use super::{invalid, RehearsalError, RehearsalPlan, REHEARSAL_MARKER_FILE};

/// Per-element comparison outcome against a rehearsal destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComparisonStatus {
    /// Destination bytes hash to the planned fingerprint.
    Matched,
    /// No file exists at the planned path.
    Missing,
    /// A file exists but its bytes differ from the plan.
    Mismatch {
        /// Fingerprint pinned by the plan.
        expected: String,
        /// Fingerprint observed in the destination.
        actual: String,
    },
}

impl ComparisonStatus {
    /// Stable machine-readable name of this status.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Missing => "missing",
            Self::Mismatch { .. } => "mismatch",
        }
    }
}

/// Comparison of one planned element against the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonEntry {
    /// Plan-relative element path.
    pub path: String,
    /// Observed outcome.
    pub status: ComparisonStatus,
}

/// Full comparison of a plan against a rehearsal destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RehearsalComparison {
    /// Rehearsal identity compared.
    pub rehearsal_id: String,
    /// Per-element outcomes in plan order.
    pub entries: Vec<ComparisonEntry>,
    /// Files present in the destination that the plan does not
    /// name (the rehearsal marker itself excluded), sorted.
    pub extras: Vec<String>,
}

impl RehearsalComparison {
    /// Whether the destination matches the plan exactly: every
    /// element matched and nothing extra is present.
    #[must_use]
    pub fn matches_plan(&self) -> bool {
        self.extras.is_empty()
            && self
                .entries
                .iter()
                .all(|entry| entry.status == ComparisonStatus::Matched)
    }

    /// Deterministic plain-text form of this comparison.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Rehearsal {} comparison: {} ({} extras)\n",
            self.rehearsal_id,
            if self.matches_plan() {
                "matches plan"
            } else {
                "differs from plan"
            },
            self.extras.len()
        );
        for entry in &self.entries {
            match &entry.status {
                ComparisonStatus::Matched => {
                    text.push_str(&format!("  {} matched\n", entry.path));
                }
                ComparisonStatus::Missing => {
                    text.push_str(&format!("  {} missing\n", entry.path));
                }
                ComparisonStatus::Mismatch { expected, actual } => {
                    text.push_str(&format!(
                        "  {} mismatch expected={} actual={}\n",
                        entry.path, expected, actual
                    ));
                }
            }
        }
        for extra in &self.extras {
            text.push_str(&format!("  {extra} extra\n"));
        }
        text
    }
}

/// Compares `plan` against the bytes actually present in
/// `destination_root`, element by element, and names every extra
/// file the plan does not account for. IDs, states and relations
/// ride inside the element bytes, so fingerprint equality per
/// element is the comparison; semantic readers (task, decision and
/// document loaders) can then be run over the destination and must
/// observe the same records as over the source.
///
/// # Errors
///
/// Returns a typed [`RehearsalError`] for invalid plans, a missing
/// destination directory, or filesystem failures while walking.
pub fn compare_rehearsal(
    plan: &RehearsalPlan,
    destination_root: &Path,
) -> Result<RehearsalComparison, RehearsalError> {
    plan.validate()?;
    if !destination_root.is_dir() {
        return Err(invalid("destination root must be an existing directory"));
    }
    let mut entries = Vec::with_capacity(plan.elements.len());
    let planned: BTreeSet<&str> = plan.elements.iter().map(|e| e.path.as_str()).collect();
    for element in &plan.elements {
        let path = join_relative(destination_root, &element.path);
        let status = match file_fingerprint(&path)? {
            None => ComparisonStatus::Missing,
            Some(actual) if actual == element.fingerprint => ComparisonStatus::Matched,
            Some(actual) => ComparisonStatus::Mismatch {
                expected: element.fingerprint.clone(),
                actual,
            },
        };
        entries.push(ComparisonEntry {
            path: element.path.clone(),
            status,
        });
    }
    let present = collect_destination_files(destination_root)?;
    let extras: Vec<String> = present
        .iter()
        .filter(|path| path.as_str() != REHEARSAL_MARKER_FILE && !planned.contains(path.as_str()))
        .cloned()
        .collect();
    Ok(RehearsalComparison {
        rehearsal_id: plan.rehearsal_id.clone(),
        entries,
        extras,
    })
}
