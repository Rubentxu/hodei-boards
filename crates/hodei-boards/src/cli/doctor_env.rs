//! Local environment checks for `doctor` (HDB-422).
//!
//! The classic doctor diagnoses the corpus; this module diagnoses
//! the machine around it: `PATH`, the configured port, write bits on
//! the directories `hodei-boards` owns, and the rebuildable task
//! cache. Every check yields a stable code, a cause and an action,
//! rendered as text (support bundle and classic preview) and as
//! JSON (`doctor --support --json`). Diagnosis writes nothing: the
//! write-bit check reads metadata only, and the port check binds
//! and immediately releases a loopback listener. The single repair
//! owned here is a damaged cache file, moved aside — never deleted
//! — by `doctor --fix --yes` into a `doctor-backup` directory that
//! can be moved back by hand.
//!
//! Declared limits: write bits are checked from the mode (no probe
//! file is created, so owner/group nuances beyond the owner write
//! bit are not distinguished); `PATH` and port findings are
//! informative in `--support` and do not change the classic doctor
//! exit code; a large tasks directory reader rebuilds a damaged
//! cache on load, so the check snapshots the file before any task
//! load and the repair re-validates before moving anything. A
//! `config` origin for `default_port` means the loaded
//! configuration carries the value (the loader applies the 6420
//! default when the file omits it). Values are redacted exactly
//! like the rest of the support bundle.

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use hodei_boards_backlog::config::ConfigNumber;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::{task_cache_location, validate_task_cache_file, TaskCacheLocation};

use super::{support_collapse_home, support_redact};

/// Port used when the configuration carries no usable value.
const DEFAULT_PORT: u16 = 6420;
const HOSTED_MODE_ENV: &str = "HODEI_BOARDS_HOSTED_MODE";
const NO_CACHE_ENV: &str = "HODEI_BOARDS_NO_CACHE";
const CACHE_DIR_ENV: &str = "HODEI_BOARDS_CACHE_DIR";

/// Severity of one environment check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    /// The checked property holds.
    Ok,
    /// Something is off but operation can continue.
    Warning,
    /// Operation is unreliable until the cause is resolved.
    Failure,
}

impl CheckStatus {
    /// Stable lowercase label used in text and JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            CheckStatus::Ok => "ok",
            CheckStatus::Warning => "warning",
            CheckStatus::Failure => "failure",
        }
    }
}

/// One environment diagnosis: stable `code`, human `cause` and
/// `action`, already redacted for publication.
#[derive(Debug, Clone)]
pub struct EnvCheck {
    /// Check identifier (`path`, `port`, `permissions.tasks`, ...).
    pub id: &'static str,
    /// Stable machine code (`path.ok`, `port.in_use`, ...).
    pub code: &'static str,
    /// Severity of the finding.
    pub status: CheckStatus,
    /// Why the code was produced (redacted).
    pub cause: String,
    /// What the user can do about it (redacted); empty when healthy.
    pub action: String,
    /// Whether `doctor --fix --yes` repairs this finding.
    pub repairable: bool,
}

impl EnvCheck {
    fn new(
        id: &'static str,
        code: &'static str,
        status: CheckStatus,
        cause: impl Into<String>,
        action: impl Into<String>,
    ) -> Self {
        Self {
            id,
            code,
            status,
            cause: cause.into(),
            action: action.into(),
            repairable: false,
        }
    }
}

/// One effective configuration value with where it came from:
/// `environment`, `config`, `default`, `home`, `discovered` or
/// `unset`.
#[derive(Debug, Clone)]
pub struct EffectiveValue {
    /// Configuration key (`default_port`, `cache_dir`, ...).
    pub key: &'static str,
    /// Effective value, redacted for publication.
    pub value: String,
    /// Origin of the value.
    pub source: &'static str,
}

/// A snapshot of every environment check plus the effective
/// configuration with origins. Taken before any task load so a
/// damaged cache file is observed as found, not as rebuilt.
#[derive(Debug, Clone)]
pub struct EnvSnapshot {
    /// Ordered checks: path, port, permissions, cache.
    pub checks: Vec<EnvCheck>,
    /// Effective values with their origin.
    pub effective: Vec<EffectiveValue>,
    /// Located cache file for the project, when one is located.
    pub cache_file: Option<PathBuf>,
}

