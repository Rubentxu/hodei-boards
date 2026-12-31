//! Reliable lifecycle dates: closing stamps the completion, a later
//! edit never moves it, reopening retires it, and archiving/restoring
//! record their own transitions with provenance. Documents written
//! before these stamps existed read as unknown instead of borrowing
//! `updated_date`.

use std::cmp::Ordering;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::lifecycle::{archive_task, find_task, restore_task};
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{history_stamp, parse_task, LifecycleDateOrigin};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Lifecycle Dates Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const ACTIVE: &str = "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-02T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n";

fn temp_project(tag: &str) -> (PathBuf, ProjectContext) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-lifecycle-dates-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    let project = ProjectContext::open(&root).expect("open project");
    (root, project)
}

fn edit_status(
    project: &ProjectContext,
    status: &str,
    frozen: &str,
) -> hodei_boards_backlog::task::Task {
    edit_task(
        project,
        "1",
        EditTaskInput {
            status: Some(status.to_string()),
            frozen_updated_date: Some(frozen.to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("status edit")
    .task
}

#[test]
fn close_then_edit_then_reopen_then_close_again() {
    let (root, project) = temp_project("close-reopen");
    fs::write(root.join("backlog/tasks/task-1 - Target.md"), ACTIVE).expect("write fixture");

    // Closing records the completion at the edit's own instant.
    let closed = edit_status(&project, "Done", "2026-02-01T10:00:00Z");
    let stamp = closed.completed_at.expect("closing must stamp");
    assert_eq!(stamp.at, "2026-02-01T10:00:00Z");
    assert_eq!(stamp.origin, LifecycleDateOrigin::SharedWrite);
    assert_eq!(closed.updated_date.as_deref(), Some("2026-02-01T10:00:00Z"));

    // A later plain edit moves updated_date but never the completion.
    let edited = edit_task(
        &project,
        "1",
        EditTaskInput {
            title: Some("Renamed".to_string()),
            frozen_updated_date: Some("2026-03-01T10:00:00Z".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("title edit")
    .task;
    assert_eq!(
        edited.completed_at.as_ref().map(|stamp| stamp.at.as_str()),
        Some("2026-02-01T10:00:00Z"),
        "a later edit must not move the completion date: {edited:?}"
    );
    assert_eq!(edited.updated_date.as_deref(), Some("2026-03-01T10:00:00Z"));

    // Reopening retires the completion stamp entirely.
    let reopened = edit_status(&project, "To Do", "2026-04-01T10:00:00Z");
    assert_eq!(reopened.completed_at, None, "reopening must clear it");

    // Closing again stamps the new closing, not the first one.
    let reclosed = edit_status(&project, "Done", "2026-05-01T10:00:00Z");
    assert_eq!(
        reclosed
            .completed_at
            .as_ref()
            .map(|stamp| stamp.at.as_str()),
        Some("2026-05-01T10:00:00Z")
    );

    // The persisted document agrees with the returned task.
    let reread = find_task(&project, "1").expect("reread");
    assert_eq!(reread.completed_at, reclosed.completed_at);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn archive_and_restore_record_their_transitions_with_origin() {
    let (root, project) = temp_project("archive-restore");
    fs::write(root.join("backlog/tasks/task-1 - Target.md"), ACTIVE).expect("write fixture");
    let active_path = root.join("backlog/tasks/task-1 - Target.md");
    let archived_path = root.join("backlog/archive/tasks/task-1 - Target.md");

    let archived = archive_task(&project, "1").expect("archive");
    let archive_stamp = archived.archived_at.clone().expect("archiving must stamp");
    assert_eq!(archive_stamp.origin, LifecycleDateOrigin::SharedWrite);
    assert!(!archive_stamp.at.is_empty());
    // Archiving an active task invents no completion date.
    assert_eq!(archived.completed_at, None);
    assert_eq!(
        history_stamp(&archived).map(|stamp| stamp.at.as_str()),
        Some(archive_stamp.at.as_str())
    );

    // Only the stamp lines were added to the archived bytes.
    let archived_bytes = fs::read_to_string(&archived_path).expect("read archived");
    let without_stamps: String = archived_bytes
        .lines()
        .filter(|line| {
            !line.starts_with("archived_at:")
                && !line.starts_with("archived_at_origin:")
                && !line.starts_with("restored_at:")
                && !line.starts_with("restored_at_origin:")
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    assert_eq!(without_stamps, ACTIVE);
    assert!(archived_bytes.contains("archived_at_origin: shared-write"));

    let restored = restore_task(&project, "1").expect("restore");
    let restore_stamp = restored.restored_at.clone().expect("restoring must stamp");
    assert_eq!(restore_stamp.origin, LifecycleDateOrigin::SharedWrite);
    // The last archiving remains recorded; history falls back to the
    // (still unknown) completion while the task is active again.
    assert_eq!(restored.archived_at, Some(archive_stamp.clone()));
    assert_eq!(history_stamp(&restored), None);
    assert!(active_path.exists());
    assert!(!archived_path.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn legacy_documents_without_stamps_read_as_unknown() {
    // A done task whose only dates are created/updated: the completion
    // is unknown, never borrowed from updated_date.
    let done = "---\nid: TASK-1\ntitle: Old\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-06-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nOld.\n";
    let task = parse_task(done, None).expect("legacy document parses");
    assert_eq!(task.completed_at, None);
    assert_eq!(task.archived_at, None);
    assert_eq!(task.restored_at, None);
    assert_eq!(task.updated_date.as_deref(), Some("2026-06-01T00:00:00Z"));
    assert_eq!(history_stamp(&task), None);

    // A malformed stamp is unknown too, not a parse error.
    let malformed = done.replace(
        "labels: []",
        "completed_at: 'not-a-date'\ncompleted_at_origin: shared-write\nlabels: []",
    );
    let task = parse_task(&malformed, None).expect("malformed stamp must not fail the read");
    assert_eq!(task.completed_at, None);

    // A well-formed journal-origin stamp round-trips its provenance.
    let stamped = done.replace(
        "labels: []",
        "completed_at: '2026-02-02T00:00:00Z'\ncompleted_at_origin: journal\nlabels: []",
    );
    let task = parse_task(&stamped, None).expect("stamped document parses");
    let stamp = task.completed_at.expect("valid stamp parses");
    assert_eq!(stamp.at, "2026-02-02T00:00:00Z");
    assert_eq!(stamp.origin, LifecycleDateOrigin::Journal);
}

/// Days-from-civil (Howard Hinnant's algorithm), the inverse of the
/// civil-from-days conversion the writer uses for UTC timestamps.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

/// Calendar day of a UTC instant at a fixed offset (seconds east of UTC).
fn day_at_offset(instant: &str, offset_seconds: i64) -> String {
    let date = &instant[0..10];
    let (year, month, day): (i64, u32, u32) = (
        date[0..4].parse().expect("year"),
        date[5..7].parse().expect("month"),
        date[8..10].parse().expect("day"),
    );
    let secs: i64 = instant[11..19]
        .split(':')
        .map(|part| part.parse::<i64>().expect("time part"))
        .fold(0, |acc, part| acc * 60 + part);
    let local = days_from_civil(year, month, day) * 86_400 + secs + offset_seconds;
    let (y, m, d) = civil_from_days(local.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

#[test]
fn unknown_stamps_sort_last_and_the_instant_survives_a_timezone_change() {
    // History order: newest first, unknown last, identity tiebreak.
    let doc = |id: &str, stamp: Option<&str>| -> hodei_boards_backlog::task::Task {
        let stamp_lines = stamp.map_or_else(String::new, |at| {
            format!("completed_at: '{at}'\ncompleted_at_origin: shared-write\n")
        });
        let content = format!(
            "---\nid: {id}\ntitle: T\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\n{stamp_lines}labels: []\ndependencies: []\n---\n\n## Description\n\nT.\n"
        );
        parse_task(&content, None).expect("parse")
    };
    let mut tasks = vec![
        doc("TASK-3", None),
        doc("TASK-1", Some("2026-02-01T00:30:00Z")),
        doc("TASK-2", Some("2026-02-01T00:30:00Z")),
        doc("TASK-4", Some("2026-03-01T00:00:00Z")),
    ];
    tasks.sort_by(|left, right| {
        let by_stamp = match (history_stamp(left), history_stamp(right)) {
            (Some(a), Some(b)) => b.at.cmp(&a.at),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        by_stamp.then_with(|| left.id.cmp(&right.id))
    });
    let order: Vec<&str> = tasks.iter().map(|task| task.id.as_str()).collect();
    assert_eq!(order, ["TASK-4", "TASK-1", "TASK-2", "TASK-3"]);

    // The stamp is an instant: at UTC-5 the closing falls on the
    // previous natural day, at UTC+13 on the same one. The recorded
    // instant itself never changes; the natural day is derived by the
    // reader in the project's timezone.
    let at = "2026-02-01T00:30:00Z";
    assert_eq!(day_at_offset(at, -5 * 3600), "2026-01-31");
    assert_eq!(day_at_offset(at, 0), "2026-02-01");
    assert_eq!(day_at_offset(at, 13 * 3600), "2026-02-01");
}
