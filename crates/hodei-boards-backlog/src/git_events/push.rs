//! Push intention and confirmation (HDB-81/DIST-GIT3): building a
//! requested attempt from a captured `pre-push` intention, converging
//! repeated deliveries on one attempt, and confirming or rejecting
//! refs through the explicit remote query or an authenticated
//! provider event. Interpretation only ever records intention here;
//! confirmation arrives afterwards and never from the hook alone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use hodei_boards_core::{
    parse_pre_push_refs, requested_push_publication, transition_push_ref, PushEvidence,
    PushPublication, PushRefRequest, PushRefState,
};

use crate::git_hooks::{
    locator_argument_looks_like_value, remote_locator_digest_of, remote_locator_material,
    remote_name_of,
};
use crate::locks::sha256_hex;
use crate::project::CheckoutIdentity;

use super::capture::{
    commit_parents, git_text_at, resolve_task_binding, revalidate_captured, ManifestBinding,
    TaskResolution,
};
use super::parse::ParsedEvent;
use super::{
    git_push_registry_path, git_registry_path, load_push_registry_file, load_registry_file,
    save_push_registry_file, GitEventsError, GitLink, GitLinkKind, GitPushVerifyReport,
    ProviderPushEvent, GIT_PUSH_QUERY_TIMEOUT_SECS,
};

/// Digest identifying a remote locator without persisting it
/// (HDB-81). The pre-push hook reports the locator exactly as
/// configured; provider events must present the same string to
/// converge on the same attempt.
pub(super) fn remote_locator_digest(raw_locator: &str) -> String {
    remote_locator_digest_of(raw_locator)
}

/// Whether a locator can be persisted for later explicit queries
/// without storing credentials: no userinfo in a URL authority
/// and no scp-like `user@host` spelling.
pub(super) fn locator_is_credential_free(locator: &str) -> bool {
    if let Some((_, rest)) = locator.split_once("://") {
        let authority = rest.split('/').next().unwrap_or_default();
        return !authority.contains('@');
    }
    !(locator.contains('@') && locator.contains(':'))
}

/// Remote name, safely persistable locator and locator digest
/// derived from the pre-push hook arguments (HDB-81).
pub(super) struct RemoteParts {
    pub(super) name: Option<String>,
    pub(super) stored_locator: Option<String>,
    pub(super) digest: String,
}

pub(super) fn remote_parts(args: &[String]) -> RemoteParts {
    let raw_name = args.first().map(String::as_str);
    let raw_url = args.get(1).map(String::as_str);
    let stored_locator = raw_url
        .filter(|value| locator_is_credential_free(value))
        .or_else(|| {
            raw_name.filter(|value| {
                locator_argument_looks_like_value(value) && locator_is_credential_free(value)
            })
        })
        .map(str::to_string);
    RemoteParts {
        name: remote_name_of(args),
        stored_locator,
        digest: remote_locator_digest_of(remote_locator_material(args)),
    }
}

