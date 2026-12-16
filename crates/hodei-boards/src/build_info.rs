//! Build identity embedded at compile time.
//!
//! The revision comes from `build.rs` running `git rev-parse` and
//! `git status --porcelain` against the checkout: uncommitted changes add a
//! `-dirty` suffix, and the value falls back to [`UNKNOWN_REVISION`] when the
//! source tree has no usable Git metadata (for example, a source archive).
//! The profile is the Cargo profile that produced the binary.

/// Revision value reported when Git metadata is unavailable at build time.
pub const UNKNOWN_REVISION: &str = "unknown";

/// Cargo profile that produced this build (for example `debug` or `release`).
pub const BUILD_PROFILE: &str = env!("HODEI_BUILD_PROFILE");

/// Short Git revision of the checkout that produced this build, with a
/// `-dirty` suffix when the worktree had uncommitted changes, or `unknown`.
pub const GIT_REVISION: &str = env!("HODEI_BUILD_REVISION");

/// Product version from the workspace manifest.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Product name from the core crate.
pub const PRODUCT_NAME: &str = hodei_boards_core::PRODUCT_NAME;

/// Single-line build identity: `<name> <version> (revision <rev>, profile <profile>)`.
#[must_use]
pub fn version_line() -> String {
    format!(
        "{} {} (revision {}, profile {})",
        PRODUCT_NAME, VERSION, GIT_REVISION, BUILD_PROFILE
    )
}

/// CLI usage text with the build identity as its first line.
#[must_use]
pub fn usage() -> String {
    format!(
        "{}\n\nhodei-boards — Hodei Boards (bootstrap)\n\nUsage: hodei-boards [OPTIONS]\n\nOptions:\n  -h, --help     Print this help and exit\n  -V, --version  Print version and build identity and exit\n",
        version_line()
    )
}
