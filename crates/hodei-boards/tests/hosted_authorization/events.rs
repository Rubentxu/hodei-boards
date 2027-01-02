//! Revocation and cursor tests: revocation cuts the
//! subscription, cursor and cache; cursor tampering and
//! principal binding fail closed.

use super::*;

#[tokio::test]
async fn ac3_revocation_cuts_subscription_cursor_and_cache() {
    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let log = fixture.service.events();
    log.append(
        source_hrn("acme", "src-main"),
        "task-updated",
        Some("HDB-1".to_string()),
    );
    log.append(
        source_hrn("acme", "src-main"),
        "task-updated",
        Some("HDB-2".to_string()),
    );
    log.append(source_hrn("acme", "src-main"), "source-changed", None);

    let (replayed, cursor) = fixture
        .service
        .replay(&alice, &acme, None)
        .expect("replay rev1");
    let kinds: Vec<String> = replayed.iter().map(|e| e.kind.clone()).collect();
    assert_eq!(kinds, vec!["task-updated", "source-changed"]);
    assert!(replayed
        .iter()
        .all(|e| e.task_id.as_deref() != Some("HDB-2")));

    let subscription = fixture.service.subscribe(&alice, &acme);
    assert!(subscription.allows(fixture.service.authorizer().as_ref(), &alice, &acme));

    let subject = "hrn:hodei:iam:global:acme:User/alice";
    let cache = fixture.service.cache();
    let key = HostedQueryCache::key(
        "acme",
        subject,
        "rev1",
        acme.source_hrn(),
        &query_fingerprint(&["Alpha"]),
    );
    let other_key = HostedQueryCache::key(
        "other",
        "hrn:hodei:iam:global:other:User/carol",
        "rev1",
        acme.source_hrn(),
        &query_fingerprint(&["Alpha"]),
    );
    assert_ne!(key, other_key, "cache keys must differ per principal");
    cache.put(&key, subject, "rev1", "cached-alpha".to_string());
    assert_eq!(
        cache.get(&key, subject, "rev1").as_deref(),
        Some("cached-alpha")
    );
    assert_eq!(cache.get(&key, subject, "rev2"), None);

    // Draft edit alone changes nothing (AC3): rev3 still draft.
    let draft = PolicyBundleDraft::new("rev3", None, POLICY_REV1);
    assert_eq!(draft.diagnostic().state, BundleState::Draft);
    assert_eq!(fixture.service.diagnostic().revision, "rev1");
    assert!(fixture
        .service
        .authorizer()
        .can_read_task(&alice, &acme, "HDB-1"));

    // Publishing rev2 (revocation) cuts subscription, cursor and cache.
    let diag = fixture.service.publish(effective("rev2", POLICY_REV2));
    assert_eq!(diag.revision, "rev2");
    assert!(!subscription.allows(fixture.service.authorizer().as_ref(), &alice, &acme));
    assert_eq!(
        fixture.service.replay(&alice, &acme, Some(&cursor)).err(),
        Some(HostedError::StaleRevision)
    );
    assert!(cache.is_empty(), "revision purge must drop rev1 entries");
    assert_eq!(cache.get(&key, subject, "rev1"), None);
    assert!(!fixture
        .service
        .authorizer()
        .can_read_task(&alice, &acme, "HDB-1"));

    // Publishing rev3 restores access under the new revision only.
    fixture.service.publish(effective("rev3", POLICY_REV1));
    assert!(fixture
        .service
        .authorizer()
        .can_read_task(&alice, &acme, "HDB-1"));
    assert_eq!(
        fixture.service.replay(&alice, &acme, Some(&cursor)).err(),
        Some(HostedError::StaleRevision),
        "old-revision cursor must never replay after later publications"
    );
}

#[tokio::test]
async fn ac3_cursor_tamper_and_principal_binding() {
    let fixture = fixture().await;
    let (alice, _) = acme_scope(&fixture, "alice").await;
    let bob = context_for("bob").await;
    let secret = "test-secret-not-for-production";
    let cursor = hodei_boards::hosted::issue_cursor(secret, &alice, "rev1", 7);
    assert_eq!(validate_cursor(secret, &alice, "rev1", &cursor), Ok(7));
    assert_eq!(
        validate_cursor(secret, &bob, "rev1", &cursor),
        Err(HostedError::InvalidCursor)
    );
    assert_eq!(
        validate_cursor(secret, &alice, "rev2", &cursor),
        Err(HostedError::StaleRevision)
    );
    let forged = format!("{}x", &cursor[..cursor.len() - 1]);
    assert_eq!(
        validate_cursor(secret, &alice, "rev1", &forged),
        Err(HostedError::InvalidCursor)
    );
    assert_eq!(
        validate_cursor(secret, &alice, "rev1", "garbage"),
        Err(HostedError::InvalidCursor)
    );
}

#[tokio::test]
async fn pruned_cursor_fails_closed_with_cursor_expired() {
    // HDB-307 AC2: once pruning passes a live cursor, replay must
    // fail closed (CursorExpired, resync) — never a partial replay.
    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let log = fixture.service.events();
    log.append(
        source_hrn("acme", "src-main"),
        "task-updated",
        Some("HDB-1".to_string()),
    );
    let (_, cursor) = fixture
        .service
        .replay(&alice, &acme, None)
        .expect("initial replay");
    for _ in 0..(EVENT_LOG_MAX_RETAINED + 2) {
        log.append(
            source_hrn("acme", "src-main"),
            "task-updated",
            Some("HDB-1".to_string()),
        );
    }
    assert!(log.base_seq() >= 1, "pruning must have advanced base_seq");
    assert!(log.retained_len() <= EVENT_LOG_MAX_RETAINED);
    assert_eq!(
        fixture.service.replay(&alice, &acme, Some(&cursor)).err(),
        Some(HostedError::CursorExpired),
        "cursor behind the retained window must expire, not replay partially"
    );
    // Cursor-less resync returns the retained window.
    let (replayed, _) = fixture
        .service
        .replay(&alice, &acme, None)
        .expect("resync without cursor");
    assert!(!replayed.is_empty());
    assert!(replayed.len() <= EVENT_LOG_MAX_RETAINED);
}
