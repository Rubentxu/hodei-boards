//! HDB-282 (KUBE-27) environment pinning: the default image is
//! pinned by digest, the offline manifest in `deploy/code-mode`
//! cross-checks against the Rust constants, and a missing
//! runtime, an unpinned reference or a digest mismatch fails
//! closed through `check_environment` without ever issuing a
//! container `run` (a fake podman logs every invocation).
//!
//! The real Podman run of the bounded synthetic recipe lives in
//! `code_mode.rs` integration tests and in the checker receipt
//! (`compat/evidence/hdb-282/receipt.json`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use hodei_boards::code_mode::{
    environment_reasons, PodmanExecutor, SandboxError, SandboxExecutor, SandboxLimits,
    DEFAULT_IMAGE, MIN_PODMAN_VERSION, PINNED_IMAGE_DIGEST, PINNED_PYTHON_VERSION,
    UNLOCKABLE_RECIPE,
};
use hodei_boards::hosted_isolation::CancellationFlag;
use serde_json::Value;

const ZERO_HEX: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Serializes fake-podman scenarios: concurrent stub spawns
/// from parallel test threads raced intermittently in this
/// sandbox (spawn failures reading back as unknown version /
/// missing image). The scenarios are millisecond-fast, so the
/// lock costs nothing and keeps the failure signal honest.
fn serial_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn pinned_hex() -> String {
    PINNED_IMAGE_DIGEST
        .strip_prefix("sha256:")
        .expect("pin carries sha256 prefix")
        .to_string()
}

/// Writes a fake podman script answering version/info/image
/// probes with baked values and logging every invocation.
/// `run` invocations exit 99 so an accidental spawn is visible.
fn fake_podman(
    scenario: &str,
    version: &str,
    rootless: &str,
    exists_exit: i32,
    inspect_hex: &str,
) -> (PathBuf, PathBuf) {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::SeqCst);
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "hdb282-env-{scenario}-{}-{sequence}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("fake podman dir");
    let log = dir.join("invocations.log");
    let script_path = dir.join("podman-stub");
    let script = format!(
        "#!/bin/sh\n\
         echo \"$@\" >> \"{log}\"\n\
         case \"$1\" in\n\
         \x20 --version) echo \"podman version {version}\"; exit 0 ;;\n\
         \x20 info) echo \"{rootless}\"; exit 0 ;;\n\
         \x20 image)\n\
         \x20   if [ \"$2\" = \"exists\" ]; then exit {exists_exit}; fi\n\
         \x20   if [ \"$2\" = \"inspect\" ]; then echo '[{{\"RepoDigests\":[\"docker.io/library/python@sha256:{inspect_hex}\"],\"Digest\":\"sha256:{inspect_hex}\"}}]'; exit 0; fi ;;\n\
         \x20 run) echo \"RECIPE-RUN-ISSUED\" >> \"{log}\"; exit 99 ;;\n\
         \x20 ps) exit 0 ;;\n\
         \x20 kill|rm) exit 0 ;;\n\
         esac\n\
         exit 0\n",
        log = log.display(),
    );
    std::fs::write(&script_path, script).expect("fake podman script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&script_path)
            .expect("fake podman metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&script_path, permissions).expect("fake podman executable");
    }
    (script_path, log)
}

