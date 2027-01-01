use super::*;

use crate::claims::VerifiedPrincipal;

fn support(
    hash: &str,
    text: &str,
    result: ExecutionResult,
    knowledge: KnowledgeClass,
    origin: RecordOrigin,
) -> EvidenceRecord {
    EvidenceRecord {
        version: EVIDENCE_SCHEMA_VERSION,
        id: format!("ev-{hash:0>8}"),
        kind: RecordKind::Support,
        task_id: "TASK-1".to_string(),
        source_id: None,
        task_revision: None,
        criterion_hash: hash.to_string(),
        criterion_text: text.to_string(),
        criterion_index: Some(2),
        code_revision: None,
        producer: "tests".to_string(),
        method: "unit".to_string(),
        knowledge_class: knowledge,
        result: Some(result),
        verdict: None,
        command: None,
        exit_code: None,
        duration_ms: None,
        output_digest: None,
        receipt_id: None,
        termination: None,
        artifacts: Vec::new(),
        references: Vec::new(),
        scope: None,
        policy: None,
        target_status: None,
        acceptor: None,
        canonical_receipt: None,
        origin,
        recorded_at: 1_700_000_000,
        note: None,
    }
}

fn executed(hash: &str, text: &str) -> EvidenceRecord {
    let mut record = support(
        hash,
        text,
        ExecutionResult::Pass,
        KnowledgeClass::Observed,
        RecordOrigin::Local,
    );
    record.command = Some("true".to_string());
    record.exit_code = Some(0);
    record
}

#[test]
fn sha256_matches_known_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
}

#[test]
fn criterion_identity_survives_renumbering_not_editing() {
    let text = "The widget renders within 100 ms";
    let hash = criterion_identity(text);
    // Same observed text under another presentation number.
    assert_eq!(
        criterion_identity("  The widget   renders within 100 ms "),
        hash
    );
    // One character edited: different identity.
    assert_ne!(criterion_identity("The widget renders within 101 ms"), hash);
    assert_ne!(
        criterion_identity("The widget renders within 100 mss"),
        hash
    );
}

#[test]
fn executed_pass_is_verified_and_fulfills() {
    let text = "Criterion two text";
    let hash = criterion_identity(text);
    let record = executed(&hash, text);
    record.validate().expect("valid");
    let state = derive_support_state(&record, true, |_| ArtifactState::Unchecked);
    assert_eq!(state, SupportDerivedState::Verified);
    assert!(state.fulfills());
}

#[test]
fn declared_pass_without_execution_never_verifies() {
    let text = "Criterion two text";
    let hash = criterion_identity(text);
    let mut record = support(
        &hash,
        text,
        ExecutionResult::Pass,
        KnowledgeClass::Declared,
        RecordOrigin::Local,
    );
    let state = derive_support_state(&record, true, |_| ArtifactState::Available);
    assert_eq!(state, SupportDerivedState::Declared);
    record.artifacts = vec!["out/report.txt".to_string()];
    let state = derive_support_state(&record, true, |_| ArtifactState::Available);
    assert_eq!(state, SupportDerivedState::Available);
    let state = derive_support_state(&record, true, |_| ArtifactState::Unavailable);
    assert_eq!(state, SupportDerivedState::NotAvailable);
    let state = derive_support_state(&record, true, |_| ArtifactState::Unchecked);
    assert_eq!(state, SupportDerivedState::Declared);
    // Imported observed run: still not verified by the import.
    let mut imported = executed(&hash, text);
    imported.origin = RecordOrigin::Imported {
        from_source: Some("src-a".to_string()),
    };
    imported.artifacts = vec!["out/report.txt".to_string()];
    let state = derive_support_state(&imported, true, |_| ArtifactState::Available);
    assert_eq!(state, SupportDerivedState::Available);
}

