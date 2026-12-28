//! Fabric adapter publication tests: declared publications
//! assessed by custody without downloads, and criterion
//! traceability where a green run still never accepts.

use super::*;

#[tokio::test]
async fn publication_stays_declared_until_custody_and_never_accredits() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-pub", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-pub").await.expect("register");
    fabric
        .link_run("exec-pub", "run-1", "observed")
        .await
        .expect("link");

    // No custody capability in this fixture: declared-unverified.
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    fabric
        .observe_all("exec-pub", &driver, 10, 10)
        .await
        .expect("observe all");
    let custody_report = fabric
        .refresh_custody("exec-pub", &driver)
        .await
        .expect("custody absent");
    assert!(!custody_report.capability_available);

    let status = fabric
        .refresh_status("exec-pub", &driver)
        .await
        .expect("status");
    assert_eq!(status.state, "snapshot");
    assert_eq!(status.revision.as_deref(), Some("f5.abc123"));

    let projection = fabric.projection("exec-pub").await.expect("projection");
    assert_eq!(projection.publications.len(), 1);
    let publication = &projection.publications[0];
    assert_eq!(publication.availability.as_str(), "declared-unverified");
    assert!(!publication.accredits_criterion);
    assert_eq!(publication.members.len(), 2);
    assert_eq!(publication.members[0].custody_matched, None);
    assert_eq!(projection.publication_evidence.len(), 1);
    let record = &projection.publication_evidence[0];
    assert_eq!(record.knowledge_class.as_str(), "declared");
    assert_eq!(record.result.expect("result").as_str(), "not-run");
    // Status edges travel with the projection coverage.
    assert_eq!(projection.coverage.status_uncovered_through, Some(3));
    assert!(projection
        .coverage
        .reasons
        .iter()
        .any(|reason| reason == "status-uncovered-through"));
    assert!(projection.coverage.partial);

    // Partial custody (one member sealed, more held): still missing.
    let partial_custody = serde_json::json!({
        "sealed": [{"name": "index.html", "digest": format!("sha256:{REVISION}"), "size_bytes": 10}],
        "held": ["data.json"],
        "takes_more": true,
        "expired": false
    });
    let partial_driver =
        JsonFixtureFabricDriver::from_json(&fixture_value(Some(partial_custody))).expect("partial");
    let report = fabric
        .refresh_custody("exec-pub", &partial_driver)
        .await
        .expect("partial custody");
    assert!(report.capability_available);
    assert_eq!(report.sealed_count, 1);
    assert!(report.takes_more);
    let projection = fabric
        .projection("exec-pub")
        .await
        .expect("projection partial");
    let publication = &projection.publications[0];
    assert_eq!(publication.availability.as_str(), "custody-missing");
    assert_eq!(publication.members[0].custody_matched, Some(true));
    assert_eq!(publication.members[1].custody_matched, Some(false));
    assert!(publication
        .limitations
        .iter()
        .any(|note| note.starts_with("custody-missing-members:data.json")));

    // Full custody seals availability — and still accredits nothing.
    let full_custody = serde_json::json!({
        "sealed": [
            {"name": "index.html", "digest": REVISION, "size_bytes": 10},
            {"name": "data.json", "digest": format!("sha256:{SHA_B}"), "size_bytes": 20}
        ],
        "held": [],
        "takes_more": false,
        "expired": false
    });
    let full_driver =
        JsonFixtureFabricDriver::from_json(&fixture_value(Some(full_custody))).expect("full");
    fabric
        .refresh_custody("exec-pub", &full_driver)
        .await
        .expect("full custody");
    let projection = fabric
        .projection("exec-pub")
        .await
        .expect("projection full");
    let publication = &projection.publications[0];
    assert_eq!(publication.availability.as_str(), "custody-sealed");
    assert!(!publication.accredits_criterion);
    let record = &projection.publication_evidence[0];
    let derived = hodei_boards_core::derive_support_state(record, true, |_| {
        hodei_boards_core::ArtifactState::Available
    });
    assert!(!derived.fulfills());

    // Listing publications never downloaded bytes and never called
    // an invented RPC: the driver log holds only real proto verbs.
    for driver in [&driver, &partial_driver, &full_driver] {
        for call in driver.calls().await {
            assert!(
                call.starts_with("ObserveRun:")
                    || call.starts_with("GetRunStatus:")
                    || call.starts_with("ReadCustody")
                    || call.starts_with("StartRun:")
                    || call.starts_with("StartReexecutableRun:"),
                "unexpected driver call {call}"
            );
            assert!(!call.contains("Artifact"), "{call}");
            assert!(!call.contains("ListReports"), "{call}");
        }
    }
    // The second status refresh sent the held revision.
    assert!(driver
        .calls()
        .await
        .iter()
        .any(|call| call == "GetRunStatus:none"));
}

