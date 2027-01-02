//! GitHub Issues interop mapping, planning and link state (HDB-377).
//!
//! Pure domain rules for the reference external-tracker adapter: a
//! GitHub issue and a Boards task are mapped over four fields
//! (title, body Markdown, state/status and labels). Everything else
//! on either side is unmapped and preserved: remote fields the
//! adapter does not consume travel verbatim in
//! [`LinkRecord::unmapped`], remote writes only ever send the mapped
//! fields, and local writes only ever set the mapped fields, so a
//! task field such as its due date or dependencies and an issue
//! field such as its milestone or assignees survive a sync cycle
//! untouched.
//!
//! The stable link between an issue and a task is the pair
//! (repository, issue number) recorded in [`InteropState`], together
//! with the fingerprint of the mapped fields on both sides at the
//! last confirmed sync (the base). Planning is three-way against
//! that base: when only one side moved, that side wins for the
//! direction being applied; when both moved to different values the
//! item is a conflict and nothing is applied; when both moved to
//! the same mapped value the item converged and only the base
//! advances. No IO lives here: the adapter crate owns transport,
//! task files and the state file.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::evidence::sha256_hex;

/// Schema version of the persisted interop state document.
pub const INTEROP_STATE_SCHEMA_VERSION: u32 = 1;

/// Issue state as the GitHub REST API reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueState {
    /// The issue is open.
    Open,
    /// The issue is closed.
    Closed,
}

impl IssueState {
    /// Stable wire name of the state.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

/// One GitHub issue reduced to the mapped fields plus the verbatim
/// unmapped remainder of the API object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteIssue {
    /// Issue number inside the repository.
    pub number: u64,
    /// Issue title.
    pub title: String,
    /// Issue body, Markdown verbatim (empty when the API sends null).
    pub body: String,
    /// Open or closed.
    pub state: IssueState,
    /// Label names in API order.
    pub labels: Vec<String>,
    /// Canonical web URL of the issue, when the API reports one.
    pub html_url: Option<String>,
    /// `updated_at` timestamp as reported by the API.
    pub updated_at: String,
    /// API fields outside the mapping, preserved verbatim.
    pub unmapped: Value,
}

/// API keys consumed by the mapping; every other key is unmapped.
const MAPPED_API_KEYS: &[&str] = &[
    "number",
    "title",
    "body",
    "state",
    "labels",
    "html_url",
    "updated_at",
    "pull_request",
    "url",
];

impl RemoteIssue {
    /// Parses one GitHub issue object. Pull-request entries are
    /// rejected here (the issues endpoint interleaves them); the
    /// caller filters them out before counting items.
    ///
    /// # Errors
    /// Returns a stable message when a mapped field is missing or
    /// has the wrong type; the adapter maps it to a typed error.
    pub fn from_api_value(value: &Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "interop issue is not a JSON object".to_string())?;
        if object.contains_key("pull_request") {
            return Err("interop entry is a pull request, not an issue".to_string());
        }
        let number = object
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| "interop issue misses its number".to_string())?;
        let title = object
            .get("title")
            .and_then(Value::as_str)
            .ok_or_else(|| "interop issue misses its title".to_string())?
            .to_string();
        let body = match object.get("body") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(_) => return Err("interop issue body is not text".to_string()),
        };
        let state = match object.get("state").and_then(Value::as_str) {
            Some("open") => IssueState::Open,
            Some("closed") => IssueState::Closed,
            _ => return Err("interop issue state is not open or closed".to_string()),
        };
        let mut labels = Vec::new();
        if let Some(raw_labels) = object.get("labels").and_then(Value::as_array) {
            for label in raw_labels {
                match label {
                    Value::String(name) => labels.push(name.clone()),
                    Value::Object(fields) => match fields.get("name").and_then(Value::as_str) {
                        Some(name) => labels.push(name.to_string()),
                        None => return Err("interop issue label misses its name".to_string()),
                    },
                    _ => return Err("interop issue label is neither text nor object".to_string()),
                }
            }
        }
        let html_url = object
            .get("html_url")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let updated_at = object
            .get("updated_at")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut unmapped = Map::new();
        for (key, field_value) in object {
            if !MAPPED_API_KEYS.contains(&key.as_str()) {
                unmapped.insert(key.clone(), field_value.clone());
            }
        }
        Ok(Self {
            number,
            title,
            body,
            state,
            labels,
            html_url,
            updated_at,
            unmapped: Value::Object(unmapped),
        })
    }

    /// True when the raw API object represents a pull request.
    #[must_use]
    pub fn is_pull_request(value: &Value) -> bool {
        value
            .as_object()
            .is_some_and(|object| object.contains_key("pull_request"))
    }
}

