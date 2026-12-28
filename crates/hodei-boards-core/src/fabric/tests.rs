use super::*;
use std::collections::BTreeSet;

use crate::claims::{VerifiedPrincipal, PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE};
use crate::evidence::{
    criterion_identity, derive_support_state, ArtifactState, ExecutionResult, KnowledgeClass,
    SupportDerivedState,
};
use crate::execution::{
    CriterionBinding, ExecutionLimits, ExecutionRequest, ExecutionRoute, WorkOrderRef,
};
use crate::extension::TaskIdentity;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn principal(subject: &str) -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: subject.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    }
}

fn sample_request(route: ExecutionRoute) -> ExecutionRequest {
    let text = "Criterion holds";
    ExecutionRequest {
        schema_version: crate::execution::EXECUTION_SCHEMA_VERSION.to_string(),
        request_id: "exec-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        identity: TaskIdentity {
            account: "local".to_string(),
            source_id: "src-1".to_string(),
            task_id: "TASK-1".to_string(),
            incarnation: None,
        },
        task_revision: SHA_A.to_string(),
        criterion: CriterionBinding {
            criterion_hash: criterion_identity(text),
            criterion_text: text.to_string(),
            criterion_index: Some(1),
        },
        requester: principal("alice"),
        effective_actor: principal("alice"),
        delegation: None,
        route,
        destination: "dest".to_string(),
        limits: ExecutionLimits {
            max_deliveries: 3,
            deadline_unix: 1_900_000_100,
        },
        work_order_ref: (route == ExecutionRoute::Factory).then(|| WorkOrderRef::factory("wo-1")),
        context_capsule_id: None,
        issued_at_unix: 1_900_000_000,
    }
}

fn fact(run: &str, sequence: i64, origin: FabricFactOrigin) -> FabricProjectionFact {
    FabricProjectionFact {
        envelope: FabricFactEnvelope {
            run_id: run.to_string(),
            sequence,
            observed_at_unix: Some(1_900_000_000),
            caused_by: None,
            origin,
        },
        fact_kind: "run_phase_changed".to_string(),
        report_published: None,
        external_refs: Vec::new(),
    }
}

fn report_fact(
    outcome: FabricReportOutcome,
    bundle: Option<FabricReportBundle>,
) -> FabricProjectionFact {
    let mut fact = fact(
        "run-1",
        5,
        FabricFactOrigin::FromProducer {
            producer_run_id: "prod-1".to_string(),
        },
    );
    fact.fact_kind = "report_published".to_string();
    fact.report_published = Some(FabricReportPublished {
        name: "summary".to_string(),
        outcome,
        stage_id: Some("stage-1".to_string()),
        reason: None,
        bundle,
    });
    fact
}

fn bundle() -> FabricReportBundle {
    FabricReportBundle {
        publication_id: "pub-1".to_string(),
        format: "html".to_string(),
        entry_points: vec!["index.html".to_string()],
        members: vec![
            FabricReportMember {
                rel_path: "index.html".to_string(),
                sha256: SHA_A.to_string(),
                size_bytes: 10,
                capture_id: Some("cap-1".to_string()),
            },
            FabricReportMember {
                rel_path: "data.json".to_string(),
                sha256: SHA_B.to_string(),
                size_bytes: 20,
                capture_id: None,
            },
        ],
    }
}

#[test]
fn same_text_in_different_identity_slots_never_collapses() {
    let shared = "shared-text";
    let identities = [
        FabricIdentity::command_id(shared).expect("command"),
        FabricIdentity::fabric_run_id(shared).expect("run"),
        FabricIdentity::producer_run_id(shared).expect("producer"),
        FabricIdentity::publication_id(shared).expect("publication"),
        FabricIdentity::capture_id(shared).expect("capture"),
    ];
    let keys: BTreeSet<String> = identities.iter().map(FabricIdentity::stable_key).collect();
    assert_eq!(keys.len(), 5);
    let digest = FabricIdentity::sha256(SHA_A).expect("digest");
    assert_ne!(
        digest.stable_key(),
        FabricIdentity::capture_id(SHA_A).expect("cap").stable_key()
    );
    // Digest hygiene: bare lowercase hex only.
    assert!(FabricIdentity::sha256("sha256:abc").is_err());
    assert!(FabricIdentity::sha256(&SHA_A.to_uppercase()).is_err());
    assert!(FabricIdentity::sha256("xyz").is_err());
    // Origin keys: a producer id equal to the run id still keys
    // apart from both Fabric-side origins.
    let from_producer = FabricFactOrigin::FromProducer {
        producer_run_id: "run-1".to_string(),
    }
    .stable_key("run-1");
    let fabric_only = FabricFactOrigin::FabricOnly.stable_key("run-1");
    let unknown = FabricFactOrigin::Unknown.stable_key("run-1");
    assert_ne!(from_producer, fabric_only);
    assert_ne!(from_producer, unknown);
    assert_ne!(fabric_only, unknown);
}

