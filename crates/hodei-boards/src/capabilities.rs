//! Versioned capability catalog and progressive discovery (HDB-89 /
//! DIST-API1).
//!
//! The catalog is the single declaration of what each surface can do:
//! every MCP tool of the pinned catalog, the CLI-only context,
//! next-work and sync commands, and the discovery commands themselves. Each
//! entry carries its input requirements, output nature, permission,
//! effects, offline availability and idempotency, plus the handler
//! handle on every surface that implements it (CLI command, MCP tool
//! name, WebMCP tool name in the browser bundle).
//!
//! Discovery is progressive: `discover` lists only the capabilities
//! available to the requesting actor, surface and catalog version, and
//! `describe` answers with a three-way verdict that never conflates
//! an *absent* capability (unknown, not on that surface, or not in
//! that version) with a *denied* one (present but the actor's profile
//! or presented permission does not allow it). The catalog reflects
//! real handlers only; the detector tests in
//! `tests/capability_discovery.rs` fail on any declaration without a
//! handler and on any contract change that was not made deliberately.
//!
//! The pilot capabilities `task.list` and `task.edit` (HDB-123) go
//! one step further: each declares its identifier, every surface
//! alias, title, description, permission, effects, idempotency,
//! catalog version and input-schema generator exactly once in
//! [`crate::capabilities::PILOT_CAPABILITIES`]. The catalog entry and the MCP
//! announcement (name, description, annotations and schema) are
//! both derived from that single declaration, so they cannot
//! diverge. Differences that are real transport differences stay
//! explicit in the declaration instead of being flattened away:
//! the WebMCP alias of `task.edit` exposes only the status change,
//! and the MCP schema gains a `project` property only when the
//! project configuration declares projects (declared as a
//! conditional property, never silently added or dropped).
//! Declaration is description only: it carries no authorization,
//! and execution always revalidates profile and schema per call.
//!
//! The coordination family (`task.next`, `task.claim`,
//! `task.renew`, `task.release`, HDB-145) reuses the same single
//! declaration: each operation states its identifier, surface
//! aliases, title, description, permission, effects, idempotency,
//! catalog version and input-schema generator once in
//! [`crate::capabilities::COORDINATION_CAPABILITIES`], and the catalog plus the MCP
//! announcement derive from it exactly as the pilots do. Real
//! transport differences stay declared: `task.next` is CLI-only
//! (empty MCP alias, so it announces no MCP tool), and the claim
//! operations announce no WebMCP tool. [`crate::capabilities::declaration_conflicts`]
//! fails on any duplicate identifier or surface alias, so two
//! operations can never announce the same alias silently.
//!
//! Announcement is not traversal (HDB-124 / R2-DT-10): a declared
//! handle only counts as covered once a real call on that surface
//! has reached its handler. [`crate::capabilities::pilot_announced_handlers`] lists
//! every handler the pilot declarations announce, and
//! [`crate::capabilities::missing_pilot_handlers`] names each announced handler that a
//! traversal fixture did not observe, so a handler removed in a
//! fixture fails by the capability it leaves uncovered instead of
//! passing silently. Surfaces the declarations do not announce
//! (for example `task.list` on WebMCP) are absent by declaration
//! and never appear in that list.

use std::sync::OnceLock;

use hodei_boards_backlog::config::BacklogConfig;
use serde_json::{json, Map, Value};

/// Schema version of the discovery and description documents.
pub const CATALOG_SCHEMA_VERSION: u32 = 1;

/// Pinned MCP tool metadata asset, shared with the MCP server so the
/// catalog can never drift from the announced tools.
const MCP_TOOLS_ASSET: &str = include_str!("../assets/mcp/tools.json");

/// One surface a capability can be handled on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Surface {
    /// The `hodei-boards` command line.
    Cli,
    /// The MCP stdio server.
    Mcp,
    /// The browser WebMCP tools over the local API.
    WebMcp,
}

impl Surface {
    /// Parses a surface name as accepted by `--surface` and the APIs.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "cli" => Some(Self::Cli),
            "mcp" => Some(Self::Mcp),
            "webmcp" | "web" | "browser" => Some(Self::WebMcp),
            _ => None,
        }
    }

    /// Stable surface name used in documents.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Mcp => "mcp",
            Self::WebMcp => "webmcp",
        }
    }
}

/// Permission a capability requires from the requesting actor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Permission {
    /// Reading only; no record changes.
    Read,
    /// Creating, changing or removing records.
    Write,
}

impl Permission {
    /// Parses a permission name (`read` or `write`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            _ => None,
        }
    }

    /// Stable permission name used in documents.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// Serving profile of the asking process. The discovery surfaces in
/// this binary are local-profile surfaces: in hosted mode they refuse
/// to serve records (HDB-27), so every catalogued capability is
/// present but denied there, never silently absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Profile {
    /// Local single-user filesystem profile.
    Local,
    /// Hosted profile (`HODEI_BOARDS_HOSTED_MODE`): local surfaces
    /// refuse outright.
    Hosted,
}

impl Profile {
    /// Stable profile name used in documents.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Hosted => "hosted",
        }
    }
}

/// Resolves the profile of this process for discovery requests.
#[must_use]
pub fn current_profile() -> Profile {
    if crate::hosted::hosted_mode_requested() {
        Profile::Hosted
    } else {
        Profile::Local
    }
}

/// CLI handle of a capability: the invocation template and the
/// `--help` probe that proves the handler exists.
#[derive(Debug, Clone, Copy)]
pub struct CliHandle {
    /// Invocation template shown to callers, for example
    /// `task view <id> [options]`.
    pub command: &'static str,
    /// Command path whose `--help` prints the handler help.
    pub help: &'static [&'static str],
}

/// One catalogued capability.
#[derive(Debug, Clone)]
pub struct Capability {
    /// Stable capability identifier, for example `task.view`.
    pub id: &'static str,
    /// Human-readable title.
    pub title: String,
    /// Human-readable description of what the capability does.
    pub description: String,
    /// Permission the actor must hold.
    pub permission: Permission,
    /// Effect class: `read-only`, `write` or `destructive`.
    pub effects: &'static str,
    /// Whether the capability works fully offline (local profile).
    pub offline: bool,
    /// Whether repeating the same call is safe (reads always; writes
    /// only where the pinned annotations promise idempotency).
    pub idempotent: bool,
    /// CLI handle, when the CLI implements the capability.
    pub cli: Option<CliHandle>,
    /// MCP tool name, when the MCP server announces it.
    pub mcp_tool: Option<&'static str>,
    /// WebMCP tool name, when the browser bundle registers it.
    pub webmcp_tool: Option<&'static str>,
    /// Required input parameters on the handling surfaces.
    pub required: Vec<String>,
    /// Known input parameter names on the handling surfaces.
    pub properties: Vec<String>,
    /// Input properties that exist only under a declared condition
    /// (pilot capabilities, HDB-123). Empty for every other entry.
    pub conditional_properties: Vec<String>,
    /// Why the conditional properties above appear or not.
    pub conditional_note: Option<String>,
    /// Output summary for callers deciding without calling.
    pub output: String,
}

/// Mapping from an MCP tool of the pinned catalog to its capability
/// identifier and its handlers on the other surfaces. An empty CLI
/// command or WebMCP name means that surface does not implement the
/// capability (absent there, by declaration).
struct McpMapping {
    /// MCP tool name in the pinned catalog.
    tool: &'static str,
    /// Stable capability identifier.
    id: &'static str,
    /// CLI invocation template.
    cli_command: &'static str,
    /// CLI `--help` probe path.
    cli_help: &'static [&'static str],
    /// WebMCP tool name in the browser bundle.
    webmcp_tool: &'static str,
}

const fn mcp(
    tool: &'static str,
    id: &'static str,
    cli_command: &'static str,
    cli_help: &'static [&'static str],
    webmcp_tool: &'static str,
) -> McpMapping {
    McpMapping {
        tool,
        id,
        cli_command,
        cli_help,
        webmcp_tool,
    }
}

/// Single declaration of one declared capability: the HDB-123
/// pilots and, since HDB-145, the coordination family.
///
/// Both the catalog entry and the MCP announcement are derived
/// from this declaration: identifier, surface aliases, title,
/// description, permission, effects, idempotency, catalog version
/// and the input-schema generator are stated here and nowhere
/// else in live code. Real transport differences are declared
/// explicitly (`webmcp_note`, `conditional_properties`, an empty
/// surface alias for a surface that does not implement the
/// capability) instead of being flattened into a false uniform
/// description. The pinned asset stays as the compatibility
/// record; a test pins it to this declaration.
#[derive(Debug, Clone, Copy)]
pub struct PilotCapability {
    /// Stable capability identifier.
    pub id: &'static str,
    /// MCP tool alias, empty when the MCP surface does not
    /// implement the capability (absent there, by declaration).
    pub mcp_tool: &'static str,
    /// CLI invocation template.
    pub cli_command: &'static str,
    /// CLI `--help` probe path.
    pub cli_help: &'static [&'static str],
    /// WebMCP tool alias, empty when the surface does not
    /// implement the capability.
    pub webmcp_tool: &'static str,
    /// Catalog version this declaration belongs to.
    pub version: u32,
    /// Human-readable title.
    pub title: &'static str,
    /// MCP-facing description; the catalog appends
    /// `webmcp_note` when the WebMCP surface is narrower.
    pub description: &'static str,
    /// Extra catalog-only sentence naming the narrower WebMCP
    /// surface, when the transport really differs.
    pub webmcp_note: Option<&'static str>,
    /// Permission the actor must hold.
    pub permission: Permission,
    /// Effect class: `read-only`, `write` or `destructive`.
    pub effects: &'static str,
    /// Whether repeating the same call is safe.
    pub idempotent: bool,
    /// Input-schema generator shared by catalog and MCP. The
    /// catalog derives required and base property names from it
    /// with the default (project-less) configuration.
    pub schema: fn(&BacklogConfig) -> Value,
    /// Properties the generated schema adds only under a
    /// configuration condition, declared so the difference is
    /// explicit rather than silent drift.
    pub conditional_properties: &'static [&'static str],
    /// Condition under which the conditional properties appear.
    pub conditional_note: &'static str,
    /// Catalog output summary when the generic per-effects text
    /// would hide what the handler returns; `None` keeps the
    /// generic summary.
    pub output: Option<&'static str>,
}

/// Pilot declarations (HDB-123): `task.list` and `task.edit`, over
/// the existing handlers. Descriptions and titles match the
/// pinned MCP asset; effects match its annotations.
pub const PILOT_CAPABILITIES: &[PilotCapability] = &[
    PilotCapability {
        id: "task.list",
        mcp_tool: "task_list",
        cli_command: "task list [options]",
        cli_help: &["task", "list"],
        webmcp_tool: "",
        version: CATALOG_SCHEMA_VERSION,
        title: "List Tasks",
        description: "List Backlog.md tasks with optional filtering by status, type, project, assignee (or unassigned: true for tasks with no assignee), milestone, labels, search, or unanswered questions (needsFeedback)",
        webmcp_note: None,
        permission: Permission::Read,
        effects: "read-only",
        idempotent: true,
        schema: crate::mcp::schemas::task_list_schema,
        conditional_properties: &["project"],
        conditional_note: "The MCP schema adds `project` only when the project configuration declares projects; the catalog publishes the base property set.",
        output: None,
    },
    PilotCapability {
        id: "task.edit",
        mcp_tool: "task_edit",
        cli_command: "task edit <id> [options]",
        cli_help: &["task", "edit"],
        webmcp_tool: "update_task_status",
        version: CATALOG_SCHEMA_VERSION,
        title: "Edit Task",
        description: "Edit a Backlog.md task, including metadata (status, priority, type, project), implementation plan/notes, dependencies, acceptance criteria, and task-specific Definition of Done items",
        webmcp_note: Some(" On WebMCP only the status change is exposed."),
        permission: Permission::Write,
        effects: "write",
        idempotent: false,
        schema: crate::mcp::schemas::task_edit_schema,
        conditional_properties: &["project"],
        conditional_note: "The MCP schema adds `project` only when the project configuration declares projects; the catalog publishes the base property set.",
        output: None,
    },
];

/// Every pilot declaration, in declaration order.
#[must_use]
pub fn pilot_capabilities() -> &'static [PilotCapability] {
    PILOT_CAPABILITIES
}

/// Coordination declarations (HDB-145): next-work selection and the
/// native claim reservation lifecycle (`claim`, `renew`, `release`),
/// over the existing CLI and MCP handlers. Titles, descriptions and
/// effects match the pinned MCP asset; `task.next` keeps the CLI-only
/// announcement it already had (empty MCP alias).
pub const COORDINATION_CAPABILITIES: &[PilotCapability] = &[
    PilotCapability {
        id: "task.next",
        mcp_tool: "",
        cli_command: "task next [options]",
        cli_help: &["task", "next"],
        webmcp_tool: "",
        version: CATALOG_SCHEMA_VERSION,
        title: "Choose Next Work",
        description: "Choose the next eligible task deterministically; previews only unless --claim reserves it for the actor.",
        webmcp_note: None,
        permission: Permission::Write,
        effects: "write",
        idempotent: false,
        schema: crate::mcp::schemas::task_next_schema,
        conditional_properties: &[],
        conditional_note: "",
        output: Some(
            "The selected task with its selection keys; with --claim, the reservation and its context capsule.",
        ),
    },
    PilotCapability {
        id: "task.claim",
        mcp_tool: "task_claim",
        cli_command: "task claim <id> --actor <name>",
        cli_help: &["task", "claim"],
        webmcp_tool: "",
        version: CATALOG_SCHEMA_VERSION,
        title: "Claim Task",
        description: "Reserve a task with a native claim under the compatible file provider. The actor is the declared local principal; the assignee never substitutes it.",
        webmcp_note: None,
        permission: Permission::Write,
        effects: "write",
        idempotent: false,
        schema: crate::mcp::schemas::task_claim_schema,
        conditional_properties: &[],
        conditional_note: "",
        output: None,
    },
    PilotCapability {
        id: "task.renew",
        mcp_tool: "task_renew",
        cli_command: "task renew <id> --actor <name> --generation <n>",
        cli_help: &["task", "renew"],
        webmcp_tool: "",
        version: CATALOG_SCHEMA_VERSION,
        title: "Renew Task Claim",
        description: "Renew a claim lease presenting holder and generation.",
        webmcp_note: None,
        permission: Permission::Write,
        effects: "write",
        idempotent: false,
        schema: crate::mcp::schemas::task_renew_schema,
        conditional_properties: &[],
        conditional_note: "",
        output: None,
    },
    PilotCapability {
        id: "task.release",
        mcp_tool: "task_release",
        cli_command: "task release <id> --actor <name> --generation <n>",
        cli_help: &["task", "release"],
        webmcp_tool: "",
        version: CATALOG_SCHEMA_VERSION,
        title: "Release Task Claim",
        description: "Release a claim presenting holder and generation.",
        webmcp_note: None,
        permission: Permission::Write,
        effects: "write",
        idempotent: false,
        schema: crate::mcp::schemas::task_release_schema,
        conditional_properties: &[],
        conditional_note: "",
        output: None,
    },
];

/// Every coordination declaration, in declaration order.
#[must_use]
pub fn coordination_capabilities() -> &'static [PilotCapability] {
    COORDINATION_CAPABILITIES
}

/// Finds the single declaration behind one MCP tool alias, across
/// the pilot and coordination families. An empty alias never
/// matches: it declares absence on the MCP surface, not a tool.
/// Declaration carries no authorization; the MCP surface still
/// resolves the schema from this declaration per call.
#[must_use]
pub fn pilot_by_mcp_tool(tool: &str) -> Option<&'static PilotCapability> {
    if tool.is_empty() {
        return None;
    }
    PILOT_CAPABILITIES
        .iter()
        .chain(COORDINATION_CAPABILITIES.iter())
        .find(|declaration| declaration.mcp_tool == tool)
}

