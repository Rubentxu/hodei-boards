//! Fabric adapter observation tests: mapping registration,
//! paginated observation with cursor resume, dedup and gaps,
//! start guards, refusal visibility and the CLI fabric flow.

use super::*;

#[tokio::test]
async fn register_preserves_distinct_references_and_replays_across_instances() {
    let (executions, store, fabric) = services();
    let request = sample_request("exec-reg", ExecutionRoute::Factory);
    issued(&executions, &request).await;

    let first = fabric.register("exec-reg").await.expect("register");
    assert!(!first.replayed);
    let mapping = &first.mapping;
    assert_eq!(mapping.request_id, "exec-reg");
    assert_eq!(mapping.identity, request.identity);
    assert_eq!(mapping.task_revision, request.task_revision);
    assert_eq!(mapping.criterion_hash, request.criterion.criterion_hash);
    assert_eq!(mapping.requester, request.requester);
    assert_eq!(mapping.effective_actor, request.effective_actor);
    assert_eq!(mapping.delegation, request.delegation);
    assert_eq!(mapping.work_order_ref, request.work_order_ref);
    assert_eq!(mapping.route, ExecutionRoute::Factory);
    assert_ne!(mapping.command_id, mapping.correlation);
    assert_eq!(mapping.correlation, "exec-reg");
    assert!(mapping.command_id.starts_with("boards-fabric-cmd-"));

    let replay = fabric.register("exec-reg").await.expect("replay");
    assert!(replay.replayed);
    assert_eq!(replay.mapping, first.mapping);

    // A fresh adapter over the same journal replays the same mapping.
    let source = executions.source_key().to_string();
    let executions2 = Arc::new(ExecutionService::new(store.clone(), source).expect("exec2"));
    let fabric2 =
        FabricService::new(executions2, store as Arc<dyn OperationStore>).expect("fabric2");
    let again = fabric2.register("exec-reg").await.expect("cross-instance");
    assert!(again.replayed);
    assert_eq!(again.mapping, first.mapping);

    // No issued request, no invented binding.
    assert_eq!(
        fabric.register("exec-unknown").await,
        Err(FabricServiceError::NotFound)
    );
    assert_eq!(fabric.mapping("exec-unknown").await.expect("none"), None);
}

#[tokio::test]
async fn observe_resumes_by_cursor_deduplicates_and_keeps_gap_visible() {
    let (executions, store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-obs", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-obs").await.expect("register");
    fabric
        .link_run("exec-obs", "run-1", "observed")
        .await
        .expect("link");

    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    let page1 = fabric
        .observe_page("exec-obs", &driver, 10)
        .await
        .expect("page1");
    assert_eq!(page1.status, "page");
    assert_eq!(page1.new_facts, 3);
    assert_eq!(page1.duplicates, 0);
    assert_eq!(page1.cursor_token.as_deref(), Some("tok-1"));
    assert!(page1.coverage.partial);
    assert!(page1.coverage.gaps.is_empty());

    // Fresh adapter instance over the same journal resumes at tok-1.
    let source = executions.source_key().to_string();
    let executions2 = Arc::new(ExecutionService::new(store.clone(), source).expect("exec2"));
    let fabric2 =
        FabricService::new(executions2, store as Arc<dyn OperationStore>).expect("fabric2");
    let driver2 = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver2");
    let page2 = fabric2
        .observe_page("exec-obs", &driver2, 10)
        .await
        .expect("page2");
    assert_eq!(
        driver2.calls().await,
        vec!["ObserveRun:tok-1:10".to_string()]
    );
    assert_eq!(page2.new_facts, 2);
    assert_eq!(page2.cursor_token, None);
    // Sequence 3 was never delivered: the gap stays visible and the
    // stream is partial even though the last page said complete.
    assert_eq!(page2.coverage.gaps, vec![3]);
    assert!(!page2.coverage.complete);
    assert!(page2.coverage.partial);
    assert_eq!(page2.coverage.observed_sequences, vec![1, 2, 4, 5]);

    // Re-delivery of both pages deduplicates by (origin, sequence).
    let replay1 = fabric2
        .observe_page("exec-obs", &driver2, 10)
        .await
        .expect("replay1");
    assert_eq!(replay1.new_facts, 0);
    assert_eq!(replay1.duplicates, 3);
    let replay2 = fabric2
        .observe_page("exec-obs", &driver2, 10)
        .await
        .expect("replay2");
    assert_eq!(replay2.new_facts, 0);
    assert_eq!(replay2.duplicates, 2);
    assert_eq!(replay2.coverage.gaps, vec![3]);

    let projection = fabric2.projection("exec-obs").await.expect("projection");
    assert_eq!(projection.facts.len(), 5);
    let sequences: Vec<i64> = projection
        .facts
        .iter()
        .map(|fact| fact.envelope.sequence)
        .collect();
    assert_eq!(sequences, vec![1, 1, 2, 4, 5]);
    assert_eq!(projection.coverage.duplicates_skipped, 5);
    assert_eq!(projection.live_fabric_interop, "not-run");
    assert_eq!(
        projection.proto_revision,
        "7f9da6bf505add115a3eb386b913135f66fbea59"
    );
}

