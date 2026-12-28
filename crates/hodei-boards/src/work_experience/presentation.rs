//! Plain-text presentation of work-experience views (HDB-174):
//! renderers only; every rule they display was decided by the
//! calculation modules and the pure core.

use hodei_boards_core::ParallelWorkView;

use super::MyWorkReport;

/// Plain-text form of a My Work report.
#[must_use]
pub fn render_my_work_plain(report: &MyWorkReport) -> String {
    let mut out = format!(
        "My Work for {} (scope {}/{}/{}) claims: {}\n",
        report.principal,
        report.scope.account,
        report.scope.project_id.as_deref().unwrap_or("-"),
        report.scope.source_id,
        report.claims_status
    );
    if report.items.is_empty() {
        out.push_str("No work matches for this principal in this scope.\n");
        return out;
    }
    for entry in &report.items {
        let item = &entry.item;
        let mut roles = String::new();
        if item.is_assignee {
            roles.push_str("assignee ");
        }
        if item.claim_role.held_by_principal() {
            roles.push_str("claim-holder ");
        }
        out.push_str(&format!(
            "- {} [{}] {} claim:{}",
            item.task_id,
            roles.trim(),
            item.title,
            item.claim_role.state
        ));
        if let Some(holder) = &item.claim_role.holder_subject {
            out.push_str(&format!(" ({holder})"));
        }
        if let Some(agent) = &item.agent_execution {
            out.push_str(&format!(" agent-execution:{}", agent.reference));
        }
        out.push_str(&format!("\n  link: {}\n", entry.deep_link));
    }
    out
}
/// Plain-text form of the parallel view: one block per project
/// with its repository, Git and Boards states side by side, then
/// the principal's tasks with session and worktree labels. This
/// renderer is the CLI twin of the browser lanes.
#[must_use]
pub fn render_parallel_plain(view: &ParallelWorkView) -> String {
    let mut out = format!(
        "My Work in parallel for {} ({} project(s))\n",
        view.principal,
        view.lanes.len()
    );
    for lane in &view.lanes {
        out.push_str(&format!(
            "\nProject: {} [{}{}]\n",
            lane.display_name,
            lane.accessible_label,
            if lane.is_homonym {
                "; homonym name"
            } else {
                ""
            }
        ));
        if let Some(repository) = &lane.repository {
            out.push_str(&format!("  repository: {repository}\n"));
        }
        out.push_str(&format!(
            "  git: {}{}\n",
            lane.git.state,
            lane.git
                .detail
                .as_ref()
                .map(|detail| format!(" ({detail})"))
                .unwrap_or_default()
        ));
        for git_ref in &lane.git.refs {
            out.push_str(&format!(
                "    ref {}: {}{}\n",
                git_ref.remote_ref,
                git_ref.state,
                git_ref
                    .expected_commit
                    .as_ref()
                    .map(|commit| format!(" @{commit}"))
                    .unwrap_or_default()
            ));
        }
        out.push_str(&format!(
            "  boards: {}{}\n",
            lane.boards.state,
            lane.boards
                .detail
                .as_ref()
                .map(|detail| format!(" ({detail})"))
                .unwrap_or_default()
        ));
        if lane.tasks.is_empty() {
            out.push_str("  No work matches for this principal in this project.\n");
            continue;
        }
        for entry in &lane.tasks {
            let item = &entry.item;
            let mut roles = String::new();
            if item.is_assignee {
                roles.push_str("assignee ");
            }
            if item.claim_role.held_by_principal() {
                roles.push_str("claim-holder ");
            }
            out.push_str(&format!(
                "  - {} [{}] {} claim:{}",
                item.task_id,
                roles.trim(),
                item.title,
                item.claim_role.state
            ));
            if let Some(holder) = &item.claim_role.holder_subject {
                out.push_str(&format!(" ({holder})"));
            }
            if let Some(agent) = &item.agent_execution {
                out.push_str(&format!(" agent-execution:{}", agent.reference));
            }
            out.push_str(&format!("\n    key: {}\n", entry.stable_key));
            out.push_str(&format!("    label: {}\n", entry.accessible_label));
            if let Some(session) = &entry.session {
                out.push_str(&format!("    session: {session}\n"));
            }
            if let Some(worktree) = &entry.worktree {
                out.push_str(&format!("    worktree: {worktree}\n"));
            }
            out.push_str(&format!("    link: {}\n", entry.deep_link));
        }
    }
    out
}
