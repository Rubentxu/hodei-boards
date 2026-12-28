use super::*;
use hodei_hrn::Hrn;

use crate::registry::{
    AuthorityMode, BacklogSource, BoardView, CanonicalLocation, Project, SourceId,
};

fn source(account: &str, id: &str) -> BacklogSource {
    BacklogSource::new(
        "hodei",
        "boards",
        account,
        SourceId::new(id).expect("source id"),
        CanonicalLocation::new(format!("git+file:///tmp/{id}")).expect("location"),
        AuthorityMode::Owner,
        crate::registry::SourceCapabilities::read_write(),
    )
    .expect("source")
}

#[test]
fn same_visible_id_on_two_sources_has_distinct_global_identity() {
    let a = source("acme", "src-a");
    let b = source("acme", "src-b");
    let left = GlobalWorkItemId::new(a.hrn().clone(), "HDB-1").expect("left");
    let right = GlobalWorkItemId::new(b.hrn().clone(), "HDB-1").expect("right");
    assert_ne!(left, right);
    assert_ne!(left.canonical(), right.canonical());
    assert_eq!(left.visible_id(), right.visible_id());
    assert_eq!(
        GlobalWorkItemId::parse(&left.canonical()).expect("roundtrip"),
        left
    );
}

#[test]
fn revision_kinds_stay_distinct() {
    let git = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("git");
    let provider = SourceRevision::provider_generation("jira", "gen-7").expect("provider");
    assert_ne!(git, provider);
    assert!(git.is_git_sha());
    assert!(provider.is_provider_generation());
    assert_eq!(git.kind().as_str(), "git-sha");
    assert_eq!(provider.kind().as_str(), "provider-generation");
    assert!(SourceRevision::git_sha("not-hex", "HEAD").is_err());
    assert!(SourceRevision::provider_generation("jira", "").is_err());
}

#[test]
fn index_decision_invalidates_on_revision_or_content_change() {
    let first = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("rev");
    let second = SourceRevision::git_sha("fedcba9876543210", "HEAD").expect("rev");
    assert_eq!(
        index_decision(Some((&first, Some("digest"))), &first, Some("digest")),
        IndexDecision::Fresh
    );
    assert_eq!(
        index_decision(Some((&first, Some("digest"))), &second, Some("digest")),
        IndexDecision::Invalidated
    );
    assert_eq!(
        index_decision(Some((&first, Some("digest"))), &first, Some("other")),
        IndexDecision::Invalidated
    );
    assert_eq!(
        index_decision(None, &first, None),
        IndexDecision::Invalidated
    );
}

#[test]
fn advanced_ref_is_a_recoverable_conflict_and_equal_revision_proceeds() {
    let old = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("old");
    let moved = SourceRevision::git_sha("fedcba9876543210", "HEAD").expect("moved");
    assert_eq!(check_owner_revision(&old, &old), RefCheck::Proceed);
    assert_eq!(
        check_owner_revision(&old, &moved),
        RefCheck::Conflict {
            expected: old,
            actual: moved
        }
    );
}

#[test]
fn navigation_only_marks_planning_repository_editable() {
    let source = source("acme", "src-a");
    let repo = crate::registry::RepositoryBinding::new(
        "hodei",
        "boards",
        "acme",
        "code-a",
        CanonicalLocation::new("https://host/acme/code.git").expect("url"),
    )
    .expect("repo");
    let project = Project::new(
        "hodei",
        "boards",
        "acme",
        "proj",
        "Project",
        source.source_id().clone(),
        vec![repo],
    )
    .expect("project");
    let view = BoardView::new(
        "hodei",
        "boards",
        "acme",
        "main",
        "Main",
        project.hrn().clone(),
        source.source_id().clone(),
    )
    .expect("view");
    let entries = project_navigation(&project, &source, &[view]).expect("navigation");
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].kind(), NavigationKind::PlanningRepository);
    assert!(entries[0].editable());
    assert_eq!(entries[1].kind(), NavigationKind::CodeRepository);
    assert!(!entries[1].editable());
    assert_eq!(entries[2].kind(), NavigationKind::BoardView);
    assert!(!entries[2].editable());
}

