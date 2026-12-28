//! Reversible installation of the managed hook chain (HDB-79):
//! install preserves any previous hook as a sidecar and
//! uninstall restores it, preserving foreign or changed files.

use std::fs;
use std::path::Path;

use crate::locks::sha256_hex;

use super::chain::{
    create_dir, file_bytes, incompatible, inspect_layout, load_manifest, make_executable,
    manifest_path, repo_layout, save_manifest, symlink_present, ManifestEntry,
};
use super::template::{contains_marker, managed_hook_script, previous_sidecar_name};
use super::{
    GitHooksError, HookInstallOutcome, HookManagerKind, HookState, HookUninstallOutcome,
    HooksOptions, MANAGED_HOOKS,
};

/// Installs the delegating hook chain idempotently.
///
/// A second installation changes nothing: already-installed hooks are
/// reported as such, no second previous-hook sidecar is created, and
/// Git therefore invokes the chain (and any previous hook) only once
/// per operation. Installation refuses in the hosted profile, while
/// `bypass_git_hooks` is on, and under a detected manager unless
/// `options.integrate` explicitly opts into integration.
pub fn install_hooks(
    start: &Path,
    options: &HooksOptions,
) -> Result<HookInstallOutcome, GitHooksError> {
    if options.hosted {
        return Err(GitHooksError::HostedProfile);
    }
    if options.bypass_git_hooks {
        return Err(GitHooksError::Bypassed);
    }
    let layout = repo_layout(start)?;
    if layout.manager.kind != HookManagerKind::None && !options.integrate {
        return Err(incompatible(&layout));
    }
    let integrated = layout.manager.kind != HookManagerKind::None;
    let mut manifest = load_manifest(&manifest_path(&layout));
    manifest.version = 1;

    enum Plan {
        Fresh { preserve_previous: bool },
    }
    let mut plans: Vec<(&str, Plan)> = Vec::new();
    for name in MANAGED_HOOKS {
        let target = layout.hooks_dir.join(name);
        let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
        let template = managed_hook_script(name).into_bytes();
        if symlink_present(&target) {
            let content = file_bytes(&target).ok_or_else(|| GitHooksError::Conflict {
                path: target.display().to_string(),
                message: "hook file exists but cannot be read".to_string(),
            })?;
            if content == template {
                continue;
            }
            if contains_marker(&content) {
                return Err(GitHooksError::ChangedSinceInstall {
                    hook: name.to_string(),
                    path: target.display().to_string(),
                });
            }
            if symlink_present(&sidecar) {
                return Err(GitHooksError::Conflict {
                    path: sidecar.display().to_string(),
                    message: format!(
                        "previous-hook sidecar already exists while {name} is not installed; refusing to overwrite either file"
                    ),
                });
            }
            plans.push((
                name,
                Plan::Fresh {
                    preserve_previous: true,
                },
            ));
        } else {
            if symlink_present(&sidecar) {
                return Err(GitHooksError::Conflict {
                    path: sidecar.display().to_string(),
                    message: format!(
                        "orphan previous-hook sidecar exists without {name}; refusing to guess which file is current"
                    ),
                });
            }
            plans.push((
                name,
                Plan::Fresh {
                    preserve_previous: false,
                },
            ));
        }
    }
    // Include already-installed hooks in the report by re-checking.
    let status_before = inspect_layout(&layout, options);
    let mut outcome = HookInstallOutcome {
        hooks_dir: layout.hooks_dir.display().to_string(),
        manager: layout.manager.kind,
        integrated,
        installed: Vec::new(),
        already_installed: status_before
            .hooks
            .iter()
            .filter(|hook| hook.state == HookState::Installed)
            .map(|hook| hook.name.clone())
            .collect(),
        previous_preserved: Vec::new(),
    };
    create_dir(&layout.hooks_dir)?;
    for hook in status_before
        .hooks
        .iter()
        .filter(|hook| hook.state == HookState::Installed)
    {
        let previous = if hook.previous_present {
            Some(previous_sidecar_name(&hook.name))
        } else {
            hook.previous_hook.clone()
        };
        manifest.hooks.insert(
            hook.name.clone(),
            ManifestEntry {
                hash: sha256_hex(&managed_hook_script(&hook.name).into_bytes()),
                previous_hash: previous.as_deref().and_then(|sidecar| {
                    file_bytes(&layout.hooks_dir.join(sidecar)).map(|bytes| sha256_hex(&bytes))
                }),
                previous,
            },
        );
    }
    for (name, plan) in plans {
        let Plan::Fresh { preserve_previous } = plan;
        let target = layout.hooks_dir.join(name);
        let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
        let mut previous_name = None;
        let mut previous_hash = None;
        if preserve_previous {
            let bytes = file_bytes(&target);
            previous_hash = bytes.as_deref().map(sha256_hex);
            fs::rename(&target, &sidecar).map_err(|error| {
                GitHooksError::Message(format!(
                    "cannot preserve previous hook {} as {}: {error}",
                    target.display(),
                    sidecar.display()
                ))
            })?;
            previous_name = Some(previous_sidecar_name(name));
            outcome.previous_preserved.push(name.to_string());
        }
        let script = managed_hook_script(name);
        fs::write(&target, &script).map_err(|error| {
            GitHooksError::Message(format!("cannot write hook {}: {error}", target.display()))
        })?;
        make_executable(&target)?;
        manifest.hooks.insert(
            name.to_string(),
            ManifestEntry {
                hash: sha256_hex(script.as_bytes()),
                previous: previous_name,
                previous_hash,
            },
        );
        outcome.installed.push(name.to_string());
    }
    save_manifest(&manifest_path(&layout), &manifest)?;
    // Second installations must observe one chain: fold freshly
    // installed hooks out of already_installed duplicates.
    outcome
        .already_installed
        .retain(|name| !outcome.installed.contains(name));
    Ok(outcome)
}

