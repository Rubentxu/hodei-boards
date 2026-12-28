//! Reconciliation coordination: link building from interpreted
//! events, convergence of Boards-emitted commits with hook events,
//! and the single pass that folds the event log into both registries.
//! This module orchestrates capture, parse, push and rewrites; it
//! owns no rule of its own beyond convergence order.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use hodei_boards_core::{parse_post_rewrite_pairs, PushPublication};

use crate::git_hooks::{
    HookCheckoutCapture, HOOKS_STATE_DIR, HOOK_EVENTS_FILE, HOOK_FAILURES_FILE,
};
use crate::locks::sha256_hex;
use crate::project::CheckoutIdentity;

use super::capture::{
    commit_is_merge, commit_lookup_root, load_bindings, merge_in_progress_at, merge_unresolved,
    resolve_task_binding, revalidate_captured, ManifestBinding, TaskResolution,
};
use super::parse::{parse_event_line, ParsedEvent};
use super::push::{apply_merge_evidence, build_requested_push_from_event, merge_requested_push};
use super::rewrites::{apply_rewrite_trace, rewrite_pairs_from_links};
use super::{
    git_push_registry_path, git_registry_path, load_push_registry_file, load_registry_file,
    save_push_registry_file, save_registry_file, GitEventsError, GitLink, GitLinkKind,
    GitLinkSource, GitReconcileReport,
};

pub(super) fn link_id(
    kind: GitLinkKind,
    commit: Option<&str>,
    capture: &HookCheckoutCapture,
    digest: &str,
    occurrence: Option<&str>,
) -> String {
    // Checkout and rewrite links are per occurrence: a v3 event
    // keys them by its concrete occurrence identity (HDB-106),
    // while a legacy event (no occurrence identity) keeps keying
    // by its digest, which the old content deduplication made
    // occurrence-unique. Commit and merge links stay keyed by
    // commit identity so a Boards-emitted commit and its hook
    // event converge on one link.
    let occurrence_key = occurrence.unwrap_or(digest);
    match (kind, commit) {
        (GitLinkKind::Checkout, _) => sha256_hex(
            format!(
                "checkout\u{0}{occurrence_key}\u{0}{}\u{0}{}",
                capture.worktree_root, capture.branch
            )
            .as_bytes(),
        ),
        (GitLinkKind::Rewrite, _) => sha256_hex(
            format!(
                "rewrite\u{0}{occurrence_key}\u{0}{}\u{0}{}",
                capture.worktree_root, capture.branch
            )
            .as_bytes(),
        ),
        (_, Some(commit)) => sha256_hex(
            format!(
                "{}\u{0}{commit}\u{0}{}",
                kind.as_str(),
                capture.worktree_root
            )
            .as_bytes(),
        ),
        _ => sha256_hex(format!("{}\u{0}{digest}", kind.as_str()).as_bytes()),
    }
}

pub(super) fn build_link_from_event(
    event: &ParsedEvent,
    bindings: &[ManifestBinding],
    fallback_root: &Path,
) -> (Option<GitLink>, Vec<String>) {
    let capture = event.capture.clone().unwrap_or_default();
    let legacy = event.capture.is_none();
    let mut parse_diagnostics: Vec<String> = Vec::new();
    let (kind, commit, file_only, rewrites, rewrite_command) = match event.hook.as_str() {
        "post-checkout" => (
            GitLinkKind::Checkout,
            event
                .checkout_new_head
                .clone()
                .filter(|value| !value.is_empty())
                .or_else(|| event.args.get(1).cloned())
                .or_else(|| event.head.clone()),
            event
                .checkout_file_only
                .unwrap_or_else(|| event.args.get(2).map(String::as_str) == Some("0")),
            Vec::new(),
            None,
        ),
        "post-commit" => {
            let root = commit_lookup_root(&capture, fallback_root);
            let kind = match &event.head {
                Some(commit) if commit_is_merge(&root, commit) => GitLinkKind::Merge,
                _ => GitLinkKind::Commit,
            };
            (kind, event.head.clone(), false, Vec::new(), None)
        }
        "post-merge" => (
            GitLinkKind::Merge,
            event.head.clone(),
            false,
            Vec::new(),
            None,
        ),
        "post-rewrite" => {
            let parsed = parse_post_rewrite_pairs(&event.stdin);
            if parsed.pairs.is_empty() {
                return (None, parsed.diagnostics);
            }
            parse_diagnostics = parsed.diagnostics;
            (
                GitLinkKind::Rewrite,
                event.head.clone(),
                false,
                parsed.pairs,
                event.args.first().cloned(),
            )
        }
        _ => return (None, Vec::new()),
    };
    let mut diagnostics: Vec<String> = Vec::new();
    diagnostics.extend(parse_diagnostics);
    let resolution = if legacy {
        diagnostics.push(
            "legacy hook event without a captured checkout destination; no task is bound from it"
                .to_string(),
        );
        TaskResolution::default()
    } else {
        let resolution = resolve_task_binding(&capture, bindings);
        diagnostics.extend(resolution.diagnostics.iter().cloned());
        resolution
    };
    if !legacy {
        diagnostics.extend(revalidate_captured(&capture));
    }
    let unresolved =
        kind == GitLinkKind::Merge && merge_unresolved(&capture, commit.as_deref(), fallback_root);
    if unresolved {
        diagnostics.push(
            "merge is not integrated: an unresolved merge still stands at the captured checkout"
                .to_string(),
        );
    }
    let pending = legacy
        || unresolved
        || diagnostics.iter().any(|line| {
            line.starts_with("checkout changed since")
                || line.contains("no longer resolves")
                || line.contains("matches several task bindings")
        });
    (
        Some(GitLink {
            id: link_id(
                kind,
                commit.as_deref(),
                &capture,
                &event.digest,
                event.event_id.as_deref(),
            ),
            kind,
            hook: Some(event.hook.clone()),
            commit,
            branch: (!capture.branch.is_empty()).then(|| capture.branch.clone()),
            checkout: capture,
            task_id: resolution.task_id,
            suggested_task_ids: resolution.suggested_task_ids,
            source: GitLinkSource::HookEvent,
            file_only,
            integrated: kind != GitLinkKind::Merge || !unresolved,
            pending,
            diagnostics,
            event_digest: Some(event.digest.clone()),
            event_id: event.event_id.clone(),
            idempotency_key: Some(event.digest.clone()),
            rewrites,
            rewrite_command,
        }),
        Vec::new(),
    )
}