fn sync_key(account: &str, id: &str, ref_name: &str) -> SyncCursorKey {
    let hrn: Hrn = format!("hrn:hodei:boards:global:{account}:BacklogSource/{id}")
        .parse()
        .expect("source hrn");
    SyncCursorKey::new(account, hrn, ref_name).expect("sync key")
}

fn git_rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

fn page(revision: SourceRevision, earliest: u64, events: Vec<RemoteEvent>) -> FetchPage {
    FetchPage::new(revision, None, earliest, events, true, 1_000).expect("page")
}

#[test]
fn second_fetch_without_changes_reapplies_nothing() {
    let key = sync_key("acme", "src-a", "refs/heads/main");
    let events = vec![
        RemoteEvent::upsert(1, "HDB-1", "doc-v1").expect("e1"),
        RemoteEvent::tombstone(2, "HDB-2").expect("e2"),
    ];
    let first = page(git_rev(1), 1, events.clone());
    assert_eq!(
        decide_fetch(None, &first).expect("first"),
        FetchDecision::Apply {
            events: events.clone(),
            duplicates_skipped: 0,
        }
    );
    let cursor = SyncCursor::new(key, 2, Some(git_rev(1)), None, 1_000, true, false);
    assert_eq!(
        decide_fetch(Some(&cursor), &first).expect("second"),
        FetchDecision::UpToDate {
            cursor_sequence: 2,
            duplicates_skipped: 2,
        }
    );
    // A later tombstone resumes exactly after the cursor.
    let third = page(
        git_rev(2),
        1,
        vec![
            events[0].clone(),
            events[1].clone(),
            RemoteEvent::tombstone(3, "HDB-1").expect("e3"),
        ],
    );
    assert_eq!(
        decide_fetch(Some(&cursor), &third).expect("third"),
        FetchDecision::Apply {
            events: vec![RemoteEvent::tombstone(3, "HDB-1").expect("e3")],
            duplicates_skipped: 2,
        }
    );
}

#[test]
fn cursor_jump_and_internal_gap_report_gap_with_contiguous_prefix() {
    let key = sync_key("acme", "src-a", "refs/heads/main");
    let cursor = SyncCursor::new(key, 2, Some(git_rev(1)), None, 1_000, true, false);
    // History jump: remote retained window starts at 10.
    let jumped = page(
        git_rev(9),
        10,
        vec![
            RemoteEvent::upsert(10, "HDB-9", "doc").expect("e10"),
            RemoteEvent::upsert(11, "HDB-10", "doc").expect("e11"),
        ],
    );
    assert_eq!(
        decide_fetch(Some(&cursor), &jumped).expect("jump"),
        FetchDecision::Gap {
            expected_next: 3,
            earliest_available: 10,
            prefix: Vec::new(),
            duplicates_skipped: 0,
        }
    );
    // Internal jump: prefix up to the gap stays applicable.
    let internal = page(
        git_rev(3),
        1,
        vec![
            RemoteEvent::upsert(3, "HDB-3", "doc").expect("e3"),
            RemoteEvent::upsert(5, "HDB-5", "doc").expect("e5"),
        ],
    );
    match decide_fetch(Some(&cursor), &internal).expect("internal") {
        FetchDecision::Gap {
            expected_next: 4,
            prefix,
            ..
        } => {
            assert_eq!(prefix.len(), 1);
            assert_eq!(prefix[0].sequence(), 3);
        }
        other => panic!("expected internal gap, got {other:?}"),
    }
}