#[tokio::test]
async fn trace_follows_criterion_revision_execution_and_artifact_references() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-trace1", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-trace1").await.expect("register");
    fabric
        .link_run("exec-trace1", "run-1", "observed")
        .await
        .expect("link");
    // Controlled-environment result: hermetic fixture driver
    // plus full custody, replayed through the real service.
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    fabric
        .observe_all("exec-trace1", &driver, 10, 10)
        .await
        .expect("observe all");
    fabric
        .refresh_status("exec-trace1", &driver)
        .await
        .expect("status");
    let full_custody = serde_json::json!({
        "sealed": [
            {"name": "index.html", "digest": REVISION, "size_bytes": 10},
            {"name": "data.json", "digest": format!("sha256:{SHA_B}"), "size_bytes": 20}
        ],
        "held": [],
        "takes_more": false,
        "expired": false
    });
    let full_driver =
        JsonFixtureFabricDriver::from_json(&fixture_value(Some(full_custody))).expect("full");
    fabric
        .refresh_custody("exec-trace1", &full_driver)
        .await
        .expect("custody");

    let context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    // `trace` takes no driver: composing the chain cannot
    // consult Fabric again, let alone download artifacts.
    let calls_before = full_driver.calls().await.len() + driver.calls().await.len();
    let trace = fabric.trace("exec-trace1", &context).await.expect("trace");
    let calls_after = full_driver.calls().await.len() + driver.calls().await.len();
    assert_eq!(calls_before, calls_after);
    for call in driver
        .calls()
        .await
        .iter()
        .chain(full_driver.calls().await.iter())
    {
        assert!(!call.contains("Artifact"), "{call}");
        assert!(!call.contains("Download"), "{call}");
    }

    // Criterion leg.
    assert_eq!(trace.task_id, "HDB-1");
    assert_eq!(trace.criterion_hash, criterion_identity("Criterion holds"));
    assert_eq!(trace.criterion_text, "Criterion holds");
    // Revision legs: task revision from the mapping, code
    // revision from the GIT3 confirmed push.
    assert_eq!(trace.task_revision, REVISION);
    assert_eq!(trace.confirmed_commit.as_deref(), Some(COMMIT_A));
    assert_eq!(trace.confirmed_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(trace.push_state.as_deref(), Some("confirmed"));
    assert_eq!(trace.superseded_by, None);
    // Execution leg.
    assert_eq!(trace.request_id, "exec-trace1");
    assert_eq!(trace.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(trace.execution_state.as_deref(), Some("running"));
    assert_eq!(trace.status_revision.as_deref(), Some("f5.abc123"));
    // Artifact leg: references only, custody-sealed, with its
    // AG-03 evidence record enriched to the confirmed commit.
    assert_eq!(trace.publications.len(), 1);
    let publication = &trace.publications[0];
    assert_eq!(publication.publication_id.as_deref(), Some("pub-1"));
    assert_eq!(publication.outcome, "published");
    assert_eq!(publication.availability, "custody-sealed");
    assert!(!publication.accredits_criterion);
    assert_eq!(publication.members.len(), 2);
    assert_eq!(publication.members[0].rel_path, "index.html");
    assert_eq!(publication.members[0].sha256, REVISION);
    assert_eq!(publication.members[0].size_bytes, 10);
    assert_eq!(publication.members[1].rel_path, "data.json");
    assert_eq!(publication.members[1].sha256, SHA_B);
    let record = &publication.evidence_record;
    assert!(record.id.starts_with("fabric-pub-"), "{}", record.id);
    assert_eq!(
        record.artifacts,
        vec!["fabric-run:run-1/publication:pub-1".to_string()]
    );
    assert_eq!(record.code_revision.as_deref(), Some(COMMIT_A));
    assert_eq!(record.task_revision.as_deref(), Some(REVISION));
    assert_eq!(record.result.map(|result| result.as_str()), Some("not-run"));
    // GIT4 composition over the enriched record: a captured
    // rewrite superseding COMMIT_A makes its rewrite status
    // superseded, exactly as evidence freshness derives.
    let rewrites = vec![RewritePair {
        old_commit: COMMIT_A.to_string(),
        new_commit: COMMIT_B.to_string(),
    }];
    assert!(evidence_rewrite_status(record, &rewrites).is_superseded());
    // Currency and non-acceptance.
    assert!(trace.speaks_for_current_revision);
    assert!(trace.reasons.is_empty(), "{:?}", trace.reasons);
    assert!(!trace.accredits_criterion);
    assert!(!trace.task_accepted);
    assert!(trace.acceptance_note.contains("never-accepts"));
    let derived = hodei_boards_core::derive_support_state(record, true, |_| {
        hodei_boards_core::ArtifactState::Available
    });
    assert_ne!(derived.as_str(), "verified");
    assert!(!derived.fulfills());
}

#[tokio::test]
async fn duplicate_and_late_results_never_replace_current_evidence() {
    let (executions, _store, fabric) = services();
    let current_projection = base_projection(
        &executions,
        &fabric,
        "exec-cur",
        None,
        "run-1",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-1",
            "run-1",
        ),
    )
    .await;
    let old_revision = old_task_revision();
    let late_projection = base_projection(
        &executions,
        &fabric,
        "exec-late",
        Some(&old_revision),
        "run-0",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-0",
            "run-0",
        ),
    )
    .await;

    let current_context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let late_context = trace_context(&old_revision, COMMIT_OLD, COMMIT_OLD, Vec::new());
    let current = build_fabric_trace(&current_projection, &current_context).expect("current");
    let late = build_fabric_trace(&late_projection, &late_context).expect("late");
    // Rebuilding the same trace is exact: duplication at the
    // source composes to the same references, never new ones.
    assert_eq!(
        build_fabric_trace(&current_projection, &current_context).expect("again"),
        current
    );
    assert!(current.speaks_for_current_revision);
    // Built under its own contemporaneous context the late
    // trace spoke for its revision then; lateness is judged
    // by the repeat view under the current context below.
    assert!(late.speaks_for_current_revision);
    assert_eq!(late.confirmed_commit.as_deref(), Some(COMMIT_OLD));
    assert_eq!(late.task_revision, old_revision);

    // Late first, then current twice: the duplicate collapses
    // and the current trace is still the selected one.
    let view = build_fabric_repeat_view(
        &[late.clone(), current.clone(), current.clone()],
        &current_context,
    );
    assert_eq!(view.duplicates_collapsed, 1);
    assert_eq!(view.current.len(), 1);
    assert_eq!(view.current[0].request_id, "exec-cur");
    assert!(view.repeat_needed.is_empty());
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].request_id, "exec-late");
    assert!(!view.history[0].speaks_for_current_revision);
    assert!(view.history[0]
        .reasons
        .iter()
        .any(|reason| reason == "stale-task-revision"));
    assert_eq!(
        view.history[0].publications[0].publication_id.as_deref(),
        Some("pub-0")
    );

    // Current first, late last: arrival order never lets the
    // late result substitute the current evidence either.
    let reversed = build_fabric_repeat_view(&[current, late], &current_context);
    assert_eq!(reversed.current.len(), 1);
    assert_eq!(reversed.current[0].request_id, "exec-cur");
    assert_eq!(reversed.duplicates_collapsed, 0);
    assert!(reversed.repeat_needed.is_empty());
}