#[test]
fn not_run_blocked_failed_and_stale_never_fulfill() {
    let text = "Criterion two text";
    let hash = criterion_identity(text);
    for (result, expected) in [
        (ExecutionResult::NotRun, SupportDerivedState::NotRun),
        (ExecutionResult::Blocked, SupportDerivedState::Blocked),
        (ExecutionResult::Fail, SupportDerivedState::Failed),
    ] {
        let record = support(
            &hash,
            text,
            result,
            KnowledgeClass::Declared,
            RecordOrigin::Local,
        );
        let state = derive_support_state(&record, true, |_| ArtifactState::Available);
        assert_eq!(state, expected);
        assert!(!state.fulfills());
    }
    let record = executed(&hash, text);
    let state = derive_support_state(&record, false, |_| ArtifactState::Available);
    assert_eq!(state, SupportDerivedState::Stale);
    assert!(!state.fulfills());
}

#[test]
fn report_keeps_history_after_edit_and_delete() {
    let old_text = "Original criterion";
    let old_hash = criterion_identity(old_text);
    let record = executed(&old_hash, old_text);
    // Text edited by one character: identity moved to history.
    let edited = vec![CurrentCriterion {
        index: 1,
        text: "Originall criterion".to_string(),
    }];
    let report = build_report(
        "TASK-1",
        None,
        "To Do",
        &edited,
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
    );
    assert_eq!(report.criteria.len(), 1);
    assert!(!report.criteria[0].fulfilled_by_verified_support);
    assert_eq!(report.historical.len(), 1);
    assert_eq!(
        report.historical[0].supports[0].derived_state,
        SupportDerivedState::Stale
    );
    // Renumbered only: same identity, still fulfilled, index moved.
    let renumbered = vec![
        CurrentCriterion {
            index: 1,
            text: "Inserted first".to_string(),
        },
        CurrentCriterion {
            index: 2,
            text: old_text.to_string(),
        },
    ];
    let report = build_report(
        "TASK-1",
        None,
        "To Do",
        &renumbered,
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
    );
    assert!(report.historical.is_empty());
    let group = &report.criteria[1];
    assert_eq!(group.current_index, Some(2));
    assert!(group.fulfilled_by_verified_support);
    // Deleted: history only.
    let report = build_report(
        "TASK-1",
        None,
        "To Do",
        &[],
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
    );
    assert!(report.criteria.is_empty());
    assert_eq!(report.historical.len(), 1);
}

#[test]
fn acceptance_confirmation_requires_receipt_for_confirmed() {
    let text = "Criterion text";
    let hash = criterion_identity(text);
    let mut record = support(
        &hash,
        text,
        ExecutionResult::Pass,
        KnowledgeClass::Declared,
        RecordOrigin::Local,
    );
    record.kind = RecordKind::Acceptance;
    record.result = None;
    record.acceptor = Some(VerifiedPrincipal {
        subject: "alice".to_string(),
        kind: "local".to_string(),
        account: None,
    });
    record.validate().expect("valid acceptance");
    assert_eq!(
        acceptance_confirmation(&record, true, "To Do"),
        AcceptanceConfirmation::RecordedPending
    );
    record.target_status = Some("Done".to_string());
    assert_eq!(
        acceptance_confirmation(&record, true, "Done"),
        AcceptanceConfirmation::ObservedExternal
    );
    record.canonical_receipt = Some("rcpt-1".to_string());
    assert_eq!(
        acceptance_confirmation(&record, true, "Done"),
        AcceptanceConfirmation::ConfirmedByReceipt
    );
    assert_eq!(
        acceptance_confirmation(&record, false, "Done"),
        AcceptanceConfirmation::Historical
    );
}

#[test]
fn validation_rejects_hash_text_mismatch_and_bad_kinds() {
    let text = "Criterion text";
    let mut record = executed(&"0".repeat(64), text);
    assert_eq!(
        record.validate(),
        Err(EvidenceError::InvalidField("criterionHash"))
    );
    record.criterion_hash = criterion_identity(text);
    record.kind = RecordKind::Evaluation;
    record.verdict = None;
    assert_eq!(
        record.validate(),
        Err(EvidenceError::InvalidField("verdict"))
    );
    record.kind = RecordKind::Acceptance;
    record.acceptor = None;
    assert_eq!(
        record.validate(),
        Err(EvidenceError::InvalidField("acceptor"))
    );
}

