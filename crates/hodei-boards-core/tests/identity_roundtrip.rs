//! JSON and constructor parity for Fabric identity values.
use hodei_boards_core::{
    assess_publication, FabricAvailability, FabricFactCausation, FabricFactEnvelope,
    FabricFactOrigin, FabricIdentity, FabricProjectionFact, FabricPublicationRef,
    FabricReportBundle, FabricReportMember, FabricReportOutcome, FabricReportPublished,
    KnowledgeClass,
};
use serde_json::{from_value, json, to_value};

fn valid_digest_a() -> String {
    "a".repeat(64)
}

fn valid_digest_b() -> String {
    "b".repeat(64)
}

fn sample_published_fact() -> FabricProjectionFact {
    FabricProjectionFact {
        envelope: FabricFactEnvelope {
            run_id: "run-1".to_string(),
            sequence: 7,
            observed_at_unix: Some(1_900_000_000),
            caused_by: Some(FabricFactCausation::CommandIssued {
                correlation: "corr-1".to_string(),
            }),
            origin: FabricFactOrigin::FromProducer {
                producer_run_id: "prod-1".to_string(),
            },
        },
        fact_kind: "report_published".to_string(),
        state_transition: None,
        phase_changed: None,
        execution_linked: None,
        report_published: Some(FabricReportPublished {
            name: "summary".to_string(),
            outcome: FabricReportOutcome::Published,
            stage_id: Some("stage-1".to_string()),
            reason: None,
            bundle: Some(FabricReportBundle {
                publication_id: "pub-1".to_string(),
                format: "html-bundle".to_string(),
                entry_points: vec!["index.html".to_string()],
                members: vec![
                    FabricReportMember {
                        rel_path: "index.html".to_string(),
                        sha256: valid_digest_a(),
                        size_bytes: 128,
                        capture_id: Some("cap-1".to_string()),
                    },
                    FabricReportMember {
                        rel_path: "data.json".to_string(),
                        sha256: valid_digest_b(),
                        size_bytes: 64,
                        capture_id: None,
                    },
                ],
            }),
        }),
        observed_artifact: None,
    }
}

#[test]
fn rejects_values_rejected_by_constructors() {
    assert!(FabricIdentity::sha256("bad").is_err());
    assert!(FabricIdentity::sha256(format!("sha256:{}", valid_digest_a())).is_err());
    assert!(FabricIdentity::sha256(valid_digest_a().to_uppercase()).is_err());
    assert!(FabricIdentity::publication_id("").is_err());
    assert!(FabricIdentity::publication_id("   ").is_err());

    for (kind, value) in [
        ("sha256", "bad".to_string()),
        ("sha256", format!("sha256:{}", valid_digest_a())),
        ("sha256", valid_digest_a().to_uppercase()),
        ("publication-id", "".to_string()),
        ("publication-id", "   ".to_string()),
        ("command-id", "".to_string()),
        ("fabric-run-id", "bad id".to_string()),
        ("producer-run-id", "bad\nid".to_string()),
        ("capture-id", "".to_string()),
    ] {
        assert!(
            from_value::<FabricIdentity>(json!({ "kind": kind, "value": value })).is_err(),
            "expected JSON deserialize to reject kind={kind} value={value:?}"
        );
    }
}

#[test]
fn preserves_valid_identities_and_wire_names() {
    for id in [
        FabricIdentity::command_id("a").unwrap(),
        FabricIdentity::producer_run_id("a").unwrap(),
        FabricIdentity::fabric_run_id("a").unwrap(),
        FabricIdentity::publication_id("b").unwrap(),
        FabricIdentity::capture_id("c").unwrap(),
        FabricIdentity::sha256(valid_digest_a()).unwrap(),
    ] {
        let wire = to_value(&id).unwrap();
        assert_eq!(wire["kind"], id.kind.as_str());
        assert_eq!(wire["value"], id.value);
        assert_eq!(from_value::<FabricIdentity>(wire).unwrap(), id);
    }
}

#[test]
fn valid_publication_roundtrips_without_claiming_remote_authenticity() {
    let fact = sample_published_fact();
    let publication = assess_publication(&fact, None).expect("valid publication projection");
    assert_eq!(publication.availability, FabricAvailability::DeclaredUnverified);
    assert!(!publication.accredits_criterion);
    assert!(publication
        .limitations
        .iter()
        .any(|note| note == "no-custody-capability-consulted"));

    let wire = to_value(&publication).expect("serialize publication");
    let decoded: FabricPublicationRef = from_value(wire).expect("deserialize valid publication");
    assert_eq!(decoded, publication);
    assert_eq!(decoded.availability, FabricAvailability::DeclaredUnverified);
    assert!(!decoded.accredits_criterion);

    let evidence = decoded.to_evidence_record(
        "run-1",
        "TASK-1",
        Some("src-1".to_string()),
        None,
        "crit-hash",
        "Criterion",
        1_900_000_000,
    );
    assert_eq!(evidence.knowledge_class, KnowledgeClass::Declared);
}

#[test]
fn rejects_invalid_historical_publication_without_rewriting() {
    let publication = assess_publication(&sample_published_fact(), None).expect("valid baseline");

    // Corrupt publicationId in serialized history.
    let mut bad_pub_id = to_value(&publication).expect("serialize");
    bad_pub_id["publicationId"]["value"] = json!("");
    let bad_pub_snapshot = bad_pub_id.clone();
    assert!(from_value::<FabricPublicationRef>(bad_pub_id.clone()).is_err());
    assert_eq!(bad_pub_id, bad_pub_snapshot);

    // Corrupt member sha256 digest in serialized history.
    let mut bad_digest = to_value(&publication).expect("serialize");
    bad_digest["members"][0]["sha256"]["value"] = json!("not-a-sha256");
    let bad_digest_snapshot = bad_digest.clone();
    assert!(from_value::<FabricPublicationRef>(bad_digest.clone()).is_err());
    assert_eq!(bad_digest, bad_digest_snapshot);

    // Corrupt member captureId in serialized history.
    let mut bad_capture = to_value(&publication).expect("serialize");
    bad_capture["members"][0]["captureId"]["value"] = json!("");
    let bad_capture_snapshot = bad_capture.clone();
    assert!(from_value::<FabricPublicationRef>(bad_capture.clone()).is_err());
    assert_eq!(bad_capture, bad_capture_snapshot);
}
