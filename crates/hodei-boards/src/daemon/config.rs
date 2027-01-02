//! Daemon configuration (HDB-182): the process configuration
//! ([`DaemonConfig`]), its run-argument rendering, the default
//! state/config paths, the systemd user unit rendering and
//! installation, and the `daemon` command-line parsing that
//! builds a configuration. Extracted verbatim from `daemon/mod.rs`;
//! this submodule owns no server lifecycle and no worker or
//! metrics state, and the facade re-exports its surface at the
//! original `daemon::` paths.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hodei_boards_store::daemon::{daemon_socket_path, resolve_runtime_dir, DEFAULT_DEBOUNCE};
use serde_json::{json, Value};

use super::{backend, DaemonError};

/// Help text of the daemon command.
pub const DAEMON_HELP: &str = "Usage: hodei-boards daemon <start|stop|status|ping|notify|recover|resume|wake|install-service|run> [options]\n\nOptional per-user background sync daemon (HDB-84 / DIST-DAE1): groups bursts of notices, observes Markdown, receives remote pages and recovers missed events by the persisted cursor. The daemon is an accelerator over the durable store, never an authority: every direct CLI command works identically with the daemon stopped.\n\nCommands:\n  start [--ensure options]  Start on demand if not running (never installs a service)\n  stop                      Ask the running daemon to shut down (idempotent)\n  status [--json]           Counters, batch latency, RSS and pending notices\n  ping [--ensure]           Round-trip health check over the private socket\n  notify --project <k> --detail <s>   Queue one notice for grouping\n  recover --account <a> --source <hrn> --ref <r> --revision-seq <n>\n          [--event <seq>:<item>:<content>]... [--tombstone <seq>:<item>]...\n                                    Receive one remote page and persist it by cursor\n  resume --account <a> --source <hrn> --ref <r> [--after <seq>]\n                                    List staged events missed after a cursor\n  wake --project <root> --actor <a> [--after <n>]\n                                    List wake events after a cursor from the persisted feed (HDB-369); recovers missed events after a restart\n  install-service [--config-home <d>] [--dry-run]\n                                    Write the systemd user unit (explicit only;\n                                    never enables or starts anything)\n  run                       Foreground server (used by on-demand start)\n\nOptions:\n  --socket <path>           Socket path (default: <runtime-dir>/hodei-boards/daemon.sock)\n  --runtime-dir <path>      User runtime dir (default: XDG_RUNTIME_DIR or per-user temp)\n  --state <path>            Daemon state database (default: XDG state home)\n  --debounce-ms <n>         Burst quiet window in ms (default 50)\n  --recovery-interval-ms <n> Periodic cursor recovery interval (default 5000)
  --recovery-concurrency <n> Max recovery tasks admitted at once (default 8)\n  --watch <dir>             Markdown directory to observe (repeatable)\n  --offline-project <key>   Project key that never fetches (repeatable)\n  --project-delay <key>=<ms> Artificial per-project processing delay (repeatable)\n  --json                    JSON output\n  -h, --help                Display this help\n";

/// Default number of per-key recovery tasks admitted at once
/// (HDB-120): the shared concurrency budget of one recovery cycle.
/// Admission is gradual, so spawned recovery tasks never exceed
/// the budget either; the remaining known keys wait as plain work
/// items, observable through `recovery_pending`.
pub const DEFAULT_RECOVERY_CONCURRENCY: usize = 8;

/// Configuration of one daemon process.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Private socket path.
    pub socket_path: PathBuf,
    /// State database path (sync staging and cursors live there).
    pub state_db_path: PathBuf,
    /// Burst quiet window before a batch flushes.
    pub debounce: Duration,
    /// Interval of the periodic cursor recovery cycle.
    pub recovery_interval: Duration,
    /// Shared budget of per-key recovery tasks admitted at once
    /// in one cycle (HDB-120). Zero is clamped to one at admission.
    pub recovery_concurrency: usize,
    /// Markdown directories observed for changes.
    pub watch_dirs: Vec<PathBuf>,
    /// Source keys (or `account|source|ref` composites) that never fetch.
    pub offline_projects: HashSet<String>,
    /// Per-project processing delay keyed by project or source key.
    pub project_delays: HashMap<String, Duration>,
}

impl DaemonConfig {
    /// Arguments that reproduce this configuration for `daemon run`.
    #[must_use]
    pub fn to_run_args(&self) -> Vec<String> {
        let mut args = vec![
            "daemon".to_string(),
            "run".to_string(),
            "--socket".to_string(),
            self.socket_path.display().to_string(),
            "--state".to_string(),
            self.state_db_path.display().to_string(),
            "--debounce-ms".to_string(),
            self.debounce.as_millis().to_string(),
            "--recovery-interval-ms".to_string(),
            self.recovery_interval.as_millis().to_string(),
            "--recovery-concurrency".to_string(),
            self.effective_recovery_concurrency().to_string(),
        ];
        for dir in &self.watch_dirs {
            args.push("--watch".to_string());
            args.push(dir.display().to_string());
        }
        for project in &self.offline_projects {
            args.push("--offline-project".to_string());
            args.push(project.clone());
        }
        let mut delays: Vec<(&String, &Duration)> = self.project_delays.iter().collect();
        delays.sort_by(|left, right| left.0.cmp(right.0));
        for (project, delay) in delays {
            args.push("--project-delay".to_string());
            args.push(format!("{project}={}", delay.as_millis()));
        }
        args
    }