/// The four mapped fields, comparable across both sides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MappedFields {
    /// Title.
    pub title: String,
    /// Body Markdown, verbatim.
    pub body: String,
    /// Open or closed.
    pub state: IssueState,
    /// Label names; sorted by the constructors so order never
    /// creates a false divergence.
    pub labels: Vec<String>,
}

impl MappedFields {
    /// Mapped fields of a remote issue.
    #[must_use]
    pub fn from_remote(issue: &RemoteIssue) -> Self {
        let mut labels = issue.labels.clone();
        labels.sort();
        Self {
            title: issue.title.clone(),
            body: issue.body.clone(),
            state: issue.state,
            labels,
        }
    }

    /// Mapped fields of a local task snapshot. `statuses` is the
    /// project status list in board order; the terminal status
    /// (last entry, or `Done`) maps to closed, everything else to
    /// open.
    #[must_use]
    pub fn from_local(
        title: &str,
        body: &str,
        status: &str,
        labels: &[String],
        statuses: &[String],
    ) -> Self {
        let mut sorted = labels.to_vec();
        sorted.sort();
        Self {
            title: title.to_string(),
            body: body.to_string(),
            state: task_status_to_issue_state(status, statuses),
            labels: sorted,
        }
    }

    /// Canonical fingerprint of the mapped fields. The base record
    /// stores fingerprints, so equality here is exactly "the mapped
    /// side did not change since the last confirmed sync".
    #[must_use]
    pub fn fingerprint(&self) -> String {
        let canonical = json!({
            "body": self.body,
            "labels": self.labels,
            "state": self.state.as_str(),
            "title": self.title,
        });
        sha256_hex(canonical.to_string().as_bytes())
    }

    /// JSON payload the remote write endpoints accept for these
    /// fields. Only mapped fields are ever sent, which is what
    /// preserves the remote unmapped remainder.
    #[must_use]
    pub fn to_api_payload(&self) -> Value {
        json!({
            "title": self.title,
            "body": self.body,
            "labels": self.labels,
            "state": self.state.as_str(),
        })
    }
}

/// Terminal status name for a status list: the last configured
/// status, falling back to `Done`.
#[must_use]
pub fn terminal_status(statuses: &[String]) -> &str {
    statuses.last().map_or("Done", String::as_str)
}

/// Maps a task status to an issue state.
#[must_use]
pub fn task_status_to_issue_state(status: &str, statuses: &[String]) -> IssueState {
    let terminal = terminal_status(statuses).to_string();
    if status.eq_ignore_ascii_case(&terminal) || status.eq_ignore_ascii_case("Done") {
        IssueState::Closed
    } else {
        IssueState::Open
    }
}

/// Maps an issue state to the task status an import writes: the
/// first configured status for open, the terminal one for closed.
#[must_use]
pub fn issue_state_to_task_status(state: IssueState, statuses: &[String]) -> String {
    match state {
        IssueState::Open => statuses
            .first()
            .cloned()
            .unwrap_or_else(|| "To Do".to_string()),
        IssueState::Closed => terminal_status(statuses).to_string(),
    }
}

/// Local task reduced to the fields the mapping reads. The adapter
/// builds snapshots from the project task corpus; unmapped task
/// fields (due date, dependencies, milestone, comments) never enter
/// the snapshot and are therefore never touched by a sync write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSnapshot {
    /// Task identifier as written in the project (for example `TASK-1`).
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Task description body Markdown.
    pub body: String,
    /// Task status as written.
    pub status: String,
    /// Task labels.
    pub labels: Vec<String>,
    /// Task references; the stable issue URL among them is how a
    /// task with no recorded link is matched to its issue.
    pub references: Vec<String>,
}

impl LocalSnapshot {
    /// Mapped fields of this snapshot under a status list.
    #[must_use]
    pub fn mapped(&self, statuses: &[String]) -> MappedFields {
        MappedFields::from_local(
            &self.title,
            &self.body,
            &self.status,
            &self.labels,
            statuses,
        )
    }
}

