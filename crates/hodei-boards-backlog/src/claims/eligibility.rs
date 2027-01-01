//! Deterministic eligibility explanation shared by CLI, MCP and
//! API (extracted verbatim from `claims.rs`, HDB-180). Hidden or
//! missing dependencies are counted here, never named in the
//! report this module builds.

use std::collections::{HashSet, VecDeque};

use hodei_boards_core::{ClaimRecord, VerifiedPrincipal};

use crate::config::BacklogConfig;
use crate::task::{self, Task};

/// Authorization dimension of an eligibility query, as decided by the
/// surface's profile: hosted surfaces pass the authorizer verdict,
/// the local compatible surface passes `LocalUnverified` honestly
/// (single-user filesystem, no credential channel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationVerdict {
    /// The verified principal may write the task.
    Allowed,
    /// The verified principal may not write the task.
    Denied,
    /// Local profile: no verified authorization exists to report.
    LocalUnverified,
}

impl AuthorizationVerdict {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::Denied => "denied",
            Self::LocalUnverified => "local-unverified",
        }
    }
}

/// Claim lookup outcome for an eligibility query. `Unknown` is the
/// fail-closed state when a profile's claim provider is not composed
/// for the scope: eligibility then refuses instead of guessing free.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimLookup {
    /// The provider was consulted and answered (record or none).
    Known(Option<ClaimRecord>),
    /// The provider could not be consulted for this scope.
    Unknown,
}

/// Inputs of the shared eligibility explanation. Hosted surfaces pass
/// only the tasks the principal may read as `visible_tasks`, so hidden
/// dependencies are counted without ever being named.
pub struct EligibilityInput<'a> {
    /// Task being explained.
    pub task: &'a Task,
    /// Corpus the caller may see (filtered in hosted profiles).
    pub visible_tasks: &'a [Task],
    /// Project configuration.
    pub config: &'a BacklogConfig,
    /// Claim lookup under the effective provider.
    pub claim: ClaimLookup,
    /// Declared effective provider for the scope.
    pub provider: String,
    /// Declared visibility of the effective provider's scope:
    /// `local`, `shared-clone`, `shared-service` or `unknown`.
    pub claim_scope_visibility: String,
    /// Authorization verdict for the requesting principal.
    pub authorization: AuthorizationVerdict,
    /// Principal asking, when the profile has one (holder matching).
    pub requesting_principal: Option<VerifiedPrincipal>,
    /// Current time as Unix seconds.
    pub now_unix: i64,
    /// Current canonical revision of the task file, when known.
    pub current_revision: Option<String>,
    /// Whether the holder subject may be disclosed to the asker.
    pub expose_holder: bool,
}

/// Deterministic eligibility report shared by CLI, MCP and API.
///
/// `isReady` keeps the baseline semantics (dependencies resolved and
/// initial status) and never means "free": a ready task with a live
/// holder, a quarantine or a denied authorization is not eligible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibilityReport {
    /// Task identifier.
    pub task_id: String,
    /// Task status as written.
    pub status: String,
    /// Baseline readiness (dependencies resolved, initial status).
    pub is_ready: bool,
    /// Baseline blocked flag (unfinished or unresolved dependencies).
    pub is_blocked: bool,
    /// Visible unfinished dependency IDs (never hidden ones).
    pub visible_blocking_dependencies: Vec<String>,
    /// Count of dependencies with no visible resolution; their IDs
    /// and titles are never exposed.
    pub hidden_or_missing_dependencies: usize,
    /// Authorization dimension label.
    pub authorization: String,
    /// Claim dimension: `free`, `held-by-you`, `held-by-other`,
    /// `expired`, `released`, `quarantined` or `unknown`.
    pub claim_state: String,
    /// Holder subject, only when the caller may see it.
    pub claim_holder_subject: Option<String>,
    /// Claim generation, when a record exists.
    pub claim_generation: Option<u64>,
    /// Lease expiry as Unix seconds, when a record exists.
    pub lease_expires_at_unix: Option<i64>,
    /// Effective claim provider for the scope.
    pub provider: String,
    /// Declared visibility of the effective provider's scope. A
    /// `local` value states plainly that no shared authority
    /// exists for this reservation; it is never upgraded to a
    /// shared claim the project cannot back (HDB-110).
    pub claim_scope_visibility: String,
    /// Whether the provider supports verified delegation.
    pub delegation_supported: bool,
    /// Freshness dimension: `fresh`, `stale`, `expired` or `unknown`.
    pub freshness: String,
    /// Whether the asker may claim and start now.
    pub eligible: bool,
    /// Ordered deterministic reason codes.
    pub reasons: Vec<String>,
    /// Deterministic resume condition (what unblocks eligibility).
    pub resume_condition: String,
    /// Dependent task IDs impacted by this task, deduplicated.
    pub dependents: Vec<String>,
    /// Count of `dependents` (each dependent listed once).
    pub dependents_count: usize,
    /// A graph suggestion/recommendation never reserves or authorizes.
    pub suggestion_does_not_reserve: bool,
}