/// Refreshes drift and merge state of a link kept without a fresh
/// event (a Boards-emitted commit whose hook event never landed).
fn refresh_link(link: &mut GitLink, fallback_root: &Path) {
    let mut diagnostics = revalidate_captured(&link.checkout);
    let unresolved = link.kind == GitLinkKind::Merge
        && merge_unresolved(&link.checkout, link.commit.as_deref(), fallback_root);
    if unresolved {
        diagnostics.push(
            "merge is not integrated: an unresolved merge still stands at the captured checkout"
                .to_string(),
        );
    }
    link.integrated = link.kind != GitLinkKind::Merge || !unresolved;
    link.pending = unresolved
        || diagnostics.iter().any(|line| {
            line.starts_with("checkout changed since") || line.contains("no longer resolves")
        });
    link.diagnostics = diagnostics;
}

/// Reconciles the local hook events of a checkout into the Git
/// registry (HDB-80).
///
/// Reads only: the hook event and failure logs in the clone-common
/// Git directory, task-worktree manifests, captured checkout
/// identities and read-only Git state (`rev-parse`, `ls-files`,
/// `rev-list`, `symbolic-ref`). It runs no hook and no
/// state-changing Git command, uses no network, and therefore
/// cannot recurse into the hook chain or block Git. Malformed
/// lines, hook recording failures and drift are returned as
/// recoverable diagnostics instead of failing the pass; a corrupt
/// registry file is a typed error and is preserved untouched.
pub fn reconcile_git_events(start: &Path) -> Result<GitReconcileReport, GitEventsError> {
    let identity =
        CheckoutIdentity::capture_at(start).ok_or_else(|| GitEventsError::NotGitRepository {
            path: start.display().to_string(),
        })?;
    let common_dir = identity.common_dir.clone().ok_or_else(|| {
        GitEventsError::Message(
            "cannot resolve the clone-common Git directory for this checkout".to_string(),
        )
    })?;
    let start_root = identity
        .worktree_root
        .clone()
        .unwrap_or_else(|| start.to_path_buf());
    let state_dir = common_dir.join(HOOKS_STATE_DIR);
    let registry_path = git_registry_path(&common_dir);
    let existing = load_registry_file(&registry_path)?;
    let mut by_id: BTreeMap<String, GitLink> = existing
        .into_iter()
        .map(|link| (link.id.clone(), link))
        .collect();
    let push_registry_path = git_push_registry_path(&common_dir);
    let mut pushes_by_id: BTreeMap<String, PushPublication> =
        load_push_registry_file(&push_registry_path)?
            .into_iter()
            .map(|push| (push.id.clone(), push))
            .collect();
    let (bindings, mut diagnostics) = load_bindings(&common_dir);

    let failures_path = state_dir.join(HOOK_FAILURES_FILE);
    if let Ok(content) = fs::read_to_string(&failures_path) {
        for line in content.lines().filter(|line| !line.trim().is_empty()) {
            diagnostics.push(format!("hook recording failure: {line}"));
        }
    }

    let events_path = state_dir.join(HOOK_EVENTS_FILE);
    let events_content = fs::read_to_string(&events_path).unwrap_or_default();
    let mut events_seen = 0usize;
    let mut links_added = 0usize;
    let mut pushes_added = 0usize;
    let mut touched: BTreeSet<String> = BTreeSet::new();
    // Occurrence identities already applied in this pass
    // (HDB-106): a duplicated log line (a retried append) is
    // reprocessing of the same occurrence and must produce no
    // second effect. Legacy lines carry no occurrence identity
    // and keep converging by their semantic identities below.
    let mut seen_event_ids: BTreeSet<String> = BTreeSet::new();
    for line in events_content
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let event = match parse_event_line(line) {
            Ok(event) => event,
            Err(reason) => {
                diagnostics.push(format!(
                    "malformed hook event line skipped ({reason}): {line}"
                ));
                continue;
            }
        };
        if let Some(event_id) = &event.event_id {
            if !seen_event_ids.insert(event_id.clone()) {
                continue;
            }
        }
        if event.hook == "pre-push" {
            // Intention only (HDB-81): never a publication. The
            // attempt converges by identity; proven states are
            // preserved across repeated events.
            let (incoming, parse_diagnostics) = build_requested_push_from_event(&event, &bindings);
            diagnostics.extend(parse_diagnostics);
            if let Some(incoming) = incoming {
                if merge_requested_push(&mut pushes_by_id, incoming) {
                    pushes_added += 1;
                }
            }
            continue;
        }
        let (link_option, parse_diagnostics) =
            build_link_from_event(&event, &bindings, &start_root);
        let Some(mut link) = link_option else {
            diagnostics.extend(parse_diagnostics);
            continue;
        };
        events_seen += 1;
        // Converge on a Boards record for the same commit even if
        // the shell-captured root and the Rust-captured root differ
        // in spelling (for example through a symlinked prefix).
        if !by_id.contains_key(&link.id) {
            if let Some(convergent_id) = by_id
                .values()
                .find(|candidate| {
                    candidate.kind == link.kind
                        && candidate.commit.is_some()
                        && candidate.commit == link.commit
                        && candidate.source != GitLinkSource::HookEvent
                })
                .map(|candidate| candidate.id.clone())
            {
                if let Some(previous) = by_id.remove(&convergent_id) {
                    link.id = convergent_id;
                    link.source = GitLinkSource::HookEvent.upgraded_with(previous.source);
                    if link.task_id.is_none() {
                        link.task_id = previous.task_id.clone();
                    }
                }
            }
        }
        if let Some(previous) = by_id.get(&link.id) {
            link.source = GitLinkSource::HookEvent.upgraded_with(previous.source);
            // A Boards-emitted commit may carry a task hint from
            // its subject that event consumption cannot re-derive;
            // preserve it when convergent resolution binds nothing.
            if link.task_id.is_none() && previous.source != GitLinkSource::HookEvent {
                link.task_id = previous.task_id.clone();
            }
            if link.hook.is_none() {
                link.hook = previous.hook.clone();
            }
            if link.event_id.is_none() {
                link.event_id = previous.event_id.clone();
            }
            if link.idempotency_key.is_none() {
                link.idempotency_key = previous.idempotency_key.clone();
            }
        } else {
            links_added += 1;
        }
        touched.insert(link.id.clone());
        by_id.insert(link.id.clone(), link);
    }
    // Boards-emitted links whose hook event never landed (bypass,
    // hosted-adjacent paths) survive on their captured context.
    for link in by_id
        .values_mut()
        .filter(|link| !touched.contains(&link.id))
    {
        refresh_link(link, &start_root);
    }
    if merge_in_progress_at(&start_root) {
        diagnostics.push(format!(
            "merge in progress at {}; it is not integrated while it remains unresolved",
            start_root.display()
        ));
    }
    let mut links: Vec<GitLink> = by_id.into_values().collect();
    let rewrites = rewrite_pairs_from_links(&links);
    for link in links.iter_mut() {
        apply_rewrite_trace(link, &rewrites, &start_root);
    }
    let mut pushes: Vec<PushPublication> = pushes_by_id.into_values().collect();
    apply_merge_evidence(&mut pushes, &links, &start_root);
    save_registry_file(&registry_path, &links)?;
    save_push_registry_file(&push_registry_path, &pushes)?;
    Ok(GitReconcileReport {
        registry_path: registry_path.display().to_string(),
        links,
        diagnostics,
        events_seen,
        links_added,
        pushes,
        pushes_added,
        rewrites,
    })
}