fn revision_hex(pair: &str) -> String {
    pair.repeat(32)
}

fn executed_with_provenance(
    hash: &str,
    text: &str,
    task_revision: Option<String>,
    code_revision: Option<String>,
) -> EvidenceRecord {
    let mut record = executed(hash, text);
    record.task_revision = task_revision;
    record.code_revision = code_revision;
    record
}

#[test]
fn freshness_exposure_distinguishes_dimensions_without_degrading() {
    let text = "Freshness criterion holds";
    let hash = criterion_identity(text);
    let task_then = revision_hex("a1");
    let task_now = revision_hex("b2");
    let record = executed_with_provenance(
        &hash,
        text,
        Some(task_then.clone()),
        Some("code-a".to_string()),
    );
    record.validate().expect("valid provenance");
    // Both dimensions match: affirmatively current.
    assert_eq!(
        support_freshness(&record, Some(&task_then), Some("code-a")),
        SupportFreshness::Current
    );
    assert!(support_freshness(&record, Some(&task_then), Some("code-a")).is_current());
    // Body/task dimension moved only.
    assert_eq!(
        support_freshness(&record, Some(&task_now), Some("code-a")),
        SupportFreshness::StaleTaskRevision
    );
    // Code dimension moved only.
    assert_eq!(
        support_freshness(&record, Some(&task_then), Some("code-b")),
        SupportFreshness::StaleCodeRevision
    );
    // Both moved.
    assert_eq!(
        support_freshness(&record, Some(&task_now), Some("code-b")),
        SupportFreshness::StaleRevision
    );
    // Unobserved current code revision: unknown, never presumed.
    assert_eq!(
        support_freshness(&record, Some(&task_then), None),
        SupportFreshness::Unknown
    );
    // Record without declared provenance: unknown.
    let bare = executed(&hash, text);
    assert_eq!(
        support_freshness(&bare, Some(&task_then), Some("code-a")),
        SupportFreshness::Unknown
    );
}

#[test]
fn required_freshness_degrades_only_accreditation() {
    let text = "Freshness criterion holds";
    let hash = criterion_identity(text);
    let task_then = revision_hex("a1");
    let task_now = revision_hex("b2");
    let record = executed_with_provenance(
        &hash,
        text,
        Some(task_then.clone()),
        Some("code-a".to_string()),
    );
    let unchecked = |_: &str| ArtifactState::Unchecked;
    // Before: default derivation accredits verbatim.
    assert_eq!(
        derive_support_state(&record, true, unchecked),
        SupportDerivedState::Verified
    );
    assert_eq!(
        derive_support_state_with_freshness(&record, true, unchecked, None),
        SupportDerivedState::Verified
    );
    assert_eq!(
        derive_support_state_with_freshness(
            &record,
            true,
            unchecked,
            Some(&FreshnessRequirement::none())
        ),
        SupportDerivedState::Verified
    );
    // Body changed under a demanded current task revision:
    // no longer accredits in current.
    let body_fresh = FreshnessRequirement {
        task_revision: Some(task_now.clone()),
        code_revision: None,
    };
    let degraded = derive_support_state_with_freshness(&record, true, unchecked, Some(&body_fresh));
    assert_eq!(degraded, SupportDerivedState::StaleRevision);
    assert!(!degraded.fulfills());
    // Code changed under a demanded current code revision.
    let code_fresh = FreshnessRequirement {
        task_revision: None,
        code_revision: Some("code-b".to_string()),
    };
    assert_eq!(
        derive_support_state_with_freshness(&record, true, unchecked, Some(&code_fresh)),
        SupportDerivedState::StaleRevision
    );
    // Demanded revisions equal to the recorded provenance:
    // still accredits.
    let satisfied = FreshnessRequirement {
        task_revision: Some(task_then.clone()),
        code_revision: Some("code-a".to_string()),
    };
    assert_eq!(
        derive_support_state_with_freshness(&record, true, unchecked, Some(&satisfied)),
        SupportDerivedState::Verified
    );
    // Demanding a dimension the record never declared fails
    // closed instead of presuming currency.
    let bare = executed(&hash, text);
    assert_eq!(
        derive_support_state_with_freshness(&bare, true, unchecked, Some(&code_fresh)),
        SupportDerivedState::StaleRevision
    );
    // Non-accrediting states keep their precise meaning.
    let text2 = "Declared criterion text";
    let hash2 = criterion_identity(text2);
    let mut declared = support(
        &hash2,
        text2,
        ExecutionResult::Pass,
        KnowledgeClass::Declared,
        RecordOrigin::Local,
    );
    declared.task_revision = Some(task_then.clone());
    assert_eq!(
        derive_support_state_with_freshness(&declared, true, unchecked, Some(&body_fresh)),
        SupportDerivedState::Declared
    );
    let failed = support(
        &hash2,
        text2,
        ExecutionResult::Fail,
        KnowledgeClass::Observed,
        RecordOrigin::Local,
    );
    assert_eq!(
        derive_support_state_with_freshness(&failed, true, unchecked, Some(&body_fresh)),
        SupportDerivedState::Failed
    );
}