#[test]
fn sync_key_rejects_cross_account_and_bad_pages() {
    let hrn: Hrn = "hrn:hodei:boards:global:acme:BacklogSource/src-a"
        .parse()
        .expect("hrn");
    assert!(SyncCursorKey::new("other", hrn.clone(), "refs/heads/main").is_err());
    assert!(SyncCursorKey::new("acme", hrn, "bad ref").is_err());
    assert!(RemoteEvent::upsert(0, "HDB-1", "doc").is_err());
    assert!(RemoteEvent::upsert(1, "bad id", "doc").is_err());
    assert!(RemoteEvent::upsert(1, "HDB-1", "").is_err());
    // Non-increasing sequences are an invalid page.
    let bad = FetchPage::new(
        git_rev(1),
        None,
        1,
        vec![
            RemoteEvent::upsert(2, "HDB-1", "a").expect("e2"),
            RemoteEvent::upsert(2, "HDB-2", "b").expect("e2b"),
        ],
        true,
        1_000,
    );
    assert!(bad.is_err());
}

#[test]
fn status_view_distinguishes_unknown_stale_behind_and_denied() {
    let key = sync_key("acme", "src-a", "refs/heads/main");
    let unknown = build_status_view(
        key.clone(),
        None,
        0,
        0,
        Some("boards:3".to_string()),
        2,
        true,
        1_000,
        3_600,
    );
    assert_eq!(unknown.state(), SyncState::Unknown);
    assert_eq!(unknown.coverage(), CoverageStatus::Unknown);
    assert_eq!(unknown.base_label(), Some("boards:3"));
    assert_eq!(unknown.pending_local(), 2);
    assert_eq!(unknown.age_seconds(), None);

    let cursor = SyncCursor::new(key.clone(), 4, Some(git_rev(7)), None, 1_000, true, false);
    let behind = build_status_view(
        key.clone(),
        Some(&cursor),
        3,
        1,
        Some("boards:3".to_string()),
        0,
        true,
        1_010,
        3_600,
    );
    assert_eq!(behind.state(), SyncState::Behind);
    assert_eq!(behind.coverage(), CoverageStatus::Complete);
    assert_eq!(behind.remote_observed(), Some(&git_rev(7)));
    assert_eq!(behind.age_seconds(), Some(10));
    assert_eq!(behind.staged_tombstones(), 1);

    let stale = build_status_view(
        key.clone(),
        Some(&cursor),
        0,
        0,
        None,
        0,
        true,
        1_000 + 7_200,
        3_600,
    );
    assert_eq!(stale.state(), SyncState::Stale);
    assert_eq!(stale.coverage(), CoverageStatus::Partial);
    assert!(stale.stale());

    let denied = build_status_view(
        key,
        Some(&cursor),
        4,
        0,
        Some("boards:3".to_string()),
        1,
        false,
        1_010,
        3_600,
    );
    assert_eq!(denied.state(), SyncState::PermissionDenied);
    assert_eq!(denied.coverage(), CoverageStatus::Unknown);
    assert_eq!(denied.remote_observed(), None);
    assert_eq!(denied.staged_upserts(), 0);
    assert_eq!(denied.cursor_sequence(), 0);
}

#[test]
fn external_reference_requires_owner_contract_shape() {
    let reference = ExternalReference::new("artifacts", "artifacts.reference@1", "artifact://abc")
        .expect("reference");
    assert_eq!(reference.owner_product(), "artifacts");
    assert!(ExternalReference::new("bad product", "contract", "ref").is_err());
    assert!(ExternalReference::new("artifacts", "contract", "with space").is_err());
}

fn gid(account: &str, visible: &str) -> GlobalWorkItemId {
    let src = source(account, "src-a");
    GlobalWorkItemId::new(src.hrn().clone(), visible).expect("global id")
}

fn node(visible: &str, deps: &[&str]) -> SelectiveTaskNode {
    SelectiveTaskNode::new(
        gid("acme", visible),
        deps.iter().map(|dep| gid("acme", dep)).collect(),
    )
}

