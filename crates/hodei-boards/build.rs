//! Embeds the Git revision, dirty state and Cargo profile into the binary.
//!
//! The revision is read at compile time with `git rev-parse`, and
//! `git status --porcelain` adds the `-dirty` suffix when the worktree has
//! uncommitted changes. When Git is missing or the checkout has no metadata
//! the script reports `unknown` instead of inventing a revision.

#[path = "src/build_identity.rs"]
mod build_identity;

use std::path::Path;
use std::process::Command;

use build_identity::{detect_revision, UNKNOWN};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/build_identity.rs");
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();

    announce_git_rerun_paths(&manifest_dir);
    let revision = detect_revision(|args| run_git(&manifest_dir, args));
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| UNKNOWN.to_string());

    println!("cargo:rustc-env=HODEI_BUILD_REVISION={revision}");
    println!("cargo:rustc-env=HODEI_BUILD_PROFILE={profile}");
    compile_fabric_proto(&manifest_dir);
}

/// Generates the Fabric control client from the vendored pinned
/// proto (`proto/fabric_control.proto`, byte-identical to revision
/// `7f9da6bf505add115a3eb386b913135f66fbea59` of the Fabric repo,
/// sha256
/// `812949e01e66c2c3b444bc386b926eb74a8bd3aa5e41eda7d531055c6f587b56`)
/// when the `fabric-wire` feature is on. Default builds never run
/// protoc and never touch the network. Publishing a build that uses
/// this feature is gated on a recorded holder decision
/// (`legal/fabric-concession.md`, checked by
/// `scripts/fabric_gate.py check-connector`); the base package lot
/// excludes `proto/` (Cargo `exclude` in Cargo.toml, HDB-276 AC1).
fn compile_fabric_proto(manifest_dir: &str) {
    if std::env::var_os("CARGO_FEATURE_FABRIC_WIRE").is_none() {
        return;
    }
    let proto_dir = Path::new(manifest_dir).join("proto");
    let proto_file = proto_dir.join("fabric_control.proto");
    println!("cargo:rerun-if-changed={}", proto_file.display());
    tonic_build::configure()
        .build_server(false)
        .compile_protos(&[proto_file.as_path()], &[proto_dir.as_path()])
        .expect("fabric_control.proto must compile under tonic-build");
}

fn announce_git_rerun_paths(manifest_dir: &str) {
    let git_dir = match run_git(manifest_dir, &["rev-parse", "--absolute-git-dir"]) {
        Some(path) if !path.is_empty() => path,
        _ => return,
    };
    let git_dir = Path::new(&git_dir);
    // In a linked worktree the branch refs and packed-refs live in the
    // common git dir, not the per-worktree git dir. Watching the
    // per-worktree paths would name files that do not exist, and cargo
    // treats a rerun-if-changed on a missing path as always dirty, so
    // the crate would recompile on every build (HDB-126). Resolve the
    // common dir explicitly and fall back to the git dir when the
    // query fails (a plain clone has git_dir == common_dir anyway).
    let common_dir = run_git(
        manifest_dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .filter(|path| !path.is_empty())
    .map(|path| Path::new(&path).to_path_buf())
    .unwrap_or_else(|| git_dir.to_path_buf());

    // Re-run when HEAD, the branch it points to, or the index changes, so a
    // rebuild after a commit or status change records the current state.
    // HEAD and the index are per-worktree; refs and packed-refs are common.
    let head = git_dir.join("HEAD");
    println!("cargo:rerun-if-changed={}", head.display());
    if let Ok(contents) = std::fs::read_to_string(&head) {
        if let Some(reference) = contents.trim().strip_prefix("ref:") {
            let ref_path = common_dir.join(reference.trim());
            println!("cargo:rerun-if-changed={}", ref_path.display());
        }
    }
    println!(
        "cargo:rerun-if-changed={}",
        common_dir.join("packed-refs").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        git_dir.join("index").display()
    );
    if let Some(root) = run_git(manifest_dir, &["rev-parse", "--show-toplevel"]) {
        if !root.is_empty() {
            println!("cargo:rerun-if-changed={root}");
        }
    }
}

fn run_git(manifest_dir: &str, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(manifest_dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|stdout| stdout.trim().to_string())
}
