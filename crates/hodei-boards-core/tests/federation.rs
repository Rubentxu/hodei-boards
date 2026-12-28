//! Characterization of the federation path for an incomplete source
//! and an old revision, through the public core API only (HDB-158).
//!
//! An incomplete source (a selective-clone cut that cannot resolve
//! its whole closure, or a fetch page that did not answer completely)
//! must report partial coverage and never present unresolved tasks as
//! resolved. An old revision (a stale observation, or an indexed
//! revision the origin has moved past) must be declared stale or
//! invalidated, affecting only the moved records and their dependents.
//! These outcomes are pinned here so the private-module extraction
//! keeps them equivalent.

use hodei_boards_core::federation::{
    build_status_view, check_owner_revision, index_decision, plan_index_refresh,
    plan_selective_clone, CoverageStatus, FederationModelError, GlobalWorkItemId, IndexDecision,
    LocalIndexEntry, ObservedIndexTask, RefCheck, SelectiveTaskNode, SourceFreshness,
    SourceRevision, SyncCursor, SyncCursorKey, SyncState, MAX_SELECTIVE_DEPTH,
};
use hodei_boards_core::registry::{
    AuthorityMode, BacklogSource, CanonicalLocation, SourceCapabilities, SourceId,
};

fn source() -> BacklogSource {
    BacklogSource::new(
        "hodei",
        "boards",
        "acme",
        SourceId::new("src-a").expect("source id"),
        CanonicalLocation::new("git+file:///tmp/src-a").expect("location"),
        AuthorityMode::Owner,
        SourceCapabilities::read_write(),
    )
    .expect("source")
}

fn gid(visible: &str) -> GlobalWorkItemId {
    GlobalWorkItemId::new(source().hrn().clone(), visible).expect("global id")
}

fn git_rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

fn node(visible: &str, deps: &[&str]) -> SelectiveTaskNode {
    SelectiveTaskNode::new(gid(visible), deps.iter().map(|dep| gid(dep)).collect())
}

fn visible(ids: &[GlobalWorkItemId]) -> Vec<&str> {
    ids.iter().map(|id| id.visible_id()).collect()
}

#[test]
fn incomplete_source_reports_partial_missing_and_outside_without_resolving_them() {
    // A -> B, C; B -> MISSING (absent), D; C -> E; D -> F; E -> G.
    let catalog = vec![
        node("A", &["B", "C"]),
        node("B", &["MISSING", "D"]),
        node("C", &["E"]),
        node("D", &["F"]),
        node("E", &["G"]),
        node("F", &[]),
        node("G", &[]),
    ];
    let cut = plan_selective_clone(&gid("A"), 2, &catalog, &[]).expect("cut");
    assert_eq!(cut.coverage(), CoverageStatus::Partial);
    assert_eq!(visible(cut.included()), vec!["A", "B", "C", "D", "E"]);
    // MISSING sits inside the requested depth but outside the
    // catalog; F and G sit beyond the depth-2 boundary. Neither is
    // resolved, and MISSING is not reclassified as outside.
    assert_eq!(visible(cut.missing()), vec!["MISSING"]);
    assert_eq!(visible(cut.outside_depth()), vec!["F", "G"]);
    for id in ["A", "B", "C", "D", "E"] {
        assert!(cut.is_resolved(&gid(id)), "{id} must be resolved");
    }
    for id in ["MISSING", "F", "G"] {
        assert!(!cut.is_resolved(&gid(id)), "{id} must stay unresolved");
    }

    // A deeper cut resolves F and G but still cannot satisfy MISSING,
    // so coverage stays partial instead of certifying completeness.
    let deep = plan_selective_clone(&gid("A"), 5, &catalog, &[]).expect("deep cut");
    assert_eq!(deep.coverage(), CoverageStatus::Partial);
    assert_eq!(visible(deep.missing()), vec!["MISSING"]);
    assert!(deep.outside_depth().is_empty());
    assert!(deep.is_resolved(&gid("F")));
    assert!(deep.is_resolved(&gid("G")));

    assert_eq!(
        plan_selective_clone(&gid("ZZZ"), 1, &catalog, &[]),
        Err(FederationModelError::InvalidSelectiveClone("rootNotFound"))
    );
    assert_eq!(
        plan_selective_clone(&gid("A"), MAX_SELECTIVE_DEPTH + 1, &catalog, &[]),
        Err(FederationModelError::InvalidSelectiveClone("depth"))
    );

    // An incomplete fetch page never certifies complete coverage,
    // even when the observation itself is fresh.
    let key =
        SyncCursorKey::new("acme", source().hrn().clone(), "refs/heads/main").expect("sync key");
    let incomplete = SyncCursor::new(key.clone(), 4, Some(git_rev(7)), None, 1_000, false, false);
    let fresh_incomplete = build_status_view(
        key.clone(),
        Some(&incomplete),
        0,
        0,
        None,
        0,
        true,
        1_010,
        3_600,
    );
    assert_eq!(fresh_incomplete.state(), SyncState::UpToDate);
    assert_eq!(fresh_incomplete.coverage(), CoverageStatus::Partial);

    let complete = SyncCursor::new(key.clone(), 4, Some(git_rev(7)), None, 1_000, true, false);
    let fresh_complete = build_status_view(
        key.clone(),
        Some(&complete),
        0,
        0,
        None,
        0,
        true,
        1_010,
        3_600,
    );
    assert_eq!(fresh_complete.state(), SyncState::UpToDate);
    assert_eq!(fresh_complete.coverage(), CoverageStatus::Complete);
}