#[test]
fn missing_origin_decodes_as_unknown_not_fabric_only() {
    let fact: FabricProjectionFact = serde_json::from_value(serde_json::json!({
        "envelope": {"run_id": "run-1", "sequence": 1},
        "fact_kind": "run_registered"
    }))
    .expect("decode");
    assert_eq!(fact.envelope.origin, FabricFactOrigin::Unknown);
    assert_ne!(
        fact.envelope.origin.stable_key("run-1"),
        FabricFactOrigin::FabricOnly.stable_key("run-1")
    );
}

#[test]
fn start_request_carries_only_real_proto_fields() {
    let mapping =
        FabricMapping::for_request(&sample_request(ExecutionRoute::ExternalRunner), "src");
    let auth = FabricStartAuthorization {
        endpoint_configured: true,
        authorized: true,
    };
    let built = build_start_run_request(
        &mapping,
        &auth,
        FabricStartSpec {
            pipeline_key: "pipe-1".to_string(),
            display_name: "Run".to_string(),
            parameters: vec![FabricRunParameter {
                name: "mode".to_string(),
                value: FabricParameterValue::Text {
                    value: "fast".to_string(),
                },
            }],
            job_id: None,
            reexecution: FabricReexecution::NotTolerated,
        },
    )
    .expect("start builds");
    let value = serde_json::to_value(&built).expect("json");
    let keys: BTreeSet<&str> = value
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "command_id",
            "correlation",
            "display_name",
            "parameters",
            "pipeline_key",
            "reexecution"
        ])
    );
    assert!(!value
        .as_object()
        .expect("object")
        .contains_key("external_refs"));
    assert_eq!(built.command_id, mapping.command_id);
    assert_eq!(
        built.correlation.as_deref(),
        Some(mapping.correlation.as_str())
    );
    assert_eq!(built.rpc_name(), "StartRun");
    // No ListReports-shaped surface anywhere on the start type:
    // publications arrive only as ObserveRun facts (AC3).
    let text = serde_json::to_string(&built).expect("text");
    assert!(!text.contains("external_refs"));
    assert!(!text.contains("list_reports"));
}

#[test]
fn start_guards_factory_route_endpoint_and_authorization() {
    let spec = FabricStartSpec {
        pipeline_key: "pipe-1".to_string(),
        display_name: "Run".to_string(),
        parameters: Vec::new(),
        job_id: None,
        reexecution: FabricReexecution::Tolerated,
    };
    let allowed = FabricStartAuthorization {
        endpoint_configured: true,
        authorized: true,
    };
    // Factory route (with a WorkOrderRef): never re-started.
    let factory = FabricMapping::for_request(&sample_request(ExecutionRoute::Factory), "src");
    assert_eq!(
        build_start_run_request(&factory, &allowed, spec.clone()),
        Err(FabricError::FactoryRouteForbidden)
    );
    // External route without endpoint, then without authorization.
    let external =
        FabricMapping::for_request(&sample_request(ExecutionRoute::ExternalRunner), "src");
    assert_eq!(
        build_start_run_request(
            &external,
            &FabricStartAuthorization {
                endpoint_configured: false,
                authorized: true,
            },
            spec.clone()
        ),
        Err(FabricError::NoEndpointConfigured)
    );
    assert_eq!(
        build_start_run_request(
            &external,
            &FabricStartAuthorization {
                endpoint_configured: true,
                authorized: false,
            },
            spec.clone()
        ),
        Err(FabricError::StartNotAuthorized)
    );
    let tolerated = build_start_run_request(&external, &allowed, spec).expect("builds");
    assert_eq!(tolerated.rpc_name(), "StartReexecutableRun");
    // Mapping preserves actor pieces as distinct references.
    let request = sample_request(ExecutionRoute::Factory);
    let mapped = FabricMapping::for_request(&request, "src");
    assert_eq!(mapped.requester, request.requester);
    assert_eq!(mapped.effective_actor, request.effective_actor);
    assert_eq!(mapped.work_order_ref, request.work_order_ref);
    assert_eq!(mapped.identity, request.identity);
    assert_ne!(mapped.command_id, mapped.correlation);
}

