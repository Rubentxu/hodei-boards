//! Tenant-scoped registry of projects, task sources, repository bindings and views.
//!
//! Every resource is identified by a canonical HRN owned by `hodei-hrn`. The
//! account field of that HRN is the tenant boundary; the registry never stores
//! an account independent from the resource identity. A `BoardView` is a
//! read-only projection definition and is deliberately a different type from a
//! `BacklogSource`, so registering a view can never make it an editable
//! source.
//!
//! # Layering (HDB-195)
//!
//! - `binding` — registry identity: sources, projects,
//!   repository bindings, views, workspaces and project groups,
//!   plus the attach/detach list transitions coordinating with
//!   identity matching.
//! - `remote_match` — canonical repository identity,
//!   matching against observed remotes and the discovery
//!   preview over observed checkouts.
//! - `clone_plan` — the pure clone decision over an
//!   observed target state and the derived clone URL.
//! - `remote_authority` — the single active remote authority
//!   per source: local-copy promotion preserving project/source
//!   identity, double-writing conflicts, indeterminate-operation
//!   guards and previous-authority restoration.
//!
//! This facade keeps [`RegistryError`], re-exports every
//! public item at its original `registry::` path, and leaves
//! cross-responsibility coordination in the callers that
//! already owned it (`Project::with_repository`,
//! `Project::without_repository`, [`preview_discoveries`]).

use std::fmt;

mod binding;
mod clone_plan;
mod remote_authority;
mod remote_match;

pub use binding::{
    attach_to_bindings, detach_from_bindings, projects_in_groups, resolve_project_code_roots,
    AttachOutcome, AuthorityMode, BacklogSource, BoardView, CanonicalLocation, CheckoutBinding,
    Project, ProjectCodeResolution, ProjectGroup, RepositoryBinding, RepositorySubdirectory,
    ResolvedRepositoryRoot, SourceCapabilities, SourceId, Workspace, HRN_BACKLOG_SOURCE_TYPE,
    HRN_BOARD_VIEW_TYPE, HRN_PROJECT_GROUP_TYPE, HRN_PROJECT_TYPE, HRN_REPOSITORY_TYPE,
    HRN_WORKSPACE_TYPE, REDACTED_USERINFO, REDACTED_USERINFO_TOKEN,
};
pub use clone_plan::{clone_url, plan_clone, CloneAction, TargetState};
pub use remote_authority::{AuthorityState, RemoteAlias, Replica};
pub use remote_match::{
    binding_matches_remotes, canonical_repository_identity, preview_discoveries,
    repository_identity_matches, same_repository_identity, DiscoveryPreview, ObservedCheckout,
    PreviewClassification, PreviewEntry,
};

/// Validation errors for registry value objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// An identifier or name is empty or does not match its contract.
    InvalidIdentifier(&'static str),
    /// A canonical location is empty or contains whitespace/control characters.
    InvalidLocation,
    /// A root or subdirectory is empty, absolute, malformed or escapes
    /// the root it is resolved under.
    InvalidPath,
    /// A checkout binding names a different repository binding than the
    /// one being resolved.
    BindingMismatch,
    /// The same repository binding is claimed by more than one local
    /// checkout on one machine.
    DuplicateCheckoutBinding,
    /// The resulting HRN is not valid under the `hodei-hrn` contract.
    InvalidHrn,
    /// A project lists the same repository binding more than once.
    DuplicateRepository,
    /// A resource does not belong to the account being registered.
    AccountMismatch,
    /// The same repository identity is already registered with a
    /// different canonical URL.
    RepositoryConflict,
    /// The same repository URL is already bound under another identity.
    RepositoryUrlConflict,
    /// No binding with the requested identity is registered.
    RepositoryNotFound,
    /// A project group lists the same project more than once.
    DuplicateGroupMember,
    /// A project does not belong to the workspace of the group.
    WorkspaceMismatch,
    /// No membership with the requested identity is registered in the group.
    GroupMemberNotFound,
    /// A local-copy promotion was requested without confirmation.
    UnconfirmedPromotion,
    /// Another remote authority is already active for the source.
    AuthorityConflict,
    /// The source has operations with an indeterminate outcome.
    IndeterminateOperations,
    /// No previous remote authority was kept for restoration.
    NoPreviousAuthority,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier(field) => write!(f, "invalid {field}"),
            Self::InvalidLocation => f.write_str("invalid canonical location"),
            Self::InvalidPath => f.write_str("invalid path or path escapes its root"),
            Self::BindingMismatch => {
                f.write_str("checkout binding targets another repository binding")
            }
            Self::DuplicateCheckoutBinding => {
                f.write_str("duplicate checkout binding for one repository")
            }
            Self::InvalidHrn => f.write_str("invalid HRN"),
            Self::DuplicateRepository => f.write_str("duplicate repository binding"),
            Self::AccountMismatch => f.write_str("resource belongs to another account"),
            Self::RepositoryConflict => {
                f.write_str("repository identity already registered with another URL")
            }
            Self::RepositoryUrlConflict => {
                f.write_str("repository URL already bound under another identity")
            }
            Self::RepositoryNotFound => f.write_str("repository binding not found"),
            Self::DuplicateGroupMember => f.write_str("duplicate project group member"),
            Self::WorkspaceMismatch => f.write_str("project belongs to another workspace"),
            Self::GroupMemberNotFound => f.write_str("project not found in group"),
            Self::UnconfirmedPromotion => f.write_str("promotion requires explicit confirmation"),
            Self::AuthorityConflict => {
                f.write_str("another remote authority is already active for this source")
            }
            Self::IndeterminateOperations => {
                f.write_str("the source has operations with an indeterminate outcome")
            }
            Self::NoPreviousAuthority => f.write_str("no previous remote authority to restore"),
        }
    }
}

impl std::error::Error for RegistryError {}

#[cfg(test)]
mod tests;