/// Collects the snapshot. `project` is `None` only on the
/// no-project support path: then PATH and the default port are
/// still checked, the cache check is omitted (there is no tasks
/// directory to validate), and no directory checks run.
pub fn collect(project: Option<&ProjectContext>) -> EnvSnapshot {
    let (port, port_invalid) = configured_port(project);
    let mut checks = vec![check_path(), check_port(port, port_invalid)];
    let mut cache_file = None;
    if let Some(project) = project {
        checks.push(check_writable(
            "permissions.backlog",
            "backlog directory",
            &project.backlog_path,
        ));
        checks.push(check_writable(
            "permissions.tasks",
            "tasks directory",
            &project.tasks_dir(),
        ));
        let (cache_check, located) = check_cache(&project.tasks_dir());
        if let Some(parent) = located.as_ref().and_then(|path| path.parent()) {
            if parent.is_dir() {
                checks.push(check_writable(
                    "permissions.cache",
                    "cache directory",
                    parent,
                ));
            }
        }
        cache_file = located;
        checks.push(cache_check);
    }
    EnvSnapshot {
        effective: effective_values(project, port),
        checks,
        cache_file,
    }
}

/// Findings that make the classic doctor preview fail and offer a
/// repair path: damaged cache and read-only owned directories.
/// PATH and port stay informative (support bundle only) so a busy
/// machine or a developer checkout never changes the corpus
/// doctor verdict.
pub fn is_blocking(check: &EnvCheck) -> bool {
    check.status == CheckStatus::Failure
        && (check.code == "cache.corrupt" || check.id.starts_with("permissions."))
}

/// Text lines for the checks accepted by `include`, one
/// `env.check.<id>: code=... status=...` header per check plus
/// cause/action lines for non-healthy findings.
pub fn render_check_lines(
    snapshot: &EnvSnapshot,
    include: impl Fn(&EnvCheck) -> bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    for check in &snapshot.checks {
        if !include(check) {
            continue;
        }
        lines.push(format!(
            "env.check.{}: code={} status={}",
            check.id,
            check.code,
            check.status.as_str()
        ));
        if check.status != CheckStatus::Ok {
            lines.push(format!("  cause: {}", check.cause));
            if !check.action.is_empty() {
                lines.push(format!("  action: {}", check.action));
            }
        }
    }
    lines
}

/// Text lines for the effective configuration values with origins.
pub fn render_config_lines(snapshot: &EnvSnapshot) -> Vec<String> {
    snapshot
        .effective
        .iter()
        .map(|value| {
            format!(
                "env.config.{}: {} (source: {})",
                value.key, value.value, value.source
            )
        })
        .collect()
}

/// JSON object with `checks` and `effectiveConfig` arrays, ready
/// to embed in the `doctor --support --json` bundle.
pub fn checks_json_value(snapshot: &EnvSnapshot) -> serde_json::Value {
    serde_json::json!({
        "checks": snapshot

            .checks
            .iter()
            .map(|check| {
                serde_json::json!({
                    "id": check.id,
                    "code": check.code,
                    "status": check.status.as_str(),
                    "cause": check.cause,
                    "action": check.action,
                    "repairable": check.repairable,
                })
            })
            .collect::<Vec<_>>(),
        "effectiveConfig": snapshot
            .effective
            .iter()
            .map(|value| {
                serde_json::json!({
                    "key": value.key,
                    "value": value.value,
                    "source": value.source,
                })
            })
            .collect::<Vec<_>>(),
    })
}

/// Effective listen port and whether the configured value was
/// unusable (out of range or not a number), in which case callers
/// surface `port.invalid` and fall back to the default.
fn configured_port(project: Option<&ProjectContext>) -> (u16, bool) {
    let Some(project) = project else {
        return (DEFAULT_PORT, false);
    };
    match &project.config.default_port {
        Some(ConfigNumber::Int(value)) if (1..=65535).contains(value) => (*value as u16, false),
        Some(ConfigNumber::Int(_)) | Some(ConfigNumber::NotANumber) => (DEFAULT_PORT, true),
        None => (DEFAULT_PORT, false),
    }
}

fn check_path() -> EnvCheck {
    let Some(path_var) = std::env::var_os("PATH").filter(|value| !value.is_empty()) else {
        return EnvCheck::new(
            "path",
            "path.missing",
            CheckStatus::Warning,
            "PATH is not set or is empty",
            "set PATH to include the directory containing this executable, or invoke hodei-boards by its full path",
        );
    };
    let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        return EnvCheck::new(
            "path",
            "path.unknown",
            CheckStatus::Warning,
            "current executable directory cannot be determined",
            "invoke hodei-boards by its full path if shell lookup fails",
        );
    };
    let entries: Vec<PathBuf> = std::env::split_paths(&path_var).collect();
    if path_contains_exe(&entries, &exe_dir) {
        EnvCheck::new(
            "path",
            "path.ok",
            CheckStatus::Ok,
            "current executable directory is on PATH",
            "",
        )
    } else {
        EnvCheck::new(
            "path",
            "path.binary_not_in_path",
            CheckStatus::Warning,
            "current executable directory is not on PATH",
            "add the executable directory to PATH, or invoke hodei-boards by its full path",
        )
    }
}