/// Builds the requested attempt for one captured pre-push event
/// (HDB-81), plus global diagnostics when no ref could be parsed.
pub(super) fn build_requested_push_from_event(
    event: &ParsedEvent,
    bindings: &[ManifestBinding],
) -> (Option<PushPublication>, Vec<String>) {
    let parsed = parse_pre_push_refs(&event.stdin);
    if parsed.refs.is_empty() {
        return (None, parsed.diagnostics);
    }
    // A ref whose local commit already equals the previous remote
    // commit moves nothing: it is not a publication (HDB-106,
    // the consumer twin of the empty pre-push the shell script
    // no longer records). Deletions and creations keep differing
    // commits and survive the filter.
    let mut diagnostics: Vec<String> = parsed.diagnostics;
    let mut moving_refs: Vec<PushRefRequest> = Vec::new();
    for request in parsed.refs {
        if !request.local_commit.is_empty()
            && request.local_commit == request.previous_remote_commit
        {
            diagnostics.push(format!(
                "skipping pre-push ref {}: local commit equals the previous remote commit; nothing moves",
                request.remote_ref
            ));
        } else {
            moving_refs.push(request);
        }
    }
    if moving_refs.is_empty() {
        return (None, diagnostics);
    }
    let capture = event.capture.clone().unwrap_or_default();
    let legacy = event.capture.is_none();
    let resolution = if legacy {
        diagnostics.push(
            "legacy hook event without a captured checkout destination; no task is bound from it"
                .to_string(),
        );
        TaskResolution::default()
    } else {
        let resolution = resolve_task_binding(&capture, &bindings);
        diagnostics.extend(resolution.diagnostics.iter().cloned());
        diagnostics.extend(revalidate_captured(&capture));
        resolution
    };
    // A minimized v4 line identifies the remote by alias and
    // locator digest only (HDB-107); legacy lines keep deriving
    // both from their full arguments, still withholding any
    // credential-bearing locator from storage (HDB-81).
    let parts = match &event.remote_locator_digest {
        Some(digest) if !digest.is_empty() => RemoteParts {
            name: event.remote_name.clone().filter(|value| !value.is_empty()),
            stored_locator: None,
            digest: digest.clone(),
        },
        _ => remote_parts(&event.args),
    };
    let mut attempt = requested_push_publication(
        parts.name,
        parts.stored_locator,
        parts.digest,
        (!capture.branch.is_empty()).then(|| capture.branch.clone()),
        (!capture.worktree_root.is_empty()).then(|| capture.worktree_root.clone()),
        (!capture.common_dir.is_empty()).then(|| capture.common_dir.clone()),
        Some(event.digest.clone()),
        moving_refs,
    );
    // Bind the attempt to its concrete occurrence (HDB-106): the
    // identity derives from the semantic attempt identity plus
    // the EventId, so publishing, deleting remotely and
    // republishing the same commit yields a second attempt,
    // while reprocessing this occurrence derives the same
    // identity again and converges. Legacy events keep the
    // semantic identity, as provider-created attempts do.
    attempt.idempotency_key = Some(event.digest.clone());
    if let Some(event_id) = &event.event_id {
        attempt.event_id = Some(event_id.clone());
        let semantic_id = attempt.id.clone();
        attempt.id =
            sha256_hex(format!("push-occurrence\u{0}{semantic_id}\u{0}{event_id}").as_bytes());
    }
    attempt.task_id = resolution.task_id;
    attempt.suggested_task_ids = resolution.suggested_task_ids;
    attempt.diagnostics = diagnostics;
    (Some(attempt), Vec::new())
}

/// Merges one freshly requested attempt into the registry,
/// preserving every already-proven ref state (HDB-81).
/// Returns whether a new attempt was created.
pub(super) fn merge_requested_push(
    by_id: &mut BTreeMap<String, PushPublication>,
    incoming: PushPublication,
) -> bool {
    if by_id.contains_key(&incoming.id) {
        enrich_push(by_id.get_mut(&incoming.id).expect("present"), incoming);
        return false;
    }
    // Converge on a provider-created attempt whose refs are a
    // subset of this intention (the webhook arrived first). The
    // candidate must not already be bound to a concrete
    // occurrence (HDB-106): an attempt created by an earlier
    // genuine publication of the same refs is a distinct attempt,
    // never a convergence target for a later occurrence.
    let reusable_id = by_id
        .values()
        .find(|candidate| {
            candidate.event_id.is_none()
                && candidate.remote_locator_digest == incoming.remote_locator_digest
                && !candidate.refs.is_empty()
                && candidate.refs.iter().all(|record| {
                    incoming.refs.iter().any(|inc| {
                        inc.remote_ref == record.remote_ref
                            && inc.expected_commit == record.expected_commit
                    })
                })
        })
        .map(|candidate| candidate.id.clone());
    if let Some(existing) = reusable_id.and_then(|id| by_id.get_mut(&id)) {
        enrich_push(existing, incoming);
        return false;
    }
    by_id.insert(incoming.id.clone(), incoming);
    true
}