/// Conflicts that would make a set of declarations announce the
/// same scope twice: a duplicate capability identifier, a
/// duplicate MCP alias or a duplicate WebMCP alias within any one
/// surface scope, and a declaration version other than the current
/// catalog version. An empty result means the set can be announced
/// without aliasing. Tests feed this detector the live slices and
/// synthetic duplicates, so a duplicated alias fails by name here
/// instead of reaching the catalog silently.
#[must_use]
pub fn declaration_conflicts(declarations: &[PilotCapability]) -> Vec<String> {
    fn check_aliases(
        conflicts: &mut Vec<String>,
        scope: &str,
        entries: impl Iterator<Item = (&'static str, &'static str)>,
    ) {
        let mut first: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
        for (alias, capability) in entries {
            if let Some(previous) = first.insert(alias, capability) {
                conflicts.push(format!(
                    "duplicate {scope} alias '{alias}' declared by {previous} and {capability}"
                ));
            }
        }
    }
    let mut conflicts = Vec::new();
    check_aliases(
        &mut conflicts,
        "capability id",
        declarations.iter().map(|d| (d.id, d.id)),
    );
    check_aliases(
        &mut conflicts,
        "MCP",
        declarations
            .iter()
            .filter(|d| !d.mcp_tool.is_empty())
            .map(|d| (d.mcp_tool, d.id)),
    );
    check_aliases(
        &mut conflicts,
        "WebMCP",
        declarations
            .iter()
            .filter(|d| !d.webmcp_tool.is_empty())
            .map(|d| (d.webmcp_tool, d.id)),
    );
    for declaration in declarations {
        if declaration.version != CATALOG_SCHEMA_VERSION {
            conflicts.push(format!(
                "{} declares version {} but the catalog version is {}",
                declaration.id, declaration.version, CATALOG_SCHEMA_VERSION
            ));
        }
    }
    conflicts
}

/// One handler a pilot declaration announces on one surface
/// (HDB-124). Traversal fixtures observe these by actually
/// calling the handler; [`missing_pilot_handlers`] compares the
/// announcement against what was observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AnnouncedHandler {
    /// Stable capability identifier, for example `task.edit`.
    pub capability: &'static str,
    /// Surface announcing the handler.
    pub surface: Surface,
    /// Handle on that surface: the CLI invocation template, the
    /// MCP tool name or the WebMCP tool name.
    pub handle: &'static str,
}

impl AnnouncedHandler {
    /// Stable label naming the capability, surface and handle,
    /// for failure messages that must identify the announced
    /// capability left without traversal.
    #[must_use]
    pub fn label(self) -> String {
        format!(
            "{} on {} ({})",
            self.capability,
            self.surface.as_str(),
            self.handle
        )
    }
}

/// Every handler one declaration family announces, in
/// declaration order: the CLI handle when the declaration carries
/// one, its MCP tool when it carries one, and its WebMCP tool
/// when it carries one. A surface with no declared handle
/// (`task.list` on WebMCP, `task.next` on MCP) announces nothing
/// here and stays absent by declaration.
fn announced_handlers_for(declarations: &[PilotCapability]) -> Vec<AnnouncedHandler> {
    let mut announced = Vec::new();
    for declaration in declarations {
        if !declaration.cli_command.is_empty() {
            announced.push(AnnouncedHandler {
                capability: declaration.id,
                surface: Surface::Cli,
                handle: declaration.cli_command,
            });
        }
        if !declaration.mcp_tool.is_empty() {
            announced.push(AnnouncedHandler {
                capability: declaration.id,
                surface: Surface::Mcp,
                handle: declaration.mcp_tool,
            });
        }
        if !declaration.webmcp_tool.is_empty() {
            announced.push(AnnouncedHandler {
                capability: declaration.id,
                surface: Surface::WebMcp,
                handle: declaration.webmcp_tool,
            });
        }
    }
    announced
}

/// Every handler the pilot declarations announce (HDB-124).
#[must_use]
pub fn pilot_announced_handlers() -> Vec<AnnouncedHandler> {
    announced_handlers_for(PILOT_CAPABILITIES)
}

/// Every handler the coordination declarations announce (HDB-145):
/// the CLI handle of each operation, plus its MCP tool where the
/// declaration carries one (`task.next` announces CLI only).
#[must_use]
pub fn coordination_announced_handlers() -> Vec<AnnouncedHandler> {
    announced_handlers_for(COORDINATION_CAPABILITIES)
}

/// The announced pilot handlers absent from `observed`, in
/// declaration order. An empty result means every announced
/// handler was traversed; a non-empty result names each gap by
/// its capability so the failure points at the declaration left
/// without a functional path.
#[must_use]
pub fn missing_pilot_handlers(
    observed: &std::collections::HashSet<AnnouncedHandler>,
) -> Vec<AnnouncedHandler> {
    pilot_announced_handlers()
        .into_iter()
        .filter(|handler| !observed.contains(handler))
        .collect()
}

/// The announced coordination handlers absent from `observed`, in
/// declaration order (HDB-145). Same contract as
/// [`missing_pilot_handlers`], for the coordination family.
#[must_use]
pub fn missing_coordination_handlers(
    observed: &std::collections::HashSet<AnnouncedHandler>,
) -> Vec<AnnouncedHandler> {
    coordination_announced_handlers()
        .into_iter()
        .filter(|handler| !observed.contains(handler))
        .collect()
}

/// Maximum length of a sanitized WebMCP diagnostic error snippet.
const WEBMCP_MAX_ERROR_LEN: usize = 160;

/// Every WebMCP tool alias announced by the live catalog, sorted
/// deterministically (HDB-231).
#[must_use]
pub fn webmcp_announced_aliases() -> Vec<&'static str> {
    let mut aliases: Vec<&'static str> = catalog()
        .iter()
        .filter_map(|capability| capability.webmcp_tool)
        .collect();
    aliases.sort_unstable();
    aliases.dedup();
    aliases
}

/// Aggregate availability of WebMCP tools after registration (HDB-231).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebMcpAvailability {
    /// Every attempted alias registered successfully.
    Available,
    /// At least one alias registered and at least one was rejected.
    Partial,
    /// Zero aliases registered (all rejected or none attempted).
    Unavailable,
}

impl WebMcpAvailability {
    /// Stable availability name used in diagnostic documents.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Partial => "partial",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One rejected WebMCP tool registration, with a sanitized message
/// that never exposes secrets, tokens, or credentials (HDB-231).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMcpRegistrationFailure {
    /// Tool alias whose registration failed.
    pub alias: String,
    /// Stable machine-readable rejection code.
    pub code: String,
    /// Sanitized diagnostic text without sensitive content.
    pub message: String,
}

/// Structured outcome of attempting to register WebMCP tools (HDB-231).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMcpRegistrationReport {
    /// Tool aliases attempted, in attempt order.
    pub attempted: Vec<String>,
    /// Tool aliases actually registered and available to call.
    pub registered: Vec<String>,
    /// Rejected tool aliases and sanitized reasons.
    pub rejected: Vec<WebMcpRegistrationFailure>,
    /// Aggregate availability (`available`, `partial`, or `unavailable`).
    pub availability: WebMcpAvailability,
    /// Number of registered (available) aliases.
    pub available_count: usize,
    /// Accessible plain-text diagnostic when any registration failed or
    /// availability is zero; `None` when every attempted alias succeeded.
    pub diagnostic: Option<String>,
}

impl WebMcpRegistrationReport {
    /// Whether at least one WebMCP tool alias is available.
    #[must_use]
    pub const fn is_available(&self) -> bool {
        self.available_count > 0
    }

    /// Serializes this registration report as a versioned JSON document.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "schemaVersion": CATALOG_SCHEMA_VERSION,
            "kind": "webmcp-registration-report",
            "availability": self.availability.as_str(),
            "availableCount": self.available_count,
            "attempted": self.attempted,
            "registered": self.registered,
            "rejected": self.rejected.iter().map(|failure| json!({
                "alias": failure.alias,
                "code": failure.code,
                "message": failure.message,
            })).collect::<Vec<_>>(),
            "diagnostic": self.diagnostic,
        })
    }
}

/// Sanitizes a WebMCP registration error message so diagnostics never
/// leak tokens, passwords, API keys, cookies, or control characters.
#[must_use]
pub fn sanitize_webmcp_error(raw: &str) -> String {
    let single_line: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = single_line.trim();
    if trimmed.is_empty() {
        return "registration rejected".to_string();
    }

    let mut sanitized_tokens = Vec::new();
    let mut redact_next = false;
    for token in trimmed.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if redact_next {
            if lower == "bearer" || lower == "basic" {
                sanitized_tokens.push(token.to_string());
                continue;
            }
            sanitized_tokens.push("[redacted]".to_string());
            redact_next = false;
            continue;
        }
        if lower == "bearer" || lower == "basic" {
            sanitized_tokens.push(token.to_string());
            redact_next = true;
            continue;
        }
        if let Some((key, value)) = token.split_once('=') {
            let key_lower = key.to_ascii_lowercase();
            if is_sensitive_key(&key_lower) {
                sanitized_tokens.push(format!("{key}=[redacted]"));
                if value.is_empty() {
                    redact_next = true;
                }
                continue;
            }
        }
        if let Some((key, value)) = token.split_once(':') {
            let key_lower = key.to_ascii_lowercase();
            if is_sensitive_key(&key_lower) {
                sanitized_tokens.push(format!("{key}:[redacted]"));
                if value.is_empty() {
                    redact_next = true;
                }
                continue;
            }
        }
        if lower.starts_with("sk-") && token.len() > 8 {
            sanitized_tokens.push("[redacted]".to_string());
            continue;
        }
        sanitized_tokens.push(token.to_string());
    }

    let joined = sanitized_tokens.join(" ");
    if joined.chars().count() <= WEBMCP_MAX_ERROR_LEN {
        joined
    } else {
        let mut truncated: String = joined.chars().take(WEBMCP_MAX_ERROR_LEN - 3).collect();
        truncated.push_str("...");
        truncated
    }
}

fn is_sensitive_key(key_lower: &str) -> bool {
    matches!(
        key_lower,
        "token"
            | "access_token"
            | "refresh_token"
            | "api_key"
            | "apikey"
            | "authorization"
            | "password"
            | "passwd"
            | "secret"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
    )
}

/// Evaluates WebMCP tool registration outcomes and produces an explicit
/// availability report with an accessible diagnostic on any rejection.
///
/// Missing outcomes for attempted aliases are treated as rejections
/// (`no-registration-outcome`) so silent skips never report availability.
#[must_use]
pub fn evaluate_webmcp_registration(
    attempted: &[&str],
    outcomes: &[(&str, Result<(), &str>)],
) -> WebMcpRegistrationReport {
    let mut seen = std::collections::HashSet::new();
    let mut attempted_list = Vec::new();
    let mut registered = Vec::new();
    let mut rejected = Vec::new();

    let outcome_map: std::collections::HashMap<&str, Result<(), &str>> =
        outcomes.iter().copied().collect();

    for &alias in attempted {
        if !seen.insert(alias) {
            continue;
        }
        attempted_list.push(alias.to_string());
        match outcome_map.get(alias).copied() {
            Some(Ok(())) => registered.push(alias.to_string()),
            Some(Err(reason)) => rejected.push(WebMcpRegistrationFailure {
                alias: alias.to_string(),
                code: "registration-rejected".to_string(),
                message: sanitize_webmcp_error(reason),
            }),
            None => rejected.push(WebMcpRegistrationFailure {
                alias: alias.to_string(),
                code: "no-registration-outcome".to_string(),
                message: "no registration outcome recorded".to_string(),
            }),
        }
    }

    let available_count = registered.len();
    let availability = if available_count == 0 {
        WebMcpAvailability::Unavailable
    } else if !rejected.is_empty() {
        WebMcpAvailability::Partial
    } else {
        WebMcpAvailability::Available
    };

    let diagnostic = if attempted_list.is_empty() {
        Some("WebMCP unavailable (0 of 0 tools registered).".to_string())
    } else if rejected.is_empty() {
        None
    } else {
        let rejected_summary = rejected
            .iter()
            .map(|failure| format!("{} ({}: {})", failure.alias, failure.code, failure.message))
            .collect::<Vec<_>>()
            .join(", ");
        if available_count == 0 {
            Some(format!(
                "WebMCP unavailable (0 of {} tools registered). Rejected: {}.",
                attempted_list.len(),
                rejected_summary
            ))
        } else {
            Some(format!(
                "WebMCP partially available ({} of {} tools registered). Available: {}. Rejected: {}.",
                available_count,
                attempted_list.len(),
                registered.join(", "),
                rejected_summary
            ))
        }
    };

    WebMcpRegistrationReport {
        attempted: attempted_list,
        registered,
        rejected,
        availability,
        available_count,
        diagnostic,
    }
}

/// Validates the `title` field for WebMCP `create_task` before issuing
/// any write request. Blank or whitespace-only titles fail without
/// writing (HDB-231).
pub fn validate_webmcp_create_title(title: &str) -> Result<String, &'static str> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err("Tool input requires a non-empty \"title\" string.");
    }
    Ok(trimmed.to_string())
}

/// Verification verdict for a WebMCP `update_task_status` call (HDB-231).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebMcpMutationOutcome {
    /// HTTP 2xx returned the requested status (and matching revision
    /// when an expected revision was supplied).
    Confirmed,
    /// HTTP 2xx returned a status other than the requested one (for
    /// example the previous status). Must never be reported as confirmed.
    UnconfirmedStaleState,
    /// HTTP 2xx returned the requested status, but the revision did not
    /// match the expected revision.
    UnconfirmedRevisionMismatch,
    /// Server rejected the request with a non-2xx HTTP status.
    Rejected,
}

impl WebMcpMutationOutcome {
    /// Stable outcome name used in diagnostic documents.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::UnconfirmedStaleState => "unconfirmed-stale-state",
            Self::UnconfirmedRevisionMismatch => "unconfirmed-revision-mismatch",
            Self::Rejected => "rejected",
        }
    }
}

/// Verification result for a WebMCP `update_task_status` response.
///
/// Mutations are never retried automatically (`retry_recommended` is
/// always `false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebMcpStatusVerification {
    /// Identifier of the task being updated.
    pub task_id: String,
    /// Status requested by the caller.
    pub requested_status: String,
    /// Status known before the call, when supplied.
    pub previous_status: Option<String>,
    /// Status returned by the HTTP response, when present.
    pub returned_status: Option<String>,
    /// HTTP status code returned by the transport.
    pub http_status: u16,
    /// Revision expected after the call, when supplied.
    pub expected_revision: Option<String>,
    /// Revision returned by the server, when present.
    pub returned_revision: Option<String>,
    /// Verification verdict.
    pub outcome: WebMcpMutationOutcome,
    /// Whether the requested status change is confirmed.
    pub confirmed: bool,
    /// Always `false`: mutating calls are never auto-retried.
    pub retry_recommended: bool,
    /// Accessible diagnostic explaining the verdict.
    pub diagnostic: String,
}

impl WebMcpStatusVerification {
    /// Serializes this verification result as a JSON document.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "schemaVersion": CATALOG_SCHEMA_VERSION,
            "kind": "webmcp-status-verification",
            "taskId": self.task_id,
            "requestedStatus": self.requested_status,
            "previousStatus": self.previous_status,
            "returnedStatus": self.returned_status,
            "httpStatus": self.http_status,
            "expectedRevision": self.expected_revision,
            "returnedRevision": self.returned_revision,
            "outcome": self.outcome.as_str(),
            "confirmed": self.confirmed,
            "retryRecommended": self.retry_recommended,
            "diagnostic": self.diagnostic,
        })
    }
}