    /// Recovery tasks admitted at once, never below one (HDB-120).
    pub(crate) fn effective_recovery_concurrency(&self) -> usize {
        self.recovery_concurrency.max(1)
    }

    pub(crate) fn delay_for(&self, project: &str, source_key: &str) -> Duration {
        self.project_delays
            .get(project)
            .or_else(|| self.project_delays.get(source_key))
            .copied()
            .unwrap_or(Duration::ZERO)
    }

    pub(crate) fn is_offline(&self, account: &str, source_key: &str, ref_name: &str) -> bool {
        let composite = format!("{account}|{source_key}|{ref_name}");
        self.offline_projects.contains(source_key) || self.offline_projects.contains(&composite)
    }
}

/// Default state database path for a resolved runtime directory.
#[must_use]
pub fn default_state_db_path(runtime_dir: &Path) -> PathBuf {
    if let Ok(value) = std::env::var("XDG_STATE_HOME") {
        if !value.trim().is_empty() {
            return PathBuf::from(value).join("hodei-boards").join("daemon.db");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".local/state/hodei-boards/daemon.db");
        }
    }
    runtime_dir.join("hodei-boards").join("state.db")
}

/// Default config home for the user service unit.
#[must_use]
pub fn default_config_home() -> PathBuf {
    if let Ok(value) = std::env::var("XDG_CONFIG_HOME") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".config");
        }
    }
    PathBuf::from(".config")
}

/// Renders the systemd user unit for the daemon. Rendering never
/// touches the filesystem or the service manager.
#[must_use]
pub fn render_service_unit(exe: &Path, config: &DaemonConfig) -> String {
    format!(
        "[Unit]\nDescription=Hodei Boards background sync daemon (optional)\nAfter=default.target\n\n[Service]\nType=simple\nExecStart={} daemon run --socket {} --state {}\nRestart=on-failure\n\n[Install]\nWantedBy=default.target\n",
        exe.display(),
        config.socket_path.display(),
        config.state_db_path.display()
    )
}

/// Writes the systemd user unit under
/// `<config_home>/systemd/user/hodei-boards.service` and returns its
/// path. This is the explicit installation action: it never enables,
/// disables or starts the service, and starting the daemon never
/// calls it.
pub fn install_service_unit(
    exe: &Path,
    config: &DaemonConfig,
    config_home: &Path,
) -> Result<PathBuf, DaemonError> {
    let dir = config_home.join("systemd").join("user");
    std::fs::create_dir_all(&dir).map_err(backend)?;
    let path = dir.join("hodei-boards.service");
    std::fs::write(&path, render_service_unit(exe, config)).map_err(backend)?;
    Ok(path)
}

#[derive(Debug, Default)]
pub(crate) struct DaemonCli {
    pub(crate) subcommand: String,
    pub(crate) socket: Option<PathBuf>,
    pub(crate) runtime_dir: Option<PathBuf>,
    pub(crate) state: Option<PathBuf>,
    pub(crate) debounce_ms: Option<u64>,
    pub(crate) recovery_ms: Option<u64>,
    pub(crate) recovery_concurrency: Option<usize>,
    pub(crate) watch_dirs: Vec<PathBuf>,
    pub(crate) offline_projects: Vec<String>,
    pub(crate) project_delays: Vec<(String, u64)>,
    pub(crate) json: bool,
    pub(crate) dry_run: bool,
    pub(crate) ensure: bool,
    pub(crate) incomplete: bool,
    pub(crate) config_home: Option<PathBuf>,
    pub(crate) project: Option<String>,
    pub(crate) detail: Option<String>,
    pub(crate) account: Option<String>,
    pub(crate) source: Option<String>,
    pub(crate) ref_name: Option<String>,
    pub(crate) revision_hex: Option<String>,
    pub(crate) revision_seq: Option<u64>,
    pub(crate) events: Vec<Value>,
    pub(crate) after: u64,
    pub(crate) actor: Option<String>,
}

fn cli_next_value(args: &[String], index: &mut usize, option: &str) -> Result<String, String> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| format!("option '{option}' argument missing"))
}