#[test]
fn cursor_deduplicates_by_origin_and_sequence_and_shows_gaps() {
    let from_producer = FabricFactOrigin::FromProducer {
        producer_run_id: "prod-1".to_string(),
    };
    let page1 = FabricFactPage {
        run_id: "run-1".to_string(),
        facts: vec![
            fact("run-1", 2, from_producer.clone()),
            fact("run-1", 1, FabricFactOrigin::FabricOnly),
            fact("run-1", 1, from_producer.clone()),
        ],
        next_page_token: Some("tok-1".to_string()),
        complete: false,
        version: 1,
    };
    let mut ledger = FabricCursorLedger::new("exec-1");
    let first = ledger.ingest_page(&page1, Some("run-1")).expect("ingest");
    assert_eq!(first.new_identities.len(), 3);
    assert_eq!(first.duplicate_count, 0);
    // Same sequence under another origin is another fact;
    // ranges 1..=2 show no gap yet, stream still partial.
    assert!(!first.coverage.complete);
    assert!(first.coverage.partial);
    // Re-delivery of the same page deduplicates everything.
    let replay = ledger.ingest_page(&page1, Some("run-1")).expect("replay");
    assert_eq!(replay.new_identities.len(), 0);
    assert_eq!(replay.duplicate_count, 3);
    assert_eq!(ledger.duplicates_skipped, 3);
    assert_eq!(ledger.fact_identities.len(), 3);
    // A later page jumps to 4: sequence 3 stays a visible gap.
    let page2 = FabricFactPage {
        run_id: "run-1".to_string(),
        facts: vec![fact("run-1", 4, FabricFactOrigin::FabricOnly)],
        next_page_token: None,
        complete: true,
        version: 1,
    };
    let third = ledger.ingest_page(&page2, Some("run-1")).expect("ingest2");
    assert_eq!(third.coverage.gaps, vec![3]);
    assert!(!third.coverage.complete);
    assert!(third.coverage.partial);
    assert!(third
        .coverage
        .reasons
        .iter()
        .any(|reason| reason.starts_with("sequence-gaps")));
    assert_eq!(ledger.next_page_token, None);
    // Foreign page refused whole: cursor does not move.
    let foreign = FabricFactPage {
        run_id: "run-2".to_string(),
        facts: vec![fact("run-2", 9, FabricFactOrigin::FabricOnly)],
        next_page_token: Some("tok-x".to_string()),
        complete: true,
        version: 1,
    };
    assert_eq!(
        ledger.ingest_page(&foreign, Some("run-1")),
        Err(FabricError::ForeignRun)
    );
    assert_eq!(ledger.fact_identities.len(), 4);
    assert_eq!(ledger.pages_ingested, 3);
}