#[tokio::test]
async fn failed_execution_preserves_its_specific_diagnostic() {
    let (executions, _store, fabric) = services();
    let reason = "stage-1 compile failed: E0425 cannot find value `mode` in scope";
    let projection = base_projection(
        &executions,
        &fabric,
        "exec-fail",
        None,
        "run-1",
        "failed",
        trace_publication(
            FabricReportOutcome::Failed,
            FabricAvailability::PublicationFailed,
            Some(reason),
            "pub-failed",
            "run-1",
        ),
    )
    .await;
    let context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let trace = build_fabric_trace(&projection, &context).expect("trace");
    assert_eq!(trace.execution_state.as_deref(), Some("failed"));
    assert!(!trace.speaks_for_current_revision);
    assert_eq!(trace.publications[0].outcome, "failed");
    assert_eq!(trace.publications[0].reason.as_deref(), Some(reason));
    // The specific diagnostic survives verbatim in both the
    // preserved diagnostics and the blocking reason — never
    // collapsed into a generic failure.
    assert!(trace.diagnostics.iter().any(|note| note == reason));
    assert!(
        trace
            .reasons
            .iter()
            .any(|blocking| blocking.contains("E0425")),
        "{:?}",
        trace.reasons
    );
    assert!(trace.publications[0]
        .evidence_record
        .note
        .as_ref()
        .expect("note")
        .contains("outcome=failed"));

    let view = build_fabric_repeat_view(&[trace], &context);
    assert!(view.current.is_empty());
    assert_eq!(view.repeat_needed.len(), 1);
    let entry = &view.repeat_needed[0];
    assert_eq!(entry.criterion_hash, criterion_identity("Criterion holds"));
    assert!(
        entry
            .reasons
            .iter()
            .any(|blocking| blocking.contains("E0425")),
        "{:?}",
        entry.reasons
    );
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "fabric-run:run-1"));
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "publication:pub-failed"));
}

