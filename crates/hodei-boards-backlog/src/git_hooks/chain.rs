//! Local hook chain layout and inspection (HDB-79): repository
//! discovery, manager detection, the on-disk manifest and the
//! per-hook status every lifecycle entry point shares.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use super::template::{contains_marker, managed_hook_script, previous_sidecar_name};
use super::{
    GitHooksError, HookManagerDetection, HookManagerKind, HookState, HookStatus, HooksOptions,
    HooksStatus, HOOKS_MANIFEST_FILE, HOOKS_STATE_DIR, HOOK_EVENTS_FILE, MANAGED_HOOKS,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ManifestEntry {
    pub(super) hash: String,
    pub(super) previous: Option<String>,
    pub(super) previous_hash: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct HooksManifest {
    pub(super) version: u32,
    pub(super) hooks: BTreeMap<String, ManifestEntry>,
}

pub(super) struct RepoLayout {
    pub(super) root: PathBuf,
    pub(super) common_dir: PathBuf,
    pub(super) hooks_dir: PathBuf,
    pub(super) core_hooks_path: Option<String>,
    pub(super) manager: HookManagerDetection,
}

fn git_output(repo_root: &Path, args: &[&str]) -> Result<(bool, String), GitHooksError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            GitHooksError::Message(format!(
                "Git command failed: git {}\n{error}",
                args.join(" ")
            ))
        })?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    ))
}

fn absolute_from(repo_root: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo_root.join(path)
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

fn detect_manager(root: &Path, core_hooks_path: Option<&str>) -> HookManagerDetection {
    let integrate = "`hodei-boards hooks install --integrate`";
    if core_hooks_path.is_some_and(|value| value.to_ascii_lowercase().contains("husky"))
        || root.join(".husky").is_dir()
    {
        return HookManagerDetection {
            kind: HookManagerKind::Husky,
            detail: "Husky owns the hook chain".to_string(),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install a delegating chain in the resolved hooks directory. core.hooksPath and every Husky file stay untouched and the previous hook still runs first; a later `husky install` may regenerate that directory, which `hooks doctor` will then report."
            ),
        };
    }
    if root.join("lefthook.yml").is_file() || root.join("lefthook.yaml").is_file() {
        return HookManagerDetection {
            kind: HookManagerKind::Lefthook,
            detail: "Lefthook configuration found at the repository root".to_string(),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install a delegating chain in the resolved hooks directory without editing lefthook.yml/lefthook.yaml. Git runs the chain file, which delegates to the previous hook unchanged."
            ),
        };
    }
    if root.join(".pre-commit-config.yaml").is_file()
        || root.join(".pre-commit-config.yml").is_file()
    {
        return HookManagerDetection {
            kind: HookManagerKind::PreCommit,
            detail: "pre-commit framework configuration found at the repository root".to_string(),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install a delegating chain in the resolved hooks directory without editing .pre-commit-config.yaml. The previous hook still runs first with the same arguments and stdin."
            ),
        };
    }
    if let Some(value) = core_hooks_path {
        return HookManagerDetection {
            kind: HookManagerKind::CustomHooksPath,
            detail: format!("core.hooksPath is set to {value}"),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install the delegating chain into the core.hooksPath directory. The configuration value itself is never changed and the previous hook there is preserved and delegated to."
            ),
        };
    }
    HookManagerDetection {
        kind: HookManagerKind::None,
        detail: "no hook manager detected".to_string(),
        integration_hint: String::new(),
    }
}

pub(super) fn repo_layout(start: &Path) -> Result<RepoLayout, GitHooksError> {
    let probe = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                GitHooksError::Message(format!("cannot resolve working directory: {error}"))
            })?
            .join(start)
    };
    let (ok, top) = {
        let output = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&probe)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                GitHooksError::Message(format!("Git command failed: git rev-parse\n{error}"))
            })?;
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )
    };
    if !ok || top.is_empty() {
        return Err(GitHooksError::NotGitRepository {
            path: start.display().to_string(),
        });
    }
    let root = PathBuf::from(top);
    let (_, common) = git_output(&root, &["rev-parse", "--git-common-dir"])?;
    let common_dir = normalize_lexical(&absolute_from(&root, &common));
    let common_dir = fs::canonicalize(&common_dir).unwrap_or(common_dir);
    let (has_path, hooks_path_value) = git_output(&root, &["config", "--get", "core.hooksPath"])?;
    let core_hooks_path = if has_path && !hooks_path_value.is_empty() {
        Some(hooks_path_value)
    } else {
        None
    };
    let hooks_dir = match &core_hooks_path {
        Some(value) => normalize_lexical(&absolute_from(&root, value)),
        None => {
            let (_, local) = git_output(&root, &["rev-parse", "--git-path", "hooks"])?;
            normalize_lexical(&absolute_from(&root, &local))
        }
    };
    let manager = detect_manager(&root, core_hooks_path.as_deref());
    Ok(RepoLayout {
        root,
        common_dir,
        hooks_dir,
        core_hooks_path,
        manager,
    })
}

