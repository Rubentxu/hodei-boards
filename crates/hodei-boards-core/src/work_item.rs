//! Work-item identity expressed with the Hodei Resource Name contract.
//!
//! `hodei-hrn` is a pure parsing and canonicalization contract: it performs
//! no IO and knows nothing about Cedar. Keeping it in the core crate gives the
//! domain one canonical resource identity without exposing storage or
//! authorization concerns.
//!
//! # Layering (HDB-199)
//!
//! - [`identity`] — the HRN service/resource constants and
//!   [`WorkItemRef`], the canonical HRN identity of a work item.
//! - [`aliases`] — stable identity composition, the human alias
//!   shape, and the pure alias-allocation state (`AliasState`)
//!   that assigns final aliases to pending tasks.
//! - [`references`] — the per-batch provisional-to-final map and
//!   the structured-reference rewrite against that map.
//!
//! This facade re-exports every public item at its original
//! `work_item::` path. Assignment (`aliases`) and rewriting
//! (`references`) stay separate: `references` depends on the alias
//! and identity surfaces, never the other way around, and the
//! caller coordinates assigning first and rewriting second.

mod aliases;
mod identity;
mod references;

pub use aliases::{
    AliasAssignment, AliasError, AliasState, HumanAlias, PendingAssignment, StableWorkItemId,
    MAX_OPERATION_KEY_LEN,
};
pub use identity::{WorkItemRef, HRN_RESOURCE_TYPE, HRN_SERVICE};
pub use references::{rewrite_structured_refs, PublicationMap, RewriteReport, TaskStructuredRefs};

#[cfg(test)]
mod tests;
