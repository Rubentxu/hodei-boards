use super::*;

#[test]
fn managed_script_delegates_and_guards_hosted_and_bypass() {
    let script = managed_hook_script("pre-push");
    assert!(script.contains(MANAGED_HOOK_MARKER));
    assert!(script.contains("pre-push.hodei-boards-prev"));
    assert!(script.contains(HOSTED_MODE_ENV));
    assert!(script.contains(BYPASS_HOOKS_ENV));
    assert!(script.contains("\"$prev\" \"$@\""));
    assert!(script.contains("cat > \"$tmp\""));
}

#[test]
fn managed_script_captures_checkout_destination_without_network() {
    let script = managed_hook_script("post-commit");
    for needle in [
        "symbolic-ref --short -q HEAD",
        "rev-parse --show-toplevel",
        "rev-parse --absolute-git-dir",
        "branch=%s",
        "root=%s",
        "gitdir=%s",
        "common=%s",
        "detached=%s",
        HOOK_FAILURES_FILE,
        "event-log-append-failed",
        HOOK_RECEIPTS_DIR,
        "v4\\t%s\\t%s\\t%s\\thead=%s%s\\tbranch=%s",
        "remoteName=%s",
        "locatorDigest=%s",
        "refs=%s",
        "newHead=%s",
        "fileOnly=%s",
        "command=%s",
        "rewrites=%s",
    ] {
        assert!(script.contains(needle), "script misses {needle}");
    }
    for forbidden in [
        "curl", "wget", "fetch", "pull", "git push", "clone", "nc ", "args=%s", "stdin=%s",
    ] {
        assert!(
            !script.contains(forbidden),
            "hook script must never wait on the network ({forbidden})"
        );
    }
    assert!(
        !script.contains("grep"),
        "recording must never scan the event log (HDB-106)"
    );
}