fn enrich_push(existing: &mut PushPublication, incoming: PushPublication) {
    if existing.remote_name.is_none() {
        existing.remote_name = incoming.remote_name;
    }
    if existing.remote_locator.is_none() {
        existing.remote_locator = incoming.remote_locator;
    }
    if existing.checkout_branch.is_none() {
        existing.checkout_branch = incoming.checkout_branch;
    }
    if existing.worktree_root.is_none() {
        existing.worktree_root = incoming.worktree_root;
    }
    if existing.common_dir.is_none() {
        existing.common_dir = incoming.common_dir;
    }
    if existing.task_id.is_none() {
        existing.task_id = incoming.task_id;
    }
    if existing.suggested_task_ids.is_empty() {
        existing.suggested_task_ids = incoming.suggested_task_ids;
    }
    if existing.event_digest.is_none() {
        existing.event_digest = incoming.event_digest;
    }
    if existing.event_id.is_none() {
        existing.event_id = incoming.event_id;
    }
    if existing.idempotency_key.is_none() {
        existing.idempotency_key = incoming.idempotency_key;
    }
    for diagnostic in incoming.diagnostics {
        if !existing.diagnostics.contains(&diagnostic) {
            existing.diagnostics.push(diagnostic);
        }
    }
    for record in incoming.refs {
        let existing_record = existing.refs.iter_mut().find(|candidate| {
            candidate.remote_ref == record.remote_ref
                && candidate.expected_commit == record.expected_commit
        });
        match existing_record {
            Some(candidate) => {
                // A provider-created record carries an unknown
                // previous commit; the intention knows it.
                if candidate.previous_remote_commit.is_empty() {
                    candidate.previous_remote_commit = record.previous_remote_commit;
                }
            }
            None => existing.refs.push(record),
        }
    }
    existing.refs.sort_by(|left, right| {
        left.remote_ref
            .cmp(&right.remote_ref)
            .then_with(|| left.expected_commit.cmp(&right.expected_commit))
    });
}

/// Advances confirmed refs whose commit a recorded integrated
/// merge (HDB-80) contains to `integrated` (HDB-81). A push
/// alone never reaches this state.
pub(super) fn apply_merge_evidence(
    pushes: &mut [PushPublication],
    links: &[GitLink],
    fallback_root: &Path,
) {
    for push in pushes.iter_mut() {
        let root = match &push.worktree_root {
            Some(root) if Path::new(root).exists() => PathBuf::from(root),
            _ => fallback_root.to_path_buf(),
        };
        for record in push.refs.iter_mut() {
            if record.state != PushRefState::Confirmed {
                continue;
            }
            let integrated = links.iter().any(|link| {
                link.kind == GitLinkKind::Merge
                    && link.integrated
                    && link.commit.as_deref().is_some_and(|merge_commit| {
                        merge_commit == record.expected_commit
                            || commit_parents(&root, merge_commit)
                                .iter()
                                .any(|parent| parent == &record.expected_commit)
                    })
            });
            if integrated {
                transition_push_ref(record, &PushEvidence::MergeObserved { integrated: true });
            }
        }
    }
}

/// Runs one bounded `git ls-remote` query (HDB-81).
///
/// Returns the commit observed on the exact ref, `Ok(None)` when
/// the ref is absent, or `Err(detail)` when no definitive answer
/// arrived (nonzero exit, spawn failure or timeout).
fn ls_remote_ref(
    directory: &Path,
    locator: &str,
    remote_ref: &str,
    timeout: std::time::Duration,
) -> Result<Option<String>, String> {
    let mut child = Command::new("git")
        .args(["ls-remote", "--", locator, remote_ref])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run git ls-remote: {error}"))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let exited = child
            .try_wait()
            .map_err(|error| format!("cannot wait for git ls-remote: {error}"))?;
        if exited.is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "git ls-remote timed out after {}s; publication stays unknown",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot collect git ls-remote output: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("git ls-remote failed");
        let trimmed: String = detail.chars().take(200).collect();
        return Err(format!("git ls-remote failed: {trimmed}"));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(commit), Some(name)) = (fields.next(), fields.next()) {
            if name == remote_ref {
                return Ok(Some(commit.to_string()));
            }
        }
    }
    Ok(None)
}