#[test]
fn report_freshness_before_after_and_renumber_reuse() {
    let text = "Freshness criterion holds";
    let hash = criterion_identity(text);
    let task_then = revision_hex("a1");
    let task_now = revision_hex("b2");
    let record = executed_with_provenance(
        &hash,
        text,
        Some(task_then.clone()),
        Some("code-a".to_string()),
    );
    let current = vec![CurrentCriterion {
        index: 1,
        text: text.to_string(),
    }];
    // Before: without demanding freshness the report accredits
    // exactly as before, but exposes the moved task dimension
    // and the observed current code revision.
    let exposed = build_report_with_freshness(
        "TASK-1",
        Some(task_now.clone()),
        "To Do",
        &current,
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
        Some("code-b".to_string()),
        None,
    );
    assert_eq!(exposed.current_code_revision.as_deref(), Some("code-b"));
    assert!(exposed.required_freshness.is_none());
    let support = &exposed.criteria[0].supports[0];
    assert_eq!(support.derived_state, SupportDerivedState::Verified);
    assert_eq!(support.freshness, SupportFreshness::StaleRevision);
    assert!(exposed.criteria[0].fulfilled_by_verified_support);
    // After: demanding the current revisions stops accrediting
    // in current (body and code both moved here).
    let demanded = FreshnessRequirement {
        task_revision: Some(task_now.clone()),
        code_revision: Some("code-b".to_string()),
    };
    let degraded = build_report_with_freshness(
        "TASK-1",
        Some(task_now.clone()),
        "To Do",
        &current,
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
        Some("code-b".to_string()),
        Some(&demanded),
    );
    assert_eq!(
        degraded.required_freshness.as_ref(),
        Some(&demanded),
        "the report states the freshness it was derived under"
    );
    let support = &degraded.criteria[0].supports[0];
    assert_eq!(support.derived_state, SupportDerivedState::StaleRevision);
    assert!(!degraded.criteria[0].fulfilled_by_verified_support);
    // Renumbering keeps the identity and the default reuse
    // (HDB-31); only the descriptive task freshness notes the
    // file bytes moved.
    let renumbered = vec![
        CurrentCriterion {
            index: 1,
            text: "Inserted first".to_string(),
        },
        CurrentCriterion {
            index: 2,
            text: text.to_string(),
        },
    ];
    let reused = build_report(
        "TASK-1",
        Some(task_now),
        "To Do",
        &renumbered,
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
    );
    let group = &reused.criteria[1];
    assert_eq!(group.current_index, Some(2));
    assert!(group.fulfilled_by_verified_support);
    assert_eq!(
        group.supports[0].derived_state,
        SupportDerivedState::Verified
    );
    assert_eq!(
        group.supports[0].freshness,
        SupportFreshness::StaleTaskRevision
    );
    assert!(reused.current_code_revision.is_none());
    assert!(reused.required_freshness.is_none());
}