#[test]
fn depth_two_cut_reports_partial_and_outside_dependency_unresolved() {
    // A -> B, C; B -> D; C -> E; D -> F; E -> G.
    let catalog = vec![
        node("A", &["B", "C"]),
        node("B", &["D"]),
        node("C", &["E"]),
        node("D", &["F"]),
        node("E", &["G"]),
        node("F", &[]),
        node("G", &[]),
    ];
    let cut = plan_selective_clone(&gid("acme", "A"), 2, &catalog, &[]).expect("cut");
    assert_eq!(cut.coverage(), CoverageStatus::Partial);
    assert_eq!(cut.depth(), 2);
    let included: Vec<&str> = cut
        .included()
        .iter()
        .map(|id| id.visible_id())
        .collect::<Vec<_>>();
    assert_eq!(included, vec!["A", "B", "C", "D", "E"]);
    let outside: Vec<&str> = cut
        .outside_depth()
        .iter()
        .map(|id| id.visible_id())
        .collect::<Vec<_>>();
    assert_eq!(outside, vec!["F", "G"]);
    assert!(cut.missing().is_empty());
    // Outside the cut is never resolved, however present in catalog.
    assert!(!cut.is_resolved(&gid("acme", "F")));
    assert!(!cut.is_resolved(&gid("acme", "G")));
    assert!(cut.is_resolved(&gid("acme", "D")));
    assert!(cut.is_resolved(&gid("acme", "A")));

    // Depth zero downloads only the root; depth three closes all.
    let shallow = plan_selective_clone(&gid("acme", "A"), 0, &catalog, &[]).expect("cut0");
    assert_eq!(shallow.included().len(), 1);
    assert_eq!(shallow.coverage(), CoverageStatus::Partial);
    assert!(!shallow.is_resolved(&gid("acme", "B")));
    let deep = plan_selective_clone(&gid("acme", "A"), 3, &catalog, &[]).expect("cut3");
    assert_eq!(deep.coverage(), CoverageStatus::Complete);
    assert_eq!(deep.included().len(), 7);
    assert!(deep.outside_depth().is_empty());
    assert!(deep.is_resolved(&gid("acme", "G")));
}

#[test]
fn missing_within_depth_and_bad_requests_are_not_resolved() {
    // A -> X (absent from catalog), B; B -> A (cycle back).
    let catalog = vec![node("A", &["X", "B"]), node("B", &["A"])];
    let cut = plan_selective_clone(&gid("acme", "A"), 2, &catalog, &[]).expect("cut");
    assert_eq!(cut.coverage(), CoverageStatus::Partial);
    assert_eq!(cut.missing().len(), 1);
    assert_eq!(cut.missing()[0].visible_id(), "X");
    assert!(!cut.is_resolved(&gid("acme", "X")));
    assert!(cut.is_resolved(&gid("acme", "B")));

    assert_eq!(
        plan_selective_clone(&gid("acme", "ZZZ"), 1, &catalog, &[]),
        Err(FederationModelError::InvalidSelectiveClone("rootNotFound"))
    );
    assert_eq!(
        plan_selective_clone(&gid("acme", "A"), MAX_SELECTIVE_DEPTH + 1, &catalog, &[]),
        Err(FederationModelError::InvalidSelectiveClone("depth"))
    );
    let duplicated = vec![node("A", &[]), node("A", &[])];
    assert_eq!(
        plan_selective_clone(&gid("acme", "A"), 0, &duplicated, &[]),
        Err(FederationModelError::InvalidSelectiveClone("duplicateTask"))
    );
}