fn state_dir(layout: &RepoLayout) -> PathBuf {
    layout.common_dir.join(HOOKS_STATE_DIR)
}

pub(super) fn manifest_path(layout: &RepoLayout) -> PathBuf {
    state_dir(layout).join(HOOKS_MANIFEST_FILE)
}

fn event_log_path(layout: &RepoLayout) -> PathBuf {
    state_dir(layout).join(HOOK_EVENTS_FILE)
}

pub(super) fn load_manifest(path: &Path) -> HooksManifest {
    let Ok(content) = fs::read_to_string(path) else {
        return HooksManifest::default();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

pub(super) fn save_manifest(path: &Path, manifest: &HooksManifest) -> Result<(), GitHooksError> {
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    let content = serde_json::to_string_pretty(manifest)
        .map_err(|error| GitHooksError::Message(format!("cannot encode hook manifest: {error}")))?;
    fs::write(path, format!("{content}\n")).map_err(|error| {
        GitHooksError::Message(format!(
            "cannot write hook manifest {}: {error}",
            path.display()
        ))
    })
}

pub(super) fn create_dir(path: &Path) -> Result<(), GitHooksError> {
    fs::create_dir_all(path).map_err(|error| {
        GitHooksError::Message(format!(
            "cannot create directory {}: {error}",
            path.display()
        ))
    })
}

pub(super) fn make_executable(path: &Path) -> Result<(), GitHooksError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|error| {
            GitHooksError::Message(format!(
                "cannot make {} executable: {error}",
                path.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(path) {
            Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

pub(super) fn file_bytes(path: &Path) -> Option<Vec<u8>> {
    fs::read(path).ok()
}

pub(super) fn inspect_layout(layout: &RepoLayout, options: &HooksOptions) -> HooksStatus {
    let manifest = load_manifest(&manifest_path(layout));
    let hooks: Vec<HookStatus> = MANAGED_HOOKS
        .iter()
        .map(|name| {
            let target = layout.hooks_dir.join(name);
            let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
            let entry = manifest.hooks.get(*name);
            let previous_hook = entry.and_then(|value| value.previous.clone());
            let previous_present = symlink_present(&sidecar);
            let previous_missing = previous_hook.is_some() && !previous_present;
            let bytes = file_bytes(&target);
            let template = managed_hook_script(name).into_bytes();
            let state = match &bytes {
                None => {
                    if entry.is_some() {
                        HookState::ChangedSinceInstall
                    } else {
                        HookState::NotInstalled
                    }
                }
                Some(content) if *content == template => HookState::Installed,
                Some(content) => {
                    if entry.is_some() || contains_marker(content) {
                        HookState::ChangedSinceInstall
                    } else {
                        HookState::Foreign
                    }
                }
            };
            HookStatus {
                name: (*name).to_string(),
                path: target.display().to_string(),
                state,
                previous_hook,
                previous_present,
                previous_missing,
                changed_since_install: state == HookState::ChangedSinceInstall,
                executable: is_executable_file(&target),
            }
        })
        .collect();
    let log_path = event_log_path(layout);
    let event_count = fs::read_to_string(&log_path)
        .map(|content| {
            content
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
        })
        .unwrap_or(0);
    HooksStatus {
        repository_root: layout.root.display().to_string(),
        hooks_dir: layout.hooks_dir.display().to_string(),
        core_hooks_path: layout.core_hooks_path.clone(),
        manager: layout.manager.kind,
        manager_detail: layout.manager.detail.clone(),
        integration_hint: layout.manager.integration_hint.clone(),
        bypass_git_hooks: options.bypass_git_hooks,
        hosted: options.hosted,
        hooks,
        manifest_path: if manifest_path(layout).is_file() {
            Some(manifest_path(layout).display().to_string())
        } else {
            None
        },
        event_log: log_path.display().to_string(),
        event_count,
    }
}

pub(super) fn symlink_present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

pub(super) fn incompatible(layout: &RepoLayout) -> GitHooksError {
    GitHooksError::IncompatibleManager {
        manager: layout.manager.kind.to_string(),
        detail: layout.manager.detail.clone(),
        hint: layout.manager.integration_hint.clone(),
    }
}