#[test]
fn publication_is_declared_until_custody_seals_it_and_never_accredits() {
    let fact = report_fact(FabricReportOutcome::Published, Some(bundle()));
    // No custody capability consulted: declared, unverified.
    let unchecked = assess_publication(&fact, None).expect("assess");
    assert_eq!(
        unchecked.availability,
        FabricAvailability::DeclaredUnverified
    );
    assert!(!unchecked.accredits_criterion);
    assert!(unchecked
        .limitations
        .iter()
        .any(|note| note == "no-custody-capability-consulted"));
    assert_eq!(unchecked.members.len(), 2);
    assert_eq!(unchecked.members[0].custody_matched, None);
    assert_eq!(unchecked.members[1].capture_id, None);
    // Typed member identities stay distinct from the publication id.
    assert_eq!(
        unchecked.publication_id.as_ref().expect("pub").stable_key(),
        "publication-id:pub-1"
    );
    assert_eq!(
        unchecked.members[0].sha256.stable_key(),
        format!("sha256:{SHA_A}")
    );
    assert_eq!(
        unchecked.members[0]
            .capture_id
            .as_ref()
            .expect("cap")
            .stable_key(),
        "capture-id:cap-1"
    );
    // AG-03 record: declared support, not-run here, never verified.
    let record = unchecked.to_evidence_record(
        "run-1",
        "TASK-1",
        Some("src-1".to_string()),
        Some(SHA_A.to_string()),
        &criterion_identity("Criterion holds"),
        "Criterion holds",
        1_900_000_000,
    );
    record.validate().expect("evidence valid");
    assert_eq!(record.knowledge_class, KnowledgeClass::Declared);
    let derived = derive_support_state(&record, true, |_| ArtifactState::Available);
    assert_ne!(derived, SupportDerivedState::Verified);
    assert!(!derived.fulfills());

    // Partial custody: only one member sealed (prefixed digest).
    let partial = FabricCustodySnapshot {
        sealed: vec![FabricCustodyObject {
            name: "index.html".to_string(),
            digest: format!("sha256:{SHA_A}"),
            size_bytes: 10,
            reference: None,
            stage_id: None,
        }],
        held: vec!["data.json".to_string()],
        takes_more: true,
        expired: false,
    };
    let assessed = assess_publication(&fact, Some(&partial)).expect("assess partial");
    assert_eq!(assessed.availability, FabricAvailability::CustodyMissing);
    assert_eq!(assessed.members[0].custody_matched, Some(true));
    assert_eq!(assessed.members[1].custody_matched, Some(false));
    assert!(assessed
        .limitations
        .iter()
        .any(|note| note.starts_with("custody-missing-members:data.json")));
    assert!(assessed
        .limitations
        .iter()
        .any(|note| note == "custody-takes-more"));

    // Full custody seals it as available custody — and still
    // accredits nothing by itself.
    let full = FabricCustodySnapshot {
        sealed: vec![
            FabricCustodyObject {
                name: "index.html".to_string(),
                digest: SHA_A.to_string(),
                size_bytes: 10,
                reference: None,
                stage_id: None,
            },
            FabricCustodyObject {
                name: "data.json".to_string(),
                digest: format!("sha256:{SHA_B}"),
                size_bytes: 20,
                reference: None,
                stage_id: None,
            },
        ],
        held: Vec::new(),
        takes_more: false,
        expired: false,
    };
    let sealed = assess_publication(&fact, Some(&full)).expect("assess full");
    assert_eq!(sealed.availability, FabricAvailability::CustodySealed);
    assert!(!sealed.accredits_criterion);
    let sealed_record = sealed.to_evidence_record(
        "run-1",
        "TASK-1",
        None,
        None,
        &criterion_identity("Criterion holds"),
        "Criterion holds",
        1_900_000_000,
    );
    let derived_sealed = derive_support_state(&sealed_record, true, |_| ArtifactState::Available);
    assert!(!derived_sealed.fulfills());
}

#[test]
fn publication_partial_states_stay_visible() {
    let skipped = report_fact(FabricReportOutcome::Skipped, None);
    let assessed = assess_publication(&skipped, None).expect("skipped");
    assert_eq!(assessed.availability, FabricAvailability::NotPublished);
    assert_eq!(assessed.publication_id, None);
    assert!(assessed.members.is_empty());

    let no_bundle = report_fact(FabricReportOutcome::Published, None);
    let assessed = assess_publication(&no_bundle, None).expect("no bundle");
    assert_eq!(
        assessed.availability,
        FabricAvailability::DeclaredWithoutBundle
    );
    assert_eq!(assessed.publication_id, None);

    let expired_custody = FabricCustodySnapshot {
        sealed: vec![FabricCustodyObject {
            name: "index.html".to_string(),
            digest: SHA_A.to_string(),
            size_bytes: 10,
            reference: None,
            stage_id: None,
        }],
        held: Vec::new(),
        takes_more: false,
        expired: true,
    };
    let failed_fact = report_fact(FabricReportOutcome::Published, Some(bundle()));
    let assessed = assess_publication(&failed_fact, Some(&expired_custody)).expect("expired");
    assert_eq!(assessed.availability, FabricAvailability::CustodyMissing);
    assert!(assessed
        .limitations
        .iter()
        .any(|note| note == "custody-expired"));
    assert_eq!(assessed.members[0].custody_matched, Some(false));
}

