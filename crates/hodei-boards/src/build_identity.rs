//! Build identity resolution shared between `build.rs` and the library.
//!
//! The logic stays here, free of Cargo or process globals, so unit tests can
//! pin the formatting rules and the no-Git fallback without rebuilding the
//! whole workspace.

/// Value reported when Git metadata is unavailable at build time.
pub const UNKNOWN: &str = "unknown";

/// Number of hexadecimal characters kept from the commit hash.
pub const SHORT_LEN: usize = 12;

/// Suffix appended when the worktree has uncommitted changes.
pub const DIRTY_SUFFIX: &str = "-dirty";

/// Normalizes a full commit hash to its short lowercase form.
fn short_sha(full_sha: &str) -> Option<String> {
    let sha = full_sha.trim();
    if sha.len() < SHORT_LEN || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(sha[..SHORT_LEN].to_ascii_lowercase())
}

/// Formats the revision as `<sha12>`, `<sha12>-dirty` or `unknown`.
///
/// An unusable HEAD hash yields `unknown` even when the worktree is dirty,
/// because there is no revision to qualify.
pub fn format_revision(full_sha: Option<&str>, dirty: bool) -> String {
    let Some(sha) = full_sha.and_then(short_sha) else {
        return UNKNOWN.to_string();
    };
    if dirty {
        format!("{sha}{DIRTY_SUFFIX}")
    } else {
        sha
    }
}

/// Interprets `git status --porcelain` output.
///
/// A failed probe (`None`) is treated as dirty so an unreadable status never
/// claims a clean worktree.
pub fn is_dirty(porcelain: Option<&str>) -> bool {
    match porcelain {
        Some(output) => !output.trim().is_empty(),
        None => true,
    }
}

/// Detects the revision through a Git command seam.
///
/// `run_git` receives the arguments after `git -C <manifest_dir>` and
/// returns trimmed stdout only on success. Without a usable HEAD the result
/// is `unknown` and the status probe is not attempted.
pub fn detect_revision<G>(mut run_git: G) -> String
where
    G: FnMut(&[&str]) -> Option<String>,
{
    let head = run_git(&["rev-parse", "--verify", "HEAD"]);
    if format_revision(head.as_deref(), false) == UNKNOWN {
        return UNKNOWN.to_string();
    }
    let porcelain = run_git(&["status", "--porcelain"]);
    format_revision(head.as_deref(), is_dirty(porcelain.as_deref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn format_revision_keeps_twelve_lowercase_hex_chars() {
        assert_eq!(format_revision(Some(SHA), false), "0123456789ab");
        assert_eq!(
            format_revision(Some("0123456789ABCDEF"), false),
            "0123456789ab"
        );
    }

    #[test]
    fn format_revision_marks_dirty_worktree() {
        assert_eq!(format_revision(Some(SHA), true), "0123456789ab-dirty");
    }

    #[test]
    fn format_revision_falls_back_to_unknown_for_unusable_head() {
        assert_eq!(format_revision(None, true), UNKNOWN);
        assert_eq!(format_revision(Some(""), true), UNKNOWN);
        assert_eq!(format_revision(Some("not-hex"), true), UNKNOWN);
        assert_eq!(format_revision(Some("abc123"), true), UNKNOWN);
    }

    #[test]
    fn is_dirty_reads_porcelain_output() {
        assert!(!is_dirty(Some("")));
        assert!(!is_dirty(Some(" \n")));
        assert!(is_dirty(Some(" M crates/hodei-boards/build.rs\n")));
        assert!(is_dirty(Some("?? compat/evidence/new.json\n")));
    }

    #[test]
    fn failed_status_probe_is_reported_as_dirty() {
        assert!(is_dirty(None));
    }

    #[test]
    fn detect_revision_without_git_command_is_unknown() {
        let mut calls = Vec::new();
        let revision = detect_revision(|args| {
            calls.push(args.join(" "));
            None
        });
        assert_eq!(revision, UNKNOWN);
        assert_eq!(calls, vec!["rev-parse --verify HEAD"]);
    }

    #[test]
    fn detect_revision_reports_clean_and_dirty_heads() {
        let clean = detect_revision(|args| match args[0] {
            "rev-parse" => Some(SHA.to_string()),
            "status" => Some(String::new()),
            _ => None,
        });
        assert_eq!(clean, "0123456789ab");

        let dirty = detect_revision(|args| match args[0] {
            "rev-parse" => Some(SHA.to_string()),
            "status" => Some(" M crates/hodei-boards/build.rs\n".to_string()),
            _ => None,
        });
        assert_eq!(dirty, "0123456789ab-dirty");
    }

    #[test]
    fn detect_revision_without_git_repository_is_unknown() {
        let dir = std::env::temp_dir().join(format!("hodei-boards-no-git-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temporary directory without git metadata");
        let revision = detect_revision(|args| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .ok()?;
            if !output.status.success() {
                return None;
            }
            String::from_utf8(output.stdout)
                .ok()
                .map(|stdout| stdout.trim().to_string())
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(revision, UNKNOWN);
    }
}