#[test]
fn record_event_with_checkout_distinguishes_occurrences_and_collapses_replays() {
    let dir =
        std::env::temp_dir().join(format!("hodei-boards-hooks-v3-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let capture = HookCheckoutCapture {
        branch: "feature/task-1".to_string(),
        worktree_root: "/wt-a".to_string(),
        git_dir: "/clone/.git/worktrees/a".to_string(),
        common_dir: "/clone/.git".to_string(),
        detached: false,
    };
    let args: Vec<String> = Vec::new();
    // Two calls with identical content are two genuine
    // occurrences: two lines, distinct EventIds, one shared
    // semantic IdempotencyKey (HDB-106).
    assert!(
        record_hook_event_with_checkout(&dir, "post-commit", "head1", &args, b"", &capture)
            .expect("record")
    );
    assert!(
        record_hook_event_with_checkout(&dir, "post-commit", "head1", &args, b"", &capture)
            .expect("record again")
    );
    // The same commit in another linked worktree of the clone
    // is a different captured destination and records a third
    // occurrence with a different semantic key.
    let other = HookCheckoutCapture {
        worktree_root: "/wt-b".to_string(),
        git_dir: "/clone/.git/worktrees/b".to_string(),
        ..capture.clone()
    };
    assert!(
        record_hook_event_with_checkout(&dir, "post-commit", "head1", &args, b"", &other)
            .expect("record other checkout")
    );
    let log =
        fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE)).expect("event log");
    assert_eq!(log.lines().count(), 3, "log: {log}");
    assert!(
        log.lines().all(|line| line.starts_with("v4\t")),
        "log: {log}"
    );
    assert!(
        log.lines()
            .all(|line| line.contains("\tbranch=feature/task-1\t")),
        "log: {log}"
    );
    let fields: Vec<Vec<&str>> = log.lines().map(|line| line.split('\t').collect()).collect();
    let event_ids: Vec<&str> = fields.iter().map(|line| line[2]).collect();
    let keys: Vec<&str> = fields.iter().map(|line| line[3]).collect();
    assert_ne!(
        event_ids[0], event_ids[1],
        "occurrences stay distinct: {log}"
    );
    assert_eq!(
        keys[0], keys[1],
        "equal content shares the semantic key: {log}"
    );
    assert_ne!(keys[0], keys[2], "another checkout keys differently: {log}");
    // Re-recording the first occurrence under its own EventId
    // collapses onto its receipt: no fourth line.
    let first = EventId::new(event_ids[0]).expect("valid recorded id");
    let replay = record_hook_event_occurrence(
        &dir,
        "post-commit",
        "head1",
        &args,
        b"",
        Some(&capture),
        &first,
    )
    .expect("replay occurrence");
    assert!(!replay.recorded && replay.duplicate, "receipt: {replay:?}");
    assert_eq!(replay.idempotency_key.as_str(), keys[0]);
    let after = fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE))
        .expect("event log after replay");
    assert_eq!(after.lines().count(), 3, "log after replay: {after}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn record_event_appends_per_occurrence_and_skips_empty_pre_push() {
    let dir = std::env::temp_dir().join(format!("hodei-boards-hooks-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let args = vec!["origin".to_string()];
    let stdin = b"refs/heads/main abc refs/heads/main 000\n";
    assert!(record_hook_event(&dir, "pre-push", "head1", &args, stdin).expect("record"));
    // Identical content again is a new occurrence (HDB-106),
    // not a replay of the first one.
    assert!(record_hook_event(&dir, "pre-push", "head1", &args, stdin).expect("record again"));
    assert!(record_hook_event(&dir, "pre-push", "head2", &args, stdin).expect("record new head"));
    // An empty pre-push moves no ref and records nothing.
    assert!(!record_hook_event(&dir, "pre-push", "head2", &args, b"").expect("record empty"));
    let log =
        fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE)).expect("event log");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3, "log: {log}");
    assert!(
        lines.iter().all(|line| line.starts_with("v4\tpre-push\t")),
        "log: {log}"
    );
    let event_of = |line: &str| line.split('\t').nth(2).expect("event id").to_string();
    assert_ne!(event_of(lines[0]), event_of(lines[1]), "log: {log}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn record_event_minimizes_pre_push_without_credential_url() {
    let dir =
        std::env::temp_dir().join(format!("hodei-boards-hooks-v4-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let capture = HookCheckoutCapture {
        branch: "feature/task-1".to_string(),
        worktree_root: "/wt-a".to_string(),
        git_dir: "/clone/.git/worktrees/a".to_string(),
        common_dir: "/clone/.git".to_string(),
        detached: false,
    };
    let url = "https://user:s3cr3tpass@host.invalid/private/repo.git";
    let args = vec!["origin".to_string(), url.to_string()];
    let stdin = b"refs/heads/main abc123 refs/heads/main 000;\n";
    assert!(
        record_hook_event_with_checkout(&dir, "pre-push", "head1", &args, stdin, &capture)
            .expect("record")
    );
    let log =
        fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE)).expect("event log");
    let line = log.lines().next().expect("one line");
    assert!(line.starts_with("v4\tpre-push\t"), "log: {log}");
    assert!(line.contains("\tremoteName=origin\t"), "log: {log}");
    assert!(line.contains("refs/heads/main"), "log: {log}");
    for forbidden in [
        "s3cr3tpass",
        "host.invalid",
        "private/repo",
        "args=",
        "stdin=",
    ] {
        assert!(!line.contains(forbidden), "diary leaks {forbidden}: {log}");
    }
    // The semantic key is unchanged: it still digests the full
    // arguments and stdin, exactly as a v2 line for the same
    // content would (HDB-107 keeps the HDB-106 key material).
    let expected_key = event_digest_v2("pre-push", "head1", &args, stdin, &capture);
    let fields: Vec<&str> = line.split('\t').collect();
    assert_eq!(fields[3], expected_key, "log: {log}");
    assert!(
        line.contains(&format!("locatorDigest={}", sha256_hex(url.as_bytes()))),
        "log: {log}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn record_event_minimizes_checkout_and_rewrite_payloads() {
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-hooks-v4b-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    let capture = HookCheckoutCapture {
        branch: "feature/task-1".to_string(),
        worktree_root: "/wt-a".to_string(),
        git_dir: "/clone/.git/worktrees/a".to_string(),
        common_dir: "/clone/.git".to_string(),
        detached: false,
    };
    let checkout_args = vec!["prev000".to_string(), "new111".to_string(), "1".to_string()];
    assert!(record_hook_event_with_checkout(
        &dir,
        "post-checkout",
        "new111",
        &checkout_args,
        b"",
        &capture
    )
    .expect("record checkout"));
    let rewrite_args = vec!["rebase".to_string()];
    assert!(record_hook_event_with_checkout(
        &dir,
        "post-rewrite",
        "head9",
        &rewrite_args,
        b"old1 new1\n",
        &capture
    )
    .expect("record rewrite"));
    let log =
        fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE)).expect("event log");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "log: {log}");
    assert!(lines[0].starts_with("v4\tpost-checkout\t"), "log: {log}");
    assert!(lines[0].contains("\tnewHead=new111\t"), "log: {log}");
    assert!(lines[0].contains("\tfileOnly=0"), "log: {log}");
    assert!(!lines[0].contains("prev000"), "log: {log}");
    assert!(lines[1].starts_with("v4\tpost-rewrite\t"), "log: {log}");
    assert!(lines[1].contains("\tcommand=rebase\t"), "log: {log}");
    assert!(lines[1].contains("\trewrites=old1 new1"), "log: {log}");
    for line in &lines {
        assert!(!line.contains("args="), "log: {log}");
        assert!(!line.contains("stdin="), "log: {log}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn event_id_validation_rejects_unsafe_values() {
    for invalid in ["", ".", "..", "a/b", "a\\b", "a b", "a\tb"] {
        assert!(EventId::new(invalid).is_err(), "must reject {invalid:?}");
    }
    assert!(EventId::new("evt-123-abc_DEF.1").is_ok());
    assert_ne!(EventId::mint(), EventId::mint(), "mints never repeat");
}