/// Extracts a task identifier hint such as `TASK-1` from a Boards
/// commit subject ("Create task TASK-1").
pub(super) fn task_hint_from_subject(message: &str) -> Option<String> {
    for token in message.lines().next().unwrap_or(message).split_whitespace() {
        let cleaned = token.trim_matches(|ch: char| matches!(ch, '"' | '\'' | ':' | ',' | ';'));
        let Some((prefix, suffix)) = cleaned.split_once('-') else {
            continue;
        };
        if !prefix.is_empty()
            && prefix.chars().all(|ch| ch.is_ascii_alphabetic())
            && !suffix.is_empty()
            && suffix.chars().all(|ch| ch.is_ascii_digit())
        {
            return Some(format!("{}-{suffix}", prefix.to_ascii_uppercase()));
        }
    }
    None
}

/// Registers one commit emitted by Boards itself (HDB-80).
///
/// Keyed by the same commit identity the `post-commit` hook event
/// reconciles to, so the Boards record and the hook event converge
/// on a single link. Returns whether a new link was created. The
/// captured checkout is resolved now, at emission time; the task
/// binds through an exact manifest match, falling back to the task
/// hint in the commit subject only when no manifest binds. This
/// function writes only the local registry file; it runs no Git
/// command that could fire a hook.
pub fn record_boards_commit(
    repo_root: &Path,
    commit: &str,
    board_message: Option<&str>,
) -> Result<bool, GitEventsError> {
    let identity = CheckoutIdentity::capture_at(repo_root).ok_or_else(|| {
        GitEventsError::NotGitRepository {
            path: repo_root.display().to_string(),
        }
    })?;
    let common_dir = identity.common_dir.clone().ok_or_else(|| {
        GitEventsError::Message(
            "cannot resolve the clone-common Git directory for this checkout".to_string(),
        )
    })?;
    let capture = HookCheckoutCapture::capture_at(repo_root);
    let (bindings, _) = load_bindings(&common_dir);
    let resolution = resolve_task_binding(&capture, &bindings);
    let kind = if commit_is_merge(repo_root, commit) {
        GitLinkKind::Merge
    } else {
        GitLinkKind::Commit
    };
    let task_id = resolution
        .task_id
        .clone()
        .or_else(|| board_message.and_then(task_hint_from_subject));
    let id = link_id(kind, Some(commit), &capture, "", None);
    let registry_path = git_registry_path(&common_dir);
    let mut by_id: BTreeMap<String, GitLink> = load_registry_file(&registry_path)?
        .into_iter()
        .map(|link| (link.id.clone(), link))
        .collect();
    if let Some(existing) = by_id.get_mut(&id) {
        existing.source = existing.source.upgraded_with(GitLinkSource::BoardsCommit);
        if existing.task_id.is_none() {
            existing.task_id = task_id;
        }
        let links: Vec<GitLink> = by_id.into_values().collect();
        save_registry_file(&registry_path, &links)?;
        return Ok(false);
    }
    // Converge on a hook-event link for the same commit even if
    // the captured root spellings differ (symlinked prefixes).
    let convergent_id = by_id
        .values()
        .find(|candidate| {
            candidate.kind == kind
                && candidate.commit.as_deref() == Some(commit)
                && candidate.source == GitLinkSource::HookEvent
        })
        .map(|candidate| candidate.id.clone());
    if let Some(convergent_id) = convergent_id {
        if let Some(existing) = by_id.get_mut(&convergent_id) {
            let _ = id;
            existing.source = existing.source.upgraded_with(GitLinkSource::BoardsCommit);
            if existing.task_id.is_none() {
                existing.task_id = task_id;
            }
            let links: Vec<GitLink> = by_id.into_values().collect();
            save_registry_file(&registry_path, &links)?;
            return Ok(false);
        }
    }
    let unresolved =
        kind == GitLinkKind::Merge && merge_unresolved(&capture, Some(commit), repo_root);
    let mut diagnostics = resolution.diagnostics.clone();
    if unresolved {
        diagnostics.push(
            "merge is not integrated: an unresolved merge still stands at the captured checkout"
                .to_string(),
        );
    }
    let link = GitLink {
        id: id.clone(),
        kind,
        hook: None,
        commit: Some(commit.to_string()),
        branch: (!capture.branch.is_empty()).then(|| capture.branch.clone()),
        checkout: capture,
        task_id,
        suggested_task_ids: resolution.suggested_task_ids,
        source: GitLinkSource::BoardsCommit,
        file_only: false,
        integrated: kind != GitLinkKind::Merge || !unresolved,
        pending: unresolved,
        diagnostics,
        event_digest: None,
        event_id: None,
        idempotency_key: None,
        rewrites: Vec::new(),
        rewrite_command: None,
    };
    by_id.insert(id, link);
    let links: Vec<GitLink> = by_id.into_values().collect();
    save_registry_file(&registry_path, &links)?;
    Ok(true)
}