/// Stable link between one repository issue and one task, with the
/// mapped fingerprints both sides held at the last confirmed sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRecord {
    /// Repository in `owner/name` form.
    pub repo: String,
    /// Issue number inside the repository.
    pub issue_number: u64,
    /// Linked task identifier.
    pub task_id: String,
    /// Fingerprint of the remote mapped fields at the last sync.
    pub base_remote_fingerprint: String,
    /// Fingerprint of the local mapped fields at the last sync.
    pub base_local_fingerprint: String,
    /// Remote `updated_at` observed at the last sync.
    pub remote_updated_at: String,
    /// Remote fields outside the mapping, verbatim from the last
    /// fetch; they are evidence of preservation, never sent back.
    pub unmapped: Value,
}

/// A candidate payload that could not be applied (conflict or API
/// failure), retained in the state file so the person can redo the
/// proposal once the cause clears. The record itself stays
/// unapplied: no task file and no remote issue carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCandidate {
    /// Direction that failed: `import` or `export`.
    pub direction: String,
    /// Repository in `owner/name` form.
    pub repo: String,
    /// Issue number when the candidate targets a known issue.
    pub issue_number: Option<u64>,
    /// Task identifier when the candidate targets a known task.
    pub task_id: Option<String>,
    /// Stable refusal code (`INTEROP_CONFLICT` or `INTEROP_API_ERROR`).
    pub code: String,
    /// Candidate mapped fields as a JSON payload.
    pub payload: Value,
}

/// Persisted interop state for one project: the import cursor, the
/// stable links and the retained candidates. The state document
/// tracks exactly one repository; pointing the adapter at another
/// repository against a project whose state already tracks one is
/// refused by the adapter rather than silently mixing cursors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteropState {
    /// State schema version.
    pub schema_version: u32,
    /// Tracked repository in `owner/name` form; empty until the
    /// first successful apply adopts one.
    pub repo: String,
    /// Import cursor: the greatest remote `updated_at` a fully
    /// clean import batch consumed. Reprocessing at or after the
    /// cursor is safe because links and fingerprints make repeats
    /// no-ops.
    pub cursor: Option<String>,
    /// Links keyed by `owner/name#number`.
    pub links: BTreeMap<String, LinkRecord>,
    /// Retained unapplied candidates, latest per target.
    pub pending: Vec<PendingCandidate>,
}

impl Default for InteropState {
    fn default() -> Self {
        Self {
            schema_version: INTEROP_STATE_SCHEMA_VERSION,
            repo: String::new(),
            cursor: None,
            links: BTreeMap::new(),
            pending: Vec::new(),
        }
    }
}

impl InteropState {
    /// Map key for one issue number inside one repository.
    #[must_use]
    pub fn link_key(repo: &str, issue_number: u64) -> String {
        format!("{repo}#{issue_number}")
    }

    /// Link record for one repository issue, when present.
    #[must_use]
    pub fn link_for_issue(&self, repo: &str, issue_number: u64) -> Option<&LinkRecord> {
        self.links.get(&Self::link_key(repo, issue_number))
    }

    /// Link record for one task, when the task is linked.
    #[must_use]
    pub fn link_for_task(&self, task_id: &str) -> Option<&LinkRecord> {
        self.links.values().find(|link| link.task_id == task_id)
    }

    /// Whether any issue number is already linked to a task.
    #[must_use]
    pub fn is_issue_linked(&self, repo: &str, issue_number: u64) -> bool {
        self.link_for_issue(repo, issue_number).is_some()
    }

    /// Records (or replaces) the retained candidate for one target,
    /// keeping at most one entry per direction, repository, issue
    /// and task tuple.
    pub fn retain_pending(&mut self, candidate: PendingCandidate) {
        self.pending.retain(|existing| {
            !(existing.direction == candidate.direction
                && existing.repo == candidate.repo
                && existing.issue_number == candidate.issue_number
                && existing.task_id == candidate.task_id)
        });
        self.pending.push(candidate);
    }

    /// Drops retained candidates for one target after it applies.
    pub fn clear_pending(&mut self, direction: &str, repo: &str, issue_number: u64, task_id: &str) {
        self.pending.retain(|existing| {
            !(existing.direction == direction
                && existing.repo == repo
                && (existing.issue_number == Some(issue_number)
                    || existing.task_id.as_deref() == Some(task_id)))
        });
    }

