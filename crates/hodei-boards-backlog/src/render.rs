//! Plain-text and versioned JSON rendering for tasks and task lists.
//!
//! Facade over private submodules by responsibility:
//!
//! - `ordering` — task ordering entry points for rendering (prefix
//!   resolution, direct subtasks, the list sort delegation). The
//!   sort rules stay single-sourced in `crate::task`.
//! - `graph` — dependency graph data: traversal and node/edge
//!   ordering, with no presentation of its own.
//! - `json` — versioned JSON documents for tasks, lists and graphs.
//! - `plain` — plain-text lists, task views and graph lines.
//!
//! Every public name keeps its `crate::render::` path through the
//! re-exports below; ordering and error behavior are unchanged.

mod graph;
mod json;
mod ordering;
mod plain;

pub use json::{
    api_dependency_graph_json, normalize_public_date, render_draft_list_json,
    render_task_list_json, render_task_view_json, summaries_of, summary_of, summary_with_index,
    LifecycleStampJson, TaskSummaryJson,
};
pub use ordering::sort_for_list;
pub use plain::{
    format_task_summary_line, format_utc_date_for_display, render_task_list_plain,
    render_task_view_plain,
};

#[allow(unused_imports)]
pub(crate) use ordering::{default_task_prefix, direct_subtask_tasks};
