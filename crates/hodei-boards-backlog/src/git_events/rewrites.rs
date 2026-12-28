//! Rewrite traceability (HDB-82/DIST-GIT4): conservation of captured
//! old-to-new pairs and the post-pass diagnostic over superseded or
//! unexplained commits. No equivalence is ever invented here.

use std::path::{Path, PathBuf};

use hodei_boards_core::{rewrite_terminal, RewritePair};

use super::capture::{commit_is_ancestor, commit_lookup_root, commit_resolves, current_head_at};
use super::{GitLink, GitLinkKind};

/// Every captured rewrite pair of a link set (HDB-82),
/// deduplicated and in origin/destination order.
#[must_use]
pub fn rewrite_pairs_from_links(links: &[GitLink]) -> Vec<RewritePair> {
    let mut pairs: Vec<RewritePair> = Vec::new();
    for link in links {
        for pair in &link.rewrites {
            if !pairs.contains(pair) {
                pairs.push(pair.clone());
            }
        }
    }
    pairs.sort_by(|left, right| {
        left.old_commit
            .cmp(&right.old_commit)
            .then_with(|| left.new_commit.cmp(&right.new_commit))
    });
    pairs
}

fn push_diagnostic(link: &mut GitLink, diagnostic: String) {
    if !link.diagnostics.contains(&diagnostic) {
        link.diagnostics.push(diagnostic);
    }
}

/// Post-pass traceability over one link (HDB-82).
///
/// A commit a captured rewrite chain supersedes gains a
/// diagnostic naming its terminal commit (the reference itself is
/// preserved verbatim). A registered commit that neither resolves
/// nor stays reachable from HEAD at its captured checkout — and
/// that no captured rewrite explains — is divergence: flagged
/// pending with a diagnostic, preserved untouched, and never
/// mapped to any other commit. Checkout links carry only a
/// contextual HEAD, so branch drift already covers them.
pub(super) fn apply_rewrite_trace(link: &mut GitLink, pairs: &[RewritePair], fallback_root: &Path) {
    if link.kind == GitLinkKind::Checkout {
        return;
    }
    let Some(commit) = link.commit.clone() else {
        return;
    };
    if let Some(terminal) = rewrite_terminal(&commit, pairs).filter(|terminal| terminal != &commit)
    {
        push_diagnostic(
            link,
            format!(
                "commit {commit} superseded by captured rewrite to {terminal}; evidence bound to this revision needs revalidation"
            ),
        );
        return;
    }
    let resolve_root = commit_lookup_root(&link.checkout, fallback_root);
    if !commit_resolves(&resolve_root, &commit) {
        push_diagnostic(
            link,
            format!(
                "registered commit {commit} no longer resolves in this clone and no captured rewrite explains it; the reference is preserved and no equivalence is invented"
            ),
        );
        link.pending = true;
        return;
    }
    let captured_root = (!link.checkout.worktree_root.is_empty()
        && Path::new(&link.checkout.worktree_root).exists())
    .then(|| PathBuf::from(&link.checkout.worktree_root));
    if let Some(captured_root) = captured_root {
        if let Some(head) = current_head_at(&captured_root) {
            if head != commit && !commit_is_ancestor(&captured_root, &commit, &head) {
                push_diagnostic(
                    link,
                    format!(
                        "registered commit {commit} is not reachable from current HEAD {head} at the captured checkout and no captured rewrite explains it; the reference is preserved and no equivalence is invented"
                    ),
                );
                link.pending = true;
            }
        }
    }
}