#[test]
fn support_view_without_freshness_still_deserializes() {
    // Documents written before HDB-53 carry no freshness field.
    let text = "Freshness criterion holds";
    let hash = criterion_identity(text);
    let record = executed(&hash, text);
    let view = SupportView {
        record,
        derived_state: SupportDerivedState::Verified,
        freshness: SupportFreshness::Unknown,
        rewrite_status: EvidenceRewriteStatus::Unknown,
        superseded_by: None,
    };
    let wire = serde_json::to_value(&view).expect("serialize view");
    assert!(
        wire.get("freshness").is_none(),
        "unknown stays off the wire"
    );
    assert!(
        wire.get("rewriteStatus").is_none(),
        "unknown rewrite status stays off the wire"
    );
    assert!(wire.get("supersededBy").is_none(), "{wire}");
    let reparsed: SupportView =
        serde_json::from_value(wire).expect("view without freshness parses");
    assert_eq!(reparsed.freshness, SupportFreshness::Unknown);
    assert_eq!(reparsed.rewrite_status, EvidenceRewriteStatus::Unknown);
    assert_eq!(reparsed.superseded_by, None);
}

fn pair(old: &str, new: &str) -> RewritePair {
    RewritePair {
        old_commit: old.to_string(),
        new_commit: new.to_string(),
    }
}

#[test]
fn post_rewrite_pairs_parse_real_flattened_and_malformed() {
    let real = parse_post_rewrite_pairs("old1 new1\nold2 new2 extra\n");
    assert_eq!(
        real.pairs,
        vec![pair("old1", "new1"), pair("old2", "new2")],
        "{real:?}"
    );
    assert!(real.diagnostics.is_empty(), "{real:?}");
    let flattened = parse_post_rewrite_pairs("old1 new1;old2 new2;");
    assert_eq!(flattened.pairs, real.pairs, "{flattened:?}");
    let malformed = parse_post_rewrite_pairs("lonely\nold1 new1\n");
    assert_eq!(malformed.pairs, vec![pair("old1", "new1")]);
    assert_eq!(malformed.diagnostics.len(), 1, "{malformed:?}");
    let duplicate = parse_post_rewrite_pairs("old1 new1\nold1 new1\n");
    assert_eq!(duplicate.pairs, vec![pair("old1", "new1")]);
}

#[test]
fn rewrite_terminal_follows_chains_and_squash_without_inventing() {
    let chain = vec![pair("a", "b"), pair("b", "c")];
    assert_eq!(rewrite_terminal("a", &chain).as_deref(), Some("c"));
    assert_eq!(rewrite_terminal("b", &chain).as_deref(), Some("c"));
    assert_eq!(rewrite_terminal("c", &chain).as_deref(), Some("c"));
    assert_eq!(
        rewrite_terminal("untouched", &chain).as_deref(),
        Some("untouched")
    );
    // Squash: several origins converge on one destination, with
    // the intermediate amend pairs behind the same squash.
    let squash = vec![
        pair("s1", "mid"),
        pair("mid", "final"),
        pair("s1", "final"),
        pair("s2", "final"),
        pair("s3", "final"),
    ];
    for origin in ["s1", "mid", "s2", "s3"] {
        assert_eq!(
            rewrite_terminal(origin, &squash).as_deref(),
            Some("final"),
            "{origin}"
        );
    }
    // Cycle and ambiguity stay unknown: nothing is invented.
    let cycle = vec![pair("x", "y"), pair("y", "x")];
    assert_eq!(rewrite_terminal("x", &cycle), None);
    let ambiguous = vec![pair("a", "b"), pair("a", "c")];
    assert_eq!(rewrite_terminal("a", &ambiguous), None);
    // A self-pair is identity, never a loop.
    let identity = vec![pair("a", "a")];
    assert_eq!(rewrite_terminal("a", &identity).as_deref(), Some("a"));
}

