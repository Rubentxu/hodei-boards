//! Multi-project portfolio rules (HDB-41 / UX-03): one global
//! key per task, blockers and unlockable results across authorized
//! sources, and per-source coverage with the served revision.
//!
//! This module is a pure overlay over services that already exist:
//! tasks arrive already authorized per source (the caller applies
//! the shell/hosted scope, exactly like planning does), dependency
//! readiness follows the same direct-dependency semantics as the
//! backlog readiness index, portable identities come from EXT-01
//! (`TaskIdentity` / deep links / global HRN ids), and coverage
//! states mirror the HST-04 federation contract. Nothing here
//! creates a second authority, a graph database, a global
//! scheduler or an editable copy: the view is a read projection
//! and edits are routed back to the owning source by the adapter.
//!
//! A bare task id is never an identity in a portfolio: the key is
//! always account/source/project/task/incarnation, so two sources
//! reusing the same visible id keep distinct tasks everywhere.
//!
//! The multi-worker assignment simulation (HDB-93 / DIST-PLAN2)
//! is a pure what-if over a built view: it compares assignments
//! for several workers using the view's dependency graph and the
//! caller's predicted (planned) or observed (from real events)
//! per-task files. It never assigns a task whose dependencies are
//! not satisfied inside the assignment, explains every tie-break,
//! declares duration uncertainty instead of inventing durations,
//! and acquires no reservation: effective delegation revalidates
//! its claim through the claim contract, and a file-collision
//! warning is advisory only — it neither grants nor denies
//! authority by itself.
//!
//! # Layering (HDB-156)
//!
//! - [`scope`] — global identity, portable references and
//!   already-authorized source inputs.
//! - [`blockers`] — direct dependency resolution and the
//!   transitive blocker closure over the authorized slice.
//! - [`aggregation`] — the read view: listed entries,
//!   coverage, unlockable results and portable-link opening.
//! - [`assignment`] — the pure multi-worker assignment
//!   simulation over a built view.
//!
//! This facade keeps the schema constants and re-exports
//! every public item at its original `portfolio::` path;
//! the submodules are private and coordination stays with
//! the aggregation and simulation entry points.

mod aggregation;
mod assignment;
mod blockers;
mod scope;

pub use aggregation::{
    build_portfolio_view, open_portable_link, PortfolioEntry, PortfolioSourceCoverage,
    PortfolioUnlock, PortfolioView, ENTRY_BLOCKED, ENTRY_BLOCKED_UNKNOWN, ENTRY_COMPLETED,
    ENTRY_OPEN, ENTRY_UNKNOWN,
};
pub use assignment::{
    simulate_portfolio_assignment, AssignmentSimulationError, CollisionTask, FileCollisionWarning,
    PortfolioAssignmentSimulation, SimulatedAssignment, TaskFileHint, UnassignedTask,
    WorkerAssignment, ABSENT_DURATION_DATA, ASSIGNMENT_SIMULATION_SCHEMA_VERSION,
    DURATION_STATUS_KNOWN, DURATION_STATUS_UNKNOWN, FILE_ORIGIN_OBSERVED, FILE_ORIGIN_PREDICTED,
    UNASSIGNED_BLOCKED, UNASSIGNED_COMPLETED, UNASSIGNED_UNKNOWN,
};
pub use blockers::{
    PortfolioDependencyRef, DEP_NOT_IN_SLICE, DEP_RESOLVED_COMPLETED, DEP_RESOLVED_NOT_COMPLETED,
    DEP_UNKNOWN_SOURCE,
};
pub use scope::{
    GlobalReference, PortfolioError, PortfolioKey, PortfolioRevisionRef, PortfolioSourceInput,
    PortfolioSourceState, PortfolioTaskInput,
};

#[cfg(test)]
mod tests;

/// DTO schema version emitted by the portfolio rules.
pub const PORTFOLIO_SCHEMA_VERSION: u32 = 1;

/// Default maximum age of a source observation before the source
/// is declared stale (declared, never served as fresh).
pub const DEFAULT_MAX_SOURCE_AGE_SECS: u64 = 300;
