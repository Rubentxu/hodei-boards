//! Durable watch reconnection journey (HDB-178).
//!
//! Pins the incremental-delivery contract through the public
//! `hodei_boards::watch` API before the filter/delivery split:
//! a consumer that reconnects and replays from an older cursor
//! recovers exactly the events it missed, a repeated delivery of
//! an already executed operation never executes it twice, and a
//! consumer whose cursor fell behind the retained window sees an
//! explicit gap with incomplete coverage instead of payload.

use hodei_boards::watch::{
    WakeAccess, WakeConsumer, WakeDraft, WakeEvent, WakeKind, WakeLog, WakePoll,
};

fn draft(operation_id: &str, kind: WakeKind) -> WakeDraft {
    WakeDraft {
        operation_id: operation_id.to_string(),
        kind,
        reason: "test-transition".to_string(),
    }
}

fn question_draft(task_id: &str, question_index: u32) -> WakeDraft {
    draft(
        &format!("wake:{task_id}:question-pending:{question_index}"),
        WakeKind::QuestionPending {
            task_id: task_id.to_string(),
            question_index,
        },
    )
}

#[test]
fn reconnection_after_lost_sequence_and_repeated_event_without_duplicate_delivery() {
    let mut log = WakeLog::new();
    log.append_all(vec![
        question_draft("TASK-9", 1),
        question_draft("TASK-9", 2),
        draft(
            "wake:TASK-9:review-pending:1:In Review",
            WakeKind::ReviewPending {
                task_id: "TASK-9".to_string(),
                status: "In Review".to_string(),
            },
        ),
    ]);
    assert_eq!(log.latest_sequence(), 3);

    let access = WakeAccess::new();
    assert!(access.grant("agent-a", ["TASK-9"]));
    assert!(access.grant("agent-b", ["TASK-9"]));

    // First delivery: consumer-a receives and executes sequences
    // 1..=3 exactly once and advances its cursor to 3.
    let mut consumer_a = WakeConsumer::new("agent-a", access.clone());
    let first_poll = consumer_a.fetch(&log);
    assert!(matches!(first_poll, WakePoll::Ready(_)), "{first_poll:?}");
    let first_batch: Vec<WakeEvent> = first_poll.events().to_vec();
    assert_eq!(
        first_batch
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    let mut runs_a = 0usize;
    assert_eq!(
        consumer_a.execute(&first_batch, &mut |_event| runs_a += 1),
        3
    );
    assert_eq!(runs_a, 3);
    assert_eq!(consumer_a.cursor(), 3);

    // Repeated event: delivering the same batch again executes
    // nothing twice.
    assert_eq!(
        consumer_a.execute(&first_batch, &mut |_event| runs_a += 1),
        0,
        "a repeated delivery must not execute twice"
    );
    assert_eq!(runs_a, 3);

    // Reconnection with a rewound cursor: the replay re-offers the
    // retained window, but already executed operations stay
    // executed and only the cursor-duplicate is counted.
    consumer_a.resume_from(0);
    let replay_poll = consumer_a.fetch(&log);
    assert_eq!(
        replay_poll,
        WakePoll::UpToDate {
            cursor_sequence: 3,
            duplicates_skipped: 0,
        },
        "executed operations must not be re-delivered after reconnect: {replay_poll:?}"
    );
    assert_eq!(
        consumer_a.execute(&first_batch, &mut |_event| runs_a += 1),
        0
    );
    assert_eq!(runs_a, 3);

    consumer_a.resume_from(1);
    let rewound_poll = consumer_a.fetch(&log);
    assert_eq!(
        rewound_poll,
        WakePoll::UpToDate {
            cursor_sequence: 3,
            duplicates_skipped: 1,
        },
        "sequence 1 at or below the rewound cursor is a duplicate: {rewound_poll:?}"
    );

    // A second consumer resumes after sequence 2, then reconnects
    // from 0 and recovers exactly the two events it missed.
    let mut consumer_b = WakeConsumer::with_cursor("agent-b", access.clone(), 2);
    let poll_b = consumer_b.fetch(&log);
    assert_eq!(poll_b.events().len(), 1);
    assert_eq!(poll_b.events()[0].sequence, 3);
    let mut runs_b = 0usize;
    assert_eq!(
        consumer_b.execute(poll_b.events(), &mut |_event| runs_b += 1),
        1
    );

    consumer_b.resume_from(0);
    let poll_b_replay = consumer_b.fetch(&log);
    assert_eq!(
        poll_b_replay
            .events()
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [1, 2],
        "reconnect must recover only the missed events: {poll_b_replay:?}"
    );
    assert_eq!(
        consumer_b.execute(poll_b_replay.events(), &mut |_event| runs_b += 1),
        2
    );
    assert_eq!(runs_b, 3);

    consumer_b.resume_from(0);
    assert!(matches!(consumer_b.fetch(&log), WakePoll::UpToDate { .. }));
    assert_eq!(
        consumer_b.execute(&first_batch, &mut |_event| runs_b += 1),
        0
    );
    assert_eq!(runs_b, 3);

    // Lost sequence: the retained window jumps past a lagging
    // cursor. The consumer sees an explicit gap, receives no
    // payload, its coverage is incomplete and its cursor does not
    // advance; a fresh consumer adopts the retained window.
    let stored4 = log.append(question_draft("TASK-9", 4));
    let stored5 = log.append(question_draft("TASK-9", 5));
    assert_eq!((stored4.sequence, stored5.sequence), (4, 5));
    let mut lagging = WakeConsumer::with_cursor("agent-a", access.clone(), 2);
    log.retain_from(4);
    assert_eq!(log.earliest_available(), 4);
    let gap_poll = lagging.fetch(&log);
    assert_eq!(
        gap_poll,
        WakePoll::Gap {
            expected_next: 3,
            earliest_available: 4,
        },
        "a lost sequence must surface as an explicit gap: {gap_poll:?}"
    );
    assert!(!gap_poll.coverage_complete());
    assert!(gap_poll.events().is_empty());
    assert_eq!(lagging.cursor(), 2, "a gap must not advance the cursor");

    let mut fresh = WakeConsumer::new("agent-a", access);
    let fresh_poll = fresh.fetch(&log);
    assert_eq!(
        fresh_poll
            .events()
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [4, 5]
    );
    assert!(fresh_poll.coverage_complete());
    let mut runs_fresh = 0usize;
    assert_eq!(
        fresh.execute(fresh_poll.events(), &mut |_event| runs_fresh += 1),
        2
    );
    assert_eq!(runs_fresh, 2);
}