#[test]
fn large_blob_is_deferred_and_checked_on_open() {
    let digest = "a".repeat(64);
    let small =
        DeferredBlobRef::new(gid("acme", "A"), "evidence/small.txt", 12, None).expect("small");
    let large = DeferredBlobRef::new(
        gid("acme", "A"),
        "evidence/big.bin",
        LARGE_BLOB_THRESHOLD_BYTES,
        Some(digest.clone()),
    )
    .expect("large");
    let outside =
        DeferredBlobRef::new(gid("acme", "F"), "evidence/x.bin", 5, None).expect("outside");
    assert!(!small.is_large());
    assert!(large.is_large());
    assert!(DeferredBlobRef::new(gid("acme", "A"), "bad locator", 1, None).is_err());
    assert!(DeferredBlobRef::new(gid("acme", "A"), "ok.bin", 1, Some("nope".into())).is_err());

    let catalog = vec![node("A", &["B"]), node("B", &["F"]), node("F", &[])];
    let cut = plan_selective_clone(
        &gid("acme", "A"),
        1,
        &catalog,
        &[large.clone(), small.clone(), outside],
    )
    .expect("cut");
    // F sits outside the depth-1 cut, so its blob is not planned.
    assert_eq!(cut.download_blobs(), std::slice::from_ref(&small));
    assert_eq!(cut.deferred_blobs(), std::slice::from_ref(&large));

    // Open-time reference check: fetch, proceed, and both mismatches.
    assert_eq!(
        check_blob_on_open(&large, None),
        BlobOpenDecision::NeedsFetch
    );
    let matching = ObservedBlob::new(LARGE_BLOB_THRESHOLD_BYTES, Some(digest.clone()));
    assert_eq!(
        check_blob_on_open(&large, Some(&matching)),
        BlobOpenDecision::Proceed
    );
    let edited_digest = ObservedBlob::new(LARGE_BLOB_THRESHOLD_BYTES, Some("b".repeat(64)));
    assert_eq!(
        check_blob_on_open(&large, Some(&edited_digest)),
        BlobOpenDecision::DigestMismatch {
            expected: digest.clone(),
            observed: "b".repeat(64),
        }
    );
    let edited_size = ObservedBlob::new(LARGE_BLOB_THRESHOLD_BYTES + 1, Some(digest.clone()));
    assert_eq!(
        check_blob_on_open(&large, Some(&edited_size)),
        BlobOpenDecision::SizeMismatch {
            expected: LARGE_BLOB_THRESHOLD_BYTES,
            observed: LARGE_BLOB_THRESHOLD_BYTES + 1,
        }
    );
    let no_digest = ObservedBlob::new(LARGE_BLOB_THRESHOLD_BYTES, None);
    assert_eq!(
        check_blob_on_open(&large, Some(&no_digest)),
        BlobOpenDecision::DigestMissing
    );
}

#[test]
fn external_edit_invalidates_only_affected_index_records() {
    let rev_a = git_rev(11);
    let rev_b = git_rev(12);
    let rev_c = git_rev(13);
    let indexed = vec![
        LocalIndexEntry::new(
            gid("acme", "A"),
            rev_a.clone(),
            Some("digest-a".into()),
            3,
            true,
        ),
        LocalIndexEntry::new(
            gid("acme", "B"),
            rev_b.clone(),
            Some("digest-b".into()),
            2,
            true,
        ),
        LocalIndexEntry::new(
            gid("acme", "C"),
            rev_c.clone(),
            Some("digest-c".into()),
            1,
            true,
        ),
        LocalIndexEntry::new(
            gid("acme", "G"),
            git_rev(17),
            Some("digest-g".into()),
            0,
            true,
        ),
    ];
    let observed = vec![
        // A unchanged, B edited externally (digest moved), C has
        // vanished from the origin view, D is new. G is unchanged.
        ObservedIndexTask::new(gid("acme", "A"), rev_a.clone(), Some("digest-a".into())),
        ObservedIndexTask::new(gid("acme", "B"), rev_b.clone(), Some("digest-b2".into())),
        ObservedIndexTask::new(gid("acme", "G"), git_rev(17), Some("digest-g".into())),
        ObservedIndexTask::new(gid("acme", "D"), git_rev(14), Some("digest-d".into())),
        ObservedIndexTask::new(gid("acme", "E"), git_rev(15), None),
    ];
    // G depends on A only, so the B edit and C vanishing reach nobody.
    let graph = vec![node("G", &["A"])];
    let plan = plan_index_refresh(&indexed, &observed, &graph).expect("refresh");
    fn visible(ids: &[GlobalWorkItemId]) -> Vec<&str> {
        ids.iter().map(|id| id.visible_id()).collect()
    }
    assert_eq!(visible(plan.fresh()), vec!["A", "G"]);
    assert_eq!(visible(plan.invalidated()), vec!["B"]);
    assert_eq!(visible(plan.missing()), vec!["C"]);
    assert_eq!(visible(plan.added()), vec!["D", "E"]);

    // Only B rebuilds: A and G entries answer from the index as-is.
    let index = LocalTaskIndex::build(indexed).expect("index");
    assert_eq!(
        index.get(&gid("acme", "A")).expect("A").content_digest(),
        Some("digest-a")
    );
    assert_eq!(
        index.get(&gid("acme", "G")).expect("G").revision(),
        &git_rev(17)
    );
    assert!(LocalTaskIndex::build(vec![
        LocalIndexEntry::new(gid("acme", "A"), rev_a, None, 0, true),
        LocalIndexEntry::new(gid("acme", "A"), rev_b, None, 0, true),
    ])
    .is_err());
}