#[tokio::test]
async fn green_run_never_accepts_and_change_names_what_to_repeat() {
    let (executions, _store, fabric) = services();
    let projection = base_projection(
        &executions,
        &fabric,
        "exec-green",
        None,
        "run-1",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-1",
            "run-1",
        ),
    )
    .await;
    let before = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let green = build_fabric_trace(&projection, &before).expect("green trace");
    assert!(green.speaks_for_current_revision);
    // Green, sealed and current — and still not an acceptance:
    // the task is accepted only by a Boards criterion decision.
    assert!(!green.task_accepted);
    assert!(!green.accredits_criterion);
    assert!(!green.publications[0].accredits_criterion);
    assert!(green.acceptance_note.contains("Boards criterion decision"));
    let derived = hodei_boards_core::derive_support_state(
        &green.publications[0].evidence_record,
        true,
        |_| hodei_boards_core::ArtifactState::Available,
    );
    assert_ne!(derived.as_str(), "verified");
    assert!(!derived.fulfills());

    // After the change: COMMIT_A was rewritten to COMMIT_B and
    // B is the current confirmed commit. The same trace,
    // re-evaluated under the new context, no longer speaks for
    // current, and the repeat view names the criterion from
    // references alone — run, publication and member digest,
    // with no artifact bytes involved.
    let after = trace_context(
        REVISION,
        COMMIT_B,
        COMMIT_B,
        vec![RewritePair {
            old_commit: COMMIT_A.to_string(),
            new_commit: COMMIT_B.to_string(),
        }],
    );
    let view = build_fabric_repeat_view(&[green], &after);
    assert!(view.current.is_empty());
    assert_eq!(view.repeat_needed.len(), 1);
    let entry = &view.repeat_needed[0];
    assert_eq!(entry.task_id, "HDB-1");
    assert_eq!(entry.criterion_hash, criterion_identity("Criterion holds"));
    assert_eq!(entry.criterion_text, "Criterion holds");
    assert!(
        entry
            .reasons
            .iter()
            .any(|reason| *reason == format!("superseded-by-rewrite:{COMMIT_B}")),
        "{:?}",
        entry.reasons
    );
    assert!(
        entry
            .reasons
            .iter()
            .any(|reason| reason == "stale-code-revision"),
        "{:?}",
        entry.reasons
    );
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "fabric-run:run-1"));
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "publication:pub-1"));
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| { *reference == format!("member:index.html@{REVISION}") }));
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].superseded_by.as_deref(), Some(COMMIT_B));
    assert!(!view.history[0].speaks_for_current_revision);
    assert!(!view.history[0].task_accepted);
}