#[tokio::test]
async fn foreign_run_page_is_refused_without_moving_cursor() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-foreign", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-foreign").await.expect("register");
    fabric
        .link_run("exec-foreign", "run-1", "observed")
        .await
        .expect("link");
    let mut value = fixture_value(None);
    value["pages"][0]["run_id"] = serde_json::json!("run-2");
    for fact in value["pages"][0]["facts"].as_array_mut().expect("facts") {
        fact["envelope"]["run_id"] = serde_json::json!("run-2");
    }
    let driver = JsonFixtureFabricDriver::from_json(&value).expect("driver");
    let error = fabric
        .observe_page("exec-foreign", &driver, 10)
        .await
        .expect_err("foreign refused");
    assert_eq!(error, FabricServiceError::ForeignRun);
    let projection = fabric.projection("exec-foreign").await.expect("projection");
    assert!(projection.facts.is_empty());
    assert_eq!(projection.pages_ingested, 0);
    assert_eq!(projection.cursor_token, None);
}

#[tokio::test]
async fn start_guards_route_endpoint_and_authorization_before_driver() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-factory", ExecutionRoute::Factory),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-ext", ExecutionRoute::ExternalRunner),
    )
    .await;
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");

    // Factory route with WorkOrderRef: observed, never re-started.
    let error = fabric
        .start_run("exec-factory", &allowed(), start_spec(), &driver)
        .await
        .expect_err("factory start refused");
    assert_eq!(
        error,
        FabricServiceError::Contract(FabricError::FactoryRouteForbidden)
    );
    assert!(driver.calls().await.is_empty());

    // No endpoint configured.
    let error = fabric
        .start_run(
            "exec-ext",
            &FabricStartAuthorization {
                endpoint_configured: false,
                authorized: true,
            },
            start_spec(),
            &driver,
        )
        .await
        .expect_err("no endpoint");
    assert_eq!(
        error,
        FabricServiceError::Contract(FabricError::NoEndpointConfigured)
    );
    assert!(driver.calls().await.is_empty());

    // Not authorized.
    let error = fabric
        .start_run(
            "exec-ext",
            &FabricStartAuthorization {
                endpoint_configured: true,
                authorized: false,
            },
            start_spec(),
            &driver,
        )
        .await
        .expect_err("unauthorized");
    assert_eq!(
        error,
        FabricServiceError::Contract(FabricError::StartNotAuthorized)
    );
    assert!(driver.calls().await.is_empty());

    // Happy path: accepted reply links the provider's run id.
    let report = fabric
        .start_run("exec-ext", &allowed(), start_spec(), &driver)
        .await
        .expect("start");
    assert_eq!(report.rpc, "StartRun");
    assert_eq!(report.accepted_run_id.as_deref(), Some("run-9"));
    assert!(report.linked);
    assert_eq!(report.correlation, "exec-ext");
    let calls = driver.calls().await;
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].starts_with("StartRun:boards-fabric-cmd-"),
        "{calls:?}"
    );

    let projection = fabric.projection("exec-ext").await.expect("projection");
    assert_eq!(projection.fabric_run_id.as_deref(), Some("run-9"));
    assert_eq!(projection.run_link_via.as_deref(), Some("start-run"));
    assert_eq!(projection.start_attempts.len(), 1);
    assert_eq!(projection.start_attempts[0].rpc, "StartRun");

    // Observing never starts: no further StartRun call appears.
    let before = driver.calls().await.len();
    let _ = fabric
        .projection("exec-ext")
        .await
        .expect("projection again");
    assert_eq!(driver.calls().await.len(), before);
}

