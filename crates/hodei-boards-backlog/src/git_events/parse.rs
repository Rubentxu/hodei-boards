//! Interpretation of hook event log lines (v1 legacy, v2 with capture,
//! v3 with occurrence identity, v4 minimized; HDB-106/HDB-107).

use crate::git_hooks::HookCheckoutCapture;

/// One parsed hook event line (v1 legacy, v2 with capture, v3
/// with occurrence identity, or v4 minimized, HDB-106/HDB-107).
///
/// A v4 line carries only the fields the builders below need:
/// the parser exposes the requested refs and rewrite pairs
/// through the same `stdin` view (reference and hash fields
/// only) and the rewrite command through `args`, while the
/// remote alias, locator digest and checkout flags travel in
/// their dedicated fields. Legacy lines keep their full
/// `args`/`stdin` views untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedEvent {
    pub(super) hook: String,
    /// Semantic idempotency key: the content digest carried as
    /// the digest field in v2 and the second identity field in
    /// v3/v4. Legacy lines have no occurrence identity.
    pub(super) digest: String,
    /// Concrete occurrence identity, when the line carries one.
    pub(super) event_id: Option<String>,
    pub(super) args: Vec<String>,
    pub(super) head: Option<String>,
    pub(super) stdin: String,
    pub(super) capture: Option<HookCheckoutCapture>,
    /// Remote alias of a minimized v4 `pre-push` line.
    pub(super) remote_name: Option<String>,
    /// Digest of the raw remote locator of a minimized v4
    /// `pre-push` line; the raw locator itself never travels.
    pub(super) remote_locator_digest: Option<String>,
    /// New HEAD argument of a minimized v4 `post-checkout` line.
    pub(super) checkout_new_head: Option<String>,
    /// File-only flag of a minimized v4 `post-checkout` line.
    pub(super) checkout_file_only: Option<bool>,
}

pub(super) fn parse_event_line(line: &str) -> Result<ParsedEvent, String> {
    let mut fields = line.split('\t');
    let version = fields.next().unwrap_or_default();
    if version != "v1" && version != "v2" && version != "v3" && version != "v4" {
        return Err(format!("unknown event version {version:?}"));
    }
    let hook = fields.next().unwrap_or_default().to_string();
    // v3/v4 carry the occurrence identity first and the semantic
    // idempotency key second; v1/v2 carry only the key (their
    // digest), written when content deduplication still made the
    // line itself occurrence-unique.
    let (mut event_id, digest) = if version == "v3" || version == "v4" {
        let event_id = fields.next().unwrap_or_default().to_string();
        let digest = fields.next().unwrap_or_default().to_string();
        (Some(event_id), digest)
    } else {
        (None, fields.next().unwrap_or_default().to_string())
    };
    if hook.is_empty() || digest.is_empty() {
        return Err("event line misses hook or digest".to_string());
    }
    if event_id.as_deref().is_some_and(str::is_empty) {
        return Err("v3 event line misses its occurrence identity".to_string());
    }
    let mut args: Vec<String> = Vec::new();
    let mut head: Option<String> = None;
    let mut stdin = String::new();
    let mut capture = HookCheckoutCapture::default();
    let mut has_capture = false;
    let mut remote_name: Option<String> = None;
    let mut remote_locator_digest: Option<String> = None;
    let mut checkout_new_head: Option<String> = None;
    let mut checkout_file_only: Option<bool> = None;
    for field in fields {
        let Some((key, value)) = field.split_once('=') else {
            return Err(format!("event field without '=': {field:?}"));
        };
        match key {
            "args" => args = value.split_whitespace().map(str::to_string).collect(),
            "head" => head = (!value.is_empty() && value != "none").then(|| value.to_string()),
            "stdin" => stdin = value.to_string(),
            "branch" => {
                capture.branch = value.to_string();
                has_capture = true;
            }
            "root" => {
                capture.worktree_root = value.to_string();
                has_capture = true;
            }
            "gitdir" => {
                capture.git_dir = value.to_string();
                has_capture = true;
            }
            "common" => {
                capture.common_dir = value.to_string();
                has_capture = true;
            }
            "detached" => capture.detached = value == "1",
            // v1 lines written by the Rust recorder carry their
            // occurrence identity as a field (HDB-106).
            "eventId" if !value.is_empty() => event_id = Some(value.to_string()),
            // Minimized v4 fields (HDB-107): refs and rewrite
            // pairs are reference/hash data the builders need, so
            // they surface through the same stdin view; the
            // rewrite command surfaces as the single argument.
            "refs" | "rewrites" => stdin = value.to_string(),
            "command" if !value.is_empty() => args = vec![value.to_string()],
            "remoteName" => remote_name = Some(value.to_string()),
            "locatorDigest" => remote_locator_digest = Some(value.to_string()),
            "newHead" => checkout_new_head = Some(value.to_string()),
            "fileOnly" => checkout_file_only = Some(value == "1"),
            _ => {}
        }
    }
    if version == "v4"
        && hook == "pre-push"
        && remote_locator_digest
            .as_deref()
            .is_none_or(|digest| digest.is_empty())
    {
        return Err("v4 pre-push event line misses its locator digest".to_string());
    }
    Ok(ParsedEvent {
        hook,
        digest,
        event_id,
        args,
        head,
        stdin,
        capture: has_capture.then_some(capture),
        remote_name,
        remote_locator_digest,
        checkout_new_head,
        checkout_file_only,
    })
}