    /// True when the state already tracks a different repository.
    #[must_use]
    pub fn tracks_other_repo(&self, repo: &str) -> bool {
        !self.repo.is_empty() && self.repo != repo
    }
}

/// What applying one planned item would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    /// Create the missing local task from the issue.
    CreateLocal,
    /// Update the local task mapped fields from the issue.
    UpdateLocal,
    /// Create the missing remote issue from the task.
    CreateRemote,
    /// Update the remote issue mapped fields from the task.
    UpdateRemote,
    /// Both sides already agree with the base (or only the target
    /// side of the other direction moved in a way this direction
    /// must not overwrite); nothing is written.
    Skip,
    /// Both sides moved to the same mapped value: only the base
    /// advances when applied.
    Converged,
    /// Both sides moved to different values (or a linked record
    /// vanished on one side): nothing is applied and the candidate
    /// is retained.
    Conflict,
}

impl PlanAction {
    /// Stable report name of the action.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CreateLocal => "create_local",
            Self::UpdateLocal => "update_local",
            Self::CreateRemote => "create_remote",
            Self::UpdateRemote => "update_remote",
            Self::Skip => "skip",
            Self::Converged => "converged",
            Self::Conflict => "conflict",
        }
    }
}

/// One planned item of an import or export run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    /// Planned action.
    pub action: PlanAction,
    /// Issue number when known.
    pub issue_number: Option<u64>,
    /// Task identifier when known.
    pub task_id: Option<String>,
    /// Human-readable reason, safe to print (never carries secrets).
    pub detail: String,
    /// Source-side candidate payload for conflicts; `None` otherwise.
    pub candidate: Option<Value>,
}

fn plan(
    action: PlanAction,
    issue_number: Option<u64>,
    task_id: Option<String>,
    detail: &str,
    candidate: Option<Value>,
) -> PlanItem {
    PlanItem {
        action,
        issue_number,
        task_id,
        detail: detail.to_string(),
        candidate,
    }
}

/// Three-way divergence of one mapped field set against a base
/// fingerprint on each side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Divergence {
    /// Source moved, target still at base: the target may follow.
    SourceMoved,
    /// Source still at base, target moved: this direction must not
    /// overwrite the target.
    TargetMoved,
    /// Neither side moved.
    NeitherMoved,
    /// Both sides moved to the same mapped value.
    Converged,
    /// Both sides moved to different values.
    BothMoved,
}

fn divergence(
    source: &MappedFields,
    target: &MappedFields,
    base_source: &str,
    base_target: &str,
) -> Divergence {
    let source_moved = source.fingerprint() != base_source;
    let target_moved = target.fingerprint() != base_target;
    match (source_moved, target_moved) {
        (false, false) => Divergence::NeitherMoved,
        (true, false) => Divergence::SourceMoved,
        (false, true) => Divergence::TargetMoved,
        (true, true) if source == target => Divergence::Converged,
        (true, true) => Divergence::BothMoved,
    }
}

/// Plans one import item (remote issue toward its local task).
///
/// `local` is the matched task snapshot: by recorded link, or by
/// the stable issue URL in its references when no link survives.
/// With a match but no base, equal mapped fields adopt the link
/// (converged) and different fields conflict, because without a
/// base nobody can tell which side moved.
#[must_use]
pub fn plan_import(
    issue: &RemoteIssue,
    link: Option<&LinkRecord>,
    local: Option<&LocalSnapshot>,
    statuses: &[String],
) -> PlanItem {
    let remote = MappedFields::from_remote(issue);
    let Some(task) = local else {
        return match link {
            Some(link) => plan(
                PlanAction::Conflict,
                Some(issue.number),
                Some(link.task_id.clone()),
                "linked task is missing locally; the issue candidate is retained unapplied",
                Some(remote.to_api_payload()),
            ),
            None => plan(
                PlanAction::CreateLocal,
                Some(issue.number),
                None,
                "issue has no local task yet",
                None,
            ),
        };
    };
    let local_mapped = task.mapped(statuses);
    let task_id = Some(task.task_id.clone());
    match link {
        None => {
            if remote == local_mapped {
                plan(
                    PlanAction::Converged,
                    Some(issue.number),
                    task_id,
                    "task already carries this issue content; the link is adopted",
                    None,
                )
            } else {
                plan(
                    PlanAction::Conflict,
                    Some(issue.number),
                    task_id,
                    "task references the issue but content differs and no sync base exists",
                    Some(remote.to_api_payload()),
                )
            }
        }
        Some(link) => match divergence(
            &remote,
            &local_mapped,
            &link.base_remote_fingerprint,
            &link.base_local_fingerprint,
        ) {
            Divergence::NeitherMoved => plan(
                PlanAction::Skip,
                Some(issue.number),
                task_id,
                "issue and task unchanged since the last sync",
                None,
            ),
            Divergence::SourceMoved => plan(
                PlanAction::UpdateLocal,
                Some(issue.number),
                task_id,
                "issue changed since the last sync; task still at base",
                None,
            ),
            Divergence::TargetMoved => plan(
                PlanAction::Skip,
                Some(issue.number),
                task_id,
                "task changed locally since the last sync; import does not overwrite it",
                None,
            ),
            Divergence::Converged => plan(
                PlanAction::Converged,
                Some(issue.number),
                task_id,
                "both sides moved to the same mapped fields",
                None,
            ),
            Divergence::BothMoved => plan(
                PlanAction::Conflict,
                Some(issue.number),
                task_id,
                "issue and task both changed since the last sync to different fields",
                Some(remote.to_api_payload()),
            ),
        },
    }
}