/// Whether `exe_dir` appears among PATH `entries`, comparing
/// canonicalized paths when both sides exist so symlinked system
/// directories still match.
fn path_contains_exe(entries: &[PathBuf], exe_dir: &Path) -> bool {
    let exe_canonical = fs::canonicalize(exe_dir).unwrap_or_else(|_| exe_dir.to_path_buf());
    entries.iter().any(|entry| {
        entry == exe_dir
            || fs::canonicalize(entry)
                .map(|candidate| candidate == exe_canonical)
                .unwrap_or(false)
    })
}

fn check_port(port: u16, invalid_configured: bool) -> EnvCheck {
    if invalid_configured {
        return EnvCheck::new(
            "port",
            "port.invalid",
            CheckStatus::Warning,
            format!("configured default_port is not a usable port number; using {DEFAULT_PORT}"),
            "set default_port to a number between 1 and 65535 in the project configuration",
        );
    }
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(_) => EnvCheck::new(
            "port",
            "port.ok",
            CheckStatus::Ok,
            format!("127.0.0.1:{port} is free"),
            "",
        ),
        Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => EnvCheck::new(
            "port",
            "port.in_use",
            CheckStatus::Failure,
            format!("127.0.0.1:{port} is already in use by another process"),
            "stop the process using the port or change default_port in the project configuration",
        ),
        Err(error) => EnvCheck::new(
            "port",
            "port.unavailable",
            CheckStatus::Warning,
            format!(
                "cannot bind 127.0.0.1:{port} ({:?})",
                support_redact(&format!("{:?}", error.kind()))
            ),
            "check local network permissions and retry",
        ),
    }
}

/// Write-bit check over metadata only: nothing is created inside
/// the directory, so diagnosis cannot dirty what it inspects.
fn check_writable(id: &'static str, label: &str, directory: &Path) -> EnvCheck {
    let shown = support_redact(&support_collapse_home(directory));
    match fs::metadata(directory) {
        Ok(metadata) if !metadata.is_dir() => EnvCheck::new(
            id,
            "permissions.not_a_directory",
            CheckStatus::Failure,
            format!("{label} {shown} is not a directory"),
            format!("replace {shown} with a directory"),
        ),
        Ok(metadata) if has_write_bit(&metadata) => EnvCheck::new(
            id,
            "permissions.ok",
            CheckStatus::Ok,
            format!("{label} {shown} has a write permission bit"),
            "",
        ),
        Ok(_) => EnvCheck::new(
            id,
            "permissions.readonly",
            CheckStatus::Failure,
            format!("{label} {shown} has no write permission bit"),
            format!("grant write permission on {shown}"),
        ),
        Err(_) => EnvCheck::new(
            id,
            "permissions.missing",
            CheckStatus::Warning,
            format!("{label} {shown} does not exist or cannot be read"),
            "create the directory, or ignore it where reads tolerate its absence",
        ),
    }
}

fn has_write_bit(metadata: &fs::Metadata) -> bool {
    if metadata.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.mode() & 0o200 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Validates the located cache file with the real decoder. Returns
/// the check plus the located path (when the location is known).
fn check_cache(tasks_dir: &Path) -> (EnvCheck, Option<PathBuf>) {
    match task_cache_location(tasks_dir) {
        TaskCacheLocation::Disabled => (
            EnvCheck::new(
                "cache",
                "cache.disabled",
                CheckStatus::Ok,
                "task cache disabled by HODEI_BOARDS_NO_CACHE or hosted mode",
                "",
            ),
            None,
        ),
        TaskCacheLocation::Unavailable => (
            EnvCheck::new(
                "cache",
                "cache.unavailable",
                CheckStatus::Warning,
                "no task cache directory can be determined",
                "set HOME or HODEI_BOARDS_CACHE_DIR, or ignore: reads fall back to direct parsing",
            ),
            None,
        ),
        TaskCacheLocation::File(path) => {
            if !path.exists() {
                return (
                    EnvCheck::new(
                        "cache",
                        "cache.absent",
                        CheckStatus::Ok,
                        "no cache file yet; it is created by the next large read",
                        "",
                    ),
                    Some(path),
                );
            }
            match validate_task_cache_file(&path, tasks_dir) {
                Ok(()) => (
                    EnvCheck::new(
                        "cache",
                        "cache.ok",
                        CheckStatus::Ok,
                        "cache file validates against the current decoder",
                        "",
                    ),
                    Some(path),
                ),
                Err(message) => {
                    let mut check = EnvCheck::new(
                        "cache",
                        "cache.corrupt",
                        CheckStatus::Failure,
                        support_redact(&message),
                        "run 'hodei-boards doctor --fix --yes' to move the damaged cache file into a reversible doctor-backup directory",
                    );
                    check.repairable = true;
                    (check, Some(path))
                }
            }
        }
    }
}

fn env_flag_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty() && value != "0")
}

