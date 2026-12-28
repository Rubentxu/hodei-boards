//! Watch: Markdown observation over a real watched tree, file
//! changes grouped into batches, overflow and hundred-file burst
//! invalidation, an unreadable directory that is not empty (no
//! false deletions), and create/edit-burst plus dangling-symlink
//! semantics. The shared fixtures live in the parent module.

use super::*;

#[test]
fn markdown_watch_groups_file_changes() {
    let fx = Fixture::new("watch");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    fs::write(watch_dir.join("a.md"), "# Alpha\ninitial\n").expect("write a.md");
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);

    // Rapid Markdown edits: a content change plus a new file.
    fs::write(
        watch_dir.join("a.md"),
        "# Alpha\nchanged body with more text\n",
    )
    .expect("edit a.md");
    fs::write(watch_dir.join("b.md"), "# Beta\nnew document\n").expect("write b.md");

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut observed: Option<Value> = None;
    while Instant::now() < deadline {
        match fx.status() {
            Ok(status) => {
                let batches = status["metrics"]["batches_total"].as_u64().unwrap_or(0);
                let notifies = status["metrics"]["notifies_total"].as_u64().unwrap_or(0);
                if batches >= 1 && notifies >= 1 {
                    observed = Some(status);
                    break;
                }
            }
            Err(_) => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let status = observed.expect("Markdown changes must reach the daemon as grouped batches");
    eprintln!(
        "watch: notifies={} batches={} coalesced={}",
        status["metrics"]["notifies_total"],
        status["metrics"]["batches_total"],
        status["metrics"]["coalesced_events"]
    );
}

fn metric(status: &Value, key: &str) -> u64 {
    status["metrics"][key].as_u64().unwrap_or(0)
}

/// Polls daemon status until `pred` holds (10 s deadline).
fn wait_until(fx: &Fixture, what: &str, mut pred: impl FnMut(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(status) = fx.status() {
            if pred(&status) {
                return status;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {what}; last status: {:?}",
            fx.status()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// AC1 (HDB-104): one create plus twenty content edits landing in
/// the same watch cycle must not be announced as a partial sample.
/// When the daemon's bounded sample cannot cover the burst, it
/// emits a single whole-project invalidation instead, and the
/// snapshot advances past the compensated change (no repeat).
#[test]
fn watch_overflow_invalidates_project_instead_of_partial_notices() {
    let fx = Fixture::new("watch1");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    for index in 0..20 {
        fs::write(
            watch_dir.join(format!("f{index:02}.md")),
            format!("# F{index}\nversion one\n"),
        )
        .expect("seed file");
    }
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    // Let the watcher take its baseline snapshot.
    std::thread::sleep(Duration::from_millis(600));

    // One cycle: create one file and edit the other twenty.
    fs::write(watch_dir.join("new.md"), "# New\nbrand new\n").expect("create new.md");
    for index in 0..20 {
        fs::write(
            watch_dir.join(format!("f{index:02}.md")),
            format!("# F{index}\nversion two with a longer body {index}\n"),
        )
        .expect("edit file");
    }

    let status = wait_until(&fx, "change_overflow invalidation", |status| {
        metric(status, "watch_invalidations_total") >= 1
    });
    eprintln!(
        "watch-overflow: invalidations={} notifies={} batches={}",
        metric(&status, "watch_invalidations_total"),
        metric(&status, "notifies_total"),
        metric(&status, "batches_total")
    );
    let invalidations = metric(&status, "watch_invalidations_total");
    assert!(
        invalidations >= 1,
        "partial sample must invalidate: {status}"
    );

    // The invalidation compensated the burst: with no further
    // edits, later polls announce nothing more (no repeat spam,
    // no silently stranded remainder surfacing piecemeal).
    let notifies = metric(&status, "notifies_total");
    std::thread::sleep(Duration::from_millis(800));
    let settled = fx.status().expect("settled status");
    assert_eq!(
        metric(&settled, "watch_invalidations_total"),
        invalidations,
        "invalidation must not repeat without new changes: {settled}"
    );
    assert_eq!(
        metric(&settled, "notifies_total"),
        notifies,
        "no further notices without new changes: {settled}"
    );
}

/// AC2 (HDB-104) journey leg: a burst of one hundred changed files
/// exceeds the bounded sample, so a single invalidation is emitted
/// and the recovery signal stands on its own — no further edit is
/// needed to trigger it. The lost-send leg (a failed enqueue must
/// freeze the snapshot and retry on the next poll, again without
/// waiting for another edit) is covered deterministically by the
/// daemon unit tests with a dead channel.
#[test]
fn watch_hundred_file_burst_invalidates_without_another_edit() {
    let fx = Fixture::new("watch2");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    fs::write(watch_dir.join("seed.md"), "# Seed\n").expect("seed file");
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    std::thread::sleep(Duration::from_millis(600));

    for index in 0..100 {
        fs::write(
            watch_dir.join(format!("bulk{index:03}.md")),
            format!("# Bulk {index}\n"),
        )
        .expect("bulk file");
    }
    // No further filesystem change after the burst: recovery must
    // be triggered by the invalidation signal itself.
    let status = wait_until(&fx, "hundred-file invalidation", |status| {
        metric(status, "watch_invalidations_total") >= 1
    });
    eprintln!(
        "watch-hundred: invalidations={} notifies={}",
        metric(&status, "watch_invalidations_total"),
        metric(&status, "notifies_total")
    );
    assert!(
        metric(&status, "notifies_total") <= 64 + 1,
        "announcements stay bounded even for a hundred-file burst: {status}"
    );
    let invalidations = metric(&status, "watch_invalidations_total");
    std::thread::sleep(Duration::from_millis(800));
    let settled = fx.status().expect("settled status");
    assert_eq!(
        metric(&settled, "watch_invalidations_total"),
        invalidations,
        "one burst, one invalidation: {settled}"
    );
}

/// AC3 (HDB-104): a directory that cannot be read (here: replaced
/// by a regular file, so reading it fails for any user) is not an
/// empty directory. No per-file deletions may be announced for it;
/// a single read-error invalidation is emitted for the episode.
/// Once the directory is readable again and truly empty, the real
/// deletions of its former files are announced.
#[test]
fn watch_unreadable_dir_is_not_empty_no_false_deletions() {
    let fx = Fixture::new("watch3");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    for name in ["a.md", "b.md", "c.md"] {
        fs::write(watch_dir.join(name), format!("# {name}\n")).expect("seed file");
    }
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    std::thread::sleep(Duration::from_millis(600));
    let baseline = fx.status().expect("baseline status");
    let base_notifies = metric(&baseline, "notifies_total");
    let base_invalidations = metric(&baseline, "watch_invalidations_total");
    eprintln!(
        "watch-unreadable baseline: notifies={} invalidations={}",
        base_notifies, base_invalidations
    );

    // Make the watched path unreadable as a directory.
    fs::remove_dir_all(&watch_dir).expect("remove watch dir");
    fs::write(&watch_dir, "not a directory\n").expect("replace with file");

    let status = wait_until(&fx, "read-error invalidation", |status| {
        metric(status, "watch_invalidations_total") > base_invalidations
    });
    eprintln!(
        "watch-unreadable: invalidations={} notifies={} (baseline notifies={})",
        metric(&status, "watch_invalidations_total"),
        metric(&status, "notifies_total"),
        base_notifies
    );
    assert_eq!(
        metric(&status, "notifies_total"),
        base_notifies + 1,
        "only the single invalidation notice; zero false deletions: {status}"
    );

    // The episode is announced once, not on every poll.
    std::thread::sleep(Duration::from_millis(800));
    let during = fx.status().expect("status during unreadable episode");
    assert_eq!(
        metric(&during, "watch_invalidations_total"),
        base_invalidations + 1,
        "read-error invalidation emitted once per episode: {during}"
    );
    assert_eq!(
        metric(&during, "notifies_total"),
        base_notifies + 1,
        "still no false deletions while unreadable: {during}"
    );

    // Readable and truly empty again: the three real deletions are
    // now announced as ordinary bounded notices.
    fs::remove_file(&watch_dir).expect("remove placeholder file");
    fs::create_dir_all(&watch_dir).expect("recreate empty dir");
    let restored = wait_until(&fx, "true deletions after restore", |status| {
        metric(status, "notifies_total") >= base_notifies + 1 + 3
    });
    eprintln!(
        "watch-unreadable restored: invalidations={} notifies={}",
        metric(&restored, "watch_invalidations_total"),
        metric(&restored, "notifies_total")
    );
    assert_eq!(
        metric(&restored, "watch_invalidations_total"),
        base_invalidations + 1,
        "restoring an empty dir needs no new invalidation: {restored}"
    );
}

/// HDB-185 characterization journey: pins the current watch
/// semantics end to end through the public daemon (real
/// process, real watched tree, status metrics) before the
/// signature comparison is separated from notice delivery.
/// Leg 1: one creation plus one content edit in the same cycle,
/// within both caps, announce both changes (today's behaviour,
/// no stronger guarantee invented). Leg 2: a dangling symlink
/// does not freeze the tree (an edit elsewhere is announced)
/// and removing it is announced as a deletion, with no
/// invalidation either time. Leg 3: a burst of nine content
/// edits exceeds the content cap of eight, so the cycle emits
/// exactly one whole-project invalidation notice instead of a
/// partial sample. The refactor must repeat this identical
/// result; a mutant that drops the simultaneous creation (or
/// the simultaneous edit) already fails leg 1.
#[test]
fn watch_create_edit_burst_and_dangling_symlink_semantics_journey() {
    let fx = Fixture::new("watch185");
    let watch_dir = fx.base.join("watched");
    fs::create_dir_all(&watch_dir).expect("watch dir");
    fs::write(watch_dir.join("a.md"), "# Alpha\ninitial\n").expect("write a.md");
    for index in 0..9 {
        fs::write(
            watch_dir.join(format!("e{index:02}.md")),
            format!("# E{index}\nversion one\n"),
        )
        .expect("seed file");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("nowhere.md", watch_dir.join("dangling.md"))
        .expect("create dangling symlink");
    fx.start(&[
        "--watch",
        watch_dir.display().to_string().as_str(),
        "--debounce-ms",
        "60",
    ]);
    // Let the watcher take its baseline snapshot.
    std::thread::sleep(Duration::from_millis(600));
    let baseline = fx.status().expect("baseline status");
    let base_notifies = metric(&baseline, "notifies_total");
    let base_invalidations = metric(&baseline, "watch_invalidations_total");
    eprintln!(
        "watch185 baseline: notifies={} invalidations={}",
        base_notifies, base_invalidations
    );

    // Leg 1: creation plus edit in the same cycle, within caps.
    fs::write(watch_dir.join("new.md"), "# New\nbrand new\n").expect("create new.md");
    fs::write(
        watch_dir.join("a.md"),
        "# Alpha\nchanged body with more text\n",
    )
    .expect("edit a.md");
    let after_create_edit = wait_until(&fx, "simultaneous create and edit notices", |status| {
        metric(status, "notifies_total") >= base_notifies + 2
    });
    assert_eq!(
        metric(&after_create_edit, "notifies_total"),
        base_notifies + 2,
        "creation and edit in one cycle announce both changes: {after_create_edit}"
    );
    assert_eq!(
        metric(&after_create_edit, "watch_invalidations_total"),
        base_invalidations,
        "a within-caps mixed cycle needs no invalidation: {after_create_edit}"
    );
    let mut expected_notifies = base_notifies + 2;

    // Leg 2: the dangling symlink is an ordinary entry. An edit
    // elsewhere is still announced (the tree is not frozen) and
    // removing the symlink is announced as a deletion; neither
    // leg invalidates the project.
    #[cfg(unix)]
    {
        fs::write(
            watch_dir.join("a.md"),
            "# Alpha\nsecond change with even more text\n",
        )
        .expect("edit a.md again");
        let after_edit = wait_until(&fx, "edit announced despite dangling symlink", |status| {
            metric(status, "notifies_total") >= expected_notifies + 1
        });
        assert_eq!(
            metric(&after_edit, "notifies_total"),
            expected_notifies + 1,
            "edit announced while the dangling symlink exists: {after_edit}"
        );
        assert_eq!(
            metric(&after_edit, "watch_invalidations_total"),
            base_invalidations,
            "a dangling symlink is not a read failure: {after_edit}"
        );
        expected_notifies += 1;

        fs::remove_file(watch_dir.join("dangling.md")).expect("remove dangling symlink");
        let after_removal = wait_until(&fx, "dangling symlink removal notice", |status| {
            metric(status, "notifies_total") >= expected_notifies + 1
        });
        assert_eq!(
            metric(&after_removal, "notifies_total"),
            expected_notifies + 1,
            "symlink removal announced as a deletion: {after_removal}"
        );
        assert_eq!(
            metric(&after_removal, "watch_invalidations_total"),
            base_invalidations,
            "symlink removal needs no invalidation: {after_removal}"
        );
        expected_notifies += 1;
    }

    // Leg 3: nine simultaneous content edits exceed the content
    // cap of eight, so the whole cycle collapses to exactly one
    // invalidation notice.
    for index in 0..9 {
        fs::write(
            watch_dir.join(format!("e{index:02}.md")),
            format!("# E{index}\nversion two with a longer body\n"),
        )
        .expect("edit burst file");
    }
    let after_burst = wait_until(&fx, "over-cap burst invalidation", |status| {
        metric(status, "watch_invalidations_total") >= base_invalidations + 1
    });
    assert_eq!(
        metric(&after_burst, "watch_invalidations_total"),
        base_invalidations + 1,
        "an over-cap burst invalidates exactly once: {after_burst}"
    );
    assert_eq!(
        metric(&after_burst, "notifies_total"),
        expected_notifies + 1,
        "the burst announces only the single invalidation notice: {after_burst}"
    );
    eprintln!(
        "watch185: notifies={} invalidations={}",
        metric(&after_burst, "notifies_total"),
        metric(&after_burst, "watch_invalidations_total")
    );

    // The invalidation compensated the burst: with no further
    // edits, later polls announce nothing more.
    let notifies = metric(&after_burst, "notifies_total");
    let invalidations = metric(&after_burst, "watch_invalidations_total");
    std::thread::sleep(Duration::from_millis(800));
    let settled = fx.status().expect("settled status");
    assert_eq!(
        metric(&settled, "notifies_total"),
        notifies,
        "no further notices without new changes: {settled}"
    );
    assert_eq!(
        metric(&settled, "watch_invalidations_total"),
        invalidations,
        "invalidation must not repeat without new changes: {settled}"
    );
}
