//! Pure domain model and rules for Hodei Boards.
//!
//! This crate owns work-item concepts and their invariants. It must not
//! depend on SQL, HTTP, Git, or authorization evaluators: adapters in the
//! sibling crates translate external formats into these types.

#![forbid(unsafe_code)]

pub mod compat;
pub mod work_item;

pub use work_item::{WorkItemRef, HRN_RESOURCE_TYPE, HRN_SERVICE};

/// Product name reported by the composed binary.
pub const PRODUCT_NAME: &str = "hodei-boards";

/// Returns the product name reported by the composed binary.
#[must_use]
pub const fn product_name() -> &'static str {
    PRODUCT_NAME
}
