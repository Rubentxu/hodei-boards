//! Wake delivery over the daemon socket (HDB-369 / R12-WAKE).
//!
//! The `wake` operation answers one fetch of the durable wake
//! feed for a project root and actor after a cursor, through
//! the same [`crate::watch::poll_project`] cycle the CLI and the
//! local API use. The daemon keeps no wake state of its own:
//! every operation reloads the persisted feed state from the
//! project, so delivery survives a daemon restart unchanged — a
//! consumer resuming by cursor after the restart recovers
//! exactly the events it missed, with no duplicates and no
//! renumbering — and the direct `watch` CLI keeps working
//! identically while the daemon is stopped. The daemon is a
//! delivery accelerator over the persisted feed, never an
//! authority: it writes only the wake feed state, never tasks,
//! drafts or claims.

use std::path::Path;

use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};

use super::err_json;
use crate::watch::{WakePoll, MAX_WAKE_ACTOR_LEN};

/// Maximum accepted project root length in one wake request.
const MAX_WAKE_PROJECT_LEN: usize = 4096;

/// Answers one `wake` socket request:
/// `{op:"wake", project:<root>, actor:<a>, after:<cursor>}`.
///
/// The response carries `ok`, the actor, the cursor to resume
/// from, `coverageComplete` and the visible events after the
/// cursor; a lagging cursor answers with complete=false, no
/// events and a `gap` object instead of payload.
pub(super) fn wake_response(request: &Value) -> Value {
    let valid = |value: &str, max: usize| {
        !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
    };
    let Some(project_root) = request.get("project").and_then(Value::as_str) else {
        return err_json("INVALID_INPUT", "invalid project");
    };
    if !valid(project_root, MAX_WAKE_PROJECT_LEN) {
        return err_json("INVALID_INPUT", "invalid project");
    }
    let Some(actor) = request.get("actor").and_then(Value::as_str) else {
        return err_json("INVALID_INPUT", "invalid actor");
    };
    if !valid(actor, MAX_WAKE_ACTOR_LEN) {
        return err_json("INVALID_INPUT", "invalid actor");
    }
    let after = match request.get("after") {
        None => 0,
        Some(value) => match value.as_u64() {
            Some(cursor) => cursor,
            None => return err_json("INVALID_INPUT", "invalid after"),
        },
    };
    let project = match ProjectContext::open(Path::new(project_root)) {
        Ok(project) => project,
        Err(error) => return err_json("BACKEND", error.to_string()),
    };
    match crate::watch::poll_project(&project, actor, after) {
        Ok(outcome) => match outcome.poll {
            WakePoll::Ready(events) => json!({
                "ok": true, "op": "wake", "actor": actor,
                "cursor": outcome.latest_sequence,
                "coverageComplete": true,
                "events": events.iter().map(crate::watch::WakeEvent::to_json).collect::<Vec<_>>(),
            }),
            WakePoll::UpToDate { .. } => json!({
                "ok": true, "op": "wake", "actor": actor,
                "cursor": outcome.latest_sequence,
                "coverageComplete": true,
                "events": [],
            }),
            WakePoll::Gap {
                expected_next,
                earliest_available,
            } => json!({
                "ok": true, "op": "wake", "actor": actor,
                "cursor": after,
                "coverageComplete": false,
                "events": [],
                "gap": {
                    "expectedNext": expected_next,
                    "earliestAvailable": earliest_available,
                },
            }),
            WakePoll::Revoked { .. } => json!({
                "ok": true, "op": "wake", "actor": actor,
                "cursor": after,
                "coverageComplete": true,
                "events": [],
                "revoked": true,
            }),
        },
        Err(error) => err_json("BACKEND", error.to_string()),
    }
}