pub(crate) fn parse_daemon_cli(args: &[String]) -> Result<DaemonCli, String> {
    let mut cli = DaemonCli::default();
    let Some(first) = args.first() else {
        return Ok(cli);
    };
    cli.subcommand = if matches!(first.as_str(), "-h" | "--help") {
        "help".to_string()
    } else {
        first.clone()
    };
    let mut index = 1;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "-h" | "--help" => cli.subcommand = "help".to_string(),
            "--json" => cli.json = true,
            "--dry-run" => cli.dry_run = true,
            "--ensure" => cli.ensure = true,
            "--incomplete" => cli.incomplete = true,
            "--socket" => cli.socket = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?)),
            "--runtime-dir" => {
                cli.runtime_dir = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?));
            }
            "--state" => cli.state = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?)),
            "--config-home" => {
                cli.config_home = Some(PathBuf::from(cli_next_value(args, &mut index, arg)?));
            }
            "--debounce-ms" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.debounce_ms = Some(
                    value
                        .parse()
                        .map_err(|_| "invalid --debounce-ms".to_string())?,
                );
            }
            "--recovery-interval-ms" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.recovery_ms = Some(
                    value
                        .parse()
                        .map_err(|_| "invalid --recovery-interval-ms".to_string())?,
                );
            }
            "--recovery-concurrency" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let parsed: usize = value
                    .parse()
                    .map_err(|_| "invalid --recovery-concurrency".to_string())?;
                if parsed == 0 {
                    return Err("invalid --recovery-concurrency".to_string());
                }
                cli.recovery_concurrency = Some(parsed);
            }
            "--watch" => cli
                .watch_dirs
                .push(PathBuf::from(cli_next_value(args, &mut index, arg)?)),
            "--offline-project" => cli
                .offline_projects
                .push(cli_next_value(args, &mut index, arg)?),
            "--project-delay" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let (key, ms) = value
                    .split_once('=')
                    .ok_or_else(|| "invalid --project-delay, expected <key>=<ms>".to_string())?;
                let parsed: u64 = ms
                    .parse()
                    .map_err(|_| "invalid --project-delay ms".to_string())?;
                cli.project_delays.push((key.to_string(), parsed));
            }
            "--project" => cli.project = Some(cli_next_value(args, &mut index, arg)?),
            "--detail" => cli.detail = Some(cli_next_value(args, &mut index, arg)?),
            "--account" => cli.account = Some(cli_next_value(args, &mut index, arg)?),
            "--source" => cli.source = Some(cli_next_value(args, &mut index, arg)?),
            "--ref" => cli.ref_name = Some(cli_next_value(args, &mut index, arg)?),
            "--revision-hex" => cli.revision_hex = Some(cli_next_value(args, &mut index, arg)?),
            "--revision-seq" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.revision_seq = Some(
                    value
                        .parse()
                        .map_err(|_| "invalid --revision-seq".to_string())?,
                );
            }
            "--after" => {
                let value = cli_next_value(args, &mut index, arg)?;
                cli.after = value.parse().map_err(|_| "invalid --after".to_string())?;
            }
            "--actor" => cli.actor = Some(cli_next_value(args, &mut index, arg)?),
            "--event" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let mut parts = value.splitn(3, ':');
                let sequence: u64 =
                    parts
                        .next()
                        .and_then(|part| part.parse().ok())
                        .ok_or_else(|| {
                            "invalid --event, expected <seq>:<item>:<content>".to_string()
                        })?;
                let item = parts
                    .next()
                    .filter(|part| !part.is_empty())
                    .ok_or_else(|| "invalid --event item".to_string())?;
                let content = parts
                    .next()
                    .filter(|part| !part.is_empty())
                    .ok_or_else(|| "invalid --event content".to_string())?;
                cli.events
                    .push(json!({ "sequence": sequence, "item": item, "content": content }));
            }
            "--tombstone" => {
                let value = cli_next_value(args, &mut index, arg)?;
                let mut parts = value.splitn(2, ':');
                let sequence: u64 = parts
                    .next()
                    .and_then(|part| part.parse().ok())
                    .ok_or_else(|| "invalid --tombstone, expected <seq>:<item>".to_string())?;
                let item = parts
                    .next()
                    .filter(|part| !part.is_empty())
                    .ok_or_else(|| "invalid --tombstone item".to_string())?;
                cli.events
                    .push(json!({ "sequence": sequence, "item": item, "tombstone": true }));
            }
            other => return Err(format!("unexpected argument '{other}' for daemon")),
        }
        index += 1;
    }
    Ok(cli)
}

impl DaemonCli {
    pub(crate) fn config(&self) -> Result<DaemonConfig, DaemonError> {
        let runtime = resolve_runtime_dir(self.runtime_dir.as_deref()).map_err(backend)?;
        Ok(DaemonConfig {
            socket_path: self
                .socket
                .clone()
                .unwrap_or_else(|| daemon_socket_path(&runtime)),
            state_db_path: self
                .state
                .clone()
                .unwrap_or_else(|| default_state_db_path(&runtime)),
            debounce: self
                .debounce_ms
                .map_or(DEFAULT_DEBOUNCE, Duration::from_millis),
            recovery_interval: self
                .recovery_ms
                .map_or(Duration::from_secs(5), Duration::from_millis),
            recovery_concurrency: self
                .recovery_concurrency
                .unwrap_or(DEFAULT_RECOVERY_CONCURRENCY),
            watch_dirs: self.watch_dirs.clone(),
            offline_projects: self.offline_projects.iter().cloned().collect(),
            project_delays: self
                .project_delays
                .iter()
                .map(|(key, ms)| (key.clone(), Duration::from_millis(*ms)))
                .collect(),
        })
    }
}