#[tokio::test]
async fn tolerated_start_uses_its_own_rpc_and_rejection_stays_unlinked() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-tol", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-rej", ExecutionRoute::ExternalRunner),
    )
    .await;
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    let mut spec = start_spec();
    spec.reexecution = FabricReexecution::Tolerated;
    let report = fabric
        .start_run("exec-tol", &allowed(), spec, &driver)
        .await
        .expect("tolerated start");
    assert_eq!(report.rpc, "StartReexecutableRun");
    assert!(driver.calls().await[0].starts_with("StartReexecutableRun:"));

    let mut rejected_value = fixture_value(None);
    rejected_value["start_reply"] = serde_json::json!({
        "rejected": {"kind": "conflict", "id": "boards-fabric-cmd-x", "detail": "same command, different content"}
    });
    let rejecting = JsonFixtureFabricDriver::from_json(&rejected_value).expect("rejecting");
    let report = fabric
        .start_run("exec-rej", &allowed(), start_spec(), &rejecting)
        .await
        .expect("rejected start");
    assert_eq!(report.accepted_run_id, None);
    assert!(!report.linked);
    assert_eq!(report.rejected.expect("rejection").kind, "conflict");
    let projection = fabric.projection("exec-rej").await.expect("projection");
    assert_eq!(projection.fabric_run_id, None);
    assert_eq!(projection.start_attempts.len(), 1);
    assert_eq!(
        projection.start_attempts[0].rejected_kind.as_deref(),
        Some("conflict")
    );
}

#[tokio::test]
async fn observe_refusal_is_visible_and_advances_nothing() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-ref", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-ref").await.expect("register");
    fabric
        .link_run("exec-ref", "run-1", "observed")
        .await
        .expect("link");
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    let report = fabric
        .observe_page("exec-ref", &driver, 0)
        .await
        .expect("refusal report");
    assert_eq!(report.status, "refused");
    assert_eq!(report.refusal_tag.as_deref(), Some("non_positive_limit"));
    assert_eq!(report.new_facts, 0);
    assert_eq!(report.pages_ingested, 0);
    let projection = fabric.projection("exec-ref").await.expect("projection");
    assert!(projection.facts.is_empty());
    assert!(projection.coverage.partial);
}