/// Adversarial deduplication (HDB-94 review): sharing request,
/// run and publication identities is not enough to collapse.
/// Only an exact re-delivery collapses; a differing snapshot —
/// outcome changed to failed, or only the execution state
/// changed to failed — is preserved with its diagnostic
/// consultable, and never replaces the current trace.
#[tokio::test]
async fn non_identical_snapshots_of_same_run_are_never_collapsed() {
    let (executions, _store, fabric) = services();
    let published_projection = base_projection(
        &executions,
        &fabric,
        "exec-dupkey",
        None,
        "run-1",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-1",
            "run-1",
        ),
    )
    .await;
    let context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let published = build_fabric_trace(&published_projection, &context).expect("published");
    assert!(published.speaks_for_current_revision);

    // Exact re-delivery still collapses to one.
    let exact = build_fabric_repeat_view(&[published.clone(), published.clone()], &context);
    assert_eq!(exact.duplicates_collapsed, 1);
    assert_eq!(exact.current.len(), 1);
    assert!(exact.history.is_empty());
    assert!(exact.repeat_needed.is_empty());

    // Same request/run/publication, outcome changed to failed
    // with its specific reason: not a duplicate. The published
    // snapshot stays current; the failed one stays retrievable
    // in history with its diagnostic intact.
    let reason = "stage-2 publish failed: E503 custody writer unavailable";
    let mut failed_outcome_projection = published_projection.clone();
    let (reference, record) = trace_publication(
        FabricReportOutcome::Failed,
        FabricAvailability::PublicationFailed,
        Some(reason),
        "pub-1",
        "run-1",
    );
    failed_outcome_projection.publications = vec![reference];
    failed_outcome_projection.publication_evidence = vec![record];
    let failed_outcome =
        build_fabric_trace(&failed_outcome_projection, &context).expect("failed outcome");
    let view = build_fabric_repeat_view(&[published.clone(), failed_outcome], &context);
    assert_eq!(view.duplicates_collapsed, 0);
    assert_eq!(view.current.len(), 1);
    assert_eq!(view.current[0].publications[0].outcome, "published");
    assert!(view.repeat_needed.is_empty());
    assert_eq!(view.history.len(), 1);
    let failed_history = &view.history[0];
    assert_eq!(failed_history.publications[0].outcome, "failed");
    assert_eq!(
        failed_history.publications[0].reason.as_deref(),
        Some(reason)
    );
    assert!(failed_history.diagnostics.iter().any(|note| note == reason));
    assert!(!failed_history.speaks_for_current_revision);

    // Same identities again, only the execution state changed
    // to failed (publication still published): still not a
    // duplicate, current stays the succeeded snapshot, and the
    // failed state with its diagnostic remains in history.
    let mut failed_state_projection = published_projection.clone();
    failed_state_projection
        .status
        .as_mut()
        .expect("status")
        .state = "failed".to_string();
    let failed_state =
        build_fabric_trace(&failed_state_projection, &context).expect("failed state");
    let view = build_fabric_repeat_view(&[published, failed_state], &context);
    assert_eq!(view.duplicates_collapsed, 0);
    assert_eq!(view.current.len(), 1);
    assert_eq!(
        view.current[0].execution_state.as_deref(),
        Some("succeeded")
    );
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].execution_state.as_deref(), Some("failed"));
    assert!(view.history[0]
        .diagnostics
        .iter()
        .any(|note| note == "execution-state:failed"));
    assert!(view.history[0]
        .reasons
        .iter()
        .any(|reason| reason == "execution-failed:failed"));
    assert!(!view.history[0].speaks_for_current_revision);
    assert!(view.repeat_needed.is_empty());
}