fn resolve_push_locator(root: &Path, push: &PushPublication) -> Option<String> {
    if let Some(name) = &push.remote_name {
        if let Some(url) = git_text_at(root, &["remote", "get-url", "--", name]) {
            if !url.is_empty() {
                return Some(url);
            }
        }
    }
    push.remote_locator.clone()
}

/// Verifies recorded push intentions against their remotes (HDB-81).
///
/// For every ref not already confirmed or integrated, runs one
/// explicit bounded `git ls-remote` query for its remote ref:
/// observed at the expected commit confirms, still at the
/// previous commit proves the ref was not published, and a
/// query without a definitive answer (disconnect, timeout)
/// leaves the ref `unknown` — a timeout is never a success.
/// Afterwards the recorded integrated merges join confirmed
/// refs to `integrated`. This is the explicit query path that
/// needs no webhook. Only the local push registry is written;
/// repeating the pass converges on the same records.
pub fn verify_git_pushes(start: &Path) -> Result<GitPushVerifyReport, GitEventsError> {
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
    let registry_path = git_push_registry_path(&common_dir);
    let mut pushes = load_push_registry_file(&registry_path)?;
    let links = load_registry_file(&git_registry_path(&common_dir))?;
    let timeout = std::time::Duration::from_secs(GIT_PUSH_QUERY_TIMEOUT_SECS);
    let before: Vec<Vec<PushRefState>> = pushes
        .iter()
        .map(|push| push.refs.iter().map(|record| record.state).collect())
        .collect();
    let mut diagnostics = Vec::new();
    let mut queries_run = 0usize;
    for push in pushes.iter_mut() {
        let needs_query = push.refs.iter().any(|record| {
            !matches!(
                record.state,
                PushRefState::Confirmed | PushRefState::Integrated
            )
        });
        let locator = if needs_query {
            resolve_push_locator(&start_root, push)
        } else {
            None
        };
        if needs_query && locator.is_none() {
            diagnostics.push(format!(
                "push {}: cannot resolve the remote locator for an explicit query; its refs stay unknown",
                push.id.get(..8).unwrap_or(&push.id)
            ));
        }
        for record in push.refs.iter_mut() {
            if matches!(
                record.state,
                PushRefState::Confirmed | PushRefState::Integrated
            ) {
                continue;
            }
            match &locator {
                Some(locator) => {
                    queries_run += 1;
                    let evidence =
                        match ls_remote_ref(&start_root, locator, &record.remote_ref, timeout) {
                            Ok(observed) => PushEvidence::RemoteReferenceObserved {
                                observed_commit: observed,
                            },
                            Err(detail) => PushEvidence::TransportFailure { detail },
                        };
                    transition_push_ref(record, &evidence);
                }
                None => {
                    transition_push_ref(
                        record,
                        &PushEvidence::TransportFailure {
                            detail: "cannot resolve the remote locator for an explicit query"
                                .to_string(),
                        },
                    );
                }
            }
        }
    }
    apply_merge_evidence(&mut pushes, &links, &start_root);
    let transitions = pushes
        .iter()
        .zip(before.iter())
        .map(|(push, states)| {
            push.refs
                .iter()
                .zip(states.iter())
                .filter(|(record, previous)| record.state != **previous)
                .count()
        })
        .sum();
    save_push_registry_file(&registry_path, &pushes)?;
    Ok(GitPushVerifyReport {
        registry_path: registry_path.display().to_string(),
        pushes,
        diagnostics,
        queries_run,
        transitions,
    })
}