/// Every task that (transitively) depends on `task_id`, listed once.
///
/// The reverse graph is walked with a visited set, so a diamond
/// (A -> B, A -> C, B -> D, C -> D) reports D exactly once instead of
/// once per path. Cycles terminate through the same set.
#[must_use]
pub fn dependents_impact(task_id: &str, tasks: &[Task], config: &BacklogConfig) -> Vec<String> {
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    // Resolve the starting task to its canonical id in the corpus.
    let start = tasks
        .iter()
        .find(|candidate| task::task_ids_equal(task_id, &candidate.id, &prefix))
        .map(|candidate| candidate.id.clone())
        .unwrap_or_else(|| task_id.to_string());
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    visited.insert(start.clone());
    queue.push_back(start);
    let mut found: Vec<String> = Vec::new();
    while let Some(current) = queue.pop_front() {
        // Direct dependents: tasks whose dependency list matches
        // `current` under the shared identifier equality.
        for candidate in tasks {
            if visited.contains(&candidate.id) {
                continue;
            }
            if candidate
                .dependencies
                .iter()
                .any(|dependency| task::task_ids_equal(dependency, &current, &prefix))
            {
                visited.insert(candidate.id.clone());
                found.push(candidate.id.clone());
                queue.push_back(candidate.id.clone());
            }
        }
    }
    found.sort_by(|left, right| task::compare_task_ids(left, right));
    found.dedup();
    found
}

/// The four claim-summary fields of an eligibility report:
/// `(claim_state, holder_subject, generation, lease_expires_at_unix)`.
///
/// This is the complete claim dimension of [`explain_eligibility`]
/// factored out so list projections can read the same four fields
/// from claim records alone — no task-revision reads, no dependency
/// resolution and no transitive dependents impact (HDB-349). The
/// mapping is exactly the one the full explanation applies,
/// including the precedence quarantined > released > expired >
/// held-by-you > held-by-other and the fail-closed `unknown` for
/// an unconsultable provider.
#[must_use]
pub fn claim_summary_fields(
    claim: &ClaimLookup,
    requesting_principal: Option<&VerifiedPrincipal>,
    expose_holder: bool,
    now_unix: i64,
) -> (String, Option<String>, Option<u64>, Option<i64>) {
    match claim {
        ClaimLookup::Unknown => ("unknown".to_string(), None, None, None),
        ClaimLookup::Known(None) => ("free".to_string(), None, None, None),
        ClaimLookup::Known(Some(record)) => {
            let holder = if expose_holder {
                record.holder_subject.clone()
            } else {
                None
            };
            let state = if record.quarantined || record.unresolved_operations > 0 {
                "quarantined"
            } else if record.status == "released" {
                "released"
            } else if now_unix >= record.lease_expires_at_unix {
                "expired"
            } else if requesting_principal.is_some_and(|principal| record.holder_matches(principal))
            {
                "held-by-you"
            } else {
                "held-by-other"
            };
            (
                state.to_string(),
                holder,
                Some(record.generation),
                Some(record.lease_expires_at_unix),
            )
        }
    }
}

