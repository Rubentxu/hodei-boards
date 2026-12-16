//! Embeds the Git revision and Cargo profile into the binary.
//!
//! The revision is read at compile time with `git rev-parse`. When Git is
//! missing or the checkout has no metadata the script reports `unknown`
//! instead of inventing a revision.

use std::path::Path;
use std::process::Command;

const UNKNOWN: &str = "unknown";
const SHORT_LEN: usize = 12;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();

    let revision = git_revision(&manifest_dir);
    let profile = std::env::var("PROFILE").unwrap_or_else(|_| UNKNOWN.to_string());

    println!("cargo:rustc-env=HODEI_BUILD_REVISION={revision}");
    println!("cargo:rustc-env=HODEI_BUILD_PROFILE={profile}");
}

fn git_revision(manifest_dir: &str) -> String {
    let git_dir = match run_git(manifest_dir, &["rev-parse", "--absolute-git-dir"]) {
        Some(path) if !path.is_empty() => path,
        _ => return UNKNOWN.to_string(),
    };

    // Re-run when HEAD or the branch it points to moves, so a rebuild after a
    // commit records the new revision.
    let head = Path::new(&git_dir).join("HEAD");
    println!("cargo:rerun-if-changed={}", head.display());
    if let Ok(contents) = std::fs::read_to_string(&head) {
        if let Some(reference) = contents.trim().strip_prefix("ref:") {
            let ref_path = Path::new(&git_dir).join(reference.trim());
            println!("cargo:rerun-if-changed={}", ref_path.display());
        }
    }
    let packed = Path::new(&git_dir).join("packed-refs");
    println!("cargo:rerun-if-changed={}", packed.display());

    let full = match run_git(manifest_dir, &["rev-parse", "--verify", "HEAD"]) {
        Some(sha) => sha,
        None => return UNKNOWN.to_string(),
    };
    let full = full.trim();
    if full.len() < SHORT_LEN || !full.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return UNKNOWN.to_string();
    }
    full[..SHORT_LEN].to_ascii_lowercase()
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