fn effective_values(project: Option<&ProjectContext>, port: u16) -> Vec<EffectiveValue> {
    let mut values = Vec::new();
    let default_port = match project.and_then(|project| project.config.default_port.as_ref()) {
        Some(ConfigNumber::Int(value)) => EffectiveValue {
            key: "default_port",
            value: value.to_string(),
            source: "config",
        },
        Some(ConfigNumber::NotANumber) => EffectiveValue {
            key: "default_port",
            value: "<not-a-number>".to_string(),
            source: "config",
        },
        None => EffectiveValue {
            key: "default_port",
            value: port.to_string(),
            source: "default",
        },
    };
    values.push(default_port);
    values.push(cache_dir_value(project));
    let backlog_cwd = match std::env::var("BACKLOG_CWD") {
        Ok(value) if !value.trim().is_empty() => EffectiveValue {
            key: "backlog_cwd",
            value: support_redact(&support_collapse_home(Path::new(value.trim()))),
            source: "environment",
        },
        _ => EffectiveValue {
            key: "backlog_cwd",
            value: "<unset>".to_string(),
            source: "unset",
        },
    };
    values.push(backlog_cwd);
    if let Some(project) = project {
        values.push(EffectiveValue {
            key: "project_root",
            value: support_redact(&support_collapse_home(&project.root)),
            source: "discovered",
        });
    }
    values
}

/// Effective cache directory for display. The located file (when a
/// project exists) is authoritative for the path; the origin is
/// derived from the same environment precedence the reader uses.
fn cache_dir_value(project: Option<&ProjectContext>) -> EffectiveValue {
    if env_flag_set(NO_CACHE_ENV) || env_flag_set(HOSTED_MODE_ENV) {
        return EffectiveValue {
            key: "cache_dir",
            value: "<disabled>".to_string(),
            source: "environment",
        };
    }
    if let Some(dir) = std::env::var_os(CACHE_DIR_ENV).filter(|value| !value.is_empty()) {
        return EffectiveValue {
            key: "cache_dir",
            value: support_redact(&support_collapse_home(Path::new(&dir))),
            source: "environment",
        };
    }
    let xdg_absolute = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    if let Some(project) = project {
        return match task_cache_location(&project.tasks_dir()) {
            TaskCacheLocation::File(path) => EffectiveValue {
                key: "cache_dir",
                value: support_redact(&support_collapse_home(
                    path.parent().unwrap_or(Path::new("")),
                )),
                source: if xdg_absolute.is_some() {
                    "environment"
                } else {
                    "default"
                },
            },
            TaskCacheLocation::Unavailable | TaskCacheLocation::Disabled => EffectiveValue {
                key: "cache_dir",
                value: "<none>".to_string(),
                source: "unset",
            },
        };
    }
    if let Some(xdg) = xdg_absolute {
        return EffectiveValue {
            key: "cache_dir",
            value: support_redact(&support_collapse_home(&xdg.join("hodei-boards"))),
            source: "environment",
        };
    }
    if std::env::var_os("HOME").is_some_and(|value| !value.is_empty()) {
        return EffectiveValue {
            key: "cache_dir",
            value: "~/.cache/hodei-boards".to_string(),
            source: "home",
        };
    }
    EffectiveValue {
        key: "cache_dir",
        value: "<none>".to_string(),
        source: "unset",
    }
}

/// Reversible repair plan for a damaged cache file: move it into
/// `doctor-backup/` beside the cache file (never delete it).
#[derive(Debug, Clone)]
pub struct CacheRepairPlan {
    /// Damaged cache file to move aside.
    pub cache_file: PathBuf,
    /// Destination inside the backup directory (collision-free).
    pub backup_file: PathBuf,
    /// Tasks directory the cache file must validate against.
    pub tasks_dir: PathBuf,
}