/// Explains eligibility deterministically from the shared inputs.
///
/// The same function backs CLI, MCP and API in both profiles; surfaces
/// differ only in which corpus they may pass (hosted surfaces pass the
/// filtered visible corpus) and which authorization verdict they
/// computed. Baseline readiness is preserved exactly: a task is ready
/// when its visible dependencies resolved and it sits in the initial
/// status — readiness alone never implies free or eligible.
#[must_use]
pub fn explain_eligibility(input: EligibilityInput<'_>) -> EligibilityReport {
    let task = input.task;
    let config = input.config;
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let terminal_or_archived = task.archived || task::is_terminal_status(&task.status, config);
    let mut visible_blocking: Vec<String> = Vec::new();
    let mut hidden_or_missing: usize = 0;
    if !terminal_or_archived {
        for dependency in &task.dependencies {
            let matches: Vec<&Task> = input
                .visible_tasks
                .iter()
                .filter(|candidate| task::task_ids_equal(dependency, &candidate.id, &prefix))
                .collect();
            if matches.len() != 1 {
                hidden_or_missing += 1;
            } else if !task::is_terminal_status(&matches[0].status, config) {
                visible_blocking.push(matches[0].id.clone());
            }
        }
    }
    let is_blocked = !visible_blocking.is_empty() || hidden_or_missing > 0;
    let is_ready =
        !terminal_or_archived && !is_blocked && task::is_initial_status(&task.status, config);

    let (claim_state, claim_holder_subject, claim_generation, lease_expires_at_unix) =
        claim_summary_fields(
            &input.claim,
            input.requesting_principal.as_ref(),
            input.expose_holder,
            input.now_unix,
        );
    let freshness = if claim_state == "expired" {
        "expired".to_string()
    } else if let ClaimLookup::Known(Some(record)) = &input.claim {
        if let (Some(observed), Some(current)) =
            (&record.observed_revision, &input.current_revision)
        {
            if observed == current {
                "fresh".to_string()
            } else {
                "stale".to_string()
            }
        } else if record.status == "active" {
            "fresh".to_string()
        } else {
            "unknown".to_string()
        }
    } else {
        "unknown".to_string()
    };

    let claimable_state = matches!(
        claim_state.as_str(),
        "free" | "held-by-you" | "released" | "expired"
    );
    let eligible = is_ready
        && claimable_state
        && input.authorization != AuthorizationVerdict::Denied
        && freshness != "stale";

    let mut reasons: Vec<String> = Vec::new();
    if terminal_or_archived {
        reasons.push("terminal-or-archived".to_string());
    } else if is_ready {
        reasons.push("dependencies-resolved".to_string());
    } else if is_blocked {
        reasons.push("blocked-by-dependencies".to_string());
    } else {
        reasons.push("status-not-initial".to_string());
    }
    if hidden_or_missing > 0 {
        reasons.push("hidden-or-missing-dependencies".to_string());
    }
    reasons.push(
        match input.authorization {
            AuthorizationVerdict::Allowed => "authorized",
            AuthorizationVerdict::Denied => "not-authorized",
            AuthorizationVerdict::LocalUnverified => "local-profile-unverified",
        }
        .to_string(),
    );
    reasons.push(
        match claim_state.as_str() {
            "free" => "no-confirmed-reservation",
            "held-by-you" => "held-by-you",
            "held-by-other" => "held-by-other",
            "expired" => "lease-expired",
            "released" => "reservation-released",
            "quarantined" => "quarantined-unresolved-operations",
            _ => "reservation-unknown",
        }
        .to_string(),
    );
    if freshness == "stale" {
        reasons.push("canonical-revision-moved".to_string());
    }

    let resume_condition = if terminal_or_archived {
        "none; task is terminal or archived"
    } else if claim_state == "quarantined" {
        "reconcile unresolved operations before any successor claim"
    } else if input.authorization == AuthorizationVerdict::Denied {
        "obtain write authorization for this task"
    } else if freshness == "stale" {
        "re-read the canonical revision and re-claim"
    } else if !visible_blocking.is_empty() {
        "finish blocking dependencies first"
    } else if hidden_or_missing > 0 {
        "resolve visibility of hidden or missing dependencies"
    } else if claim_state == "held-by-other" {
        "wait for holder release or lease expiry, then claim"
    } else if claim_state == "unknown" {
        "compose the effective claim provider for this scope"
    } else if eligible {
        "may claim now; a confirmed claim is still required before mutating"
    } else {
        "move the task to its initial status"
    };

    let dependents = dependents_impact(&task.id, input.visible_tasks, config);
    EligibilityReport {
        task_id: task.id.clone(),
        status: task.status.clone(),
        is_ready,
        is_blocked: !terminal_or_archived && is_blocked,
        visible_blocking_dependencies: visible_blocking,
        hidden_or_missing_dependencies: hidden_or_missing,
        authorization: input.authorization.as_str().to_string(),
        claim_state,
        claim_holder_subject,
        claim_generation,
        lease_expires_at_unix,
        provider: input.provider.clone(),
        claim_scope_visibility: input.claim_scope_visibility.clone(),
        delegation_supported: hodei_boards_core::provider_supports_verified_delegation(
            &input.provider,
        ),
        freshness,
        eligible,
        reasons,
        resume_condition: resume_condition.to_string(),
        dependents_count: dependents.len(),
        dependents,
        suggestion_does_not_reserve: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::{eligibility_json, render_eligibility_plain, CLAIM_SCOPE_LOCAL};
    use hodei_boards_core::{PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE};

    fn local(subject: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        }
    }

    fn task(id: &str, status: &str, dependencies: &[&str]) -> Task {
        Task {
            id: id.to_string(),
            title: format!("Title {id}"),
            status: status.to_string(),
            dependencies: dependencies.iter().map(|value| value.to_string()).collect(),
            ..Task::default()
        }
    }

    fn config() -> BacklogConfig {
        BacklogConfig {
            statuses: vec!["To Do".to_string(), "Done".to_string()],
            task_prefix: Some("TASK".to_string()),
            ..BacklogConfig::default()
        }
    }

    #[test]
    fn diamond_impact_counts_each_dependent_once() {
        let config = config();
        let tasks = vec![
            task("TASK-1", "To Do", &[]),
            task("TASK-2", "To Do", &["TASK-1"]),
            task("TASK-3", "To Do", &["TASK-1"]),
            task("TASK-4", "To Do", &["TASK-2", "TASK-3"]),
        ];
        let impact = dependents_impact("TASK-1", &tasks, &config);
        assert_eq!(impact, vec!["TASK-2", "TASK-3", "TASK-4"]);
        // One pending diamond branch keeps TASK-4 not ready.
        let report = explain_eligibility(EligibilityInput {
            task: &tasks[3],
            visible_tasks: &tasks,
            config: &config,
            claim: ClaimLookup::Known(None),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_LOCAL.to_string(),
            authorization: AuthorizationVerdict::LocalUnverified,
            requesting_principal: None,
            now_unix: 100,
            current_revision: None,
            expose_holder: true,
        });
        assert!(!report.is_ready && report.is_blocked, "{report:?}");
        assert!(!report.eligible);
        assert_eq!(report.dependents_count, 0);
    }

    #[test]
    fn ready_is_not_free_when_a_holder_is_live() {
        let config = config();
        let tasks = vec![task("TASK-1", "To Do", &[])];
        let held = ClaimRecord {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation: 3,
            lease_expires_at_unix: 9_999,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
            session_id: None,
        };
        let report = explain_eligibility(EligibilityInput {
            task: &tasks[0],
            visible_tasks: &tasks,
            config: &config,
            claim: ClaimLookup::Known(Some(held)),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_LOCAL.to_string(),
            authorization: AuthorizationVerdict::Allowed,
            requesting_principal: Some(local("bob")),
            now_unix: 100,
            current_revision: None,
            expose_holder: true,
        });
        assert!(report.is_ready, "baseline readiness holds: {report:?}");
        assert!(!report.eligible, "ready does not mean free: {report:?}");
        assert_eq!(report.claim_state, "held-by-other");
        assert!(report.suggestion_does_not_reserve);
        assert!(!report.delegation_supported);
    }

    #[test]
    fn hidden_dependencies_are_counted_never_named() {
        let config = config();
        let visible = vec![task("TASK-1", "To Do", &["TASK-9-secret", "TASK-2"])];
        let report = explain_eligibility(EligibilityInput {
            task: &visible[0],
            visible_tasks: &visible,
            config: &config,
            claim: ClaimLookup::Known(None),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            claim_scope_visibility: CLAIM_SCOPE_LOCAL.to_string(),
            authorization: AuthorizationVerdict::Allowed,
            requesting_principal: None,
            now_unix: 100,
            current_revision: None,
            expose_holder: true,
        });
        assert_eq!(report.hidden_or_missing_dependencies, 2);
        assert!(!report.is_ready && !report.eligible);
        let rendered = format!("{report:?}{}", render_eligibility_plain(&report));
        let _ = eligibility_json(&report);
        assert!(!rendered.contains("TASK-9-secret"), "{rendered}");
        assert!(!rendered.contains("TASK-2"), "{rendered}");
    }

    fn record(status: &str, lease: i64, quarantined: bool, unresolved: u64) -> ClaimRecord {
        ClaimRecord {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: status.to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation: 7,
            lease_expires_at_unix: lease,
            observed_revision: None,
            quarantined,
            unresolved_operations: unresolved,
            session_id: None,
        }
    }

    /// HDB-349: the four-field summary list projections read must
    /// carry exactly the claim dimension the full explanation
    /// reports, in every state, for the asking principal and for
    /// no principal (the list carries no requesting principal).
    #[test]
    fn claim_summary_fields_match_the_explain_eligibility_dimension() {
        let tasks = vec![task("TASK-1", "To Do", &[])];
        let cases: Vec<(ClaimLookup, Option<VerifiedPrincipal>, bool, &str)> = vec![
            (ClaimLookup::Unknown, None, true, "unknown"),
            (ClaimLookup::Known(None), None, true, "free"),
            (
                ClaimLookup::Known(Some(record("active", 9_999, false, 0))),
                None,
                true,
                "held-by-other",
            ),
            (
                ClaimLookup::Known(Some(record("active", 9_999, false, 0))),
                Some(local("alice")),
                true,
                "held-by-you",
            ),
            (
                ClaimLookup::Known(Some(record("active", 9_999, false, 0))),
                Some(local("bob")),
                true,
                "held-by-other",
            ),
            (
                ClaimLookup::Known(Some(record("active", 100, false, 0))),
                None,
                true,
                "expired",
            ),
            (
                ClaimLookup::Known(Some(record("released", 9_999, false, 0))),
                None,
                true,
                "released",
            ),
            (
                ClaimLookup::Known(Some(record("active", 9_999, true, 0))),
                None,
                true,
                "quarantined",
            ),
            (
                ClaimLookup::Known(Some(record("released", 9_999, false, 2))),
                None,
                true,
                "quarantined",
            ),
        ];
        for (claim, principal, expose_holder, expected_state) in cases {
            let fields = claim_summary_fields(&claim, principal.as_ref(), expose_holder, 100);
            let report = explain_eligibility(EligibilityInput {
                task: &tasks[0],
                visible_tasks: &tasks,
                config: &config(),
                claim: claim.clone(),
                provider: PROVIDER_COMPATIBLE_FILE.to_string(),
                claim_scope_visibility: CLAIM_SCOPE_LOCAL.to_string(),
                authorization: AuthorizationVerdict::Allowed,
                requesting_principal: principal.clone(),
                now_unix: 100,
                current_revision: None,
                expose_holder,
            });
            assert_eq!(fields.0, expected_state, "{claim:?}");
            assert_eq!(
                (fields.0.clone(), fields.1.clone(), fields.2, fields.3),
                (
                    report.claim_state.clone(),
                    report.claim_holder_subject.clone(),
                    report.claim_generation,
                    report.lease_expires_at_unix,
                ),
                "{claim:?} principal={principal:?}"
            );
        }
        // An undisclosed holder hides the subject but keeps the
        // generation and lease, exactly as the report does.
        let held = ClaimLookup::Known(Some(record("active", 9_999, false, 0)));
        let (state, holder, generation, lease) = claim_summary_fields(&held, None, false, 100);
        assert_eq!(state, "held-by-other");
        assert_eq!(holder, None);
        assert_eq!((generation, lease), (Some(7), Some(9_999)));
    }
}
