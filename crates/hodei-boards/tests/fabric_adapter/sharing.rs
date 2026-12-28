//! Fabric adapter sharing tests: equivalent observers share
//! one Fabric run, non-equivalent requests never share, and
//! contradictory or legacy evidence poisons sharing
//! fail-closed.

use super::*;

#[tokio::test]
async fn equivalent_observers_share_one_fabric_run_with_valid_receipt() {
    let (_executions, store, fabric, driver) = shared_run_setup().await;
    let spec = start_spec();
    let owner_key = fabric
        .validation_key("exec-owner", &spec)
        .await
        .expect("owner key");
    let observer_key = fabric
        .validation_key("exec-observer", &spec)
        .await
        .expect("observer key");
    assert_eq!(owner_key, observer_key);
    let calls_before = driver.calls().await;

    let report = fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("share");
    assert_eq!(report.mode, "fabric");
    assert_eq!(report.fabric_run_id, "run-1");
    assert_eq!(report.equivalence_key, owner_key);
    assert_eq!(report.executions_avoided, 1);
    assert!(!report.replayed);

    // The binding is a current journal receipt, payload-bound.
    let stored = store
        .operational_receipt("fabric-share:exec-observer:1")
        .await
        .expect("store")
        .expect("share receipt");
    assert_eq!(stored.kind, FABRIC_SHARE_KIND);
    assert_eq!(stored.payload_hash, payload_hash(stored.detail.as_bytes()));

    let owner_projection = fabric.projection("exec-owner").await.expect("owner");
    let observer_projection = fabric.projection("exec-observer").await.expect("observer");
    assert_eq!(observer_projection.mapping.request_id, "exec-observer");
    assert_eq!(observer_projection.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(observer_projection.run_link_via.as_deref(), Some("shared"));
    assert_eq!(observer_projection.facts.len(), 5);
    assert_eq!(
        observer_projection.facts.len(),
        owner_projection.facts.len()
    );
    assert_eq!(observer_projection.publications.len(), 1);
    assert_eq!(observer_projection.publications[0].name, "summary");
    // The observer drove nothing: no new driver calls, and the
    // only start ever was the owner's executed spec (pipe-1).
    assert_eq!(driver.calls().await, calls_before);
    let starts = calls_before
        .iter()
        .filter(|call| call.starts_with("StartRun") || call.starts_with("StartReexecutableRun"))
        .count();
    assert_eq!(starts, 1);

    let trace = fabric
        .trace(
            "exec-observer",
            &trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new()),
        )
        .await
        .expect("trace");
    assert_eq!(trace.request_id, "exec-observer");
    assert_eq!(trace.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(trace.publications.len(), 1);
    assert!(trace.speaks_for_current_revision);
    assert!(!trace.task_accepted);
    assert!(!trace.accredits_criterion);

    let replay = fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("replay");
    assert!(replay.replayed);
    assert_eq!(replay.executions_avoided, 1);
    assert!(store
        .operational_receipt("fabric-share:exec-observer:2")
        .await
        .expect("store")
        .is_none());
}

#[tokio::test]
async fn non_equivalent_requests_never_share() {
    let (executions, store, fabric) = services();
    let spec = start_spec();
    let owner = sample_request("exec-owner", ExecutionRoute::ExternalRunner);
    issued(&executions, &owner).await;
    fabric.register("exec-owner").await.expect("register owner");
    let owner_key = fabric
        .validation_key("exec-owner", &spec)
        .await
        .expect("owner key");

    // Pure key legs: revision, source (identity and service
    // source key), authorized identity and policy all move the key.
    let source = fabric.source_key().to_string();
    let base_mapping = FabricMapping::for_request(&owner, source.clone());
    let base_key = validation_equivalence_key(&base_mapping, &owner, Some(&spec));
    assert_eq!(base_key, owner_key);
    let mut by_revision = owner.clone();
    by_revision.task_revision = SHA_B.to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_revision, source.clone()),
            &by_revision,
            Some(&spec)
        ),
        base_key
    );
    let mut by_source = owner.clone();
    by_source.identity.source_id = "other-repo".to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_source, source.clone()),
            &by_source,
            Some(&spec)
        ),
        base_key
    );
    let other_source_mapping = FabricMapping::for_request(&owner, format!("{source}-other"));
    assert_ne!(
        validation_equivalence_key(&other_source_mapping, &owner, Some(&spec)),
        base_key
    );
    let mut by_requester = owner.clone();
    by_requester.requester.subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_requester, source.clone()),
            &by_requester,
            Some(&spec)
        ),
        base_key
    );
    let mut by_actor = owner.clone();
    by_actor.effective_actor.subject =
        "hrn:hodei:iam:global:acme:ServiceAccount/other-runner".to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_actor, source.clone()),
            &by_actor,
            Some(&spec)
        ),
        base_key
    );
    let mut other_pipeline = start_spec();
    other_pipeline.pipeline_key = "pipe-2".to_string();
    assert_ne!(
        validation_equivalence_key(&base_mapping, &owner, Some(&other_pipeline)),
        base_key
    );
    let mut other_params = start_spec();
    other_params.parameters = vec![FabricRunParameter {
        name: "mode".to_string(),
        value: FabricParameterValue::Text {
            value: "strict".to_string(),
        },
    }];
    assert_ne!(
        validation_equivalence_key(&base_mapping, &owner, Some(&other_params)),
        base_key
    );

    // Service gate: revision, policy (destination) and authorized
    // identity differences refuse before any binding is written.
    let mut bad_revision = sample_request("exec-bad-revision", ExecutionRoute::ExternalRunner);
    bad_revision.task_revision = SHA_B.to_string();
    issued(&executions, &bad_revision).await;
    fabric
        .register("exec-bad-revision")
        .await
        .expect("register");
    assert_eq!(
        fabric
            .share_run("exec-bad-revision", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bad-revision".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-bad-revision:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-bad-revision")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );

    let mut bad_policy = sample_request("exec-bad-policy", ExecutionRoute::ExternalRunner);
    bad_policy.destination = "dest-2".to_string();
    issued(&executions, &bad_policy).await;
    fabric.register("exec-bad-policy").await.expect("register");
    assert_eq!(
        fabric
            .share_run("exec-bad-policy", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bad-policy".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );

    let mut bad_identity = sample_request("exec-bad-identity", ExecutionRoute::ExternalRunner);
    bad_identity.requester.subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
    issued(&executions, &bad_identity).await;
    fabric
        .register("exec-bad-identity")
        .await
        .expect("register");
    assert_eq!(
        fabric
            .share_run("exec-bad-identity", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bad-identity".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );

    // Self-sharing is refused as a conflict, never a binding.
    assert_eq!(
        fabric.share_run("exec-owner", "exec-owner", &spec).await,
        Err(FabricServiceError::ShareConflict {
            request_id: "exec-owner".to_string(),
        })
    );
}

#[tokio::test]
async fn detaching_one_observer_leaves_the_other_and_the_run_intact() {
    let (_executions, _store, fabric, _driver) = shared_run_setup().await;
    let spec = start_spec();
    fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("share observer");
    fabric
        .share_run("exec-observer2", "exec-owner", &spec)
        .await
        .expect("share observer2");

    let detached = fabric.detach_share("exec-observer").await.expect("detach");
    assert_eq!(detached.state, "detached");
    assert_eq!(detached.owner_request_id, "exec-owner");
    assert_eq!(detached.fabric_run_id, "run-1");

    let cancelled = fabric.projection("exec-observer").await.expect("cancelled");
    assert_eq!(cancelled.fabric_run_id, None);
    assert!(cancelled.facts.is_empty());

    let surviving = fabric
        .projection("exec-observer2")
        .await
        .expect("surviving");
    assert_eq!(surviving.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(surviving.facts.len(), 5);

    let owner = fabric.projection("exec-owner").await.expect("owner");
    assert_eq!(owner.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(owner.facts.len(), 5);

    // Detaching again replays the detached binding; unknown has none.
    let again = fabric
        .detach_share("exec-observer")
        .await
        .expect("detach again");
    assert_eq!(again, detached);
    assert_eq!(
        fabric.detach_share("exec-unknown").await,
        Err(FabricServiceError::NotFound)
    );

    // A detached observer may attach again as a new version.
    let reshared = fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("reshare");
    assert!(!reshared.replayed);
    let restored = fabric.projection("exec-observer").await.expect("restored");
    assert_eq!(restored.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(restored.facts.len(), 5);
}

#[tokio::test]
async fn local_shared_mode_executes_once_and_measures_avoided_work() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-local-owner", ExecutionRoute::ReferenceHarness),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-local-observer", ExecutionRoute::ReferenceHarness),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-local-observer2", ExecutionRoute::ReferenceHarness),
    )
    .await;
    let mut bad_revision = sample_request("exec-local-bad", ExecutionRoute::ReferenceHarness);
    bad_revision.task_revision = SHA_B.to_string();
    issued(&executions, &bad_revision).await;
    fabric.register("exec-local-owner").await.expect("register");
    fabric
        .register("exec-local-observer")
        .await
        .expect("register");
    fabric.register("exec-local-bad").await.expect("register");

    let mut executor = ReferenceExecutor::new();
    // A mismatch executes nothing at all.
    assert_eq!(
        fabric
            .run_local_shared(
                "exec-local-bad",
                "exec-local-owner",
                &mut executor,
                true,
                NOW
            )
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-local-bad".to_string(),
            owner_request_id: "exec-local-owner".to_string(),
        })
    );
    assert_eq!(executor.delivery_count("exec-local-owner"), 0);
    assert_eq!(executor.effect_count("exec-local-owner"), 0);
    // Self-sharing is refused before any execution.
    assert_eq!(
        fabric
            .run_local_shared(
                "exec-local-owner",
                "exec-local-owner",
                &mut executor,
                true,
                NOW
            )
            .await,
        Err(FabricServiceError::ShareConflict {
            request_id: "exec-local-owner".to_string(),
        })
    );
    assert_eq!(executor.delivery_count("exec-local-owner"), 0);

    let report = fabric
        .run_local_shared(
            "exec-local-observer",
            "exec-local-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("local share");
    assert_eq!(report.mode, "local");
    assert_eq!(report.executions_avoided, 1);
    assert!(!report.replayed);
    assert!(report.fabric_run_id.starts_with("run:reference:"));
    // Real counters: one execution in total; the observer was
    // never delivered, so two independent executions (one effect
    // each) collapse to one and the avoided work is exactly 1.
    assert_eq!(executor.effect_count("exec-local-owner"), 1);
    assert_eq!(executor.delivery_count("exec-local-owner"), 1);
    assert_eq!(executor.effect_count("exec-local-observer"), 0);
    assert_eq!(executor.delivery_count("exec-local-observer"), 0);

    let second = fabric
        .run_local_shared(
            "exec-local-observer2",
            "exec-local-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("second observer");
    assert_eq!(second.fabric_run_id, report.fabric_run_id);
    assert_eq!(second.executions_avoided, 1);
    assert_eq!(executor.effect_count("exec-local-owner"), 1);
    assert_eq!(executor.delivery_count("exec-local-owner"), 1);

    let replay = fabric
        .run_local_shared(
            "exec-local-observer",
            "exec-local-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("replay");
    assert!(replay.replayed);
    assert_eq!(executor.delivery_count("exec-local-owner"), 1);
    assert_eq!(executor.delivery_count("exec-local-observer"), 0);

    let projection = fabric
        .projection("exec-local-observer")
        .await
        .expect("observer projection");
    assert_eq!(
        projection.fabric_run_id.as_deref(),
        Some(report.fabric_run_id.as_str())
    );
    assert_eq!(projection.run_link_via.as_deref(), Some("shared"));
    assert!(projection.facts.is_empty());
    assert_eq!(projection.live_fabric_interop, "not-run");
}

/// B1 regression (HDB-148 review): the equivalence key must hash
/// the full delegation grant, not only its id. An observer whose
/// grant names a different delegator (Bob), a different expiry
/// and extra actions/resources must refuse, with no binding.
#[tokio::test]
async fn grant_content_moves_the_key_and_blocks_sharing() {
    let (executions, store, fabric, _driver) = shared_run_setup().await;
    let spec = start_spec();
    let owner = sample_request("exec-owner", ExecutionRoute::ExternalRunner);
    let source = fabric.source_key().to_string();
    let base_mapping = FabricMapping::for_request(&owner, source.clone());
    let base_key = validation_equivalence_key(&base_mapping, &owner, Some(&spec));

    let mutations: Vec<(&str, Box<dyn Fn(&mut DelegationGrant)>)> = vec![
        (
            "delegator",
            Box::new(|grant: &mut DelegationGrant| {
                grant.delegator_subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
            }),
        ),
        (
            "expiry",
            Box::new(|grant: &mut DelegationGrant| {
                grant.expires_at_unix = NOW + 7200;
            }),
        ),
        (
            "actions",
            Box::new(|grant: &mut DelegationGrant| {
                grant.actions.push("extra-action".to_string());
            }),
        ),
        (
            "resources",
            Box::new(|grant: &mut DelegationGrant| {
                grant.resources.push("HDB-2".to_string());
            }),
        ),
        (
            "account",
            Box::new(|grant: &mut DelegationGrant| {
                grant.account = "other-acme".to_string();
                grant.executor_account = Some("other-acme".to_string());
                grant.delegator_account = Some("other-acme".to_string());
            }),
        ),
        (
            "executor",
            Box::new(|grant: &mut DelegationGrant| {
                grant.executor_subject =
                    "hrn:hodei:iam:global:acme:ServiceAccount/other-runner".to_string();
            }),
        ),
    ];
    for (label, mutate) in mutations {
        let mut changed = owner.clone();
        let grant = changed.delegation.as_mut().expect("grant");
        mutate(grant);
        let changed_key = validation_equivalence_key(
            &FabricMapping::for_request(&changed, source.clone()),
            &changed,
            Some(&spec),
        );
        assert_ne!(changed_key, base_key, "grant leg {label} must move the key");
    }

    // Service reproduction of the review probe: Bob delegator,
    // other expiry, extra actions/resources. Previously shared.
    let mut bob = sample_request("exec-bob-grant", ExecutionRoute::ExternalRunner);
    bob.delegation = bob.delegation.map(|mut grant| {
        grant.delegator_subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
        grant.expires_at_unix = NOW + 7200;
        grant.actions.push("extra-action".to_string());
        grant.resources.push("HDB-2".to_string());
        grant
    });
    issued(&executions, &bob).await;
    fabric
        .register("exec-bob-grant")
        .await
        .expect("register bob");
    assert_eq!(
        fabric
            .share_run("exec-bob-grant", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bob-grant".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-bob-grant:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-bob-grant")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );
}

/// B2 regression (HDB-148 review): `share_run` must contrast the
/// observer spec against the spec persisted on the owner's
/// accepted start attempt. The probe shared pipe-1 execution
/// under pipe-999 + strict parameter + Tolerated; now refused.
#[tokio::test]
async fn share_run_contrasts_the_executed_spec() {
    let (_executions, store, fabric, driver) = shared_run_setup().await;
    let calls_before = driver.calls().await;
    let mut probe_spec = start_spec();
    probe_spec.pipeline_key = "pipe-999".to_string();
    probe_spec.parameters = vec![FabricRunParameter {
        name: "mode".to_string(),
        value: FabricParameterValue::Text {
            value: "strict".to_string(),
        },
    }];
    probe_spec.reexecution = FabricReexecution::Tolerated;
    assert_eq!(
        fabric
            .share_run("exec-observer", "exec-owner", &probe_spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-observer".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );
    // No new execution was started by the refused share.
    assert_eq!(driver.calls().await, calls_before);
    // The executed spec (pipe-1 as started) still shares.
    let report = fabric
        .share_run("exec-observer", "exec-owner", &start_spec())
        .await
        .expect("executed spec shares");
    assert_eq!(report.fabric_run_id, "run-1");
    assert_eq!(report.mode, "fabric");
}

/// M2 regression (HDB-148 review): a locally executed owner link
/// reached through `share_run` must refuse, never be relabelled
/// as a fabric binding; the local binding stays intact.
#[tokio::test]
async fn share_run_rejects_local_link_instead_of_mislabelling() {
    let (executions, store, fabric) = services();
    for id in ["exec-m2-owner", "exec-m2-observer", "exec-m2-late"] {
        issued(
            &executions,
            &sample_request(id, ExecutionRoute::ReferenceHarness),
        )
        .await;
        fabric.register(id).await.expect("register");
    }
    let mut executor = ReferenceExecutor::new();
    let local = fabric
        .run_local_shared(
            "exec-m2-observer",
            "exec-m2-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("local share");
    assert_eq!(local.mode, "local");

    assert_eq!(
        fabric
            .share_run("exec-m2-late", "exec-m2-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-m2-late".to_string(),
            owner_request_id: "exec-m2-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-m2-late:1")
        .await
        .expect("store")
        .is_none());
    let projection = fabric
        .projection("exec-m2-observer")
        .await
        .expect("local projection");
    assert_eq!(
        projection.fabric_run_id.as_deref(),
        Some(local.fabric_run_id.as_str())
    );
    assert_eq!(projection.run_link_via.as_deref(), Some("shared"));
}

/// M1 regression (HDB-148 review): a share receipt whose detail
/// no longer matches its payload hash is corrupt on read, so
/// projection refuses instead of resolving a tampered binding.
#[tokio::test]
async fn corrupt_share_receipt_is_refused_on_read() {
    let (_executions, store, fabric, _driver) = shared_run_setup().await;
    fabric
        .share_run("exec-observer", "exec-owner", &start_spec())
        .await
        .expect("share");
    // Journal a second version whose payload hash binds the
    // honest bytes while the detail carries tampered content.
    let honest = FabricShare {
        request_id: "exec-observer".to_string(),
        owner_request_id: "exec-owner".to_string(),
        equivalence_key: "tampered-key".to_string(),
        fabric_run_id: "run-1".to_string(),
        mode: "fabric".to_string(),
        state: "active".to_string(),
    };
    let honest_bytes = serde_json::to_vec(&honest).expect("honest share");
    let mut tampered = honest.clone();
    tampered.fabric_run_id = "run-evil".to_string();
    store
        .record_operational_receipt(OperationalReceiptInput {
            idempotency_key: "fabric-share:exec-observer:2".to_string(),
            source_key: fabric.source_key().to_string(),
            ref_name: "fabric-adapter:exec-observer".to_string(),
            kind: FABRIC_SHARE_KIND.to_string(),
            payload: honest_bytes,
            detail: serde_json::to_string(&tampered).expect("tampered share"),
        })
        .await
        .expect("record tampered version");
    let error = fabric
        .projection("exec-observer")
        .await
        .expect_err("corrupt share refused");
    assert!(matches!(error, FabricServiceError::Storage(_)), "{error:?}");
    assert!(matches!(
        fabric
            .share_run("exec-observer", "exec-owner", &start_spec())
            .await,
        Err(FabricServiceError::Storage(_))
    ));
}

/// B2 residual regression (HDB-148 re-review), fail-closed
/// variant: distinct accepted digests for one run are
/// contradictory evidence and share with nobody. Reproduces the
/// reviewer sequence with the public API — owner starts pipe-1
/// (run-1), then starts pipe-999 on the same request and the
/// driver returns run-1 again (same command identity, first
/// admitted run) — then asserts both directions plus the
/// legitimate same-spec retry control.
#[tokio::test]
async fn contradictory_accepted_specs_poison_sharing_fail_closed() {
    let (executions, store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-seq-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-seq-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-seq-owner").await.expect("register");
    fabric
        .register("exec-seq-observer")
        .await
        .expect("register");

    let mut value = fixture_value(None);
    value["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver = JsonFixtureFabricDriver::from_json(&value).expect("driver");
    // First start: pipe-1 admits run-1 and is observed.
    let first = fabric
        .start_run("exec-seq-owner", &allowed(), start_spec(), &driver)
        .await
        .expect("start pipe-1");
    assert_eq!(first.accepted_run_id.as_deref(), Some("run-1"));
    assert!(first.linked);
    fabric
        .observe_all("exec-seq-owner", &driver, 10, 10)
        .await
        .expect("observe run-1");
    // Second start on the same request under pipe-999: the same
    // command identity returns the first admitted run again.
    let mut poisoned_spec = start_spec();
    poisoned_spec.pipeline_key = "pipe-999".to_string();
    let second = fabric
        .start_run("exec-seq-owner", &allowed(), poisoned_spec.clone(), &driver)
        .await
        .expect("start pipe-999");
    assert_eq!(second.accepted_run_id.as_deref(), Some("run-1"));
    assert_eq!(second.rpc, "StartRun");

    let owner_projection = fabric.projection("exec-seq-owner").await.expect("owner");
    assert_eq!(owner_projection.start_attempts.len(), 2);
    assert_eq!(
        owner_projection.start_attempts[0]
            .accepted_run_id
            .as_deref(),
        Some("run-1")
    );
    assert_eq!(
        owner_projection.start_attempts[1]
            .accepted_run_id
            .as_deref(),
        Some("run-1")
    );
    assert!(!owner_projection.start_attempts[0].spec_hash.is_empty());
    assert_ne!(
        owner_projection.start_attempts[0].spec_hash,
        owner_projection.start_attempts[1].spec_hash
    );

    // Direction 1: pipe-999 NEVER shares the run created by pipe-1.
    assert_eq!(
        fabric
            .share_run("exec-seq-observer", "exec-seq-owner", &poisoned_spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-seq-observer".to_string(),
            owner_request_id: "exec-seq-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-seq-observer:1")
        .await
        .expect("store")
        .is_none());
    // Direction 2 (declared fail-closed variant): contradictory
    // digests poison the evidence, so even pipe-1 refuses.
    assert_eq!(
        fabric
            .share_run("exec-seq-observer", "exec-seq-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-seq-observer".to_string(),
            owner_request_id: "exec-seq-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-seq-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-seq-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );

    // Control: a second start with the SAME spec is a legitimate
    // retry — digests agree and sharing works normally.
    let (executions2, _store2, fabric2) = services();
    issued(
        &executions2,
        &sample_request("exec-retry-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions2,
        &sample_request("exec-retry-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric2
        .register("exec-retry-owner")
        .await
        .expect("register");
    fabric2
        .register("exec-retry-observer")
        .await
        .expect("register");
    let mut value2 = fixture_value(None);
    value2["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver2 = JsonFixtureFabricDriver::from_json(&value2).expect("driver2");
    for _ in 0..2 {
        let started = fabric2
            .start_run("exec-retry-owner", &allowed(), start_spec(), &driver2)
            .await
            .expect("retry start");
        assert_eq!(started.accepted_run_id.as_deref(), Some("run-1"));
    }
    let report = fabric2
        .share_run("exec-retry-observer", "exec-retry-owner", &start_spec())
        .await
        .expect("same-spec retry shares");
    assert_eq!(report.fabric_run_id, "run-1");
    assert_eq!(report.mode, "fabric");
    assert_eq!(report.executions_avoided, 1);
}

/// B2-VACIO regression (HDB-148 re-review): an accepted legacy
/// attempt with empty spec_hash naming the linked run poisons
/// contrast exactly like a contradictory digest, in either
/// order. The legacy attempt may have executed under another
/// pipeline, so no observer shares — neither the valid spec nor
/// any other — and no binding is written.
#[tokio::test]
async fn legacy_empty_spec_hash_poisons_sharing_in_both_orders() {
    // Direction A: empty first (legacy v1), valid public retry
    // after it returns run-1 again.
    let (executions, store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-legacy-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-legacy-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric
        .register("exec-legacy-owner")
        .await
        .expect("register");
    fabric
        .register("exec-legacy-observer")
        .await
        .expect("register");
    inject_legacy_attempt(&store, &fabric, "exec-legacy-owner", 1).await;
    let mut value = fixture_value(None);
    value["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver = JsonFixtureFabricDriver::from_json(&value).expect("driver");
    let started = fabric
        .start_run("exec-legacy-owner", &allowed(), start_spec(), &driver)
        .await
        .expect("valid retry");
    assert_eq!(started.accepted_run_id.as_deref(), Some("run-1"));
    let owner_projection = fabric.projection("exec-legacy-owner").await.expect("owner");
    assert_eq!(owner_projection.start_attempts.len(), 2);
    assert!(owner_projection.start_attempts[0].spec_hash.is_empty());
    assert!(!owner_projection.start_attempts[1].spec_hash.is_empty());

    assert_eq!(
        fabric
            .share_run("exec-legacy-observer", "exec-legacy-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy-observer".to_string(),
            owner_request_id: "exec-legacy-owner".to_string(),
        })
    );
    let mut other_spec = start_spec();
    other_spec.pipeline_key = "pipe-999".to_string();
    assert_eq!(
        fabric
            .share_run("exec-legacy-observer", "exec-legacy-owner", &other_spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy-observer".to_string(),
            owner_request_id: "exec-legacy-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-legacy-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-legacy-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );

    // Direction B: valid first (public pipe-1 start), empty
    // legacy attempt journaled after it for the same run.
    let (executions2, store2, fabric2) = services();
    issued(
        &executions2,
        &sample_request("exec-legacy2-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions2,
        &sample_request("exec-legacy2-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric2
        .register("exec-legacy2-owner")
        .await
        .expect("register");
    fabric2
        .register("exec-legacy2-observer")
        .await
        .expect("register");
    let mut value2 = fixture_value(None);
    value2["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver2 = JsonFixtureFabricDriver::from_json(&value2).expect("driver2");
    let started2 = fabric2
        .start_run("exec-legacy2-owner", &allowed(), start_spec(), &driver2)
        .await
        .expect("valid start");
    assert_eq!(started2.accepted_run_id.as_deref(), Some("run-1"));
    inject_legacy_attempt(&store2, &fabric2, "exec-legacy2-owner", 2).await;
    let owner_projection2 = fabric2
        .projection("exec-legacy2-owner")
        .await
        .expect("owner2");
    assert_eq!(owner_projection2.start_attempts.len(), 2);
    assert!(!owner_projection2.start_attempts[0].spec_hash.is_empty());
    assert!(owner_projection2.start_attempts[1].spec_hash.is_empty());

    assert_eq!(
        fabric2
            .share_run("exec-legacy2-observer", "exec-legacy2-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy2-observer".to_string(),
            owner_request_id: "exec-legacy2-owner".to_string(),
        })
    );
    let mut other_spec2 = start_spec();
    other_spec2.pipeline_key = "pipe-999".to_string();
    assert_eq!(
        fabric2
            .share_run("exec-legacy2-observer", "exec-legacy2-owner", &other_spec2)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy2-observer".to_string(),
            owner_request_id: "exec-legacy2-owner".to_string(),
        })
    );
    assert!(store2
        .operational_receipt("fabric-share:exec-legacy2-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric2
            .projection("exec-legacy2-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );
}