#[test]
fn cold_and_hot_indexed_reads_match_direct_read_over_10k_tasks() {
    use std::time::Instant;

    const COUNT: usize = 10_000;
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_rank = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % 1_000
    };
    let mut tasks: Vec<LocalIndexEntry> = Vec::with_capacity(COUNT);
    for i in 0..COUNT {
        let visible = format!("T-{i:05}");
        tasks.push(LocalIndexEntry::new(
            gid("acme", &visible),
            git_rev(i as u64 + 1),
            Some(format!("digest-{i}")),
            next_rank(),
            i % 7 != 0,
        ));
    }

    // Cold: build the index from scratch, then read.
    let cold_start = Instant::now();
    let index = LocalTaskIndex::build(tasks.clone()).expect("cold build");
    let cold_read = index.read_ranked();
    let cold_elapsed = cold_start.elapsed();

    // Hot: read again over the already built index.
    let hot_start = Instant::now();
    let hot_read = index.read_ranked();
    let hot_elapsed = hot_start.elapsed();

    // Direct oracle: independent filter and sort over the slice.
    let direct_start = Instant::now();
    let mut direct: Vec<&LocalIndexEntry> = tasks.iter().filter(|entry| entry.readable()).collect();
    direct.sort_by(|a, b| {
        b.rank()
            .cmp(&a.rank())
            .then_with(|| a.id().canonical().cmp(&b.id().canonical()))
    });
    let direct_read: Vec<GlobalWorkItemId> =
        direct.iter().map(|entry| entry.id().clone()).collect();
    let direct_elapsed = direct_start.elapsed();

    eprintln!(
        "10k parity: cold={cold_elapsed:?} hot={hot_elapsed:?} direct={direct_elapsed:?} \
         ranked={}",
        cold_read.len()
    );
    assert_eq!(cold_read, direct_read);
    assert_eq!(hot_read, direct_read);
    // Every seventh task is unreadable in both paths.
    assert_eq!(cold_read.len(), COUNT - COUNT.div_ceil(7));
    assert_eq!(index.len(), COUNT);
    // Permitted sanity bound only; parity above is the oracle.
    assert!(cold_elapsed < std::time::Duration::from_secs(60));
    assert!(hot_elapsed < std::time::Duration::from_secs(60));

    // Hot refresh over unchanged observations invalidates nothing:
    // the built index is reused instead of rebuilt.
    let observed: Vec<ObservedIndexTask> = tasks
        .iter()
        .map(|entry| {
            ObservedIndexTask::new(
                entry.id().clone(),
                entry.revision().clone(),
                entry.content_digest().map(ToString::to_string),
            )
        })
        .collect();
    // No dependency edges declared: nothing propagates.
    let refresh = plan_index_refresh(&tasks, &observed, &[]).expect("hot refresh");
    assert_eq!(refresh.fresh().len(), COUNT);
    assert!(refresh.invalidated().is_empty());
    assert!(refresh.added().is_empty());
    assert!(refresh.missing().is_empty());
}

