//! Workflow resources and the init-required fallback of the MCP server.

use serde_json::{json, Value};

use hodei_boards_backlog::project::ProjectContext;

use super::Server;

/// Guide of the workflow overview exposed as a resource.
const OVERVIEW: &str = include_str!("../../assets/mcp/workflow-overview.md");
/// Guide of the workflow overview exposed through the instructions tool.
const OVERVIEW_TOOL: &str = include_str!("../../assets/mcp/workflow-overview-tool.md");
/// Guide of the task creation workflow.
const TASK_CREATION: &str = include_str!("../../assets/mcp/workflow-task-creation.md");
/// Guide of the task execution workflow.
const TASK_EXECUTION: &str = include_str!("../../assets/mcp/workflow-task-execution.md");
/// Guide of the task finalization workflow.
const TASK_FINALIZATION: &str = include_str!("../../assets/mcp/workflow-task-finalization.md");
/// Guide shown when no project is initialized.
const INIT_REQUIRED: &str = include_str!("../../assets/mcp/init-required.md");
/// Guide for isolated first-run tours linked to real capabilities.
const GUIDED_TOURS: &str = include_str!("../../assets/cli-instructions/guided-tours.md");

/// Description of one workflow guide.
pub(crate) struct Guide {
    /// Resource URI of the guide.
    pub uri: &'static str,
    /// Display name of the guide.
    pub name: &'static str,
    /// Short description of the guide.
    pub description: &'static str,
    /// Resource text of the guide.
    pub text: &'static str,
    /// Tool text of the guide, when it differs from the resource text.
    pub tool_text: &'static str,
}

/// The workflow guides of the project surface.
pub(crate) const GUIDES: [Guide; 5] = [
    Guide {
        uri: "backlog://workflow/overview",
        name: "Backlog Workflow Overview",
        description: "When to create tasks and the basic workflow",
        text: OVERVIEW,
        tool_text: OVERVIEW_TOOL,
    },
    Guide {
        uri: "backlog://workflow/task-creation",
        name: "Task Creation Guide",
        description: "How to search, scope, and create tasks",
        text: TASK_CREATION,
        tool_text: TASK_CREATION,
    },
    Guide {
        uri: "backlog://workflow/task-execution",
        name: "Task Execution Guide",
        description: "How to plan, update, and work through tasks",
        text: TASK_EXECUTION,
        tool_text: TASK_EXECUTION,
    },
    Guide {
        uri: "backlog://workflow/task-finalization",
        name: "Task Finalization Guide",
        description: "How to verify, summarize, and finish work",
        text: TASK_FINALIZATION,
        tool_text: TASK_FINALIZATION,
    },
    Guide {
        uri: "backlog://workflow/guided-tours",
        name: "Guided Tours",
        description: "Isolated first-run tours linked to real capabilities",
        text: GUIDED_TOURS,
        tool_text: GUIDED_TOURS,
    },
];

/// Returns the guide of an instruction key.
pub(crate) fn guide_by_key(key: &str) -> Option<&'static Guide> {
    GUIDES.iter().find(|guide| match guide.uri {
        "backlog://workflow/overview" => key == "overview",
        "backlog://workflow/task-creation" => key == "task-creation",
        "backlog://workflow/task-execution" => key == "task-execution",
        "backlog://workflow/task-finalization" => key == "task-finalization",
        _ => key == "guided-tours",
    })
}

/// Lists the resources of the current mode.
pub(crate) fn list_resources(
    project: Option<&ProjectContext>,
    launch_root: &std::path::Path,
    workspace_file: Option<&std::path::Path>,
) -> Value {
    if workspace_file.is_some() {
        return json!({"resources": [{
            "uri": "backlog://workflow/overview",
            "name": "Backlog.md Workspace",
            "description": "Choose a project and run its tools",
            "mimeType": "text/markdown"
        }]});
    }
    if project.is_some() {
        let resources: Vec<Value> = GUIDES
            .iter()
            .map(|guide| {
                json!({
                    "uri": guide.uri,
                    "name": guide.name,
                    "description": guide.description,
                    "mimeType": "text/markdown"
                })
            })
            .collect();
        return json!({"resources": resources});
    }
    let root = launch_root.display().to_string();
    json!({"resources": [init_required_resource(&root)]})
}

/// Builds the init-required resource of a launch directory.
fn init_required_resource(root: &str) -> Value {
    json!({
        "uri": "backlog://init-required",
        "name": format!("Backlog.md Not Initialized [{root}]"),
        "description": "Instructions for initializing Backlog.md in this project",
        "mimeType": "text/markdown"
    })
}

/// Reads one resource of the current mode.
pub(crate) fn read_resource(server: &Server, uri: &str) -> Result<Value, String> {
    if server.workspace_file().is_some() {
        if uri == "backlog://workflow/overview" {
            return Ok(json!({
                "contents": [{
                    "uri": "backlog://workflow/overview",
                    "mimeType": "text/markdown",
                    "text": super::tools::WORKSPACE_OVERVIEW_TEXT
                }]
            }));
        }
        return Err(format!("Resource not found: {uri}"));
    }
    if server.project().is_some() {
        if let Some(guide) = GUIDES.iter().find(|guide| guide.uri == uri) {
            return Ok(json!({
                "contents": [{
                    "uri": guide.uri,
                    "mimeType": "text/markdown",
                    "text": guide.text
                }]
            }));
        }
        return Err(format!("Resource not found: {uri}"));
    }
    if uri == "backlog://init-required" {
        let root = server.launch_root.display().to_string();
        let mut text = INIT_REQUIRED.trim().to_string();
        if !server.debug_log.is_empty() {
            text.push_str("\n\n---\n\n## Debug\n\n");
            text.push_str(&format!("- Resolved directory: `{root}`"));
            for line in &server.debug_log {
                text.push_str(&format!("\n- {line}"));
            }
        }
        return Ok(json!({
            "contents": [{
                "uri": "backlog://init-required",
                "mimeType": "text/markdown",
                "text": text
            }]
        }));
    }
    Err(format!("Resource not found: {uri}"))
}