#[test]
fn publication_partial_and_repeated_traversal_is_equivalent() {
    // Partial traversal: one page carrying the report fact is
    // ingested, then the publication is assessed against a
    // custody snapshot that seals only one of its two members.
    let fact = report_fact(FabricReportOutcome::Published, Some(bundle()));
    let page = FabricFactPage {
        run_id: "run-1".to_string(),
        facts: vec![fact.clone()],
        next_page_token: Some("tok-1".to_string()),
        complete: false,
        version: 1,
    };
    let mut ledger = FabricCursorLedger::new("exec-1");
    let first_ingest = ledger.ingest_page(&page, Some("run-1")).expect("ingest");
    assert_eq!(first_ingest.new_identities.len(), 1);
    assert_eq!(first_ingest.duplicate_count, 0);
    assert!(!first_ingest.coverage.complete);
    assert!(first_ingest.coverage.partial);
    assert_eq!(ledger.next_page_token.as_deref(), Some("tok-1"));

    let partial_custody = FabricCustodySnapshot {
        sealed: vec![FabricCustodyObject {
            name: "index.html".to_string(),
            digest: format!("sha256:{SHA_A}"),
            size_bytes: 10,
            reference: None,
            stage_id: None,
        }],
        held: vec!["data.json".to_string()],
        takes_more: true,
        expired: false,
    };
    let assessed = assess_publication(&fact, Some(&partial_custody)).expect("assess");
    assert_eq!(assessed.availability, FabricAvailability::CustodyMissing);
    assert!(!assessed.accredits_criterion);
    assert_eq!(assessed.members.len(), 2);
    assert_eq!(assessed.members[0].custody_matched, Some(true));
    assert_eq!(assessed.members[1].custody_matched, Some(false));
    assert!(assessed
        .limitations
        .iter()
        .any(|note| note == "report-published-declares-not-proves"));
    assert!(assessed
        .limitations
        .iter()
        .any(|note| note == "custody-takes-more"));
    assert!(assessed
        .limitations
        .iter()
        .any(|note| note.starts_with("custody-missing-members:data.json")));
    assert_eq!(
        assessed.publication_id.as_ref().expect("pub").stable_key(),
        "publication-id:pub-1"
    );
    assert_eq!(assessed.fact_identity, fact.envelope.identity());

    let record = assessed.to_evidence_record(
        "run-1",
        "TASK-1",
        Some("src-1".to_string()),
        Some(SHA_A.to_string()),
        &criterion_identity("Criterion holds"),
        "Criterion holds",
        1_900_000_000,
    );
    record.validate().expect("evidence valid");
    assert_eq!(record.knowledge_class, KnowledgeClass::Declared);
    assert_eq!(record.result, Some(ExecutionResult::NotRun));
    let derived = derive_support_state(&record, true, |_| ArtifactState::Available);
    assert!(!derived.fulfills());

    // Repeated traversal: re-ingesting the same page and
    // re-assessing the same fact reproduce the same verdicts,
    // identities and evidence record instead of duplicating or
    // drifting.
    let replay = ledger.ingest_page(&page, Some("run-1")).expect("replay");
    assert_eq!(replay.new_identities.len(), 0);
    assert_eq!(replay.duplicate_count, 1);
    assert_eq!(ledger.fact_identities.len(), 1);
    assert_eq!(ledger.duplicates_skipped, 1);
    assert_eq!(replay.coverage.observed_sequences, vec![5]);
    assert_eq!(replay.coverage.per_origin, first_ingest.coverage.per_origin);
    assert_eq!(replay.coverage.gaps, first_ingest.coverage.gaps);
    assert_eq!(replay.coverage.complete, first_ingest.coverage.complete);

    let reassessed = assess_publication(&fact, Some(&partial_custody)).expect("assess again");
    assert_eq!(reassessed, assessed);
    let record_again = reassessed.to_evidence_record(
        "run-1",
        "TASK-1",
        Some("src-1".to_string()),
        Some(SHA_A.to_string()),
        &criterion_identity("Criterion holds"),
        "Criterion holds",
        1_900_000_000,
    );
    assert_eq!(record_again.id, record.id);
    assert_eq!(record_again.producer, record.producer);
    assert_eq!(record_again.artifacts, record.artifacts);
    assert_eq!(record_again.references, record.references);
    assert_eq!(record_again.note, record.note);

    // Partial states stay visible on repetition: a skipped
    // step and a published step without a bundle name no
    // publication and carry no members.
    let skipped = report_fact(FabricReportOutcome::Skipped, None);
    let skipped_assessed = assess_publication(&skipped, None).expect("skipped");
    assert_eq!(
        skipped_assessed.availability,
        FabricAvailability::NotPublished
    );
    assert_eq!(skipped_assessed.publication_id, None);
    assert!(skipped_assessed.members.is_empty());
    let skipped_again = assess_publication(&skipped, None).expect("skipped again");
    assert_eq!(skipped_again, skipped_assessed);

    let no_bundle = report_fact(FabricReportOutcome::Published, None);
    let no_bundle_assessed = assess_publication(&no_bundle, None).expect("no bundle");
    assert_eq!(
        no_bundle_assessed.availability,
        FabricAvailability::DeclaredWithoutBundle
    );
    assert_eq!(no_bundle_assessed.publication_id, None);
    assert!(no_bundle_assessed.members.is_empty());
}
