use std::path::PathBuf;

use hodei_boards_backlog::claims::EligibilityReport;
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::EvidenceReport;

/// Caller-requested semantic budget, before clamping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SemanticBudgetRequest {
    /// Requested dependency-walk depth.
    pub max_depth: Option<u32>,
    /// Requested maximum visited task nodes.
    pub max_nodes: Option<usize>,
    /// Requested wall-clock budget in milliseconds for the walk.
    pub max_time_ms: Option<u64>,
    /// Requested criteria page size.
    pub page_size: Option<usize>,
    /// Requested criteria page offset.
    pub page_offset: Option<usize>,
}

impl SemanticBudgetRequest {
    /// Builds a request from signed surface values; negative or
    /// absent values fall back to defaults inside the builder.
    #[must_use]
    pub fn from_i64s(
        max_depth: Option<i64>,
        max_nodes: Option<i64>,
        max_time_ms: Option<i64>,
        page_size: Option<i64>,
        page_offset: Option<i64>,
    ) -> Self {
        fn non_negative(value: Option<i64>) -> Option<u64> {
            value.filter(|value| *value >= 0).map(|value| value as u64)
        }
        Self {
            max_depth: non_negative(max_depth).map(|value| value.min(u64::from(u32::MAX)) as u32),
            max_nodes: non_negative(max_nodes).map(|value| value as usize),
            max_time_ms: non_negative(max_time_ms),
            page_size: non_negative(page_size).map(|value| value as usize),
            page_offset: non_negative(page_offset).map(|value| value as usize),
        }
    }
}

/// Evidence report plus the root used to resolve its locators.
#[derive(Debug, Clone)]
pub struct EvidenceBundle {
    /// Derived evidence report from the AG-03 builder.
    pub report: EvidenceReport,
    /// Root against which artifact locators resolve now.
    pub artifact_root: PathBuf,
}

/// Composed parts for [`crate::semantic_query::build_semantic_explanation`]. Callers that
/// already hold a shared eligibility report (hosted profile) pass
/// it here; local callers use [`crate::hosted::HostedQueryService::explain_task_semantic`], which
/// composes both shared use cases itself. Errors are sanitized
/// section codes, never server paths.
pub struct SemanticParts<'a> {
    /// Focus task (already visibility-checked by the caller).
    pub task: &'a Task,
    /// Visible corpus (hosted callers pass the filtered corpus).
    pub visible_tasks: &'a [Task],
    /// Project configuration.
    pub config: &'a BacklogConfig,
    /// Observed focus revision, when readable.
    pub task_revision: Option<String>,
    /// Shared eligibility report, or a sanitized section code.
    pub eligibility: Result<EligibilityReport, String>,
    /// Evidence bundle, or a sanitized section code.
    pub evidence: Result<EvidenceBundle, String>,
    /// Eligibility section source identifier.
    pub eligibility_source: String,
    /// Evidence section source identifier.
    pub evidence_source: String,
    /// Requested budget (clamped inside the builder).
    pub budget: SemanticBudgetRequest,
}

/// Derives the backlog directory of a task from its file path
/// (`<backlog>/tasks/<file>.md`, archived variants included).
/// Returns `None` when the layout does not match.
#[must_use]
pub fn backlog_path_for_task(task: &Task) -> Option<PathBuf> {
    let file = task.file_path.as_deref()?;
    for ancestor in file.ancestors() {
        if ancestor.file_name().is_some_and(|name| name == "tasks") {
            let parent = ancestor.parent()?;
            if parent.file_name().is_some_and(|name| name == "archive") {
                return parent.parent().map(std::path::Path::to_path_buf);
            }
            return Some(parent.to_path_buf());
        }
    }
    None
}
