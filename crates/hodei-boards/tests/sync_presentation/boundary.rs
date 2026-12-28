//! HDB-140 boundary: the previous-version presentation fixture
//! still reads with distinct states, and inconsistent fixtures
//! are rejected.

use super::*;

#[test]
fn hdb140_previous_version_fixture_reads_with_distinct_states() {
    // HDB-140 AC1: the presentation JSON emitted before this change
    // still reads back, prepared / applied_local / pending_remote /
    // confirmed_by_receipt stay distinct, and a local application
    // never reads as a remote receipt.
    let fixture = hdb140_boundary();
    let cases = fixture["syncPresentation"]["previousVersion"]
        .as_array()
        .expect("previousVersion cases");
    assert_eq!(cases.len(), 4);
    let expected_states = [
        SyncItemState::Prepared,
        SyncItemState::AppliedLocal,
        SyncItemState::PendingRemote,
        SyncItemState::ConfirmedByReceipt,
    ];
    for (case, expected) in cases.iter().zip(expected_states) {
        assert_eq!(case["name"], json!(expected.as_str()), "{case}");
        let presentation = SyncReportPresentation::from_json(&case["presentation"])
            .unwrap_or_else(|| panic!("previous version reads: {}", case["name"]));
        assert_eq!(presentation.items[0].state, expected, "{case}");
        assert_eq!(
            presentation.items[0].remote_pending(),
            expected != SyncItemState::ConfirmedByReceipt,
            "{case}"
        );
        // The candidate still emits exactly the previous wire shape.
        assert_eq!(presentation.to_json(), case["presentation"], "{case}");
    }
    let local_case = &cases[1];
    let local = SyncReportPresentation::from_json(&local_case["presentation"])
        .expect("applied_local fixture reads");
    assert_eq!(local.confirmed_by_receipt, 0);
    assert_eq!(local.awaiting_remote_confirmation, 1);
    assert!(!local.remote_receipt_present);
    assert!(!local.items[0].remote_receipt_confirmed);
}

#[test]
fn hdb140_inconsistent_fixture_cases_are_rejected() {
    // HDB-140 AC1: no reading path invents a remote receipt for a
    // merely local change, serialized or deserialized.
    let fixture = hdb140_boundary();
    let cases = fixture["syncPresentation"]["inconsistent"]
        .as_array()
        .expect("inconsistent cases");
    assert_eq!(cases.len(), 2);
    for case in cases {
        assert_eq!(
            SyncReportPresentation::from_json(&case["presentation"]),
            None,
            "{}",
            case["name"]
        );
    }
}
