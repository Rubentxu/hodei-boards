//! Read-only diagnosis of the local hook chain (HDB-79): status
//! inspection and doctor findings without modifying anything.

use std::path::Path;

use super::chain::{inspect_layout, repo_layout};
use super::{
    GitHooksError, HookDoctorReport, HookFinding, HookManagerKind, HookState, HooksOptions,
    HooksStatus,
};

/// Inspects the local hook chain without executing or writing hooks.
pub fn inspect_hooks(start: &Path, options: &HooksOptions) -> Result<HooksStatus, GitHooksError> {
    let layout = repo_layout(start)?;
    Ok(inspect_layout(&layout, options))
}
/// Diagnoses the local hook chain without modifying it.
pub fn diagnose_hooks(
    start: &Path,
    options: &HooksOptions,
) -> Result<HookDoctorReport, GitHooksError> {
    let layout = repo_layout(start)?;
    let status = inspect_layout(&layout, options);
    let mut findings = Vec::new();
    let any_installed = status
        .hooks
        .iter()
        .any(|hook| hook.state == HookState::Installed);
    if status.manager != HookManagerKind::None && !any_installed {
        findings.push(HookFinding {
            code: "incompatible-manager".to_string(),
            hook: None,
            message: format!(
                "{} detected ({}). {}",
                status.manager, status.manager_detail, status.integration_hint
            ),
        });
    }
    if status.bypass_git_hooks && any_installed {
        findings.push(HookFinding {
            code: "bypass-mismatch".to_string(),
            hook: None,
            message: "bypass_git_hooks is enabled but managed hooks are installed; run `hodei-boards hooks uninstall` or turn the bypass policy off".to_string(),
        });
    }
    if status.hosted && any_installed {
        findings.push(HookFinding {
            code: "hosted-hooks-present".to_string(),
            hook: None,
            message: "managed hooks are present in a hosted profile; a hosted checkout must never execute tenant hook content".to_string(),
        });
    }
    for hook in &status.hooks {
        if hook.changed_since_install {
            findings.push(HookFinding {
                code: "changed-since-install".to_string(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "hook {} at {} changed since installation and is preserved untouched; review it before reinstalling or uninstalling",
                    hook.name, hook.path
                ),
            });
        }
        if hook.previous_missing {
            findings.push(HookFinding {
                code: "missing-previous".to_string(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "previous hook for {} ({}) is missing; uninstall cannot restore it",
                    hook.name,
                    hook.previous_hook.as_deref().unwrap_or_default()
                ),
            });
        }
        if hook.state == HookState::Installed && !hook.executable {
            findings.push(HookFinding {
                code: "not-executable".to_string(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "managed hook {} at {} is not executable; Git will skip it",
                    hook.name, hook.path
                ),
            });
        }
    }
    // HDB-80: surface registry state that needs reconciliation
    // without running it here; doctor stays read-only.
    match crate::git_events::load_git_registry(&layout.common_dir) {
        Ok(links) => {
            let pending: Vec<&crate::git_events::GitLink> =
                links.iter().filter(|link| link.pending).collect();
            if !pending.is_empty() {
                findings.push(HookFinding {
                    code: "git-events-pending".to_string(),
                    hook: None,
                    message: format!(
                        "{} Git link(s) carry recoverable diagnostics (checkout drift or an unresolved merge); run `hodei-boards hooks reconcile` to revalidate them",
                        pending.len()
                    ),
                });
            }
        }
        Err(error) => findings.push(HookFinding {
            code: "git-events-corrupt".to_string(),
            hook: None,
            message: format!(
                "Git registry cannot be loaded ({error}); fix or remove it and run `hodei-boards hooks reconcile`"
            ),
        }),
    }
    Ok(HookDoctorReport { status, findings })
}