/// Records one provider push notification (HDB-81).
///
/// Converges on the attempt recorded from the pre-push
/// intention when the locator digest, remote ref and reported
/// commit match; a repeated event identity is then a no-op.
/// With no matching attempt, an authenticated event creates a
/// single-ref attempt (its previous remote commit stays
/// unknown) that a later pre-push reconciliation merges into;
/// an unauthenticated event creates nothing. Returns whether
/// a new attempt was created.
pub fn record_provider_push_event(
    start: &Path,
    event: &ProviderPushEvent,
) -> Result<bool, GitEventsError> {
    let identity =
        CheckoutIdentity::capture_at(start).ok_or_else(|| GitEventsError::NotGitRepository {
            path: start.display().to_string(),
        })?;
    let common_dir = identity.common_dir.clone().ok_or_else(|| {
        GitEventsError::Message(
            "cannot resolve the clone-common Git directory for this checkout".to_string(),
        )
    })?;
    let registry_path = git_push_registry_path(&common_dir);
    let mut pushes = load_push_registry_file(&registry_path)?;
    let digest = remote_locator_digest(&event.remote_locator);
    let evidence = PushEvidence::ProviderPushEvent {
        event_id: event.event_id.clone(),
        commit: event.commit.clone(),
        authenticated: event.authenticated,
    };
    // With several distinguishable attempts for the same ref and
    // commit (HDB-106), a repeated delivery revisits the attempt
    // that already carries its event identity; a fresh delivery
    // prefers the attempt still awaiting confirmation, and only
    // then falls back to the first matching attempt.
    let record_matches = |push: &PushPublication| {
        push.remote_locator_digest == digest
            && push.refs.iter().any(|record| {
                record.remote_ref == event.remote_ref && record.expected_commit == event.commit
            })
    };
    let matching_index = pushes
        .iter()
        .position(|push| {
            record_matches(push)
                && push.refs.iter().any(|record| {
                    record.remote_ref == event.remote_ref
                        && record.expected_commit == event.commit
                        && record
                            .provider_event_ids
                            .iter()
                            .any(|id| id == &event.event_id)
                })
        })
        .or_else(|| {
            pushes.iter().position(|push| {
                record_matches(push)
                    && push.refs.iter().any(|record| {
                        record.remote_ref == event.remote_ref
                            && record.expected_commit == event.commit
                            && !matches!(
                                record.state,
                                PushRefState::Confirmed | PushRefState::Integrated
                            )
                    })
            })
        })
        .or_else(|| pushes.iter().position(|push| record_matches(push)));
    let matching = matching_index.map(|index| &mut pushes[index]);
    if let Some(push) = matching {
        if let Some(record) = push.refs.iter_mut().find(|record| {
            record.remote_ref == event.remote_ref && record.expected_commit == event.commit
        }) {
            transition_push_ref(record, &evidence);
        }
        save_push_registry_file(&registry_path, &pushes)?;
        return Ok(false);
    }
    if !event.authenticated {
        return Ok(false);
    }
    let stored_locator =
        locator_is_credential_free(&event.remote_locator).then(|| event.remote_locator.clone());
    let mut attempt = requested_push_publication(
        None,
        stored_locator,
        digest,
        None,
        None,
        None,
        None,
        vec![PushRefRequest {
            local_ref: event.remote_ref.clone(),
            local_commit: event.commit.clone(),
            remote_ref: event.remote_ref.clone(),
            previous_remote_commit: String::new(),
        }],
    );
    attempt.diagnostics.push(
        "created from an authenticated provider event without a local pre-push intention; the local ref and previous remote commit are unknown"
            .to_string(),
    );
    if let Some(record) = attempt.refs.first_mut() {
        transition_push_ref(record, &evidence);
    }
    pushes.push(attempt);
    save_push_registry_file(&registry_path, &pushes)?;
    Ok(true)
}
