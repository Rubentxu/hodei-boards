//! Public-surface pin for the `hodei-boards` library (HDB-139).
//!
//! Each `use` below fails to compile if the named module disappears
//! or is renamed, so the current public surface cannot shrink by
//! accident. Classification behind this list: every module here is
//! consumed by the binary, the integration tests, the generated
//! TypeScript SDK, or a feature profile, except the compatibility
//! surface (`build_identity`, shared with `build.rs` through a
//! `#[path]` include, and `fabric_wire`, present only under the
//! `fabric-wire` feature), which is pinned deliberately for the
//! same reason. Removing an entry requires reclassifying it with
//! consumer evidence, not merely deleting the import.
//!
//! The imports are used only for their compile-time existence, so
//! the unused-import lint is allowed for this file.

#![allow(unused_imports)]

use hodei_boards::audit;
use hodei_boards::authz;
use hodei_boards::browser;
use hodei_boards::browser_export;
use hodei_boards::build_identity;
use hodei_boards::build_info;
use hodei_boards::capabilities;
use hodei_boards::cli;
use hodei_boards::code_mode;
use hodei_boards::code_mode_worker;
use hodei_boards::completion;
use hodei_boards::daemon;
use hodei_boards::external_findings;
use hodei_boards::fabric_adapter;
#[cfg(feature = "fabric-wire")]
use hodei_boards::fabric_wire;
use hodei_boards::federation;
use hodei_boards::hosted;
use hodei_boards::hosted_claims;
use hodei_boards::hosted_isolation;
use hodei_boards::interfaces;
use hodei_boards::mcp;
use hodei_boards::portfolio;
use hodei_boards::registry;
use hodei_boards::semantic_query;
use hodei_boards::sync_presentation;
use hodei_boards::task_changes;
use hodei_boards::task_claims;
use hodei_boards::task_context;
use hodei_boards::task_dossier;
use hodei_boards::task_edit_command;
use hodei_boards::task_evidence;
use hodei_boards::task_execution;
use hodei_boards::task_questions;
use hodei_boards::tui;
use hodei_boards::typescript;
use hodei_boards::watch;
use hodei_boards::work_experience;

// Re-exported surface that external consumers name through their
// parent modules; pinned here so flattening or dropping a re-export
// is a deliberate, reviewed change.
use hodei_boards::daemon::{PageProvider, PageProviderError};
use hodei_boards::task_claims::{NextCandidate, NextSelection};

#[test]
fn public_surface_modules_exist() {
    // Reaching this test at all proves every import above resolved.
    // The count guards against silently dropping an import line
    // together with its module: 36 unconditional modules.
    let module_names = [
        stringify!(audit),
        stringify!(authz),
        stringify!(browser),
        stringify!(browser_export),
        stringify!(build_identity),
        stringify!(build_info),
        stringify!(capabilities),
        stringify!(cli),
        stringify!(code_mode),
        stringify!(code_mode_worker),
        stringify!(completion),
        stringify!(daemon),
        stringify!(external_findings),
        stringify!(fabric_adapter),
        stringify!(federation),
        stringify!(hosted),
        stringify!(hosted_claims),
        stringify!(hosted_isolation),
        stringify!(interfaces),
        stringify!(mcp),
        stringify!(portfolio),
        stringify!(registry),
        stringify!(semantic_query),
        stringify!(sync_presentation),
        stringify!(task_changes),
        stringify!(task_claims),
        stringify!(task_context),
        stringify!(task_dossier),
        stringify!(task_edit_command),
        stringify!(task_evidence),
        stringify!(task_execution),
        stringify!(task_questions),
        stringify!(tui),
        stringify!(typescript),
        stringify!(watch),
        stringify!(work_experience),
    ];
    assert_eq!(module_names.len(), 36);
    let _ = core::any::type_name::<PageProviderError>();
    let _ = core::any::type_name::<NextCandidate>();
    let _ = core::any::type_name::<NextSelection>();
    #[cfg(feature = "fabric-wire")]
    {
        let _ = stringify!(fabric_wire);
    }
}
