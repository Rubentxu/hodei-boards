//! Receipts: local and remote receipt examples stay distinct and
//! explicit, and retrying with the same token/batch converges or
//! reuses the receipt without upgrading a local success.

use super::*;

#[test]
fn hdb127_local_and_remote_receipt_examples_are_distinct_and_explicit() {
    let local_receipt = confirming_receipt_json("TASK-1", 'a');
    let items = json!([{ "taskId": "TASK-1", "disposition": "publish" }]);

    // Local only: applied_local, still pending remote, headline says so.
    let local_only = json!({
        "published": { "items": [local_receipt.clone()] },
        "items": items.clone(),
    });
    let local = present_sync_report(&local_only);
    assert_eq!(local.items[0].state, SyncItemState::AppliedLocal);
    assert!(local.items[0].local_receipt_confirmed);
    assert!(!local.items[0].remote_receipt_confirmed);
    assert!(local.items[0].remote_pending());
    assert_eq!(local.applied_local, 1);
    assert_eq!(local.confirmed_by_receipt, 0);
    assert_eq!(local.awaiting_remote_confirmation, 1);
    assert!(!local.remote_receipt_present);
    assert_eq!(local.headline_state(), SyncItemState::AppliedLocal);

    // With a presented remote receipt for the same item: a different,
    // explicit state — confirmed_by_receipt, nothing awaiting.
    let with_remote = json!({
        "published": { "items": [local_receipt.clone()] },
        "remoteReceipt": { "items": [confirming_receipt_json("TASK-1", 'b')] },
        "items": items.clone(),
    });
    let remote = present_sync_report(&with_remote);
    assert_eq!(remote.items[0].state, SyncItemState::ConfirmedByReceipt);
    assert!(remote.items[0].local_receipt_confirmed);
    assert!(remote.items[0].remote_receipt_confirmed);
    assert!(!remote.items[0].remote_pending());
    assert_eq!(remote.confirmed_by_receipt, 1);
    assert_eq!(remote.awaiting_remote_confirmation, 0);
    assert!(remote.remote_receipt_present);
    assert_eq!(remote.headline_state(), SyncItemState::ConfirmedByReceipt);
    assert_ne!(local.items[0].state, remote.items[0].state);

    // A malformed remote receipt (no receipt identity/revision)
    // confirms nothing: present but not confirming.
    let malformed_remote = json!({
        "published": { "items": [local_receipt.clone()] },
        "remoteReceipt": { "items": [{
            "operationId": "op-0123456789abcdef0123456789abcdef",
            "taskId": "TASK-1", "state": "confirmed",
        }]},
        "items": items.clone(),
    });
    let malformed = present_sync_report(&malformed_remote);
    assert_eq!(malformed.items[0].state, SyncItemState::AppliedLocal);
    assert!(malformed.remote_receipt_present);
    assert!(!malformed.items[0].remote_receipt_confirmed);
    assert_eq!(malformed.confirmed_by_receipt, 0);
    assert_eq!(malformed.awaiting_remote_confirmation, 1);

    // A remote receipt for another task confirms nothing here.
    let other_task = json!({
        "remoteReceipt": { "items": [confirming_receipt_json("TASK-2", 'b')] },
        "items": items.clone(),
    });
    let other = present_sync_report(&other_task);
    assert_eq!(other.items[0].state, SyncItemState::PendingRemote);
    assert_eq!(other.confirmed_by_receipt, 0);

    // Derivation and enrichment are pure and idempotent; enrichment
    // preserves the original fields and embeds the same presentation.
    assert_eq!(present_sync_report(&with_remote), remote);
    let enriched = enrich_sync_report(&with_remote);
    assert_eq!(enriched["published"], with_remote["published"]);
    assert_eq!(enriched["remoteReceipt"], with_remote["remoteReceipt"]);
    assert_eq!(enriched["presentation"], remote.to_json());
    assert_eq!(enrich_sync_report(&enriched), enriched);
    let enriched_apply = enrich_apply_value(&json!({
        "receipt": { "items": [local_receipt] },
    }));
    assert_eq!(
        enriched_apply["presentation"],
        present_apply_value(&json!({
            "receipt": { "items": [confirming_receipt_json("TASK-1", 'a')] },
        }))
        .to_json()
    );

    // The vocabulary stays exactly the four documented states: no
    // cancelled/conflict/error state was invented.
    assert_eq!(
        SyncItemState::vocabulary().map(|state| state.as_str()),
        VOCABULARY
    );
}

#[test]
fn hdb127_retry_same_token_converges_and_apply_reuses_receipt_without_upgrade() {
    // Sync retry: second run is a no-change confirmed local receipt
    // at the same resulting revision; still never remote-confirmed.
    let root = unique_project("hdb127-retry-sync");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    let policy = SyncPolicy::new(SyncMode::Automatic);
    let first = run_sync(&root, &token, &[], &policy);
    let first_revision = first["published"]["items"][0]["resultingRevision"]
        .as_str()
        .expect("first revision")
        .to_string();
    let content_after_first = task_file_content(&root, "TASK-1");
    assert_eq!(
        present_sync_report(&first).items[0].state,
        SyncItemState::AppliedLocal
    );

    let second = run_sync(&root, &token, &[], &policy);
    assert_eq!(
        second["items"][0]["outcome"],
        json!("converged"),
        "{second}"
    );
    assert_eq!(
        second["items"][0]["disposition"],
        json!("publish"),
        "{second}"
    );
    assert_eq!(
        second["published"]["items"][0]["resultingRevision"],
        json!(first_revision),
        "{second}"
    );
    assert_eq!(
        second["published"]["items"][0]["expectedRevision"],
        json!(first_revision),
        "{second}"
    );
    assert_eq!(task_file_content(&root, "TASK-1"), content_after_first);
    let presented_second = present_sync_report(&second);
    assert_eq!(presented_second.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_second.confirmed_by_receipt, 0);
    assert_eq!(presented_second.awaiting_remote_confirmation, 1);
    assert_eq!(
        presented_second.headline_state(),
        SyncItemState::AppliedLocal
    );
    let _ = fs::remove_dir_all(&root);

    // Apply retry with the same batch: identical receipt, never replayed.
    let root = unique_project("hdb127-retry-apply");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    let apply = |root: &Path| {
        apply_change(
            &project(root),
            &token,
            &binding(root),
            Some("hdb127-retry-batch"),
            &PreloadedClaims::new(),
            NOW,
            None,
        )
        .expect("apply")
    };
    let first_apply = apply(&root);
    let content_after_apply = task_file_content(&root, "TASK-1");
    let second_apply = apply(&root);
    assert_eq!(second_apply["receipt"], first_apply["receipt"]);
    assert_eq!(
        second_apply["receipt"]["items"][0]["receiptId"],
        first_apply["receipt"]["items"][0]["receiptId"]
    );
    assert_eq!(task_file_content(&root, "TASK-1"), content_after_apply);
    let presented_apply = present_apply_value(&second_apply);
    assert_eq!(presented_apply.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_apply.confirmed_by_receipt, 0);
    assert_eq!(presented_apply.awaiting_remote_confirmation, 1);
    let _ = fs::remove_dir_all(&root);
}