#[test]
fn superseded_support_needs_revalidation_others_unchanged() {
    let text = "Rewrite criterion holds";
    let hash = criterion_identity(text);
    let rewrites = vec![pair("code-old", "code-new")];
    let unchecked = |_: &str| ArtifactState::Unchecked;
    let mut record = executed_with_provenance(&hash, text, None, Some("code-old".to_string()));
    record.id = "ev-superseded".to_string();
    assert_eq!(
        evidence_rewrite_status(&record, &rewrites),
        EvidenceRewriteStatus::Superseded
    );
    assert_eq!(
        superseded_by(&record, &rewrites).as_deref(),
        Some("code-new")
    );
    // Without captured pairs the same record accredits as before.
    assert_eq!(
        derive_support_state_with_freshness_and_rewrites(&record, true, unchecked, None, &[],),
        SupportDerivedState::Verified
    );
    let degraded =
        derive_support_state_with_freshness_and_rewrites(&record, true, unchecked, None, &rewrites);
    assert_eq!(degraded, SupportDerivedState::NeedsRevalidation);
    assert!(!degraded.fulfills());
    assert_eq!(degraded.as_str(), "needs-revalidation");
    // A fresh support against the rewritten revision accredits.
    let fresh = executed_with_provenance(&hash, text, None, Some("code-new".to_string()));
    assert_eq!(
        evidence_rewrite_status(&fresh, &rewrites),
        EvidenceRewriteStatus::Current
    );
    assert_eq!(superseded_by(&fresh, &rewrites), None);
    assert_eq!(
        derive_support_state_with_freshness_and_rewrites(&fresh, true, unchecked, None, &rewrites,),
        SupportDerivedState::Verified
    );
    // No declared code revision: unknown, derivation unchanged.
    let bare = executed(&hash, text);
    assert_eq!(
        evidence_rewrite_status(&bare, &rewrites),
        EvidenceRewriteStatus::Unknown
    );
    assert_eq!(
        derive_support_state_with_freshness_and_rewrites(&bare, true, unchecked, None, &rewrites,),
        SupportDerivedState::Verified
    );
    // A declared (never fulfilling) support keeps its precise
    // state; only the descriptive status signals supersession.
    let mut declared = support(
        &hash,
        text,
        ExecutionResult::Pass,
        KnowledgeClass::Declared,
        RecordOrigin::Local,
    );
    declared.code_revision = Some("code-old".to_string());
    assert_eq!(
        derive_support_state_with_freshness_and_rewrites(
            &declared, true, unchecked, None, &rewrites,
        ),
        SupportDerivedState::Declared
    );
    assert!(evidence_rewrite_status(&declared, &rewrites).is_superseded());
}

#[test]
fn report_with_rewrites_preserves_record_and_stops_fulfilling() {
    let text = "Rewrite criterion holds";
    let hash = criterion_identity(text);
    let rewrites = vec![pair("code-old", "code-new"), pair("other", "code-new")];
    let mut record = executed_with_provenance(&hash, text, None, Some("code-old".to_string()));
    record.id = "ev-report-rewrite".to_string();
    let before = record.clone();
    let current = vec![CurrentCriterion {
        index: 1,
        text: text.to_string(),
    }];
    let report = build_report_with_freshness_and_rewrites(
        "TASK-1",
        None,
        "To Do",
        &current,
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
        Some("code-new".to_string()),
        None,
        &rewrites,
    );
    assert_eq!(report.rewrites, rewrites);
    assert!(!report.criteria[0].fulfilled_by_verified_support);
    let support = &report.criteria[0].supports[0];
    assert_eq!(
        support.record, before,
        "the record is preserved verbatim as history"
    );
    assert_eq!(support.record.code_revision.as_deref(), Some("code-old"));
    assert_eq!(
        support.derived_state,
        SupportDerivedState::NeedsRevalidation
    );
    assert_eq!(support.rewrite_status, EvidenceRewriteStatus::Superseded);
    assert_eq!(support.superseded_by.as_deref(), Some("code-new"));
    // The pre-HDB-82 report over the same record still accredits
    // and carries no rewrite exposure.
    let plain = build_report(
        "TASK-1",
        None,
        "To Do",
        &current,
        std::slice::from_ref(&record),
        |_| ArtifactState::Unchecked,
    );
    assert!(plain.criteria[0].fulfilled_by_verified_support);
    assert!(plain.rewrites.is_empty());
    assert_eq!(
        plain.criteria[0].supports[0].rewrite_status,
        EvidenceRewriteStatus::Unknown
    );
}

