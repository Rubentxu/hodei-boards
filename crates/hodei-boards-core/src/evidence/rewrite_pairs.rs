//! Captured commit rewrites (HDB-82): post-rewrite pair parsing,
//! terminal resolution and the descriptive supersession status.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::revisions::EvidenceRecord;

/// One captured commit rewrite: the commit Git replaced (`old`) and
/// the commit it stands for now (`new`) (HDB-82).
///
/// Pairs come from `post-rewrite` stdin lines
/// (`<old> <new>`, one per rewritten commit). A squash reports
/// several origins against the same destination; both sides of
/// every pair are conserved verbatim, never merged away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RewritePair {
    /// Commit replaced by the rewrite.
    pub old_commit: String,
    /// Commit the old commit was rewritten to.
    pub new_commit: String,
}

/// Result of parsing `post-rewrite` stdin (HDB-82).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewritePairsParse {
    /// Parsed origin/destination pairs, deduplicated, in line order.
    pub pairs: Vec<RewritePair>,
    /// Recoverable diagnostics for skipped malformed segments.
    pub diagnostics: Vec<String>,
}

/// Parses `post-rewrite` stdin into origin/destination pairs
/// (HDB-82).
///
/// Accepts the real hook stdin form (one `<old> <new>` line per
/// rewritten commit, with optional trailing fields Git may append)
/// and the flattened form the managed hook script writes into the
/// event log (lines joined with `;`). Malformed segments are
/// skipped with a diagnostic; nothing is invented for them.
#[must_use]
pub fn parse_post_rewrite_pairs(stdin: &str) -> RewritePairsParse {
    let mut parsed = RewritePairsParse::default();
    for segment in stdin.split(['\n', ';']) {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let fields: Vec<&str> = segment.split_whitespace().collect();
        if fields.len() < 2 {
            parsed.diagnostics.push(format!(
                "skipping malformed post-rewrite segment {segment:?}: expected at least 2 fields, found {}",
                fields.len()
            ));
            continue;
        }
        let pair = RewritePair {
            old_commit: fields[0].to_string(),
            new_commit: fields[1].to_string(),
        };
        if !parsed.pairs.contains(&pair) {
            parsed.pairs.push(pair);
        }
    }
    parsed
}

/// Resolves the terminal commit a captured rewrite chain leads to
/// (HDB-82).
///
/// Follows `old -> new` edges transitively (an amend may rewrite a
/// commit a later rebase rewrites again; a squash reports several
/// origins converging on one destination, plus the intermediate
/// amend pairs behind it). Returns `Some(terminal)` only when
/// every path from `commit` converges on exactly one terminal —
/// including `commit` itself when no captured pair touches it.
/// Returns `None` (unknown, fail closed) when the captured pairs
/// leave the resolution ambiguous (several terminals) or cyclic
/// (no terminal): no equivalence is invented for those.
#[must_use]
pub fn rewrite_terminal(commit: &str, pairs: &[RewritePair]) -> Option<String> {
    let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for pair in pairs {
        edges
            .entry(pair.old_commit.as_str())
            .or_default()
            .insert(pair.new_commit.as_str());
    }
    let mut terminals: BTreeSet<String> = BTreeSet::new();
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut frontier: Vec<&str> = vec![commit];
    while let Some(node) = frontier.pop() {
        if !visited.insert(node) {
            continue;
        }
        let next: Vec<&str> = edges
            .get(node)
            .map(|targets| {
                targets
                    .iter()
                    .copied()
                    .filter(|target| *target != node)
                    .collect()
            })
            .unwrap_or_default();
        if next.is_empty() {
            terminals.insert(node.to_string());
        } else {
            frontier.extend(next);
        }
    }
    if terminals.len() == 1 {
        terminals.into_iter().next()
    } else {
        None
    }
}

/// Descriptive rewrite status of one support record's recorded
/// code revision against the captured rewrites (HDB-82).
///
/// Exposure only, like [`super::SupportFreshness`]: it never changes the
/// derived state by itself. `unknown` means the record declared no
/// code revision, or the captured pairs leave its resolution
/// ambiguous or cyclic, so no currency is claimed either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceRewriteStatus {
    /// The recorded code revision is known and no captured rewrite
    /// supersedes it (it may itself be a rewrite destination).
    Current,
    /// Some compared revision cannot be compared.
    #[default]
    Unknown,
    /// A captured rewrite chain superseded the recorded code
    /// revision: the exact commit the support ran against no
    /// longer stands. The record stays as history and needs a
    /// fresh validation against the rewritten revision.
    Superseded,
}

impl EvidenceRewriteStatus {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Unknown => "unknown",
            Self::Superseded => "superseded",
        }
    }

    /// Whether a captured rewrite superseded the recorded code
    /// revision.
    #[must_use]
    pub const fn is_superseded(self) -> bool {
        matches!(self, Self::Superseded)
    }
}

pub(super) fn rewrite_assessment(
    record: &EvidenceRecord,
    rewrites: &[RewritePair],
) -> (EvidenceRewriteStatus, Option<String>) {
    if rewrites.is_empty() {
        // The caller supplied no captured rewrites: no currency is
        // claimed either way, and reports keep their previous shape.
        return (EvidenceRewriteStatus::Unknown, None);
    }
    let Some(code_revision) = &record.code_revision else {
        return (EvidenceRewriteStatus::Unknown, None);
    };
    match rewrite_terminal(code_revision, rewrites) {
        Some(terminal) if terminal == *code_revision => (EvidenceRewriteStatus::Current, None),
        Some(terminal) => (EvidenceRewriteStatus::Superseded, Some(terminal)),
        None => (EvidenceRewriteStatus::Unknown, None),
    }
}

/// Compares a record's recorded code revision with the captured
/// rewrites (HDB-82). With no captured pairs supplied — or no
/// declared code revision — the status is `unknown`; with pairs
/// supplied, `current` means no captured rewrite supersedes the
/// recorded revision.
#[must_use]
pub fn evidence_rewrite_status(
    record: &EvidenceRecord,
    rewrites: &[RewritePair],
) -> EvidenceRewriteStatus {
    rewrite_assessment(record, rewrites).0
}

/// Terminal commit a captured rewrite chain superseded the
/// record's code revision with, when superseded (HDB-82).
#[must_use]
pub fn superseded_by(record: &EvidenceRecord, rewrites: &[RewritePair]) -> Option<String> {
    rewrite_assessment(record, rewrites).1
}
