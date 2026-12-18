//! Pure domain model and rules for Hodei Boards.
//!
//! This crate owns work-item concepts and their invariants. It must not
//! depend on SQL, HTTP, Git, or authorization evaluators: adapters in the
//! sibling crates translate external formats into these types.

#![forbid(unsafe_code)]

pub mod claims;
pub mod compat;
pub mod extension;
pub mod registry;
pub mod work_item;

pub use claims::{
    check_confirmation, decide_claim, decide_release, decide_renew, is_claim_provider,
    is_principal_kind, provider_supports_verified_delegation, verify_delegation, with_unresolved,
    ClaimError, ClaimRecord, ClaimRequest, ClaimToken, DelegationGrant, VerifiedPrincipal,
    PRINCIPAL_LOCAL, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_COMPATIBLE_FILE,
    PROVIDER_HOSTED_SQL,
};
pub use extension::{
    ExtensionDocument, ExtensionError, ImportExportReport, LinkRelation, PlanningFields,
    TaskIdentity, TypedLink, BASELINE_FORMAT, EXTENSION_KEY, EXTENSION_NAMESPACE,
    EXTENSION_VERSION,
};
pub use registry::{
    AuthorityMode, BacklogSource, BoardView, CanonicalLocation, Project, RegistryError,
    RepositoryBinding, SourceCapabilities, SourceId, HRN_BACKLOG_SOURCE_TYPE, HRN_BOARD_VIEW_TYPE,
    HRN_PROJECT_TYPE, HRN_REPOSITORY_TYPE,
};
pub use work_item::{WorkItemRef, HRN_RESOURCE_TYPE, HRN_SERVICE};

/// Product name reported by the composed binary.
pub const PRODUCT_NAME: &str = "hodei-boards";

/// Returns the product name reported by the composed binary.
#[must_use]
pub const fn product_name() -> &'static str {
    PRODUCT_NAME
}