#[test]
fn amend_journey_revalidates_against_rewritten_revision() {
    // Full amend journey (HDB-161): support executed against the
    // original commit stops accrediting once the captured
    // post-rewrite chain supersedes it, while the record stays
    // preserved verbatim; a fresh execution against the rewritten
    // revision accredits again.
    let text = "Amend journey criterion holds";
    let hash = criterion_identity(text);
    let captured = parse_post_rewrite_pairs("code-old code-amended\ncode-amended code-final\n");
    assert!(captured.diagnostics.is_empty(), "{captured:?}");
    let rewrites = captured.pairs;

    let mut original = executed_with_provenance(&hash, text, None, Some("code-old".to_string()));
    original.id = "ev-amend-original".to_string();
    original.validate().expect("valid original support");
    assert_eq!(
        superseded_by(&original, &rewrites).as_deref(),
        Some("code-final"),
        "the terminal follows amend then rebase"
    );
    assert_eq!(
        evidence_rewrite_status(&original, &rewrites),
        EvidenceRewriteStatus::Superseded
    );

    let current = vec![CurrentCriterion {
        index: 1,
        text: text.to_string(),
    }];
    // Before the rewrites are supplied the same record accredits.
    let before = build_report_with_freshness_and_rewrites(
        "TASK-1",
        None,
        "To Do",
        &current,
        std::slice::from_ref(&original),
        |_| ArtifactState::Unchecked,
        Some("code-final".to_string()),
        None,
        &[],
    );
    assert!(before.criteria[0].fulfilled_by_verified_support);
    assert_eq!(
        before.criteria[0].supports[0].derived_state,
        SupportDerivedState::Verified
    );

    // After capture: supersession wins even over a freshness
    // demand the recorded provenance satisfies.
    let satisfied = FreshnessRequirement {
        task_revision: None,
        code_revision: Some("code-old".to_string()),
    };
    let after = build_report_with_freshness_and_rewrites(
        "TASK-1",
        None,
        "To Do",
        &current,
        std::slice::from_ref(&original),
        |_| ArtifactState::Unchecked,
        Some("code-final".to_string()),
        Some(&satisfied),
        &rewrites,
    );
    assert!(!after.criteria[0].fulfilled_by_verified_support);
    let stale = &after.criteria[0].supports[0];
    assert_eq!(stale.record, original, "the record is preserved verbatim");
    assert_eq!(stale.derived_state, SupportDerivedState::NeedsRevalidation);
    assert_eq!(stale.rewrite_status, EvidenceRewriteStatus::Superseded);
    assert_eq!(stale.superseded_by.as_deref(), Some("code-final"));

    // A fresh execution against the rewritten revision accredits.
    let mut fresh = executed_with_provenance(&hash, text, None, Some("code-final".to_string()));
    fresh.id = "ev-amend-fresh".to_string();
    let recovered = build_report_with_freshness_and_rewrites(
        "TASK-1",
        None,
        "To Do",
        &current,
        &[original, fresh],
        |_| ArtifactState::Unchecked,
        Some("code-final".to_string()),
        None,
        &rewrites,
    );
    assert!(recovered.criteria[0].fulfilled_by_verified_support);
    let states: Vec<SupportDerivedState> = recovered.criteria[0]
        .supports
        .iter()
        .map(|support| support.derived_state)
        .collect();
    assert!(
        states.contains(&SupportDerivedState::NeedsRevalidation),
        "{states:?}"
    );
    assert!(
        states.contains(&SupportDerivedState::Verified),
        "{states:?}"
    );
}