fn read_log(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

fn assert_no_run_issued(log: &Path) {
    let invocations = read_log(log);
    assert!(
        !invocations.lines().any(|line| line.starts_with("run ")),
        "recipe run must never be issued when unverified:\n{invocations}"
    );
    assert!(
        !invocations.contains("RECIPE-RUN-ISSUED"),
        "recipe run must never be issued when unverified:\n{invocations}"
    );
}

#[test]
fn offline_manifest_matches_pinned_constants() {
    let manifest_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/code-mode/manifest.json");
    let text = std::fs::read_to_string(&manifest_path)
        .expect("offline manifest must exist beside the pinned constants");
    let manifest: Value = serde_json::from_str(&text).expect("manifest json");
    assert_eq!(
        manifest["image"]["reference"].as_str(),
        Some(DEFAULT_IMAGE),
        "manifest image reference must equal DEFAULT_IMAGE"
    );
    assert_eq!(
        manifest["image"]["digest"].as_str(),
        Some(PINNED_IMAGE_DIGEST)
    );
    assert_eq!(
        manifest["image"]["pythonVersion"].as_str(),
        Some(PINNED_PYTHON_VERSION)
    );
    let expected_minimum = format!(
        "{}.{}.{}",
        MIN_PODMAN_VERSION.0, MIN_PODMAN_VERSION.1, MIN_PODMAN_VERSION.2
    );
    assert_eq!(
        manifest["podman"]["minimumVersion"].as_str(),
        Some(expected_minimum.as_str())
    );
    assert_eq!(manifest["podman"]["rootless"], Value::Bool(true));
    assert_eq!(
        manifest["limits"],
        SandboxLimits::default().to_json(),
        "offline limits must equal SandboxLimits::default()"
    );
    let licenses = manifest["licenses"].as_array().expect("licenses array");
    let spdx: Vec<&str> = licenses
        .iter()
        .filter_map(|entry| entry["spdx"].as_str())
        .collect();
    assert!(spdx.contains(&"PSF-2.0"), "{spdx:?}");
    assert!(spdx.contains(&"MIT"), "{spdx:?}");
    let expected_hash = manifest["synthetic"]["expectedReceipt"]["outputSha256"]
        .as_str()
        .expect("expected receipt hash");
    assert_eq!(expected_hash.len(), 64);
    assert!(expected_hash.bytes().all(|b| b.is_ascii_hexdigit()));
}

#[test]
fn digest_mismatch_fails_closed_and_never_issues_run() {
    let _guard = serial_guard();
    let (stub, log) = fake_podman("mismatch", "6.2.1", "true", 0, ZERO_HEX);
    let executor = PodmanExecutor::with_runtime(&stub, DEFAULT_IMAGE);
    let report = executor.check_environment();
    assert!(!report.ready);
    assert!(report.image_present, "{report:?}");
    assert!(!report.image_verified, "{report:?}");
    assert_eq!(
        report.reasons,
        vec![environment_reasons::IMAGE_DIGEST_MISMATCH.to_string()]
    );
    assert!(!executor.available());
    assert_eq!(
        executor
            .run(
                UNLOCKABLE_RECIPE,
                b"{}",
                &SandboxLimits::for_tests(),
                &CancellationFlag::new(),
            )
            .unwrap_err(),
        SandboxError::ExecutorUnavailable
    );
    assert_no_run_issued(&log);
    let _ = std::fs::remove_dir_all(stub.parent().expect("stub dir"));
}

#[test]
fn unpinned_tag_fails_closed_and_never_issues_run() {
    let _guard = serial_guard();
    let (stub, log) = fake_podman("unpinned", "6.2.1", "true", 0, &pinned_hex());
    let executor = PodmanExecutor::with_runtime(&stub, "docker.io/library/python:3.12-slim");
    let report = executor.check_environment();
    assert!(!report.ready);
    assert_eq!(
        report.reasons,
        vec![environment_reasons::IMAGE_UNPINNED.to_string()]
    );
    assert!(!executor.available());
    assert_eq!(
        executor
            .run(
                UNLOCKABLE_RECIPE,
                b"{}",
                &SandboxLimits::for_tests(),
                &CancellationFlag::new(),
            )
            .unwrap_err(),
        SandboxError::ExecutorUnavailable
    );
    assert_no_run_issued(&log);
    let _ = std::fs::remove_dir_all(stub.parent().expect("stub dir"));
}

#[test]
fn too_old_and_rootful_fail_closed() {
    let _guard = serial_guard();
    let (stub, log) = fake_podman("too-old", "3.4.2", "true", 0, &pinned_hex());
    let executor = PodmanExecutor::with_runtime(&stub, DEFAULT_IMAGE);
    let report = executor.check_environment();
    assert!(!report.ready);
    assert_eq!(
        report.reasons,
        vec![environment_reasons::PODMAN_TOO_OLD.to_string()]
    );
    assert_no_run_issued(&log);
    let _ = std::fs::remove_dir_all(stub.parent().expect("stub dir"));

    let (stub, log) = fake_podman("rootful", "6.2.1", "false", 0, &pinned_hex());
    let executor = PodmanExecutor::with_runtime(&stub, DEFAULT_IMAGE);
    let report = executor.check_environment();
    assert!(!report.ready);
    assert_eq!(
        report.reasons,
        vec![environment_reasons::NOT_ROOTLESS.to_string()]
    );
    assert_no_run_issued(&log);
    let _ = std::fs::remove_dir_all(stub.parent().expect("stub dir"));
}

#[test]
fn verified_fake_environment_is_ready_without_running() {
    let _guard = serial_guard();
    let (stub, log) = fake_podman("ready", "6.2.1", "true", 0, &pinned_hex());
    let executor = PodmanExecutor::with_runtime(&stub, DEFAULT_IMAGE);
    let report = executor.check_environment();
    assert!(report.ready, "{report:?}");
    assert!(report.reasons.is_empty(), "{report:?}");
    assert_eq!(report.podman_version, Some((6, 2, 1)));
    assert_eq!(report.rootless, Some(true));
    assert!(report.image_verified);
    assert!(executor.available());
    let json = report.to_json();
    assert_eq!(json["ready"], Value::Bool(true));
    assert_eq!(
        json["pinnedDigest"].as_str(),
        Some(PINNED_IMAGE_DIGEST),
        "{json}"
    );
    // Probing must not run recipes either.
    assert_no_run_issued(&log);
    let _ = std::fs::remove_dir_all(stub.parent().expect("stub dir"));
}