/// Verifies a WebMCP `update_task_status` HTTP response against the
/// requested status and optional expected revision (HDB-231).
///
/// An HTTP 200 response that still returns the previous (or mismatched)
/// status never confirms the mutation and never schedules an automatic
/// retry.
#[must_use]
pub fn verify_webmcp_status_update(
    task_id: &str,
    requested_status: &str,
    previous_status: Option<&str>,
    http_status: u16,
    returned_status: Option<&str>,
    expected_revision: Option<&str>,
    returned_revision: Option<&str>,
) -> WebMcpStatusVerification {
    let (outcome, confirmed, diagnostic) = if !(200..300).contains(&http_status) {
        (
            WebMcpMutationOutcome::Rejected,
            false,
            format!(
                "Status update for {task_id} was rejected (HTTP {http_status}); requested \"{requested_status}\". Not retried automatically."
            ),
        )
    } else if returned_status != Some(requested_status) {
        let seen = returned_status.unwrap_or("<missing>");
        (
            WebMcpMutationOutcome::UnconfirmedStaleState,
            false,
            format!(
                "Status update for {task_id} is unconfirmed: HTTP {http_status} returned status \"{seen}\" instead of \"{requested_status}\". Verify independently; not retried automatically."
            ),
        )
    } else if let Some(expected) = expected_revision {
        if returned_revision != Some(expected) {
            let seen = returned_revision.unwrap_or("<missing>");
            (
                WebMcpMutationOutcome::UnconfirmedRevisionMismatch,
                false,
                format!(
                    "Status update for {task_id} is unconfirmed: revision mismatch (expected {expected}, got {seen}). Verify independently; not retried automatically."
                ),
            )
        } else {
            (
                WebMcpMutationOutcome::Confirmed,
                true,
                format!(
                    "Status update for {task_id} confirmed as \"{requested_status}\" at revision {expected}."
                ),
            )
        }
    } else {
        (
            WebMcpMutationOutcome::Confirmed,
            true,
            format!("Status update for {task_id} confirmed as \"{requested_status}\"."),
        )
    };

    WebMcpStatusVerification {
        task_id: task_id.to_string(),
        requested_status: requested_status.to_string(),
        previous_status: previous_status.map(str::to_string),
        returned_status: returned_status.map(str::to_string),
        http_status,
        expected_revision: expected_revision.map(str::to_string),
        returned_revision: returned_revision.map(str::to_string),
        outcome,
        confirmed,
        retry_recommended: false,
        diagnostic,
    }
}

/// Every MCP tool of the pinned catalog, mapped to its capability.
/// Declared tools (the pilots `task_list`/`task_edit` in
/// [`PILOT_CAPABILITIES`] and the coordination tools in
/// [`COORDINATION_CAPABILITIES`]) are intentionally absent here.
const MCP_MAPPINGS: &[McpMapping] = &[
    mcp(
        "get_backlog_instructions",
        "instructions.get",
        "instructions [guide]",
        &["instructions"],
        "",
    ),
    mcp(
        "task_create",
        "task.create",
        "task create <title> [options]",
        &["task", "create"],
        "create_task",
    ),
    mcp(
        "task_search",
        "task.search",
        "search [query] [options]",
        &["search"],
        "search_tasks",
    ),
    mcp(
        "board_cards",
        "task.board-cards",
        "task board-cards [options]",
        &["task", "board-cards"],
        "board_cards",
    ),
    mcp(
        "history_tasks",
        "task.history-tasks",
        "task history-tasks [options]",
        &["task", "history-tasks"],
        "history_tasks",
    ),
    mcp(
        "task_view",
        "task.view",
        "task view <id> [options]",
        &["task", "view"],
        "",
    ),
    mcp(
        "task_explain_eligibility",
        "task.explain",
        "task explain <id> [options]",
        &["task", "explain"],
        "",
    ),
    mcp(
        "task_ask",
        "task.ask",
        "task ask <id> <question>",
        &["task", "ask"],
        "",
    ),
    mcp(
        "task_answer",
        "task.answer",
        "task answer <id> <n> <answer>",
        &["task", "answer"],
        "",
    ),
    mcp(
        "task_promote_answer",
        "task.promote-answer",
        "task promote-answer <id> <n>",
        &["task", "promote-answer"],
        "",
    ),
    mcp(
        "task_archive",
        "task.archive",
        "task archive <id>",
        &["task", "archive"],
        "",
    ),
    mcp(
        "task_delete",
        "task.delete",
        "task delete <id>",
        &["task", "delete"],
        "",
    ),
    mcp(
        "task_restore",
        "task.restore",
        "task restore <id>",
        &["task", "restore"],
        "",
    ),
    mcp(
        "milestone_list",
        "milestone.list",
        "milestone list",
        &["milestone", "list"],
        "",
    ),
    mcp(
        "milestone_add",
        "milestone.add",
        "milestone add <title> [options]",
        &["milestone", "add"],
        "",
    ),
    mcp(
        "milestone_rename",
        "milestone.rename",
        "milestone rename <idOrTitle> <title>",
        &["milestone", "rename"],
        "",
    ),
    mcp(
        "milestone_remove",
        "milestone.remove",
        "milestone remove <id>",
        &["milestone", "remove"],
        "",
    ),
    mcp(
        "milestone_archive",
        "milestone.archive",
        "milestone archive <id>",
        &["milestone", "archive"],
        "",
    ),
    mcp("definition_of_done_defaults_get", "dod.get", "", &[], ""),
    mcp(
        "definition_of_done_defaults_upsert",
        "dod.upsert",
        "",
        &[],
        "",
    ),
    mcp(
        "document_list",
        "doc.list",
        "doc list [options]",
        &["doc", "list"],
        "",
    ),
    mcp(
        "document_view",
        "doc.view",
        "doc view <id> [options]",
        &["doc", "view"],
        "",
    ),
    mcp(
        "document_create",
        "doc.create",
        "doc create <title> [options]",
        &["doc", "create"],
        "",
    ),
    mcp(
        "document_update",
        "doc.update",
        "doc update <id> [options]",
        &["doc", "update"],
        "",
    ),
    mcp(
        "document_archive",
        "doc.archive",
        "doc archive <id>",
        &["doc", "archive"],
        "",
    ),
    mcp(
        "document_restore",
        "doc.restore",
        "doc restore <id>",
        &["doc", "restore"],
        "",
    ),
    mcp(
        "document_delete",
        "doc.delete",
        "doc delete <id>",
        &["doc", "delete"],
        "",
    ),
    mcp(
        "document_search",
        "doc.search",
        "doc search <query> [options]",
        &["doc", "search"],
        "",
    ),
    mcp(
        "decision_list",
        "decision.list",
        "decision list [options]",
        &["decision", "list"],
        "",
    ),
    mcp(
        "decision_view",
        "decision.view",
        "decision view <id> [options]",
        &["decision", "view"],
        "",
    ),
    mcp(
        "decision_create",
        "decision.create",
        "decision create <title> [options]",
        &["decision", "create"],
        "",
    ),
    mcp(
        "decision_update",
        "decision.update",
        "decision edit <id> [options]",
        &["decision", "edit"],
        "",
    ),
    mcp(
        "task_evidence_list",
        "evidence.list",
        "task evidence list <id>",
        &["task", "evidence"],
        "",
    ),
    mcp(
        "task_evidence_add",
        "evidence.add",
        "task evidence add <id> [options]",
        &["task", "evidence"],
        "",
    ),
    mcp(
        "task_evidence_accept",
        "evidence.accept",
        "task evidence accept <id> --accept-by <actor>",
        &["task", "evidence"],
        "",
    ),
    mcp(
        "task_semantic_explain",
        "task.semantic-explain",
        "task semantic-explain <id> [options]",
        &["task", "semantic-explain"],
        "",
    ),
    mcp(
        "task_context_capsule",
        "context.capsule",
        "context <id> [options]",
        &["context"],
        "",
    ),
    mcp(
        "context_bootstrap",
        "context.bootstrap",
        "context bootstrap [options]",
        &["context", "bootstrap"],
        "",
    ),
    mcp(
        "task_change_preview",
        "change.preview",
        "task change preview --actor <a> --input <file>",
        &["task", "change"],
        "",
    ),
    mcp(
        "task_change_apply",
        "change.apply",
        "task change apply --actor <a> --token <t>",
        &["task", "change"],
        "",
    ),
    mcp(
        "task_change_view",
        "change.view",
        "task change view --actor <a> --token <t>",
        &["task", "change"],
        "",
    ),
    mcp(
        "task_change_draft",
        "change.draft",
        "task change draft --actor <a> --token <t> --task <id>",
        &["task", "change"],
        "",
    ),
    mcp(
        "task_change_redo",
        "change.redo",
        "task change redo --actor <a> --token <t>",
        &["task", "change"],
        "",
    ),
    mcp(
        "task_change_withdraw",
        "change.withdraw",
        "task change withdraw --actor <a> --token <t>",
        &["task", "change"],
        "",
    ),
    mcp(
        "task_review_open",
        "review.open",
        "review open <id> --actor <a>",
        &["review"],
        "",
    ),
    mcp(
        "task_review_verdict",
        "review.verdict",
        "review verdict <id> --actor <a> --verdict <v> --reason <text>",
        &["review"],
        "",
    ),
    mcp(
        "task_review_show",
        "review.show",
        "review show <id>",
        &["review"],
        "",
    ),
    mcp(
        "capabilities_discover",
        "capabilities.discover",
        "capabilities discover [options]",
        &["capabilities", "discover"],
        "",
    ),
    mcp(
        "capabilities_describe",
        "capabilities.describe",
        "capabilities describe <id> [options]",
        &["capabilities", "describe"],
        "",
    ),
];

/// Permission, effects and idempotency overrides where the pinned
/// annotations do not tell the whole story. `task_evidence_list` is a
/// pure read although its pinned annotation only denies destruction.
fn permission_override(tool: &str) -> Option<(Permission, &'static str, bool)> {
    match tool {
        "task_evidence_list" => Some((Permission::Read, "read-only", true)),
        _ => None,
    }
}

/// Derives permission, effects and idempotency from the pinned MCP
/// annotations: read-only tools need the read permission and are
/// idempotent; destructive tools change records destructively;
/// idempotent writes repeat safely.
fn classify(entry: &Value) -> (Permission, &'static str, bool) {
    let annotations = entry.get("annotations").cloned().unwrap_or(Value::Null);
    let flag = |name: &str| annotations.get(name).and_then(Value::as_bool) == Some(true);
    if let Some(override_) = permission_override(
        entry
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ) {
        return override_;
    }
    if flag("readOnlyHint") {
        (Permission::Read, "read-only", true)
    } else if flag("destructiveHint") {
        (Permission::Write, "destructive", flag("idempotentHint"))
    } else {
        (Permission::Write, "write", flag("idempotentHint"))
    }
}

/// Input contract overrides for the tools whose schema is
/// generated from the project configuration at runtime
/// (`mcp::schemas`), so the pinned asset carries no schema for
/// them, except the declared tools: `task_list`, `task_edit` and
/// the coordination MCP tools derive their input contract from
/// their single declaration and must not reappear here. These
/// mirror the generators; the detector test compares them
/// against the live `tools/list` schemas and fails on any drift.
/// Property names are configuration-independent (only enum values
/// follow the configuration).
fn dynamic_input_override(
    tool: &str,
) -> Option<(&'static [&'static str], &'static [&'static str])> {
    match tool {
        "task_create" => Some((
            &["title"],
            &[
                "acceptanceCriteria",
                "assignee",
                "definitionOfDoneAdd",
                "dependencies",
                "description",
                "disableDefinitionOfDoneDefaults",
                "documentation",
                "dueDate",
                "finalSummary",
                "idempotency_key",
                "intentKey",
                "labels",
                "milestone",
                "modifiedFiles",
                "ordinal",
                "parentTaskId",
                "priority",
                "references",
                "status",
                "title",
                "type",
            ],
        )),
        "board_cards" => Some((&[], &["after", "limit", "statusId"])),
        "history_tasks" => Some((
            &[],
            &[
                "after",
                "assignee",
                "from",
                "limit",
                "milestone",
                "q",
                "scope",
                "tag",
                "tzOffsetMinutes",
                "unknownDate",
                "until",
            ],
        )),
        "task_search" => Some((
            &[],
            &[
                "limit",
                "modifiedFiles",
                "priority",
                "query",
                "status",
                "type",
            ],
        )),
        _ => None,
    }
}

/// Output summary by effect class.
fn output_summary(effects: &str) -> String {
    match effects {
        "read-only" => "Read-only result; no record changes.".to_string(),
        "destructive" => {
            "Removal result; references to the removed record are cleaned.".to_string()
        }
        _ => "The handling surface result for the applied change.".to_string(),
    }
}

/// Reads a string array field of a schema object, sorted for stable
/// documents and contract comparisons.
fn schema_strings(schema: &Value, key: &str) -> Vec<String> {
    let mut values: Vec<String> = schema
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    values.sort();
    values.dedup();
    values
}

/// Builds one catalog entry from its single declaration
/// (pilots, HDB-123; coordination, HDB-145). Required and base
/// property names come from the declared schema generator run
/// with the default configuration, the same generator the MCP
/// surface announces and validates with. An empty surface alias
/// declares absence on that surface, so the entry carries no
/// handle there.
fn pilot_capability(pilot: &PilotCapability) -> Capability {
    let schema = (pilot.schema)(&BacklogConfig::default());
    let mut description = pilot.description.to_string();
    if let Some(note) = pilot.webmcp_note {
        description.push_str(note);
    }
    Capability {
        id: pilot.id,
        title: pilot.title.to_string(),
        description,
        permission: pilot.permission,
        effects: pilot.effects,
        offline: true,
        idempotent: pilot.idempotent,
        cli: Some(CliHandle {
            command: pilot.cli_command,
            help: pilot.cli_help,
        }),
        mcp_tool: (!pilot.mcp_tool.is_empty()).then_some(pilot.mcp_tool),
        webmcp_tool: (!pilot.webmcp_tool.is_empty()).then_some(pilot.webmcp_tool),
        required: schema_strings(&schema, "required"),
        properties: schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|object| {
                let mut names: Vec<String> = object.keys().cloned().collect();
                names.sort();
                names
            })
            .unwrap_or_default(),
        conditional_properties: pilot
            .conditional_properties
            .iter()
            .map(|value| value.to_string())
            .collect(),
        conditional_note: (!pilot.conditional_properties.is_empty())
            .then(|| pilot.conditional_note.to_string()),
        output: pilot
            .output
            .map(str::to_string)
            .unwrap_or_else(|| output_summary(pilot.effects)),
    }
}

/// Builds the catalog from the pinned MCP metadata plus the CLI-only
/// capabilities. MCP entries keep the pinned description and schema
/// requirements; classification comes from the pinned annotations
/// unless a documented override applies. Declared entries (pilots
/// and coordination) come from their single declaration instead of
/// the pinned asset.
fn build_catalog() -> Vec<Capability> {
    let parsed: Value = serde_json::from_str(MCP_TOOLS_ASSET).unwrap_or_else(|_| json!({}));
    let tools = parsed
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut catalog: Vec<Capability> = Vec::new();
    for mapping in MCP_MAPPINGS {
        let Some(entry) = tools
            .iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(mapping.tool))
        else {
            continue;
        };
        let (permission, effects, idempotent) = classify(entry);
        let annotations = entry.get("annotations").cloned().unwrap_or(Value::Null);
        let title = annotations
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(mapping.tool)
            .to_string();
        let description = entry
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let schema = entry.get("schema").cloned().unwrap_or_else(|| json!({}));
        let (required, properties) = match dynamic_input_override(mapping.tool) {
            Some((required, properties)) => (
                required.iter().map(|value| value.to_string()).collect(),
                properties.iter().map(|value| value.to_string()).collect(),
            ),
            None => (
                schema_strings(&schema, "required"),
                schema
                    .get("properties")
                    .and_then(Value::as_object)
                    .map(|object| {
                        let mut names: Vec<String> = object.keys().cloned().collect();
                        names.sort();
                        names
                    })
                    .unwrap_or_default(),
            ),
        };
        catalog.push(Capability {
            id: mapping.id,
            title,
            description,
            permission,
            effects,
            offline: true,
            idempotent,
            cli: (!mapping.cli_command.is_empty()).then_some(CliHandle {
                command: mapping.cli_command,
                help: mapping.cli_help,
            }),
            mcp_tool: Some(mapping.tool),
            webmcp_tool: (!mapping.webmcp_tool.is_empty()).then_some(mapping.webmcp_tool),
            required,
            properties,
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: output_summary(effects),
        });
    }
    catalog.extend(PILOT_CAPABILITIES.iter().map(pilot_capability));
    catalog.extend(COORDINATION_CAPABILITIES.iter().map(pilot_capability));
    catalog.extend(cli_only_capabilities());
    catalog.sort_by(|left, right| left.id.cmp(right.id));
    catalog
}