/// Removes the managed chain, preserving everything foreign.
///
/// A hook whose content changed since installation is left byte-for-
/// byte untouched (sidecar included) and reported in `changed`; a
/// foreign hook that was never managed is reported in
/// `preserved_foreign`. Unchanged managed hooks are removed and
/// their previous hook, when one was preserved, is restored into
/// place. The local event log is retained as history.
pub fn uninstall_hooks(
    start: &Path,
    options: &HooksOptions,
) -> Result<HookUninstallOutcome, GitHooksError> {
    if options.hosted {
        return Err(GitHooksError::HostedProfile);
    }
    let layout = repo_layout(start)?;
    let mut manifest = load_manifest(&manifest_path(&layout));
    let mut outcome = HookUninstallOutcome {
        removed: Vec::new(),
        restored_previous: Vec::new(),
        preserved_foreign: Vec::new(),
        changed: Vec::new(),
        missing_previous: Vec::new(),
    };
    for name in MANAGED_HOOKS {
        let target = layout.hooks_dir.join(name);
        let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
        let entry = manifest.hooks.get(name).cloned();
        if !symlink_present(&target) {
            if entry.is_some() {
                let recorded_previous = entry.as_ref().and_then(|value| value.previous.clone());
                if recorded_previous.is_some() {
                    if symlink_present(&sidecar) {
                        fs::rename(&sidecar, &target).map_err(|error| {
                            GitHooksError::Message(format!(
                                "cannot restore previous hook {}: {error}",
                                target.display()
                            ))
                        })?;
                        outcome.restored_previous.push(name.to_string());
                    } else {
                        outcome.missing_previous.push(name.to_string());
                    }
                }
                manifest.hooks.remove(name);
                outcome.removed.push(name.to_string());
            }
            continue;
        }
        let content = file_bytes(&target).unwrap_or_default();
        let template = managed_hook_script(name).into_bytes();
        let managed = content == template;
        let looks_managed = managed || contains_marker(&content);
        if entry.is_some() && !managed {
            outcome.changed.push(name.to_string());
            continue;
        }
        if !looks_managed {
            outcome.preserved_foreign.push(name.to_string());
            continue;
        }
        if !managed {
            outcome.changed.push(name.to_string());
            continue;
        }
        fs::remove_file(&target).map_err(|error| {
            GitHooksError::Message(format!(
                "cannot remove managed hook {}: {error}",
                target.display()
            ))
        })?;
        let recorded_previous = entry
            .as_ref()
            .and_then(|value| value.previous.clone())
            .or_else(|| {
                if symlink_present(&sidecar) {
                    Some(previous_sidecar_name(name))
                } else {
                    None
                }
            });
        if recorded_previous.is_some() {
            if symlink_present(&sidecar) {
                fs::rename(&sidecar, &target).map_err(|error| {
                    GitHooksError::Message(format!(
                        "cannot restore previous hook {}: {error}",
                        target.display()
                    ))
                })?;
                outcome.restored_previous.push(name.to_string());
            } else {
                outcome.missing_previous.push(name.to_string());
            }
        }
        manifest.hooks.remove(name);
        outcome.removed.push(name.to_string());
    }
    let path = manifest_path(&layout);
    if manifest.hooks.is_empty() {
        let _ = fs::remove_file(&path);
    } else {
        save_manifest(&path, &manifest)?;
    }
    Ok(outcome)
}
