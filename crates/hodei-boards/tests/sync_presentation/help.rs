//! Help contract: the executed `sync --help` text, the executed
//! JSON shape and the library rustdoc agree with the real binary
//! output.

use super::*;

#[test]
fn ac3_help_executed_json_and_lib_rustdoc_agree() {
    // Help executed from the real binary names the four states and
    // the JSON keys that carry them.
    let (ok, stdout, stderr) = run_cli(Path::new("."), &["sync", "--help"]);
    assert!(ok, "stderr: {stderr}");
    for word in VOCABULARY {
        assert!(stdout.contains(word), "help missing {word}: {stdout}");
    }
    assert!(stdout.contains("presentation.items[].state"), "{stdout}");
    assert!(stdout.contains("presentation.summary"), "{stdout}");
    assert!(stdout.contains("never claim this state"), "{stdout}");

    // Executed JSON carries exactly the documented vocabulary and
    // summary keys (compared against the binary, not against text).
    let root = unique_project("ac3");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "offline",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    let presentation = &report["presentation"];
    assert_eq!(
        presentation["vocabulary"],
        json!(VOCABULARY),
        "{presentation}"
    );
    for key in [
        "prepared",
        "appliedLocal",
        "pendingRemote",
        "confirmedByReceipt",
        "awaitingRemoteConfirmation",
    ] {
        assert!(presentation["summary"].get(key).is_some(), "missing {key}");
    }
    // The doctest-covered library derivation agrees with the binary
    // output for the same report shape.
    let derived = present_sync_report(&report);
    assert_eq!(
        derived.items[0].state.as_str(),
        presentation["items"][0]["state"].as_str().expect("state")
    );

    // The lib rustdoc no longer denies the implemented board
    // behaviour and names what the crate actually exposes.
    let lib_rs = include_str!("../../src/lib.rs");
    assert!(
        !lib_rs.contains("No board behaviour is implemented yet"),
        "lib rustdoc still claims bootstrap-only behaviour"
    );
    assert!(lib_rs.contains("sync_presentation"), "{lib_rs}");
    assert!(lib_rs.contains("Code Mode"), "{lib_rs}");

    let _ = fs::remove_dir_all(&root);
}