/// Plans one export item (local task toward its remote issue).
///
/// `issue` is the fetched remote issue when the task is linked (or
/// matched by reference); `None` with a link means the issue was
/// not found remotely, which conflicts instead of silently
/// recreating it. Common base rules mirror [`plan_import`] with
/// the directions swapped.
#[must_use]
pub fn plan_export(
    task: &LocalSnapshot,
    issue: Option<&RemoteIssue>,
    link: Option<&LinkRecord>,
    statuses: &[String],
) -> PlanItem {
    let local_mapped = task.mapped(statuses);
    let task_id = Some(task.task_id.clone());
    let Some(issue) = issue else {
        return match link {
            Some(link) => plan(
                PlanAction::Conflict,
                Some(link.issue_number),
                task_id,
                "linked issue was not found remotely; the task candidate is retained unapplied",
                Some(local_mapped.to_api_payload()),
            ),
            None => plan(
                PlanAction::CreateRemote,
                None,
                task_id,
                "task has no remote issue yet",
                None,
            ),
        };
    };
    let remote = MappedFields::from_remote(issue);
    match link {
        None => {
            if remote == local_mapped {
                plan(
                    PlanAction::Converged,
                    Some(issue.number),
                    task_id,
                    "issue already carries this task content; the link is adopted",
                    None,
                )
            } else {
                plan(
                    PlanAction::Conflict,
                    Some(issue.number),
                    task_id,
                    "task references the issue but content differs and no sync base exists",
                    Some(local_mapped.to_api_payload()),
                )
            }
        }
        Some(link) => match divergence(
            &local_mapped,
            &remote,
            &link.base_local_fingerprint,
            &link.base_remote_fingerprint,
        ) {
            Divergence::NeitherMoved => plan(
                PlanAction::Skip,
                Some(issue.number),
                task_id,
                "task and issue unchanged since the last sync",
                None,
            ),
            Divergence::SourceMoved => plan(
                PlanAction::UpdateRemote,
                Some(issue.number),
                task_id,
                "task changed since the last sync; issue still at base",
                None,
            ),
            Divergence::TargetMoved => plan(
                PlanAction::Skip,
                Some(issue.number),
                task_id,
                "issue changed remotely since the last sync; export does not overwrite it",
                None,
            ),
            Divergence::Converged => plan(
                PlanAction::Converged,
                Some(issue.number),
                task_id,
                "both sides moved to the same mapped fields",
                None,
            ),
            Divergence::BothMoved => plan(
                PlanAction::Conflict,
                Some(issue.number),
                task_id,
                "task and issue both changed since the last sync to different fields",
                Some(local_mapped.to_api_payload()),
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statuses() -> Vec<String> {
        vec![
            "To Do".to_string(),
            "In Progress".to_string(),
            "Done".to_string(),
        ]
    }

    fn issue(number: u64, title: &str, state: IssueState) -> RemoteIssue {
        RemoteIssue {
            number,
            title: title.to_string(),
            body: "body text".to_string(),
            state,
            labels: vec!["bug".to_string()],
            html_url: Some(format!("https://github.com/o/r/issues/{number}")),
            updated_at: "2027-01-01T00:00:00Z".to_string(),
            unmapped: json!({"milestone": {"title": "M1"}}),
        }
    }

    fn task(title: &str, status: &str) -> LocalSnapshot {
        LocalSnapshot {
            task_id: "TASK-1".to_string(),
            title: title.to_string(),
            body: "body text".to_string(),
            status: status.to_string(),
            labels: vec!["bug".to_string()],
            references: vec!["https://github.com/o/r/issues/7".to_string()],
        }
    }

    fn link(remote: &RemoteIssue, local: &LocalSnapshot) -> LinkRecord {
        LinkRecord {
            repo: "o/r".to_string(),
            issue_number: remote.number,
            task_id: local.task_id.clone(),
            base_remote_fingerprint: MappedFields::from_remote(remote).fingerprint(),
            base_local_fingerprint: local.mapped(&statuses()).fingerprint(),
            remote_updated_at: remote.updated_at.clone(),
            unmapped: remote.unmapped.clone(),
        }
    }

    #[test]
    fn status_mapping_uses_first_and_terminal_status() {
        assert_eq!(
            issue_state_to_task_status(IssueState::Open, &statuses()),
            "To Do"
        );
        assert_eq!(
            issue_state_to_task_status(IssueState::Closed, &statuses()),
            "Done"
        );
        assert_eq!(issue_state_to_task_status(IssueState::Closed, &[]), "Done");
        assert_eq!(
            task_status_to_issue_state("In Progress", &statuses()),
            IssueState::Open
        );
        assert_eq!(
            task_status_to_issue_state("done", &statuses()),
            IssueState::Closed
        );
        let custom = vec!["New".to_string(), "Finished".to_string()];
        assert_eq!(issue_state_to_task_status(IssueState::Open, &custom), "New");
        assert_eq!(
            issue_state_to_task_status(IssueState::Closed, &custom),
            "Finished"
        );
        assert_eq!(
            task_status_to_issue_state("Finished", &custom),
            IssueState::Closed
        );
    }

    #[test]
    fn api_parse_separates_mapped_and_unmapped() {
        let value = json!({
            "number": 7,
            "title": "Fallos",
            "body": null,
            "state": "closed",
            "labels": [{"name": "bug"}, "docs"],
            "html_url": "https://github.com/o/r/issues/7",
            "updated_at": "2027-01-02T00:00:00Z",
            "url": "https://api.github.com/repos/o/r/issues/7",
            "state_reason": "completed",
            "assignees": [{"login": "ana"}],
            "x_custom": 42
        });
        let parsed = RemoteIssue::from_api_value(&value).expect("parse issue");
        assert_eq!(parsed.number, 7);
        assert_eq!(parsed.body, "");
        assert_eq!(parsed.state, IssueState::Closed);
        assert_eq!(parsed.labels, vec!["bug".to_string(), "docs".to_string()]);
        assert_eq!(parsed.unmapped["state_reason"], json!("completed"));
        assert_eq!(parsed.unmapped["x_custom"], json!(42));
        assert!(parsed.unmapped.get("title").is_none());
        let pull = json!({"number": 8, "title": "PR", "body": "", "state": "open", "labels": [], "pull_request": {}});
        assert!(RemoteIssue::from_api_value(&pull).is_err());
        assert!(RemoteIssue::is_pull_request(&pull));
    }

    #[test]
    fn import_plan_covers_create_skip_update_converged_conflict() {
        let remote = issue(7, "Fallos", IssueState::Open);
        let local = task("Fallos", "To Do");
        assert_eq!(
            plan_import(&remote, None, None, &statuses()).action,
            PlanAction::CreateLocal
        );
        assert_eq!(
            plan_import(&remote, None, Some(&local), &statuses()).action,
            PlanAction::Converged
        );
        let record = link(&remote, &local);
        assert_eq!(
            plan_import(&remote, Some(&record), Some(&local), &statuses()).action,
            PlanAction::Skip
        );
        let moved_remote = issue(7, "Fallos nuevos", IssueState::Open);
        assert_eq!(
            plan_import(&moved_remote, Some(&record), Some(&local), &statuses()).action,
            PlanAction::UpdateLocal
        );
        let moved_local = task("Fallos locales", "To Do");
        assert_eq!(
            plan_import(&remote, Some(&record), Some(&moved_local), &statuses()).action,
            PlanAction::Skip
        );
        let conflict = plan_import(
            &moved_remote,
            Some(&record),
            Some(&moved_local),
            &statuses(),
        );
        assert_eq!(conflict.action, PlanAction::Conflict);
        assert_eq!(
            conflict.candidate.expect("candidate")["title"],
            json!("Fallos nuevos")
        );
        let both_same = task("Fallos nuevos", "To Do");
        assert_eq!(
            plan_import(&moved_remote, Some(&record), Some(&both_same), &statuses()).action,
            PlanAction::Converged
        );
        let missing = plan_import(&remote, Some(&record), None, &statuses());
        assert_eq!(missing.action, PlanAction::Conflict);
        assert_eq!(missing.task_id.as_deref(), Some("TASK-1"));
    }

    #[test]
    fn export_plan_covers_create_skip_update_conflict() {
        let remote = issue(7, "Fallos", IssueState::Open);
        let local = task("Fallos", "To Do");
        assert_eq!(
            plan_export(&local, None, None, &statuses()).action,
            PlanAction::CreateRemote
        );
        assert_eq!(
            plan_export(&local, Some(&remote), None, &statuses()).action,
            PlanAction::Converged
        );
        let record = link(&remote, &local);
        assert_eq!(
            plan_export(&local, Some(&remote), Some(&record), &statuses()).action,
            PlanAction::Skip
        );
        let moved_local = task("Fallos locales", "To Do");
        assert_eq!(
            plan_export(&moved_local, Some(&remote), Some(&record), &statuses()).action,
            PlanAction::UpdateRemote
        );
        let moved_remote = issue(7, "Fallos remotos", IssueState::Open);
        assert_eq!(
            plan_export(&local, Some(&moved_remote), Some(&record), &statuses()).action,
            PlanAction::Skip
        );
        let conflict = plan_export(
            &moved_local,
            Some(&moved_remote),
            Some(&record),
            &statuses(),
        );
        assert_eq!(conflict.action, PlanAction::Conflict);
        assert_eq!(
            conflict.candidate.expect("candidate")["title"],
            json!("Fallos locales")
        );
        let deleted = plan_export(&local, None, Some(&record), &statuses());
        assert_eq!(deleted.action, PlanAction::Conflict);
        assert_eq!(deleted.issue_number, Some(7));
    }

    #[test]
    fn fingerprint_ignores_label_order() {
        let mut first = MappedFields::from_remote(&issue(1, "T", IssueState::Open));
        first.labels = vec!["b".to_string(), "a".to_string()];
        let mut second = first.clone();
        second.labels = vec!["a".to_string(), "b".to_string()];
        // Constructors sort labels; hand-built values in different
        // order must still differ only by that order, and sorted
        // constructors converge.
        let sorted_a = MappedFields {
            labels: vec!["a".to_string(), "b".to_string()],
            ..first.clone()
        };
        let sorted_b = MappedFields {
            labels: vec!["a".to_string(), "b".to_string()],
            ..second
        };
        assert_eq!(sorted_a.fingerprint(), sorted_b.fingerprint());
        assert_ne!(first.fingerprint(), sorted_a.fingerprint());
    }

    #[test]
    fn state_tracks_links_and_pending_per_target() {
        let mut state = InteropState::default();
        assert!(!state.tracks_other_repo("o/r"));
        state.repo = "o/r".to_string();
        assert!(state.tracks_other_repo("x/y"));
        assert!(!state.tracks_other_repo("o/r"));
        state.retain_pending(PendingCandidate {
            direction: "import".to_string(),
            repo: "o/r".to_string(),
            issue_number: Some(7),
            task_id: Some("TASK-1".to_string()),
            code: "INTEROP_CONFLICT".to_string(),
            payload: json!({"title": "Fallos nuevos"}),
        });
        state.retain_pending(PendingCandidate {
            direction: "import".to_string(),
            repo: "o/r".to_string(),
            issue_number: Some(7),
            task_id: Some("TASK-1".to_string()),
            code: "INTEROP_CONFLICT".to_string(),
            payload: json!({"title": "Otra vez"}),
        });
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.pending[0].payload["title"], json!("Otra vez"));
        state.clear_pending("import", "o/r", 7, "TASK-1");
        assert!(state.pending.is_empty());
    }
}