/// Result of applying a [`CacheRepairPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheRepairOutcome {
    /// The damaged file was moved to the backup path.
    Moved,
    /// The reader already rebuilt a valid cache file; nothing moved.
    AlreadyValid,
    /// The damaged file is already gone; nothing moved.
    AlreadyGone,
}

/// Builds the plan only when the snapshot carries `cache.corrupt`.
pub fn cache_repair_plan(snapshot: &EnvSnapshot, tasks_dir: &Path) -> Option<CacheRepairPlan> {
    if !snapshot
        .checks
        .iter()
        .any(|check| check.code == "cache.corrupt")
    {
        return None;
    }
    let cache_file = snapshot.cache_file.clone()?;
    let backup_dir = cache_file.parent()?.join("doctor-backup");
    let name = cache_file.file_name()?.to_string_lossy().into_owned();
    let mut candidate = backup_dir.join(&name);
    let mut suffix = 2u32;
    while candidate.exists() {
        candidate = backup_dir.join(format!("{name}-{suffix}"));
        suffix += 1;
    }
    Some(CacheRepairPlan {
        cache_file,
        backup_file: candidate,
        tasks_dir: tasks_dir.to_path_buf(),
    })
}

/// Applies the plan: re-validates first (the reader may have
/// rebuilt the file between diagnosis and confirmation), then
/// moves the still-damaged file aside. Moving back is the reverse
/// rename, so the repair is reversible by construction.
pub fn apply_cache_repair(plan: &CacheRepairPlan) -> Result<CacheRepairOutcome, String> {
    if !plan.cache_file.exists() {
        return Ok(CacheRepairOutcome::AlreadyGone);
    }
    if validate_task_cache_file(&plan.cache_file, &plan.tasks_dir).is_ok() {
        return Ok(CacheRepairOutcome::AlreadyValid);
    }
    let parent = plan
        .backup_file
        .parent()
        .ok_or_else(|| "cache backup path lacks a parent".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create cache backup directory ({:?})", error.kind()))?;
    fs::rename(&plan.cache_file, &plan.backup_file)
        .map_err(|error| format!("cannot move damaged cache file ({:?})", error.kind()))?;
    Ok(CacheRepairOutcome::Moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_contains_exe_matches_literal_and_rejects_foreign_dirs() {
        let exe_dir = std::env::temp_dir();
        assert!(path_contains_exe(&[exe_dir.clone()], &exe_dir));
        assert!(!path_contains_exe(
            &[PathBuf::from("/hdb422-no-such-directory-xyz")],
            &exe_dir
        ));
        assert!(!path_contains_exe(&[], &exe_dir));
    }

    #[test]
    fn blocking_covers_only_cache_corruption_and_owned_permissions() {
        let corrupt = EnvCheck::new("cache", "cache.corrupt", CheckStatus::Failure, "c", "a");
        assert!(is_blocking(&corrupt));
        let readonly = EnvCheck::new(
            "permissions.tasks",
            "permissions.readonly",
            CheckStatus::Failure,
            "c",
            "a",
        );
        assert!(is_blocking(&readonly));
        let port = EnvCheck::new("port", "port.in_use", CheckStatus::Failure, "c", "a");
        assert!(!is_blocking(&port));
        let warning = EnvCheck::new(
            "permissions.tasks",
            "permissions.missing",
            CheckStatus::Warning,
            "c",
            "a",
        );
        assert!(!is_blocking(&warning));
        let healthy = EnvCheck::new("cache", "cache.ok", CheckStatus::Ok, "c", "");
        assert!(!is_blocking(&healthy));
    }

    #[test]
    fn render_lines_hide_cause_for_healthy_checks() {
        let snapshot = EnvSnapshot {
            checks: vec![
                EnvCheck::new("path", "path.ok", CheckStatus::Ok, "fine", ""),
                EnvCheck::new(
                    "port",
                    "port.in_use",
                    CheckStatus::Failure,
                    "busy",
                    "free it",
                ),
            ],
            effective: vec![EffectiveValue {
                key: "default_port",
                value: "6420".to_string(),
                source: "config",
            }],
            cache_file: None,
        };
        let lines = render_check_lines(&snapshot, |_| true);
        assert_eq!(
            lines,
            vec![
                "env.check.path: code=path.ok status=ok",
                "env.check.port: code=port.in_use status=failure",
                "  cause: busy",
                "  action: free it",
            ]
        );
        assert_eq!(
            render_config_lines(&snapshot),
            vec!["env.config.default_port: 6420 (source: config)"]
        );
    }
}