/// Capabilities only the CLI implements. Absent on MCP and WebMCP by
/// declaration; discovery on those surfaces must not announce them.
fn cli_only_capabilities() -> Vec<Capability> {
    vec![
        Capability {
            id: "context.explain",
            title: "Explain Project Resolution".to_string(),
            description: "Explain how the working directory resolves to a project (origin, scope and repository facts) without opening anything for writing.".to_string(),
            permission: Permission::Read,
            effects: "read-only",
            offline: true,
            idempotent: true,
            cli: Some(CliHandle {
                command: "context explain [options]",
                help: &["context", "explain"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: Vec::new(),
            properties: vec!["cwd".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: output_summary("read-only"),
        },
        Capability {
            id: "watch.feed",
            title: "Wake Feed".to_string(),
            description: "Emit typed wake events (dependency resolved, question pending, review pending, reservation changed) as NDJSON with a resume cursor, filtered by actor identity before delivery. One-shot or following, with the daemon stopped or running; receiving a wake never reserves the task. Only the feed state under <backlog>/.work/wake-feed.json is persisted, so cursors resume across runs; tasks, drafts and claims are never written.".to_string(),
            permission: Permission::Read,
            effects: "read-only",
            offline: true,
            idempotent: true,
            cli: Some(CliHandle {
                command: "watch --actor <actor> --json [options]",
                help: &["watch"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["actor".to_string()],
            properties: vec![
                "actor".to_string(),
                "cursor".to_string(),
                "follow".to_string(),
                "json".to_string(),
            ],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: output_summary("read-only"),
        },
        Capability {
            id: "task.why",
            title: "Explain Next Work".to_string(),
            description: "Explain why one task is or is not the next eligible work, with rank and tie-break keys.".to_string(),
            permission: Permission::Read,
            effects: "read-only",
            offline: true,
            idempotent: true,
            cli: Some(CliHandle {
                command: "task why <id> [options]",
                help: &["task", "why"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["id".to_string()],
            properties: vec!["actor".to_string(), "id".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: output_summary("read-only"),
        },
        Capability {
            id: "sync.run",
            title: "Synchronize Previewed Change".to_string(),
            description: "Synchronize a previewed task change under a mode policy (manual, assisted, automatic or offline): preview first, publish only what the mode, source policy and specific decision grants allow, and never publish a decision involuntarily. Conflicts keep their preserved candidates; resolving them stays the explicit change path.".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: true,
            idempotent: false,
            cli: Some(CliHandle {
                command: "sync [options]",
                help: &["sync"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["actor".to_string(), "token".to_string()],
            properties: vec![
                "actor".to_string(),
                "all".to_string(),
                "allow".to_string(),
                "authorizeAcceptCriteria".to_string(),
                "authorizeChangeCriteria".to_string(),
                "authorizeDelete".to_string(),
                "dryRun".to_string(),
                "mode".to_string(),
                "now".to_string(),
                "source".to_string(),
                "token".to_string(),
                "tokenFor".to_string(),
                "workspaceFile".to_string(),
                "yes".to_string(),
            ],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "Per-item sync dispositions (publish, would-publish, preview-only, holds and retained conflicts) with the summary counts and the HDB-108 presentation states (prepared, applied_local, pending_remote, confirmed_by_receipt) under presentation.items[].state; local receipts prove local writes only, so local runs stay pending remote confirmation; a dry run writes nothing.".to_string(),
        },
        Capability {
            id: "personal_remote.add",
            title: "Add Personal Remote".to_string(),
            description: "Register a named personal Boards remote in the per-user registry (URL, optional CA bundle and token variable name only; never a secret, and never the team-server profiles file). Repeating the identical definition converges; repointing the name elsewhere is refused.".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: true,
            idempotent: true,
            cli: Some(CliHandle {
                command: "remote add <name> <url>",
                help: &["remote", "add"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["name".to_string(), "url".to_string()],
            properties: vec!["actor".to_string(), "caCert".to_string(), "name".to_string(), "ref".to_string(), "tokenEnv".to_string(), "url".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "The stored remote definition (name, server, selected space, ref, local path) in text or JSON; no credential material is ever stored or printed.".to_string(),
        },
        Capability {
            id: "personal_remote.list",
            title: "List Personal Remotes".to_string(),
            description: "List the personal remotes registry in text or JSON, with each remote's selected space and bound local path.".to_string(),
            permission: Permission::Read,
            effects: "read-only",
            offline: true,
            idempotent: true,
            cli: Some(CliHandle {
                command: "remote list",
                help: &["remote", "list"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: Vec::new(),
            properties: vec!["json".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "One line or JSON object per remote (name, server, space, ref, local path).".to_string(),
        },
        Capability {
            id: "personal_remote.clone",
            title: "Clone Personal Space".to_string(),
            description: "Clone or resume a local copy of a discovered Boards space without Git: selects exactly one space, downloads its sources page by page with per-source coverage, materializes the initial copy, then previews associations to existing catalogued directories (confirmation writes only the association, never into the directories).".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: false,
            idempotent: true,
            cli: Some(CliHandle {
                command: "clone <remote>/<space>",
                help: &["clone"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["remote".to_string(), "space".to_string()],
            properties: vec!["actor".to_string(), "into".to_string(), "json".to_string(), "offline".to_string(), "tokenEnv".to_string(), "yes".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "Per-source coverage (applied events, cursor advance, coverage, needsRebuild), materialized items, the association preview and whether associations were confirmed.".to_string(),
        },
        Capability {
            id: "personal_remote.status",
            title: "Personal Remote Status".to_string(),
            description: "Offline status of a personal remote: local pending items, staged-not-integrated items, retained conflicts, last remote observed revision and its age, with sync_presentation states in text and JSON. Opens no network connection.".to_string(),
            permission: Permission::Read,
            effects: "read-only",
            offline: true,
            idempotent: true,
            cli: Some(CliHandle {
                command: "remote status <remote>",
                help: &["remote", "status"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["remote".to_string()],
            properties: vec!["json".to_string(), "path".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "Cursor and observed revision/age, ahead/behind/conflicted/agreed item ids, and presentation.items[] states identical in text and JSON.".to_string(),
        },
        Capability {
            id: "personal_remote.fetch",
            title: "Fetch Personal Remote".to_string(),
            description: "Stage paged downloads from a personal remote and advance the cursor in the local sync store without modifying the working tree. A dry run previews the whole paged download and persists nothing; explicit offline fails typed without opening the network.".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: false,
            idempotent: true,
            cli: Some(CliHandle {
                command: "fetch <remote>",
                help: &["fetch"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["remote".to_string()],
            properties: vec!["actor".to_string(), "dryRun".to_string(), "json".to_string(), "mode".to_string(), "offline".to_string(), "tokenEnv".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "Fetch report (applied, tombstones, duplicates, cursor before/after, coverage, needsRebuild) in text or JSON.".to_string(),
        },
        Capability {
            id: "personal_remote.pull",
            title: "Pull Personal Remote".to_string(),
            description: "Fetch, then integrate staged events through the field merge: independent fields converge, conflicts stay retained with their preserved candidate and are never published, staged-only items materialize. Assisted mode integrates only allow-listed ids; a dry run writes nothing.".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: false,
            idempotent: true,
            cli: Some(CliHandle {
                command: "pull <remote>",
                help: &["pull"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["remote".to_string()],
            properties: vec!["actor".to_string(), "allow".to_string(), "dryRun".to_string(), "json".to_string(), "mode".to_string(), "offline".to_string(), "path".to_string(), "tokenEnv".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "Converged, conflict-retained and materialized item ids plus the integrated cursor sequence, in text or JSON.".to_string(),
        },
        Capability {
            id: "personal_remote.push",
            title: "Push Personal Remote".to_string(),
            description: "Publish pending board items (never code, never conflict-retained items) as one content-derived idempotent batch. Confirmation is reported only from the remote receipt; repeating the same push recovers the original receipt without duplicating events.".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: false,
            idempotent: true,
            cli: Some(CliHandle {
                command: "push <remote>",
                help: &["push"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["remote".to_string()],
            properties: vec!["actor".to_string(), "dryRun".to_string(), "json".to_string(), "offline".to_string(), "path".to_string(), "tokenEnv".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "Published item ids and, only with remote confirmation, the receipt (idempotency key, generation, sequences, confirmed state); otherwise pending ids with no receipt.".to_string(),
        },
        Capability {
            id: "personal_remote.sync",
            title: "Sync Personal Remote".to_string(),
            description: "Chain fetch, pull and push for one personal remote with a result per stage and no fictitious cross-server atomicity: a failed stage preserves pending work and the staged replica of completed stages.".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: false,
            idempotent: true,
            cli: Some(CliHandle {
                command: "remote sync <remote>",
                help: &["remote", "sync"],
            }),
            mcp_tool: None,
            webmcp_tool: None,
            required: vec!["remote".to_string()],
            properties: vec!["actor".to_string(), "dryRun".to_string(), "json".to_string(), "mode".to_string(), "offline".to_string(), "path".to_string(), "tokenEnv".to_string()],
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: "Per-stage results (fetch report, pull outcome, push receipt or pending) with an overall ok flag, in text or JSON.".to_string(),
        },
    ]
}

/// Returns the full versioned catalog, sorted by capability id.
#[must_use]
pub fn catalog() -> &'static Vec<Capability> {
    static CATALOG: OnceLock<Vec<Capability>> = OnceLock::new();
    CATALOG.get_or_init(build_catalog)
}

/// Finds one capability by its stable identifier.
#[must_use]
pub fn find_capability(id: &str) -> Option<&'static Capability> {
    catalog().iter().find(|capability| capability.id == id)
}

/// The MCP annotation object one capability implies: read-only
/// behavior, destructive behavior and safe repetition, spelled
/// out as explicit booleans. Discovery documents carry it next to
/// `permission`, `effects` and `idempotent`, and every announced
/// MCP or WebMCP tool must publish exactly these hints.
#[must_use]
pub fn expected_annotations(capability: &Capability) -> Value {
    json!({
        "readOnlyHint": capability.effects == "read-only",
        "destructiveHint": capability.effects == "destructive",
        "idempotentHint": capability.idempotent,
    })
}

/// Compares one announced annotation object against the hints a
/// capability implies, naming every missing or discrepant hint.
fn check_annotation_hints(
    surface_label: &str,
    tool_name: &str,
    capability_id: &str,
    annotations: Option<&Value>,
    capability: &Capability,
    conflicts: &mut Vec<String>,
) {
    let expected = expected_annotations(capability);
    let Some(annotations) = annotations else {
        conflicts.push(format!(
            "{surface_label} tool '{tool_name}' ({capability_id}) publishes no annotations"
        ));
        return;
    };
    for hint in ["readOnlyHint", "destructiveHint", "idempotentHint"] {
        match annotations.get(hint).and_then(Value::as_bool) {
            Some(actual) if Some(actual) == expected.get(hint).and_then(Value::as_bool) => {}
            Some(actual) => conflicts.push(format!(
                "{surface_label} tool '{tool_name}' ({capability_id}) publishes {hint}={actual}, expected {}",
                expected[hint]
            )),
            None => conflicts.push(format!(
                "{surface_label} tool '{tool_name}' ({capability_id}) does not publish {hint}"
            )),
        }
    }
}

/// Annotation conflicts between the catalog and its announcements,
/// computed over explicit inputs so tests can feed synthetic
/// drift: every MCP tool of a capability and every WebMCP
/// descriptor must publish the three hints the capability implies,
/// every catalog WebMCP alias must have a descriptor, no announced
/// MCP or WebMCP tool may lack a declaring capability, and every
/// inline workspace tool (which no catalog capability declares)
/// must still publish the three hints explicitly.
fn annotation_conflicts_in(
    capabilities: &[Capability],
    mcp_annotations: &std::collections::BTreeMap<String, Value>,
    webmcp_annotations: &std::collections::BTreeMap<String, Value>,
    workspace_annotations: &std::collections::BTreeMap<String, Value>,
) -> Vec<String> {
    let mut conflicts = Vec::new();
    for capability in capabilities {
        if let Some(tool) = capability.mcp_tool {
            check_annotation_hints(
                "mcp",
                tool,
                capability.id,
                mcp_annotations.get(tool),
                capability,
                &mut conflicts,
            );
        }
        if let Some(tool) = capability.webmcp_tool {
            check_annotation_hints(
                "webmcp",
                tool,
                capability.id,
                webmcp_annotations.get(tool),
                capability,
                &mut conflicts,
            );
        }
    }
    for tool in webmcp_annotations.keys() {
        if !capabilities
            .iter()
            .any(|capability| capability.webmcp_tool == Some(tool.as_str()))
        {
            conflicts.push(format!(
                "webmcp tool '{tool}' publishes annotations but no catalog capability declares it"
            ));
        }
    }
    for tool in mcp_annotations.keys() {
        if !capabilities
            .iter()
            .any(|capability| capability.mcp_tool == Some(tool.as_str()))
        {
            conflicts.push(format!(
                "mcp tool '{tool}' publishes annotations but no catalog capability declares it"
            ));
        }
    }
    for (tool, annotations) in workspace_annotations {
        for hint in ["readOnlyHint", "destructiveHint", "idempotentHint"] {
            if annotations.get(hint).and_then(Value::as_bool).is_none() {
                conflicts.push(format!("workspace tool '{tool}' does not publish {hint}"));
            }
        }
    }
    conflicts
}

/// Verifies that every MCP and WebMCP announcement carries the
/// annotations its catalog capability implies. An empty result
/// means the pinned MCP asset, the pilot announcements and the
/// WebMCP descriptors all agree with `describe`; any missing or
/// discrepant hint is named here so the catalog check fails by
/// tool instead of passing silently.
#[must_use]
pub fn annotation_conflicts() -> Vec<String> {
    let parsed: Value = serde_json::from_str(MCP_TOOLS_ASSET).unwrap_or_else(|_| json!({}));
    let mut mcp_annotations = std::collections::BTreeMap::new();
    if let Some(tools) = parsed.get("tools").and_then(Value::as_array) {
        for entry in tools {
            if let Some(name) = entry.get("name").and_then(Value::as_str) {
                mcp_annotations.insert(
                    name.to_string(),
                    entry.get("annotations").cloned().unwrap_or(Value::Null),
                );
            }
        }
    }
    let mut webmcp_annotations = std::collections::BTreeMap::new();
    for descriptor in crate::interfaces::local_api::webmcp::tool_descriptors() {
        if let Some(name) = descriptor.get("name").and_then(Value::as_str) {
            webmcp_annotations.insert(
                name.to_string(),
                descriptor.get("annotations").cloned().unwrap_or(Value::Null),
            );
        }
    }
    let mut workspace_annotations = std::collections::BTreeMap::new();
    let workspace_tools = crate::mcp::tools::list_workspace_tools();
    if let Some(tools) = workspace_tools.get("tools").and_then(Value::as_array) {
        for entry in tools {
            if let Some(name) = entry.get("name").and_then(Value::as_str) {
                workspace_annotations.insert(
                    name.to_string(),
                    entry.get("annotations").cloned().unwrap_or(Value::Null),
                );
            }
        }
    }
    annotation_conflicts_in(
        catalog(),
        &mcp_annotations,
        &webmcp_annotations,
        &workspace_annotations,
    )
}

/// Renders the full capability schema document: every catalogued
/// capability in stable id order, with its handles, permission,
/// effects, idempotency, annotations and input contract. This is
/// the single source the committed `capabilities.json` asset is
/// generated from; no hand-maintained list duplicates it.
#[must_use]
pub fn render_capabilities_schema() -> String {
    let capabilities: Vec<Value> = catalog().iter().map(capability_json).collect();
    let document = json!({
        "schemaVersion": CATALOG_SCHEMA_VERSION,
        "kind": "capability-schema",
        "count": capabilities.len(),
        "capabilities": capabilities,
    });
    let mut rendered =
        serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string());
    rendered.push('\n');
    rendered
}

/// Renders `llms.txt` from the catalog: one line per capability
/// with its surfaces, permission, effects, idempotency and
/// annotations, so agent documentation is generated from the same
/// declaration the surfaces announce instead of a second list.
#[must_use]
pub fn render_llms_txt() -> String {
    let capabilities = catalog();
    let reads = capabilities
        .iter()
        .filter(|capability| capability.permission == Permission::Read)
        .count();
    let mut out = String::new();
    out.push_str("# Hodei Boards - agent capabilities\n");
    out.push('\n');
    out.push_str(&format!(
        "> Generated from the capability catalog (schemaVersion {}). Regenerate with `hodei-boards capabilities llms > llms.txt` and `hodei-boards capabilities schema > crates/hodei-boards/assets/capabilities.json`; a test fails when either committed file drifts from the catalog.\n",
        CATALOG_SCHEMA_VERSION
    ));
    out.push('\n');
    out.push_str(&format!(
        "{} capabilities ({} read, {} write). Every entry names its permission, effects, idempotency and published annotations (readOnlyHint, destructiveHint, idempotentHint); mutating MCP tools accept an `idempotency_key` for safe retries.\n",
        capabilities.len(),
        reads,
        capabilities.len() - reads
    ));
    out.push_str("\n## Capabilities\n\n");
    for capability in capabilities {
        let mut handles: Vec<String> = Vec::new();
        if let Some(cli) = capability.cli {
            handles.push(format!("CLI `{}`", cli.command));
        }
        if let Some(tool) = capability.mcp_tool {
            handles.push(format!("MCP `{tool}`"));
        }
        if let Some(tool) = capability.webmcp_tool {
            handles.push(format!("WebMCP `{tool}`"));
        }
        out.push_str(&format!(
            "- `{}` - {}: {} Permission: {}; effects: {}; idempotent: {}; annotations: readOnlyHint={}, destructiveHint={}, idempotentHint={}; surfaces: {}.\n",
            capability.id,
            capability.title,
            capability.description,
            capability.permission.as_str(),
            capability.effects,
            capability.idempotent,
            capability.effects == "read-only",
            capability.effects == "destructive",
            capability.idempotent,
            handles.join(", ")
        ));
    }
    out
}

/// One discovery or description request: who asks (actor name and the
/// permission the actor presents), on which surface, at which catalog
/// version, in which serving profile. Enforcement stays in each
/// surface; discovery only reports against this presented context.
#[derive(Debug, Clone)]
pub struct DiscoveryRequest {
    /// Declared actor name, echoed back in documents.
    pub actor: Option<String>,
    /// Permission set the actor presents; `None` means the full local
    /// set (`read` and `write`) in the local profile.
    pub presented: Option<Permission>,
    /// Surface to filter by; `None` announces every surface handle.
    pub surface: Option<Surface>,
    /// Requested catalog version.
    pub version: u32,
    /// Serving profile of the asking process.
    pub profile: Profile,
}

impl DiscoveryRequest {
    /// Builds a request for the current catalog version.
    #[must_use]
    pub fn new(profile: Profile) -> Self {
        Self {
            actor: None,
            presented: None,
            surface: None,
            version: CATALOG_SCHEMA_VERSION,
            profile,
        }
    }

    /// Effective permissions after the profile gate: hosted mode
    /// grants nothing on these local-profile surfaces.
    #[must_use]
    pub fn effective_permissions(&self) -> Vec<Permission> {
        match self.profile {
            Profile::Hosted => Vec::new(),
            Profile::Local => match self.presented {
                Some(permission) => vec![permission],
                None => vec![Permission::Read, Permission::Write],
            },
        }
    }

    /// Whether the requested catalog version is the current one.
    #[must_use]
    pub fn version_supported(&self) -> bool {
        self.version == CATALOG_SCHEMA_VERSION
    }
}

/// Whether a capability has a handler on the requested surface.
fn handles_on(capability: &Capability, surface: Option<Surface>) -> bool {
    match surface {
        None => {
            capability.cli.is_some()
                || capability.mcp_tool.is_some()
                || capability.webmcp_tool.is_some()
        }
        Some(Surface::Cli) => capability.cli.is_some(),
        Some(Surface::Mcp) => capability.mcp_tool.is_some(),
        Some(Surface::WebMcp) => capability.webmcp_tool.is_some(),
    }
}

/// Serializes one capability entry for discovery documents.
fn capability_json(capability: &Capability) -> Value {
    let mut handles = Map::new();
    if let Some(cli) = capability.cli {
        handles.insert("cli".to_string(), json!(cli.command));
    }
    if let Some(tool) = capability.mcp_tool {
        handles.insert("mcp".to_string(), json!(tool));
    }
    if let Some(tool) = capability.webmcp_tool {
        handles.insert("webmcp".to_string(), json!(tool));
    }
    let mut input = json!({
        "required": capability.required,
        "properties": capability.properties,
    });
    if !capability.conditional_properties.is_empty() {
        input["conditionalProperties"] = json!(capability.conditional_properties);
        if let Some(note) = &capability.conditional_note {
            input["conditionalNote"] = json!(note);
        }
    }
    let mut document = json!({
        "id": capability.id,
        "version": CATALOG_SCHEMA_VERSION,
        "title": capability.title,
        "description": capability.description,
        "permission": capability.permission.as_str(),
        "effects": capability.effects,
        "offline": capability.offline,
        "idempotent": capability.idempotent,
        "annotations": expected_annotations(capability),
        "handles": Value::Object(handles),
        "input": input,
        "output": capability.output,
    });
    if let Some(cli) = capability.cli {
        document["cliHelp"] = json!(cli.help);
    }
    document
}

/// Builds the discovery document: only the capabilities available to
/// this actor, surface and version are listed. An unsupported version
/// or a denied profile lists nothing and says why, so callers never
/// mistake an empty answer for an empty catalog.
#[must_use]
pub fn discover(request: &DiscoveryRequest) -> Value {
    let permissions = request.effective_permissions();
    let supported = request.version_supported();
    let listed: Vec<Value> = if supported {
        catalog()
            .iter()
            .filter(|capability| handles_on(capability, request.surface))
            .filter(|capability| permissions.contains(&capability.permission))
            .map(capability_json)
            .collect()
    } else {
        Vec::new()
    };
    let count = listed.len();
    json!({
        "schemaVersion": CATALOG_SCHEMA_VERSION,
        "kind": "capability-discovery",
        "catalogVersion": CATALOG_SCHEMA_VERSION,
        "revision": crate::build_info::GIT_REVISION,
        "actor": request.actor,
        "profile": request.profile.as_str(),
        "requestedVersion": request.version,
        "versionStatus": if supported { "supported" } else { "unsupported" },
        "permissions": permissions.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "surface": request.surface.map(|s| s.as_str()),
        "count": count,
        "capabilities": listed,
        "uncataloguedGaps": uncatalogued_gaps_json(),
    })
}

/// Real CLI command areas that have handlers in this binary but no
/// catalog capability id or surface alias yet (HDB-235). Kept
/// explicit so callers can see the gaps without inventing aliases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UncataloguedGap {
    /// Command area name as exposed by the CLI.
    pub area: &'static str,
    /// Exact existing CLI command path.
    pub cli_command: &'static str,
    /// Factual reason no catalog alias is announced.
    pub reason: &'static str,
}

/// Uncatalogued CLI areas: `work`, `plan`, `execution`, and `fabric`.
pub const UNCATALOGUED_GAPS: &[UncataloguedGap] = &[
    UncataloguedGap {
        area: "work",
        cli_command: "work <subcommand>",
        reason: "CLI handler exists; no catalog capability id or MCP/WebMCP alias is declared.",
    },
    UncataloguedGap {
        area: "plan",
        cli_command: "plan <subcommand>",
        reason: "CLI handler exists; no catalog capability id or MCP/WebMCP alias is declared.",
    },
    UncataloguedGap {
        area: "execution",
        cli_command: "task execution <operation> <id>",
        reason: "CLI handler exists; no catalog capability id or MCP/WebMCP alias is declared.",
    },
    UncataloguedGap {
        area: "fabric",
        cli_command: "task fabric <operation> <id>",
        reason: "CLI handler exists; no catalog capability id or MCP/WebMCP alias is declared.",
    },
];

/// Returns the explicit inventory of uncatalogued CLI areas.
#[must_use]
pub fn uncatalogued_gaps() -> &'static [UncataloguedGap] {
    UNCATALOGUED_GAPS
}

fn uncatalogued_gaps_json() -> Value {
    Value::Array(
        UNCATALOGUED_GAPS
            .iter()
            .map(|gap| {
                json!({
                    "area": gap.area,
                    "cliCommand": gap.cli_command,
                    "reason": gap.reason,
                })
            })
            .collect(),
    )
}

/// Active surface handler registry used to cross-check catalog
/// declarations against handlers actually registered at runtime
/// (HDB-235). Removing a handler from this registry causes discovery
/// to omit the capability and registry description to return
/// `unavailable` with reason `handler-unavailable`.
#[derive(Debug, Clone, Default)]
pub struct HandlerRegistry {
    registered: std::collections::HashSet<(Surface, &'static str)>,
}

impl HandlerRegistry {
    /// Builds a registry containing every handler declared in the
    /// live catalog.
    #[must_use]
    pub fn from_catalog() -> Self {
        let mut registered = std::collections::HashSet::new();
        for capability in catalog() {
            if let Some(cli) = capability.cli {
                registered.insert((Surface::Cli, cli.command));
            }
            if let Some(tool) = capability.mcp_tool {
                registered.insert((Surface::Mcp, tool));
            }
            if let Some(tool) = capability.webmcp_tool {
                registered.insert((Surface::WebMcp, tool));
            }
        }
        Self { registered }
    }

    /// Removes one handler handle from a surface registry.
    pub fn remove(&mut self, surface: Surface, handle: &str) -> bool {
        let target = self
            .registered
            .iter()
            .copied()
            .find(|(s, h)| *s == surface && *h == handle);
        match target {
            Some(entry) => self.registered.remove(&entry),
            None => false,
        }
    }

    /// Returns whether a capability has at least one registered
    /// handler on the requested surface.
    #[must_use]
    pub fn has_handler(&self, capability: &Capability, surface: Option<Surface>) -> bool {
        match surface {
            None => {
                capability
                    .cli
                    .is_some_and(|cli| self.registered.contains(&(Surface::Cli, cli.command)))
                    || capability
                        .mcp_tool
                        .is_some_and(|tool| self.registered.contains(&(Surface::Mcp, tool)))
                    || capability
                        .webmcp_tool
                        .is_some_and(|tool| self.registered.contains(&(Surface::WebMcp, tool)))
            }
            Some(Surface::Cli) => capability
                .cli
                .is_some_and(|cli| self.registered.contains(&(Surface::Cli, cli.command))),
            Some(Surface::Mcp) => capability
                .mcp_tool
                .is_some_and(|tool| self.registered.contains(&(Surface::Mcp, tool))),
            Some(Surface::WebMcp) => capability
                .webmcp_tool
                .is_some_and(|tool| self.registered.contains(&(Surface::WebMcp, tool))),
        }
    }
}

/// Availability verdict when crossing catalog declarations with
/// profile, permission, and active handler registration (HDB-235).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAvailability {
    /// Declared, permitted for this actor/profile, and registered.
    Available,
    /// Declared and permitted, but no handler is registered on the
    /// requested surface.
    Unavailable,
    /// Declared, but denied for this profile or presented permission.
    Denied,
    /// Unknown id, unsupported version, or absent from the surface.
    Absent,
}

impl ToolAvailability {
    /// Stable status string used in discovery/description documents.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unavailable => "unavailable",
            Self::Denied => "denied",
            Self::Absent => "absent",
        }
    }
}

/// Result of describing one capability against an active
/// [`HandlerRegistry`].
#[derive(Debug, Clone)]
pub struct RegistryDescription {
    /// Four-way verdict including `unavailable`.
    pub status: ToolAvailability,
    /// Machine-readable reason code.
    pub reason: &'static str,
    /// Versioned description document.
    pub document: Value,
}

/// Discovers capabilities available to `request` after cross-checking
/// each catalog entry against `registry`. Capabilities whose handler
/// was removed are omitted from `capabilities` and reported under
/// `unavailable` with reason `handler-unavailable`.
#[must_use]
pub fn discover_with_registry(request: &DiscoveryRequest, registry: &HandlerRegistry) -> Value {
    let permissions = request.effective_permissions();
    let supported = request.version_supported();
    let mut listed: Vec<Value> = Vec::new();
    let mut unavailable: Vec<Value> = Vec::new();
    if supported {
        for capability in catalog() {
            if !handles_on(capability, request.surface) {
                continue;
            }
            if !permissions.contains(&capability.permission) {
                continue;
            }
            if registry.has_handler(capability, request.surface) {
                listed.push(capability_json(capability));
            } else {
                unavailable.push(json!({
                    "id": capability.id,
                    "status": ToolAvailability::Unavailable.as_str(),
                    "reason": "handler-unavailable",
                    "surface": request.surface.map(Surface::as_str),
                }));
            }
        }
    }
    let count = listed.len();
    json!({
        "schemaVersion": CATALOG_SCHEMA_VERSION,
        "kind": "capability-discovery",
        "catalogVersion": CATALOG_SCHEMA_VERSION,
        "revision": crate::build_info::GIT_REVISION,
        "actor": request.actor,
        "profile": request.profile.as_str(),
        "requestedVersion": request.version,
        "versionStatus": if supported { "supported" } else { "unsupported" },
        "permissions": permissions.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
        "surface": request.surface.map(|s| s.as_str()),
        "count": count,
        "capabilities": listed,
        "unavailable": unavailable,
        "uncataloguedGaps": uncatalogued_gaps_json(),
    })
}

/// Describes one capability for `request` against `registry`.
/// Distinguishes `absent`, `denied`, `unavailable`, and `available`.
#[must_use]
pub fn describe_with_registry(
    id: &str,
    request: &DiscoveryRequest,
    registry: &HandlerRegistry,
) -> RegistryDescription {
    let (status, reason, capability) = match find_capability(id) {
        None => (ToolAvailability::Absent, "unknown-capability", None),
        Some(capability) => {
            if !request.version_supported() {
                (
                    ToolAvailability::Absent,
                    "unsupported-version",
                    Some(capability),
                )
            } else if !handles_on(capability, request.surface) {
                (ToolAvailability::Absent, "not-on-surface", Some(capability))
            } else if request.profile == Profile::Hosted {
                (ToolAvailability::Denied, "hosted-profile", Some(capability))
            } else if !request
                .effective_permissions()
                .contains(&capability.permission)
            {
                (
                    ToolAvailability::Denied,
                    "permission-denied",
                    Some(capability),
                )
            } else if !registry.has_handler(capability, request.surface) {
                (
                    ToolAvailability::Unavailable,
                    "handler-unavailable",
                    Some(capability),
                )
            } else {
                (ToolAvailability::Available, "ok", Some(capability))
            }
        }
    };
    let shown = match status {
        ToolAvailability::Available | ToolAvailability::Denied => capability,
        ToolAvailability::Absent | ToolAvailability::Unavailable => None,
    };
    let document = json!({
        "schemaVersion": CATALOG_SCHEMA_VERSION,
        "kind": "capability-description",
        "catalogVersion": CATALOG_SCHEMA_VERSION,
        "id": id,
        "status": status.as_str(),
        "reason": reason,
        "actor": request.actor,
        "profile": request.profile.as_str(),
        "requestedVersion": request.version,
        "surface": request.surface.map(|s| s.as_str()),
        "capability": shown.map(capability_json),
    });
    RegistryDescription {
        status,
        reason,
        document,
    }
}

/// Context key for [`DiscoveryCache`]: one cached discovery load per
/// `(profile, version, surface, actor, presented)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DiscoveryCacheKey {
    /// Serving profile.
    pub profile: Profile,
    /// Requested catalog version.
    pub version: u32,
    /// Requested surface filter.
    pub surface: Option<Surface>,
    /// Requesting actor identifier.
    pub actor: Option<String>,
    /// Presented permission filter.
    pub presented: Option<Permission>,
}

impl From<&DiscoveryRequest> for DiscoveryCacheKey {
    fn from(request: &DiscoveryRequest) -> Self {
        Self {
            profile: request.profile,
            version: request.version,
            surface: request.surface,
            actor: request.actor.clone(),
            presented: request.presented,
        }
    }
}

/// Single-entry cache keeping one discovery load per profile, version,
/// surface, actor, and permission context, invalidating automatically
/// whenever any part of the context changes (HDB-235).
#[derive(Debug, Clone, Default)]
pub struct DiscoveryCache {
    key: Option<DiscoveryCacheKey>,
    document: Option<Value>,
    loads: usize,
}

impl DiscoveryCache {
    /// Creates an empty discovery cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of discovery evaluations performed since creation.
    #[must_use]
    pub const fn loads(&self) -> usize {
        self.loads
    }

    /// Explicitly invalidates the cached document.
    pub fn invalidate(&mut self) {
        self.key = None;
        self.document = None;
    }

    /// Loads the discovery document for `request` using the full
    /// catalog registry, reusing the cached document when the context
    /// key matches and invalidating on any context change.
    pub fn load(&mut self, request: &DiscoveryRequest) -> &Value {
        let next_key = DiscoveryCacheKey::from(request);
        if self.key.as_ref() != Some(&next_key) || self.document.is_none() {
            self.document = Some(discover(request));
            self.key = Some(next_key);
            self.loads += 1;
        }
        self.document.as_ref().expect("cache populated")
    }

    /// Loads the discovery document for `request` against `registry`,
    /// reusing the cached document when the context key matches and
    /// invalidating on any context change.
    pub fn load_with_registry(
        &mut self,
        request: &DiscoveryRequest,
        registry: &HandlerRegistry,
    ) -> &Value {
        let next_key = DiscoveryCacheKey::from(request);
        if self.key.as_ref() != Some(&next_key) || self.document.is_none() {
            self.document = Some(discover_with_registry(request, registry));
            self.key = Some(next_key);
            self.loads += 1;
        }
        self.document.as_ref().expect("cache populated")
    }
}

/// Verdict of a `describe` answer. `Absent` and `Denied` are distinct
/// outcomes with distinct reasons; conflating them would either leak
/// capabilities the actor may not see or hide tools that exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescribeStatus {
    /// The capability exists and is available to this actor.
    Available,
    /// The capability does not exist for this actor, surface or
    /// version (unknown id, no handler on that surface, or an
    /// unsupported catalog version).
    Absent,
    /// The capability exists but this actor may not use it (hosted
    /// profile, or the presented permission is insufficient).
    Denied,
}

impl DescribeStatus {
    /// Stable status name used in documents and error codes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Absent => "absent",
            Self::Denied => "denied",
        }
    }
}

/// Full result of describing one capability.
#[derive(Debug, Clone)]
pub struct Description {
    /// Three-way verdict.
    pub status: DescribeStatus,
    /// Machine-readable reason: `ok`, `unknown-capability`,
    /// `not-on-surface`, `unsupported-version`, `hosted-profile` or
    /// `permission-denied`.
    pub reason: &'static str,
    /// The versioned description document.
    pub document: Value,
}

/// Describes one capability for this actor, surface and version.
/// Precedence is deliberate: an unknown id is always absent (never
/// denied), a version or surface miss is absent, and only an existing
/// capability the actor may not use is denied.
#[must_use]
pub fn describe(id: &str, request: &DiscoveryRequest) -> Description {
    let (status, reason, capability) = match find_capability(id) {
        None => (DescribeStatus::Absent, "unknown-capability", None),
        Some(capability) => {
            if !request.version_supported() {
                (
                    DescribeStatus::Absent,
                    "unsupported-version",
                    Some(capability),
                )
            } else if !handles_on(capability, request.surface) {
                (DescribeStatus::Absent, "not-on-surface", Some(capability))
            } else if request.profile == Profile::Hosted {
                (DescribeStatus::Denied, "hosted-profile", Some(capability))
            } else if !request
                .effective_permissions()
                .contains(&capability.permission)
            {
                (
                    DescribeStatus::Denied,
                    "permission-denied",
                    Some(capability),
                )
            } else {
                (DescribeStatus::Available, "ok", Some(capability))
            }
        }
    };
    // An absent verdict never carries the entry: the capability does
    // not exist for this actor, surface or version, so there is
    // nothing to hand back. A denied verdict does carry it, which is
    // exactly how denied differs from absent.
    let shown = if status == DescribeStatus::Absent {
        None
    } else {
        capability
    };
    let document = json!({
        "schemaVersion": CATALOG_SCHEMA_VERSION,
        "kind": "capability-description",
        "catalogVersion": CATALOG_SCHEMA_VERSION,
        "id": id,
        "status": status.as_str(),
        "reason": reason,
        "actor": request.actor,
        "profile": request.profile.as_str(),
        "requestedVersion": request.version,
        "surface": request.surface.map(|s| s.as_str()),
        "capability": shown.map(capability_json),
    });
    Description {
        status,
        reason,
        document,
    }
}

/// Renders a discovery document as plain text, one capability per
/// line with its permission, effects and surface handles.
#[must_use]
pub fn render_discover_plain(document: &Value) -> String {
    let mut out = format!(
        "Capabilities catalog v{} for profile {} ({} available, revision {}):\n",
        document
            .get("catalogVersion")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        document
            .get("profile")
            .and_then(Value::as_str)
            .unwrap_or("local"),
        document.get("count").and_then(Value::as_u64).unwrap_or(0),
        document
            .get("revision")
            .and_then(Value::as_str)
            .unwrap_or("unknown"),
    );
    if document.get("versionStatus").and_then(Value::as_str) == Some("unsupported") {
        out.push_str(&format!(
            "Requested version {} is not supported by catalog v{}; nothing is available at that version.\n",
            document.get("requestedVersion").and_then(Value::as_u64).unwrap_or(0),
            CATALOG_SCHEMA_VERSION,
        ));
    }
    if let Some(entries) = document.get("capabilities").and_then(Value::as_array) {
        for entry in entries {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
            let permission = entry
                .get("permission")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let effects = entry
                .get("effects")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let handles = entry
                .get("handles")
                .and_then(Value::as_object)
                .map(|object| {
                    object
                        .iter()
                        .map(|(surface, handle)| {
                            format!("{surface}={}", handle.as_str().unwrap_or_default())
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            out.push_str(&format!("{id}  {permission}  {effects}  [{handles}]\n"));
        }
    }
    out
}

/// Renders a description document as plain text.
#[must_use]
pub fn render_describe_plain(document: &Value) -> String {
    let id = document
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let status = document
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let reason = document
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut out = format!("{id}: {status} ({reason})\n");
    if let Some(entry) = document.get("capability") {
        if !entry.is_null() {
            if let Some(description) = entry.get("description").and_then(Value::as_str) {
                out.push_str(&format!("  {description}\n"));
            }
            if let Some(handles) = entry.get("handles").and_then(Value::as_object) {
                for (surface, handle) in handles {
                    out.push_str(&format!(
                        "  {surface}: {}\n",
                        handle.as_str().unwrap_or_default()
                    ));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_request() -> DiscoveryRequest {
        DiscoveryRequest::new(Profile::Local)
    }

    fn listed_ids(document: &Value) -> Vec<String> {
        document["capabilities"]
            .as_array()
            .expect("capabilities array")
            .iter()
            .filter_map(|entry| entry["id"].as_str().map(str::to_string))
            .collect()
    }

    #[test]
    fn discover_documents_carry_the_build_revision() {
        // HDB-275: the discovery document must carry the same source
        // revision as --version and GET /api/capabilities, so batch
        // manifests can cross every surface by SHA.
        let document = discover(&local_request());
        assert_eq!(document["revision"], json!(crate::build_info::GIT_REVISION));
        let registered = discover_with_registry(&local_request(), &HandlerRegistry::default());
        assert_eq!(
            registered["revision"],
            json!(crate::build_info::GIT_REVISION)
        );
    }

    #[test]
    fn discover_lists_context_explain_and_task_view() {
        let document = discover(&local_request());
        let ids = listed_ids(&document);
        assert!(ids.contains(&"task.view".to_string()), "{ids:?}");
        assert!(ids.contains(&"context.explain".to_string()), "{ids:?}");
        assert!(ids.contains(&"context.capsule".to_string()), "{ids:?}");
        assert!(ids.contains(&"sync.run".to_string()), "{ids:?}");
        assert_eq!(document["schemaVersion"], json!(1));
        assert_eq!(document["count"].as_u64().expect("count"), ids.len() as u64);
    }

    #[test]
    fn discover_on_webmcp_lists_only_the_browser_tools() {
        let mut request = local_request();
        request.surface = Some(Surface::WebMcp);
        let ids = listed_ids(&discover(&request));
        assert_eq!(
            ids,
            [
                "task.board-cards",
                "task.create",
                "task.edit",
                "task.history-tasks",
                "task.search"
            ]
        );
    }

    #[test]
    fn discover_with_read_permission_lists_only_reads() {
        let mut request = local_request();
        request.presented = Some(Permission::Read);
        let document = discover(&request);
        for entry in document["capabilities"].as_array().expect("array") {
            assert_eq!(entry["permission"], json!("read"), "{entry}");
        }
        assert!(!listed_ids(&document).contains(&"task.create".to_string()));
    }

    #[test]
    fn discover_in_hosted_profile_lists_nothing() {
        let document = discover(&DiscoveryRequest::new(Profile::Hosted));
        assert_eq!(document["count"], json!(0));
        assert_eq!(document["permissions"], json!([]));
    }

    #[test]
    fn discover_with_unsupported_version_lists_nothing_and_says_so() {
        let mut request = local_request();
        request.version = CATALOG_SCHEMA_VERSION + 1;
        let document = discover(&request);
        assert_eq!(document["count"], json!(0));
        assert_eq!(document["versionStatus"], json!("unsupported"));
    }

    #[test]
    fn describe_distinguishes_absent_from_denied() {
        let unknown = describe("task.nope", &local_request());
        assert_eq!(unknown.status, DescribeStatus::Absent);
        assert_eq!(unknown.reason, "unknown-capability");
        assert!(unknown.document["capability"].is_null());

        let mut webmcp_request = local_request();
        webmcp_request.surface = Some(Surface::WebMcp);
        let not_on_surface = describe("task.view", &webmcp_request);
        assert_eq!(not_on_surface.status, DescribeStatus::Absent);
        assert_eq!(not_on_surface.reason, "not-on-surface");
        assert!(not_on_surface.document["capability"].is_null());

        let mut read_request = local_request();
        read_request.presented = Some(Permission::Read);
        let denied = describe("task.create", &read_request);
        assert_eq!(denied.status, DescribeStatus::Denied);
        assert_eq!(denied.reason, "permission-denied");
        assert_eq!(denied.document["capability"]["id"], json!("task.create"));

        let available = describe("task.view", &local_request());
        assert_eq!(available.status, DescribeStatus::Available);
        assert_eq!(available.reason, "ok");
    }

    #[test]
    fn describe_in_hosted_profile_denies_known_but_absents_unknown() {
        let hosted = DiscoveryRequest::new(Profile::Hosted);
        let known = describe("task.view", &hosted);
        assert_eq!(known.status, DescribeStatus::Denied);
        assert_eq!(known.reason, "hosted-profile");
        let unknown = describe("task.nope", &hosted);
        assert_eq!(unknown.status, DescribeStatus::Absent);
        assert_eq!(unknown.reason, "unknown-capability");
    }

    #[test]
    fn describe_with_unsupported_version_is_absent() {
        let mut request = local_request();
        request.version = CATALOG_SCHEMA_VERSION + 1;
        let described = describe("task.view", &request);
        assert_eq!(described.status, DescribeStatus::Absent);
        assert_eq!(described.reason, "unsupported-version");
    }

    #[test]
    fn pilot_declarations_are_unique_and_collision_free() {
        let mut ids = std::collections::HashSet::new();
        let mut tools = std::collections::HashSet::new();
        let mut webmcp_tools = std::collections::HashSet::new();
        for pilot in PILOT_CAPABILITIES {
            assert!(ids.insert(pilot.id), "duplicate pilot id {}", pilot.id);
            assert!(
                tools.insert(pilot.mcp_tool),
                "duplicate pilot alias {}",
                pilot.mcp_tool
            );
            if !pilot.webmcp_tool.is_empty() {
                assert!(
                    webmcp_tools.insert(pilot.webmcp_tool),
                    "duplicate pilot webmcp alias {}",
                    pilot.webmcp_tool
                );
            }
            assert_eq!(pilot.version, CATALOG_SCHEMA_VERSION, "{}", pilot.id);
            // A pilot must not also be declared through the old
            // two-path mapping or the dynamic override list.
            assert!(
                !MCP_MAPPINGS
                    .iter()
                    .any(|mapping| mapping.id == pilot.id || mapping.tool == pilot.mcp_tool),
                "{} still declared in MCP_MAPPINGS",
                pilot.id
            );
            assert!(
                dynamic_input_override(pilot.mcp_tool).is_none(),
                "{} still declared in dynamic_input_override",
                pilot.id
            );
            // Declared conditional properties are real schema
            // differences: absent from the base generation and
            // present once projects are configured.
            let base = (pilot.schema)(&BacklogConfig::default());
            let base_properties: std::collections::HashSet<&str> = base["properties"]
                .as_object()
                .expect("schema properties")
                .keys()
                .map(String::as_str)
                .collect();
            for conditional in pilot.conditional_properties {
                assert!(
                    !base_properties.contains(conditional),
                    "{conditional} must not be in the base schema of {}",
                    pilot.id
                );
            }
            let mut with_projects = BacklogConfig::default();
            with_projects.projects = Some(vec!["Core".to_string()]);
            let generated = (pilot.schema)(&with_projects);
            for conditional in pilot.conditional_properties {
                assert!(
                    generated["properties"].get(*conditional).is_some(),
                    "{conditional} missing from {} schema with projects",
                    pilot.id
                );
            }
        }
        assert_eq!(ids.len(), 2, "the pilot is exactly task.list/task.edit");
    }

    #[test]
    fn pilot_catalog_entries_match_the_single_declaration() {
        for pilot in PILOT_CAPABILITIES {
            let capability = find_capability(pilot.id)
                .unwrap_or_else(|| panic!("{} missing from catalog", pilot.id));
            assert_eq!(capability.title, pilot.title, "{}", pilot.id);
            assert_eq!(capability.permission, pilot.permission, "{}", pilot.id);
            assert_eq!(capability.effects, pilot.effects, "{}", pilot.id);
            assert_eq!(capability.idempotent, pilot.idempotent, "{}", pilot.id);
            assert!(capability.offline, "{}", pilot.id);
            assert_eq!(capability.mcp_tool, Some(pilot.mcp_tool), "{}", pilot.id);
            assert_eq!(
                capability.cli.expect("pilot CLI handle").command,
                pilot.cli_command,
                "{}",
                pilot.id
            );
            let schema = (pilot.schema)(&BacklogConfig::default());
            assert_eq!(
                capability.required,
                schema_strings(&schema, "required"),
                "{}",
                pilot.id
            );
            let mut expected_properties: Vec<String> = schema["properties"]
                .as_object()
                .expect("schema properties")
                .keys()
                .cloned()
                .collect();
            expected_properties.sort();
            assert_eq!(capability.properties, expected_properties, "{}", pilot.id);
            assert_eq!(
                capability.conditional_properties,
                pilot
                    .conditional_properties
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>(),
                "{}",
                pilot.id
            );
            assert!(capability.conditional_note.is_some(), "{}", pilot.id);
            if let Some(note) = pilot.webmcp_note {
                assert!(
                    capability.description.ends_with(note),
                    "{} catalog description must keep the WebMCP difference: {}",
                    pilot.id,
                    capability.description
                );
                assert_eq!(capability.webmcp_tool, Some(pilot.webmcp_tool));
            } else {
                assert_eq!(capability.description, pilot.description, "{}", pilot.id);
                assert_eq!(capability.webmcp_tool, None, "{}", pilot.id);
            }
        }
        // Discovery documents carry the declared conditional
        // difference instead of hiding it.
        let document = discover(&local_request());
        for entry in document["capabilities"].as_array().expect("array") {
            let id = entry["id"].as_str().unwrap_or_default();
            if id == "task.list" || id == "task.edit" {
                assert_eq!(
                    entry["input"]["conditionalProperties"],
                    json!(["project"]),
                    "{entry}"
                );
            }
        }
    }

    #[test]
    fn pilot_discovery_is_limited_to_what_the_profile_can_run() {
        // Hosted profile announces neither pilot.
        let hosted = discover(&DiscoveryRequest::new(Profile::Hosted));
        let hosted_ids = listed_ids(&hosted);
        assert!(!hosted_ids.contains(&"task.list".to_string()));
        assert!(!hosted_ids.contains(&"task.edit".to_string()));

        // A read-only actor sees task.list but not task.edit.
        let mut read_request = local_request();
        read_request.presented = Some(Permission::Read);
        let read_ids = listed_ids(&discover(&read_request));
        assert!(read_ids.contains(&"task.list".to_string()));
        assert!(!read_ids.contains(&"task.edit".to_string()));

        // WebMCP implements task.edit (status only), not task.list.
        let mut webmcp_request = local_request();
        webmcp_request.surface = Some(Surface::WebMcp);
        let webmcp_ids = listed_ids(&discover(&webmcp_request));
        assert!(webmcp_ids.contains(&"task.edit".to_string()));
        assert!(!webmcp_ids.contains(&"task.list".to_string()));

        // Absent and denied stay distinct for the pilots.
        let absent = describe("task.list", &webmcp_request);
        assert_eq!(absent.status, DescribeStatus::Absent);
        assert_eq!(absent.reason, "not-on-surface");
        let denied = describe("task.edit", &read_request);
        assert_eq!(denied.status, DescribeStatus::Denied);
        assert_eq!(denied.reason, "permission-denied");
    }

    #[test]
    fn announced_pilot_handlers_cover_every_declared_surface() {
        let announced = pilot_announced_handlers();
        let triples: Vec<(&str, Surface, &str)> = announced
            .iter()
            .map(|handler| (handler.capability, handler.surface, handler.handle))
            .collect();
        assert_eq!(
            triples,
            [
                ("task.list", Surface::Cli, "task list [options]"),
                ("task.list", Surface::Mcp, "task_list"),
                ("task.edit", Surface::Cli, "task edit <id> [options]"),
                ("task.edit", Surface::Mcp, "task_edit"),
                ("task.edit", Surface::WebMcp, "update_task_status"),
            ]
        );
        // task.list announces no WebMCP handler: absent there by
        // declaration, so it can never be a traversal gap.
        assert!(
            !announced
                .iter()
                .any(|handler| handler.capability == "task.list"
                    && handler.surface == Surface::WebMcp)
        );
    }

    #[test]
    fn removing_an_observed_handler_fails_naming_the_capability() {
        let mut observed: std::collections::HashSet<AnnouncedHandler> =
            pilot_announced_handlers().into_iter().collect();
        assert!(
            missing_pilot_handlers(&observed).is_empty(),
            "every announced handler observed must leave no gap"
        );
        let removed = AnnouncedHandler {
            capability: "task.edit",
            surface: Surface::Mcp,
            handle: "task_edit",
        };
        assert!(observed.remove(&removed));
        let missing = missing_pilot_handlers(&observed);
        assert_eq!(missing, [removed]);
        let label = missing[0].label();
        assert!(
            label.contains("task.edit") && label.contains("mcp") && label.contains("task_edit"),
            "gap must name the announced capability: {label}"
        );
    }

    #[test]
    fn coordination_declarations_are_collision_free_and_off_the_old_paths() {
        // The live families together announce no scope twice:
        // ids, MCP aliases and WebMCP aliases are pairwise distinct
        // across pilots and coordination.
        let mut all: Vec<PilotCapability> = PILOT_CAPABILITIES.to_vec();
        all.extend(COORDINATION_CAPABILITIES.iter().copied());
        assert!(
            declaration_conflicts(&all).is_empty(),
            "{:?}",
            declaration_conflicts(&all)
        );
        assert_eq!(
            COORDINATION_CAPABILITIES
                .iter()
                .map(|declaration| declaration.id)
                .collect::<Vec<_>>(),
            ["task.next", "task.claim", "task.renew", "task.release"]
        );
        for declaration in COORDINATION_CAPABILITIES {
            assert_eq!(
                declaration.version, CATALOG_SCHEMA_VERSION,
                "{}",
                declaration.id
            );
            // Coordination must not be declared again through the
            // old two-path mapping or the dynamic override list.
            assert!(
                !MCP_MAPPINGS
                    .iter()
                    .any(|mapping| mapping.id == declaration.id
                        || (!declaration.mcp_tool.is_empty()
                            && mapping.tool == declaration.mcp_tool)),
                "{} still declared in MCP_MAPPINGS",
                declaration.id
            );
            assert!(
                declaration.mcp_tool.is_empty()
                    || dynamic_input_override(declaration.mcp_tool).is_none(),
                "{} still declared in dynamic_input_override",
                declaration.id
            );
            assert!(
                declaration.conditional_properties.is_empty(),
                "{} declares no conditional property",
                declaration.id
            );
        }
        // The MCP lookup finds coordination declarations by alias
        // and never matches the empty (absent) alias.
        assert_eq!(
            pilot_by_mcp_tool("task_claim").map(|d| d.id),
            Some("task.claim")
        );
        assert_eq!(
            pilot_by_mcp_tool("task_release").map(|d| d.id),
            Some("task.release")
        );
        assert!(pilot_by_mcp_tool("").is_none());
        assert!(pilot_by_mcp_tool("task_next").is_none());
    }

    #[test]
    fn a_duplicated_alias_fails_the_detector_by_name() {
        // Constructed cases, not declarations: a second operation
        // re-announcing an existing alias in the same scope must
        // be reported, naming the alias and both capabilities.
        let claim = COORDINATION_CAPABILITIES[1];
        let duplicate_mcp = PilotCapability {
            id: "task.copy",
            ..claim
        };
        let conflicts = declaration_conflicts(&[claim, duplicate_mcp]);
        assert!(
            conflicts
                .iter()
                .any(|c| c.contains("duplicate MCP alias 'task_claim'")
                    && c.contains("task.claim")
                    && c.contains("task.copy")),
            "{conflicts:?}"
        );

        let duplicate_id = PilotCapability {
            mcp_tool: "task_copy",
            ..claim
        };
        let conflicts = declaration_conflicts(&[claim, duplicate_id]);
        assert!(
            conflicts
                .iter()
                .any(|c| c.contains("duplicate capability id alias 'task.claim'")),
            "{conflicts:?}"
        );

        let edit = PILOT_CAPABILITIES[1];
        let duplicate_webmcp = PilotCapability {
            id: "task.other",
            mcp_tool: "task_other",
            ..edit
        };
        let conflicts = declaration_conflicts(&[edit, duplicate_webmcp]);
        assert!(
            conflicts
                .iter()
                .any(|c| c.contains("duplicate WebMCP alias 'update_task_status'")),
            "{conflicts:?}"
        );

        // Cross-family: a coordination id colliding with a pilot
        // alias scope is caught when both families are checked.
        let colliding = PilotCapability {
            id: "task.list",
            mcp_tool: "task_collision",
            cli_command: "task collision",
            cli_help: &["task", "collision"],
            webmcp_tool: "",
            version: CATALOG_SCHEMA_VERSION,
            title: "Collision",
            description: "Synthetic collision for the detector test.",
            webmcp_note: None,
            permission: Permission::Write,
            effects: "write",
            idempotent: false,
            schema: claim.schema,
            conditional_properties: &[],
            conditional_note: "",
            output: None,
        };
        let mut all: Vec<PilotCapability> = PILOT_CAPABILITIES.to_vec();
        all.push(colliding);
        assert!(
            declaration_conflicts(&all)
                .iter()
                .any(|c| c.contains("'task.list'")),
            "{:?}",
            declaration_conflicts(&all)
        );
    }

    #[test]
    fn coordination_catalog_entries_match_the_single_declaration() {
        for declaration in COORDINATION_CAPABILITIES {
            let capability = find_capability(declaration.id)
                .unwrap_or_else(|| panic!("{} missing from catalog", declaration.id));
            assert_eq!(capability.title, declaration.title, "{}", declaration.id);
            assert_eq!(
                capability.description, declaration.description,
                "{}",
                declaration.id
            );
            assert_eq!(
                capability.permission, declaration.permission,
                "{}",
                declaration.id
            );
            assert_eq!(
                capability.effects, declaration.effects,
                "{}",
                declaration.id
            );
            assert_eq!(
                capability.idempotent, declaration.idempotent,
                "{}",
                declaration.id
            );
            assert!(capability.offline, "{}", declaration.id);
            assert_eq!(
                capability.cli.expect("coordination CLI handle").command,
                declaration.cli_command,
                "{}",
                declaration.id
            );
            assert_eq!(
                capability.mcp_tool,
                (!declaration.mcp_tool.is_empty()).then_some(declaration.mcp_tool),
                "{}",
                declaration.id
            );
            assert_eq!(capability.webmcp_tool, None, "{}", declaration.id);
            let schema = (declaration.schema)(&BacklogConfig::default());
            assert_eq!(
                capability.required,
                schema_strings(&schema, "required"),
                "{}",
                declaration.id
            );
            let mut expected_properties: Vec<String> = schema["properties"]
                .as_object()
                .expect("schema properties")
                .keys()
                .cloned()
                .collect();
            expected_properties.sort();
            assert_eq!(
                capability.properties, expected_properties,
                "{}",
                declaration.id
            );
            assert!(
                capability.conditional_properties.is_empty(),
                "{}",
                declaration.id
            );
            assert!(capability.conditional_note.is_none(), "{}", declaration.id);
            let expected_output = declaration
                .output
                .map(str::to_string)
                .unwrap_or_else(|| output_summary(declaration.effects));
            assert_eq!(capability.output, expected_output, "{}", declaration.id);
        }
        // task.next keeps its pre-declaration catalog contract:
        // CLI-only, no required input, actor/claim properties.
        let next = find_capability("task.next").expect("task.next in catalog");
        assert!(next.required.is_empty());
        assert_eq!(next.properties, ["actor", "claim"]);
        assert_eq!(next.mcp_tool, None);
    }

    #[test]
    fn coordination_discovery_is_limited_to_what_the_profile_can_run() {
        let coordination = ["task.next", "task.claim", "task.renew", "task.release"];

        // Hosted profile announces none of the family.
        let hosted_ids = listed_ids(&discover(&DiscoveryRequest::new(Profile::Hosted)));
        for id in coordination {
            assert!(!hosted_ids.contains(&id.to_string()), "{id} in hosted");
        }

        // A read-only actor receives no coordination capability:
        // every operation of the family needs the write permission.
        let mut read_request = local_request();
        read_request.presented = Some(Permission::Read);
        let read_ids = listed_ids(&discover(&read_request));
        for id in coordination {
            assert!(!read_ids.contains(&id.to_string()), "{id} leaked to read");
        }
        for id in coordination {
            let denied = describe(id, &read_request);
            assert_eq!(denied.status, DescribeStatus::Denied, "{id}");
            assert_eq!(denied.reason, "permission-denied", "{id}");
        }

        // A write actor sees the whole family on its surfaces.
        let mut write_request = local_request();
        write_request.presented = Some(Permission::Write);
        let write_ids = listed_ids(&discover(&write_request));
        for id in coordination {
            assert!(
                write_ids.contains(&id.to_string()),
                "{id} missing for write"
            );
        }

        // No coordination operation is implemented on WebMCP:
        // absent there by declaration, never denied.
        let mut webmcp_request = local_request();
        webmcp_request.surface = Some(Surface::WebMcp);
        for id in coordination {
            let absent = describe(id, &webmcp_request);
            assert_eq!(absent.status, DescribeStatus::Absent, "{id}");
            assert_eq!(absent.reason, "not-on-surface", "{id}");
        }

        // task.next stays CLI-only on announcement too: asking on
        // the MCP surface is absent, while claim is available.
        let mut mcp_request = local_request();
        mcp_request.surface = Some(Surface::Mcp);
        let next_absent = describe("task.next", &mcp_request);
        assert_eq!(next_absent.status, DescribeStatus::Absent);
        assert_eq!(next_absent.reason, "not-on-surface");
        assert_eq!(
            describe("task.claim", &mcp_request).status,
            DescribeStatus::Available
        );
    }

    #[test]
    fn announced_coordination_handlers_cover_every_declared_surface() {
        let announced = coordination_announced_handlers();
        let triples: Vec<(&str, Surface, &str)> = announced
            .iter()
            .map(|handler| (handler.capability, handler.surface, handler.handle))
            .collect();
        assert_eq!(
            triples,
            [
                ("task.next", Surface::Cli, "task next [options]"),
                ("task.claim", Surface::Cli, "task claim <id> --actor <name>"),
                ("task.claim", Surface::Mcp, "task_claim"),
                (
                    "task.renew",
                    Surface::Cli,
                    "task renew <id> --actor <name> --generation <n>"
                ),
                ("task.renew", Surface::Mcp, "task_renew"),
                (
                    "task.release",
                    Surface::Cli,
                    "task release <id> --actor <name> --generation <n>"
                ),
                ("task.release", Surface::Mcp, "task_release"),
            ]
        );
        // task.next announces no MCP handler: absent there by
        // declaration, so it can never be a traversal gap.
        assert!(!announced
            .iter()
            .any(|handler| handler.capability == "task.next" && handler.surface == Surface::Mcp));

        let mut observed: std::collections::HashSet<AnnouncedHandler> =
            coordination_announced_handlers().into_iter().collect();
        assert!(missing_coordination_handlers(&observed).is_empty());
        let removed = AnnouncedHandler {
            capability: "task.release",
            surface: Surface::Mcp,
            handle: "task_release",
        };
        assert!(observed.remove(&removed));
        let missing = missing_coordination_handlers(&observed);
        assert_eq!(missing, [removed]);
        assert!(
            missing[0].label().contains("task.release"),
            "{}",
            missing[0].label()
        );
    }

    #[test]
    fn webmcp_all_three_rejected_yields_zero_availability_and_accessible_diagnostic() {
        let aliases = webmcp_announced_aliases();
        assert_eq!(
            aliases,
            [
                "board_cards",
                "create_task",
                "history_tasks",
                "search_tasks",
                "update_task_status"
            ]
        );
        let outcomes = [
            ("create_task", Err("modelContext denied")),
            ("search_tasks", Err("modelContext denied")),
            ("board_cards", Err("modelContext denied")),
            ("history_tasks", Err("modelContext denied")),
            ("update_task_status", Err("modelContext denied")),
        ];
        let report = evaluate_webmcp_registration(&aliases, &outcomes);
        assert_eq!(report.availability, WebMcpAvailability::Unavailable);
        assert_eq!(report.available_count, 0);
        assert!(!report.is_available());
        assert!(report.registered.is_empty());
        assert_eq!(report.rejected.len(), 5);
        let diagnostic = report
            .diagnostic
            .as_deref()
            .expect("accessible diagnostic required");
        assert!(diagnostic.contains("0 of 5"), "{diagnostic}");
        for alias in aliases {
            assert!(diagnostic.contains(alias), "{alias} missing in {diagnostic}");
        }
        let json = report.to_json();
        assert_eq!(json["availability"], json!("unavailable"));
        assert_eq!(json["availableCount"], json!(0));
    }

    #[test]
    fn webmcp_partial_rejection_preserves_two_aliases_and_redacts_secrets() {
        let aliases = webmcp_announced_aliases();
        let outcomes = [
            (
                "create_task",
                Err("Authorization: Bearer super-secret-token-999 api_key=abc123\nfailed"),
            ),
            ("board_cards", Ok(())),
            ("history_tasks", Ok(())),
            ("search_tasks", Ok(())),
            ("update_task_status", Ok(())),
        ];
        let report = evaluate_webmcp_registration(&aliases, &outcomes);
        assert_eq!(report.availability, WebMcpAvailability::Partial);
        assert_eq!(report.available_count, 4);
        assert!(report.is_available());
        assert_eq!(
            report.registered,
            [
                "board_cards",
                "history_tasks",
                "search_tasks",
                "update_task_status"
            ]
        );
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(report.rejected[0].alias, "create_task");
        let diagnostic = report.diagnostic.expect("partial diagnostic required");
        assert!(diagnostic.contains("4 of 5"), "{diagnostic}");
        assert!(diagnostic.contains("search_tasks"), "{diagnostic}");
        assert!(diagnostic.contains("update_task_status"), "{diagnostic}");
        assert!(!diagnostic.contains("super-secret-token-999"), "{diagnostic}");
        assert!(!diagnostic.contains("abc123"), "{diagnostic}");
        assert!(diagnostic.contains("[redacted]"), "{diagnostic}");
    }

    #[test]
    fn webmcp_sanitize_redacts_secrets_after_space() {
        let cases = [
            ("password: s3cr3t", "s3cr3t"),
            ("x-api-key: key123", "key123"),
            ("Authorization: raw-token", "raw-token"),
            ("Cookie: sid=abc", "sid=abc"),
            ("Authorization: Bearer super-secret-token-999", "super-secret-token-999"),
            ("token= my-tok-42", "my-tok-42"),
        ];
        for (raw, secret) in cases {
            let sanitized = sanitize_webmcp_error(raw);
            assert!(
                !sanitized.contains(secret),
                "secret leaked for {raw:?}: {sanitized:?}"
            );
            assert!(
                sanitized.contains("[redacted]"),
                "expected [redacted] for {raw:?}: {sanitized:?}"
            );
        }
    }

    #[test]
    fn webmcp_unreported_alias_counts_as_rejected() {
        let aliases = ["create_task", "search_tasks", "update_task_status"];
        let outcomes = [("search_tasks", Ok(())), ("update_task_status", Ok(()))];
        let report = evaluate_webmcp_registration(&aliases, &outcomes);
        assert_eq!(report.availability, WebMcpAvailability::Partial);
        assert_eq!(report.available_count, 2);
        assert_eq!(report.rejected.len(), 1);
        assert_eq!(report.rejected[0].alias, "create_task");
        assert_eq!(report.rejected[0].code, "no-registration-outcome");
    }

    #[test]
    fn webmcp_http_200_with_previous_status_does_not_confirm_or_retry() {
        let verification = verify_webmcp_status_update(
            "QA-1",
            "Done",
            Some("To Do"),
            200,
            Some("To Do"),
            None,
            None,
        );
        assert!(!verification.confirmed);
        assert_eq!(
            verification.outcome,
            WebMcpMutationOutcome::UnconfirmedStaleState
        );
        assert!(!verification.retry_recommended);
        assert!(verification.diagnostic.contains("QA-1"));
        assert!(verification.diagnostic.contains("To Do"));
        assert!(verification.diagnostic.contains("Done"));
        assert_eq!(verification.to_json()["confirmed"], json!(false));
        assert_eq!(verification.to_json()["retryRecommended"], json!(false));
    }

    #[test]
    fn webmcp_http_200_with_matching_status_and_revision_confirms() {
        let verification = verify_webmcp_status_update(
            "QA-1",
            "Done",
            Some("To Do"),
            200,
            Some("Done"),
            Some("rev-2"),
            Some("rev-2"),
        );
        assert!(verification.confirmed);
        assert_eq!(verification.outcome, WebMcpMutationOutcome::Confirmed);
        assert!(!verification.retry_recommended);
    }

    #[test]
    fn webmcp_http_200_with_revision_mismatch_does_not_confirm() {
        let verification = verify_webmcp_status_update(
            "QA-1",
            "Done",
            Some("To Do"),
            200,
            Some("Done"),
            Some("rev-2"),
            Some("rev-1"),
        );
        assert!(!verification.confirmed);
        assert_eq!(
            verification.outcome,
            WebMcpMutationOutcome::UnconfirmedRevisionMismatch
        );
        assert!(!verification.retry_recommended);
    }

    #[test]
    fn webmcp_blank_title_is_rejected_without_writing() {
        for blank in ["", " ", "   ", "\t\n"] {
            assert_eq!(
                validate_webmcp_create_title(blank),
                Err("Tool input requires a non-empty \"title\" string.")
            );
        }
        assert_eq!(validate_webmcp_create_title("  QA  "), Ok("QA".to_string()));
    }

    #[test]
    fn catalog_every_operation_declares_version_fields_and_effect() {
        let document = discover(&local_request());
        let entries = document["capabilities"]
            .as_array()
            .expect("capabilities array");
        assert_eq!(entries.len(), catalog().len());
        for entry in entries {
            let id = entry["id"].as_str().expect("id");
            assert_eq!(
                entry["version"],
                json!(CATALOG_SCHEMA_VERSION),
                "missing version on {id}"
            );
            assert!(entry["input"]["required"].is_array(), "required on {id}");
            assert!(
                entry["input"]["properties"].is_array(),
                "properties on {id}"
            );
            let effects = entry["effects"].as_str().expect("effects");
            assert!(
                ["read-only", "write", "destructive"].contains(&effects),
                "unexpected effect {effects} on {id}"
            );
        }
        let why = describe("task.why", &local_request());
        assert_eq!(why.status, DescribeStatus::Available);
        assert_eq!(why.document["capability"]["version"], json!(CATALOG_SCHEMA_VERSION));
        assert_eq!(why.document["capability"]["effects"], json!("read-only"));
        assert_eq!(why.document["capability"]["input"]["required"], json!(["id"]));
        assert_eq!(
            why.document["capability"]["input"]["properties"],
            json!(["actor", "id"])
        );
    }

    #[test]
    fn uncatalogued_gaps_map_work_plan_execution_and_fabric_without_aliases() {
        let gaps = uncatalogued_gaps();
        let areas: Vec<&str> = gaps.iter().map(|gap| gap.area).collect();
        assert_eq!(areas, ["work", "plan", "execution", "fabric"]);
        for gap in gaps {
            assert!(!gap.cli_command.is_empty());
            assert!(!gap.reason.is_empty());
            assert!(
                find_capability(gap.area).is_none(),
                "must not invent catalog alias for {}",
                gap.area
            );
        }
        let document = discover(&local_request());
        assert_eq!(
            document["uncataloguedGaps"].as_array().expect("gaps").len(),
            4
        );
    }

    #[test]
    fn handler_removal_reports_unavailable_with_reason_and_omits_from_discover() {
        let mut registry = HandlerRegistry::from_catalog();
        let mut request = local_request();
        request.surface = Some(Surface::Mcp);
        request.actor = Some("alice".to_string());

        assert!(registry.remove(Surface::Mcp, "task_view"));
        let discovered = discover_with_registry(&request, &registry);
        let ids = listed_ids(&discovered);
        assert!(!ids.contains(&"task.view".to_string()));
        let unavailable = discovered["unavailable"]
            .as_array()
            .expect("unavailable array");
        assert!(
            unavailable
                .iter()
                .any(|entry| entry["id"] == json!("task.view")
                    && entry["reason"] == json!("handler-unavailable")),
            "{unavailable:?}"
        );

        let described = describe_with_registry("task.view", &request, &registry);
        assert_eq!(described.status, ToolAvailability::Unavailable);
        assert_eq!(described.reason, "handler-unavailable");
        assert_eq!(described.document["status"], json!("unavailable"));
        assert!(described.document["capability"].is_null());
        assert_eq!(described.document["actor"], json!("alice"));
    }

    #[test]
    fn permission_removal_reports_denied_and_never_announces_other_actor() {
        let registry = HandlerRegistry::from_catalog();
        let mut writer = local_request();
        writer.actor = Some("alice".to_string());
        writer.presented = Some(Permission::Write);
        writer.surface = Some(Surface::Mcp);

        let mut reader = local_request();
        reader.actor = Some("bob".to_string());
        reader.presented = Some(Permission::Read);
        reader.surface = Some(Surface::Mcp);

        let reader_doc = discover_with_registry(&reader, &registry);
        assert_eq!(reader_doc["actor"], json!("bob"));
        assert!(!listed_ids(&reader_doc).contains(&"task.create".to_string()));
        assert!(listed_ids(&discover_with_registry(&writer, &registry))
            .contains(&"task.create".to_string()));

        let denied = describe_with_registry("task.create", &reader, &registry);
        assert_eq!(denied.status, ToolAvailability::Denied);
        assert_eq!(denied.reason, "permission-denied");
        assert_eq!(denied.document["actor"], json!("bob"));
    }

    #[test]
    fn discovery_cache_loads_once_per_context_and_invalidates_on_change() {
        let mut cache = DiscoveryCache::new();
        let mut alice = local_request();
        alice.actor = Some("alice".to_string());
        alice.presented = Some(Permission::Write);

        let first_actor = cache.load(&alice)["actor"].clone();
        assert_eq!(first_actor, json!("alice"));
        assert_eq!(cache.loads(), 1);

        // Same context reuses the cached load.
        let _ = cache.load(&alice);
        assert_eq!(cache.loads(), 1);

        // Switching actor invalidates and reloads.
        let mut bob = alice.clone();
        bob.actor = Some("bob".to_string());
        bob.presented = Some(Permission::Read);
        let bob_doc = cache.load(&bob);
        assert_eq!(bob_doc["actor"], json!("bob"));
        assert!(!listed_ids(bob_doc).contains(&"task.create".to_string()));
        assert_eq!(cache.loads(), 2);

        // Switching profile invalidates and reloads.
        let hosted = DiscoveryRequest::new(Profile::Hosted);
        assert_eq!(cache.load(&hosted)["count"], json!(0));
        assert_eq!(cache.loads(), 3);

        // Switching version invalidates and reloads.
        let mut v2 = alice.clone();
        v2.version = CATALOG_SCHEMA_VERSION + 1;
        assert_eq!(cache.load(&v2)["versionStatus"], json!("unsupported"));
        assert_eq!(cache.loads(), 4);

        cache.invalidate();
        let _ = cache.load(&alice);
        assert_eq!(cache.loads(), 5);
    }

    #[test]
    fn live_announcements_publish_the_annotations_the_catalog_implies() {
        assert_eq!(
            annotation_conflicts(),
            Vec::<String>::new(),
            "every MCP and WebMCP tool must publish readOnlyHint, destructiveHint and idempotentHint coherent with describe"
        );
    }

    #[test]
    fn generated_documents_match_the_committed_files() {
        assert_eq!(
            render_llms_txt(),
            include_str!("../../../llms.txt"),
            "llms.txt is stale: regenerate with `hodei-boards capabilities llms > llms.txt`"
        );
        assert_eq!(
            render_capabilities_schema(),
            include_str!("../assets/capabilities.json"),
            "capabilities.json is stale: regenerate with `hodei-boards capabilities schema > crates/hodei-boards/assets/capabilities.json`"
        );
        // The generated text names every catalogued capability.
        let llms = render_llms_txt();
        for capability in catalog() {
            assert!(
                llms.contains(&format!("`{}`", capability.id)),
                "llms.txt is missing {}",
                capability.id
            );
        }
    }

    #[test]
    fn annotation_drift_is_named_by_tool_and_hint() {
        let capability = Capability {
            id: "synthetic.tool",
            title: "Synthetic".to_string(),
            description: "Synthetic capability".to_string(),
            permission: Permission::Write,
            effects: "write",
            offline: true,
            idempotent: false,
            cli: None,
            mcp_tool: Some("synthetic_tool"),
            webmcp_tool: Some("synthetic_web_tool"),
            required: Vec::new(),
            properties: Vec::new(),
            conditional_properties: Vec::new(),
            conditional_note: None,
            output: String::new(),
        };
        let mut mcp = std::collections::BTreeMap::new();
        mcp.insert(
            "synthetic_tool".to_string(),
            json!({"readOnlyHint": true, "destructiveHint": false}),
        );
        let mut web = std::collections::BTreeMap::new();
        web.insert(
            "synthetic_web_tool".to_string(),
            json!({"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true}),
        );
        let mut orphan_mcp = mcp.clone();
        orphan_mcp.insert(
            "orphan_tool".to_string(),
            json!({"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}),
        );
        let mut workspace = std::collections::BTreeMap::new();
        workspace.insert(
            "workspace_synthetic".to_string(),
            json!({"readOnlyHint": true}),
        );
        let conflicts =
            annotation_conflicts_in(&[capability.clone()], &orphan_mcp, &web, &workspace);
        assert!(
            conflicts
                .iter()
                .any(|line| line.contains("synthetic_tool") && line.contains("readOnlyHint=true")),
            "{conflicts:?}"
        );
        assert!(
            conflicts
                .iter()
                .any(|line| line.contains("synthetic_tool") && line.contains("idempotentHint")),
            "{conflicts:?}"
        );
        assert!(
            conflicts
                .iter()
                .any(|line| line.contains("synthetic_web_tool") && line.contains("idempotentHint=true")),
            "{conflicts:?}"
        );
        assert!(
            conflicts.iter().any(|line| line.contains("orphan_tool")
                && line.contains("no catalog capability declares it")),
            "an announced MCP tool without a declaring capability must be named: {conflicts:?}"
        );
        assert!(
            conflicts.iter().any(
                |line| line.contains("workspace_synthetic") && line.contains("destructiveHint")
            ),
            "an inline workspace tool missing a hint must be named: {conflicts:?}"
        );

        let mut fixed_mcp = std::collections::BTreeMap::new();
        fixed_mcp.insert("synthetic_tool".to_string(), expected_annotations(&capability));
        let mut fixed_web = std::collections::BTreeMap::new();
        fixed_web.insert(
            "synthetic_web_tool".to_string(),
            expected_annotations(&capability),
        );
        let mut fixed_workspace = std::collections::BTreeMap::new();
        fixed_workspace.insert(
            "workspace_synthetic".to_string(),
            json!({"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}),
        );
        assert_eq!(
            annotation_conflicts_in(&[capability], &fixed_mcp, &fixed_web, &fixed_workspace),
            Vec::<String>::new()
        );
    }
}