#[test]
fn external_edit_propagates_to_transitive_dependents_only() {
    // Chain A -> B -> C plus an unrelated D <- E branch.
    let graph = vec![
        node("A", &["B"]),
        node("B", &["C"]),
        node("C", &[]),
        node("D", &[]),
        node("E", &["D"]),
    ];
    let indexed: Vec<LocalIndexEntry> = ["A", "B", "C", "D", "E"]
        .iter()
        .enumerate()
        .map(|(n, visible)| {
            LocalIndexEntry::new(
                gid("acme", visible),
                git_rev(21 + n as u64),
                Some(format!("digest-{visible}")),
                0,
                true,
            )
        })
        .collect();
    fn visible(ids: &[GlobalWorkItemId]) -> Vec<&str> {
        ids.iter().map(|id| id.visible_id()).collect()
    }
    fn observed_like(
        indexed: &[LocalIndexEntry],
        edited: Option<&str>,
        omit: Option<&str>,
    ) -> Vec<ObservedIndexTask> {
        indexed
            .iter()
            .filter(|entry| Some(entry.id().visible_id()) != omit)
            .map(|entry| {
                let digest = if Some(entry.id().visible_id()) == edited {
                    Some("digest-edited".to_string())
                } else {
                    entry.content_digest().map(ToString::to_string)
                };
                ObservedIndexTask::new(entry.id().clone(), entry.revision().clone(), digest)
            })
            .collect()
    }

    // Editing C invalidates C and its transitive dependents B and
    // A, while the D/E branch stays fresh.
    let edited = observed_like(&indexed, Some("C"), None);
    let plan = plan_index_refresh(&indexed, &edited, &graph).expect("edited refresh");
    assert_eq!(visible(plan.invalidated()), vec!["A", "B", "C"]);
    assert_eq!(visible(plan.fresh()), vec!["D", "E"]);
    assert!(plan.missing().is_empty());
    assert!(plan.added().is_empty());

    // Vanishing C reports missing for C and invalidates A and B.
    let vanished = observed_like(&indexed, None, Some("C"));
    let plan = plan_index_refresh(&indexed, &vanished, &graph).expect("vanished refresh");
    assert_eq!(visible(plan.missing()), vec!["C"]);
    assert_eq!(visible(plan.invalidated()), vec!["A", "B"]);
    assert_eq!(visible(plan.fresh()), vec!["D", "E"]);

    // Editing the leaf D reaches only its dependent E.
    let leaf = observed_like(&indexed, Some("D"), None);
    let plan = plan_index_refresh(&indexed, &leaf, &graph).expect("leaf refresh");
    assert_eq!(visible(plan.invalidated()), vec!["D", "E"]);
    assert_eq!(visible(plan.fresh()), vec!["A", "B", "C"]);

    let duplicated_graph = vec![node("A", &[]), node("A", &[])];
    assert_eq!(
        plan_index_refresh(&indexed, &edited, &duplicated_graph),
        Err(FederationModelError::InvalidIndex("duplicateGraphTask"))
    );
}

#[test]
fn missing_within_depth_is_not_also_outside_the_cut() {
    // GHOST is absent from the catalog and referenced from the
    // deepest included level well inside the requested depth:
    // it is missing, and must not be reclassified as outside.
    let catalog = vec![node("A", &["GHOST", "B"]), node("B", &["GHOST"])];
    let cut = plan_selective_clone(&gid("acme", "A"), 2, &catalog, &[]).expect("cut");
    assert_eq!(cut.coverage(), CoverageStatus::Partial);
    assert_eq!(cut.missing().len(), 1);
    assert_eq!(cut.missing()[0].visible_id(), "GHOST");
    assert!(
        cut.outside_depth().is_empty(),
        "GHOST must not appear outside: {:?}",
        cut.outside_depth()
    );
    assert!(!cut.is_resolved(&gid("acme", "GHOST")));
    assert!(cut.is_resolved(&gid("acme", "B")));
}