#[test]
fn old_revision_is_stale_and_invalidates_only_affected_index_records() {
    let freshness = SourceFreshness::new(1_000);
    assert_eq!(freshness.age_seconds(8_200), 7_200);
    assert!(freshness.is_stale(8_200, 3_600));
    assert!(!freshness.is_stale(2_000, 3_600));
    assert_eq!(freshness.age_seconds(500), 0);

    // The same old observation, seen through the status view, is
    // declared stale with partial coverage; the observed revision
    // stays visible instead of being served as fresh.
    let old_rev = git_rev(7);
    let key =
        SyncCursorKey::new("acme", source().hrn().clone(), "refs/heads/main").expect("sync key");
    let cursor = SyncCursor::new(
        key.clone(),
        4,
        Some(old_rev.clone()),
        None,
        1_000,
        true,
        false,
    );
    let stale = build_status_view(key, Some(&cursor), 0, 0, None, 0, true, 8_200, 3_600);
    assert_eq!(stale.state(), SyncState::Stale);
    assert_eq!(stale.coverage(), CoverageStatus::Partial);
    assert!(stale.stale());
    assert_eq!(stale.age_seconds(), Some(7_200));
    assert_eq!(stale.remote_observed(), Some(&old_rev));

    // Indexed at the old revision, the origin has since moved: the
    // entry is invalidated, by revision and by digest alike, and an
    // owner-ref precondition over the old revision conflicts.
    let moved_rev = git_rev(8);
    assert_eq!(
        index_decision(Some((&old_rev, Some("digest"))), &old_rev, Some("digest")),
        IndexDecision::Fresh
    );
    assert_eq!(
        index_decision(Some((&old_rev, Some("digest"))), &moved_rev, Some("digest")),
        IndexDecision::Invalidated
    );
    assert_eq!(
        index_decision(Some((&old_rev, Some("digest"))), &old_rev, Some("other")),
        IndexDecision::Invalidated
    );
    assert_eq!(check_owner_revision(&old_rev, &old_rev), RefCheck::Proceed);
    assert_eq!(
        check_owner_revision(&old_rev, &moved_rev),
        RefCheck::Conflict {
            expected: old_rev.clone(),
            actual: moved_rev.clone(),
        }
    );

    // Refresh: B moved at the origin, so B and its dependent A
    // rebuild while C stays fresh and reusable.
    let graph = vec![node("A", &["B"]), node("B", &["C"]), node("C", &[])];
    let indexed = vec![
        LocalIndexEntry::new(gid("A"), git_rev(21), Some("digest-a".into()), 0, true),
        LocalIndexEntry::new(gid("B"), git_rev(22), Some("digest-b".into()), 0, true),
        LocalIndexEntry::new(gid("C"), git_rev(23), Some("digest-c".into()), 0, true),
    ];
    let observed_moved = vec![
        ObservedIndexTask::new(gid("A"), git_rev(21), Some("digest-a".into())),
        ObservedIndexTask::new(gid("B"), git_rev(99), Some("digest-b".into())),
        ObservedIndexTask::new(gid("C"), git_rev(23), Some("digest-c".into())),
    ];
    let plan = plan_index_refresh(&indexed, &observed_moved, &graph).expect("moved refresh");
    assert_eq!(visible(plan.invalidated()), vec!["A", "B"]);
    assert_eq!(visible(plan.fresh()), vec!["C"]);
    assert!(plan.missing().is_empty());
    assert!(plan.added().is_empty());

    // C vanished at the origin: C is missing and its transitive
    // dependents A and B are invalidated.
    let observed_vanished = vec![
        ObservedIndexTask::new(gid("A"), git_rev(21), Some("digest-a".into())),
        ObservedIndexTask::new(gid("B"), git_rev(22), Some("digest-b".into())),
    ];
    let plan = plan_index_refresh(&indexed, &observed_vanished, &graph).expect("vanished refresh");
    assert_eq!(visible(plan.missing()), vec!["C"]);
    assert_eq!(visible(plan.invalidated()), vec!["A", "B"]);
    assert!(plan.fresh().is_empty());

    let duplicated = vec![
        LocalIndexEntry::new(gid("A"), git_rev(21), None, 0, true),
        LocalIndexEntry::new(gid("A"), git_rev(22), None, 0, true),
    ];
    assert_eq!(
        plan_index_refresh(&duplicated, &[], &[]),
        Err(FederationModelError::InvalidIndex("duplicateTask"))
    );
}