#[test]
fn cli_fabric_flow_never_touches_task_and_reports_not_run_without_endpoint() {
    let root = unique_project("cli");
    let task_file = root.join("backlog/tasks/task-1 - Fabric Work.md");
    let before = fs::read(&task_file).expect("task bytes");
    let fixture = root.join("fixture.json");
    fs::write(
        &fixture,
        serde_json::to_string_pretty(&fixture_value(None)).expect("fixture json"),
    )
    .expect("write fixture");
    let fixture_arg = fixture.to_str().expect("fixture path");

    let _issued = run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--route",
            "external-runner",
            "--request-id",
            "exec-cli-fabric",
            "--now",
            "1900000000",
            "--json",
        ],
    );

    // Without a fixture/endpoint, driver operations are honest NOT_RUN errors.
    let not_run = run_bin(
        &root,
        &[
            "task",
            "fabric",
            "observe",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--json",
        ],
    );
    assert_ne!(not_run.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&not_run.stderr).contains("not-run"),
        "stderr: {}",
        String::from_utf8_lossy(&not_run.stderr)
    );

    let registered = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "register",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--json",
        ],
    );
    assert_eq!(registered["replayed"], false);
    assert_eq!(registered["mapping"]["requestId"], "exec-cli-fabric");
    assert_eq!(registered["mapping"]["correlation"], "exec-cli-fabric");

    let linked = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "link",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--run",
            "run-1",
            "--json",
        ],
    );
    assert_eq!(linked["fabricRunId"], "run-1");
    assert_eq!(linked["via"], "observed");

    // Start without --authorize fails before any driver-built start.
    let unauthorized = run_bin(
        &root,
        &[
            "task",
            "fabric",
            "start",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--fixture",
            fixture_arg,
            "--json",
        ],
    );
    assert_ne!(unauthorized.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&unauthorized.stderr).contains("not authorized"),
        "stderr: {}",
        String::from_utf8_lossy(&unauthorized.stderr)
    );

    let observed = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "observe",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--fixture",
            fixture_arg,
            "--json",
        ],
    );
    assert_eq!(
        observed["projection"]["facts"]
            .as_array()
            .expect("facts")
            .len(),
        5
    );
    assert_eq!(
        observed["projection"]["coverage"]["gaps"],
        serde_json::json!([3])
    );
    assert_eq!(observed["projection"]["coverage"]["partial"], true);
    assert_eq!(observed["projection"]["liveFabricInterop"], "not-run");
    assert_eq!(
        observed["projection"]["publications"][0]["availability"],
        "declared-unverified"
    );
    assert_eq!(
        observed["projection"]["publications"][0]["accreditsCriterion"],
        false
    );

    let shown = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "show",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--json",
        ],
    );
    assert_eq!(shown["fabricRunId"], "run-1");
    assert_eq!(shown["facts"].as_array().expect("facts").len(), 5);

    assert_eq!(fs::read(&task_file).expect("after"), before);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_fabric_show_recovers_cursor_and_attaches_metadata_without_bytes() {
    let root = unique_project("s16-ac1");
    let task_file = root.join("backlog/tasks/task-1 - Fabric Work.md");
    let before = fs::read(&task_file).expect("task bytes");
    let full_custody = serde_json::json!({
        "sealed": [
            {"name": "index.html", "digest": REVISION, "size_bytes": 10},
            {"name": "data.json", "digest": format!("sha256:{SHA_B}"), "size_bytes": 20}
        ],
        "held": [],
        "takes_more": false,
        "expired": false
    });
    let fixture = root.join("fixture.json");
    fs::write(
        &fixture,
        serde_json::to_string_pretty(&fixture_value(Some(full_custody))).expect("fixture json"),
    )
    .expect("write fixture");
    let fixture_arg = fixture.to_str().expect("fixture path");

    // Negative check: unissued request is refused and never linked.
    let unissued = run_bin(
        &root,
        &[
            "task",
            "fabric",
            "link",
            "TASK-1",
            "--request",
            "exec-never-issued",
            "--run",
            "run-1",
            "--json",
        ],
    );
    assert_ne!(unissued.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&unissued.stderr)
            .to_lowercase()
            .contains("not found"),
        "stderr: {}",
        String::from_utf8_lossy(&unissued.stderr)
    );

    let _issued = run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--route",
            "external-runner",
            "--request-id",
            "exec-s16-ac1",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let _registered = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "register",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--json",
        ],
    );
    let _linked = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "link",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--run",
            "run-1",
            "--json",
        ],
    );

    // Page 1 only: cursor token is persisted and recovered by `task fabric show`.
    let page1 = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "observe",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--fixture",
            fixture_arg,
            "--max-pages",
            "1",
            "--json",
        ],
    );
    assert_eq!(page1["observation"]["pages"][0]["newFacts"], 3);

    let mid = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "show",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--json",
        ],
    );
    assert_eq!(mid["cursorToken"], "tok-1");
    assert_eq!(mid["pagesIngested"], 1);
    assert_eq!(mid["coverage"]["partial"], true);
    assert_eq!(mid["facts"].as_array().expect("mid facts").len(), 3);
    assert_eq!(mid["publications"], serde_json::json!([]));
    assert_eq!(mid["startAttempts"], serde_json::json!([]));
    assert_eq!(mid["liveFabricInterop"], "not-run");

    // Page 2 resumes from the persisted cursor token.
    let page2 = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "observe",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--fixture",
            fixture_arg,
            "--max-pages",
            "1",
            "--json",
        ],
    );
    assert_eq!(page2["observation"]["pages"][0]["newFacts"], 2);

    let _status = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "status",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--fixture",
            fixture_arg,
            "--json",
        ],
    );
    let custody = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "custody",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--fixture",
            fixture_arg,
            "--json",
        ],
    );
    assert_eq!(custody["custody"]["capabilityAvailable"], true);
    assert_eq!(custody["custody"]["sealedCount"], 2);

    let shown = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "show",
            "TASK-1",
            "--request",
            "exec-s16-ac1",
            "--json",
        ],
    );
    assert_eq!(shown["fabricRunId"], "run-1");
    assert_eq!(shown["runLinkVia"], "observed");
    assert_eq!(shown["cursorToken"], serde_json::Value::Null);
    assert_eq!(shown["pagesIngested"], 2);
    assert_eq!(shown["facts"].as_array().expect("facts").len(), 5);
    assert_eq!(shown["coverage"]["gaps"], serde_json::json!([3]));
    assert_eq!(shown["coverage"]["partial"], true);
    assert_eq!(shown["status"]["state"], "running");
    assert_eq!(shown["status"]["revision"], "f5.abc123");
    assert_eq!(shown["liveFabricInterop"], "not-run");
    assert_eq!(shown["startAttempts"], serde_json::json!([]));

    // Publication metadata is attached without artifact bytes.
    let pub_ref = &shown["publications"][0];
    assert_eq!(pub_ref["publicationId"]["value"], "pub-1");
    assert_eq!(pub_ref["availability"], "custody-sealed");
    assert_eq!(pub_ref["accreditsCriterion"], false);
    assert!(pub_ref.get("bytes").is_none());
    assert!(pub_ref.get("content").is_none());
    let members = pub_ref["members"].as_array().expect("members");
    assert_eq!(members.len(), 2);
    for member in members {
        assert_eq!(member["custodyMatched"], true);
        assert!(member.get("sha256").is_some());
        assert!(member.get("sizeBytes").is_some());
        assert!(member.get("bytes").is_none());
        assert!(member.get("content").is_none());
        assert!(member.get("payload").is_none());
    }

    let evidence = &shown["publicationEvidence"][0];
    assert_eq!(evidence["knowledgeClass"], "declared");
    assert_eq!(evidence["result"], "not-run");
    assert_eq!(
        evidence["artifacts"],
        serde_json::json!(["fabric-run:run-1/publication:pub-1"])
    );

    // Even with sealed custody metadata, the task file is never accepted or mutated.
    assert_eq!(fs::read(&task_file).expect("after"), before);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_fabric_without_endpoint_reports_not_run_and_never_accepts_or_starts() {
    let root = unique_project("s16-ac2");
    let task_file = root.join("backlog/tasks/task-1 - Fabric Work.md");
    let before = fs::read(&task_file).expect("task bytes");

    let _issued = run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--route",
            "external-runner",
            "--request-id",
            "exec-s16-ac2",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let _registered = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "register",
            "TASK-1",
            "--request",
            "exec-s16-ac2",
            "--json",
        ],
    );
    let _linked = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "link",
            "TASK-1",
            "--request",
            "exec-s16-ac2",
            "--run",
            "run-1",
            "--json",
        ],
    );

    // Without endpoint or fixture, every driver operation reports honest not-run.
    for op in ["observe", "status", "custody"] {
        let out = run_bin(
            &root,
            &[
                "task",
                "fabric",
                op,
                "TASK-1",
                "--request",
                "exec-s16-ac2",
                "--json",
            ],
        );
        assert_ne!(out.status.code(), Some(0), "op {op} should fail");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("not-run"),
            "op {op} stderr missing not-run: {stderr}"
        );
    }

    // Start without endpoint or fixture is refused by the guard before any driver call.
    let start = run_bin(
        &root,
        &[
            "task",
            "fabric",
            "start",
            "TASK-1",
            "--request",
            "exec-s16-ac2",
            "--authorize",
            "--json",
        ],
    );
    assert_ne!(start.status.code(), Some(0));
    let start_stderr = String::from_utf8_lossy(&start.stderr);
    assert!(
        start_stderr.contains("endpoint"),
        "start stderr missing endpoint guard: {start_stderr}"
    );

    // Read-only inspection succeeds without endpoint, declares not-run, and launches nothing.
    let shown = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "show",
            "TASK-1",
            "--request",
            "exec-s16-ac2",
            "--json",
        ],
    );
    assert_eq!(shown["liveFabricInterop"], "not-run");
    assert_eq!(shown["startAttempts"], serde_json::json!([]));
    assert_eq!(shown["facts"], serde_json::json!([]));
    assert_eq!(shown["publications"], serde_json::json!([]));
    assert_eq!(fs::read(&task_file).expect("after"), before);
    let _ = fs::remove_dir_all(&root);
}
