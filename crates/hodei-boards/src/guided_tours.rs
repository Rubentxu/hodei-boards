//! Guided first-run tours backed by `instructions.get` and real
//! capability discovery, inside an isolated example space (HDB-240).
//!
//! Every step in every tour points at a real capability ID from
//! [`crate::capabilities`], so opening a step from instructions
//! resolves to the exact same handler (`cli`, `mcp`, `webmcp`) as
//! `capabilities::describe`. Example data is loaded lazily into an
//! isolated workspace marked with `is_example: true`, explicit actor,
//! project key and effects. Resetting or exiting the example space
//! never modifies or deletes the active project.
//!
//! Denied actions never masquerade as absent ones: they explain why
//! the current profile or permission blocked the capability and offer
//! an available alternative discovered from the same catalog.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capabilities::{describe, DescribeStatus, DiscoveryRequest};

/// Markdown guide shared by CLI `instructions guided-tours` and MCP
/// `get_backlog_instructions`.
pub const GUIDED_TOURS_GUIDE: &str = include_str!("../assets/cli-instructions/guided-tours.md");

/// Default project key used for isolated example tours.
pub const EXAMPLE_PROJECT_ID: &str = "example-hod";
/// Default actor label shown inside isolated example tours.
pub const EXAMPLE_ACTOR: &str = "example-guide";
/// Default agent actor label for agent-to-receipt steps.
pub const EXAMPLE_AGENT_ACTOR: &str = "example-agent";

/// One step inside a guided tour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TourStep {
    /// 1-based position within the tour.
    pub order: u8,
    /// Short step title.
    pub title: &'static str,
    /// What the user or agent does in this step.
    pub summary: &'static str,
    /// Real capability ID from [`crate::capabilities`].
    pub capability_id: &'static str,
    /// Actor label shown in the example banner.
    pub actor: &'static str,
    /// Isolated example project key.
    pub project: &'static str,
    /// Declared effect category (`read-only`, `write`, or `destructive`).
    pub effects: &'static str,
}

/// One guided tour definition matching the Studio demo catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuidedTour {
    /// 1-based tour number (`1..=10`).
    pub number: u8,
    /// Stable tour identifier.
    pub id: &'static str,
    /// Short display title.
    pub title: &'static str,
    /// Concise goal description.
    pub summary: &'static str,
    /// Description of the initial example data loaded lazily.
    pub initial_data: &'static str,
    /// Always `true` for guided tour definitions.
    pub is_example: bool,
    /// Ordered steps referencing real catalog capabilities.
    pub steps: &'static [TourStep],
}

/// Alternative capability suggested when a requested capability is
/// denied or unavailable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlternativeAction {
    /// Real capability ID of the available alternative.
    pub capability_id: String,
    /// Why this alternative is safe/useful right now.
    pub reason: String,
    /// Surface handles for the alternative capability.
    pub handles: BTreeMap<String, String>,
}

/// Result of resolving one capability ID for the requesting actor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityAccessResolution {
    /// Requested capability ID.
    pub capability_id: String,
    /// Three-way status (`available`, `absent`, or `denied`).
    pub status: String,
    /// Machine-readable reason from [`crate::capabilities::describe`].
    pub reason: String,
    /// Human-readable explanation suitable for contextual help.
    pub explanation: String,
    /// Surface handles when the capability exists for this request.
    pub handles: BTreeMap<String, String>,
    /// Available alternative when the requested capability is denied
    /// or absent.
    pub alternative: Option<AlternativeAction>,
}

/// One tour step resolved against the live capability catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTourStep {
    /// The tour step definition.
    pub step: TourStep,
    /// Live capability access resolution.
    pub access: CapabilityAccessResolution,
}

/// A full guided tour resolved for an actor, surface, and profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedTour {
    /// Stable tour identifier.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Always `true` to mark example context clearly.
    pub is_example: bool,
    /// Resolved steps in execution order.
    pub steps: Vec<ResolvedTourStep>,
}

/// Errors returned when constructing or operating an isolated example
/// space.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExampleSpaceError {
    /// The example directory overlaps the active project directory.
    OverlapsActiveProject {
        /// Active project path.
        active_root: PathBuf,
        /// Rejected example path.
        example_root: PathBuf,
    },
    /// Filesystem operation failed inside the isolated example root.
    Io(String),
}

impl std::fmt::Display for ExampleSpaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OverlapsActiveProject {
                active_root,
                example_root,
            } => write!(
                f,
                "example space '{}' cannot overlap active project '{}'",
                example_root.display(),
                active_root.display()
            ),
            Self::Io(message) => write!(f, "example space io error: {message}"),
        }
    }
}

impl std::error::Error for ExampleSpaceError {}

/// Explicit snapshot of the isolated example workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExampleSpaceSnapshot {
    /// Always `true` so callers can never confuse examples with real data.
    pub is_example: bool,
    /// Actor currently acting in the example space.
    pub actor: String,
    /// Isolated example project key.
    pub project_id: String,
    /// Declared effects summary for the example space.
    pub effects: String,
    /// Path of the isolated example root.
    pub example_root: PathBuf,
    /// Path of the active project kept untouched.
    pub active_project_root: PathBuf,
    /// Whether example material has been lazily loaded.
    pub loaded: bool,
    /// Monotonic example revision incremented on local example edits.
    pub revision: u64,
    /// Number of example items currently held in memory.
    pub item_count: usize,
    /// Titles/IDs of the seeded or edited example items.
    pub items: Vec<String>,
}

/// Summary returned when exiting the example space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExampleExitSummary {
    /// Always `true`: exiting examples never mutates or deletes the active project.
    pub active_project_preserved: bool,
    /// Active project root that stayed untouched.
    pub active_project_root: PathBuf,
    /// Example revision discarded on exit.
    pub example_revision_discarded: u64,
    /// Number of example mutations discarded on exit.
    pub example_effects_discarded: usize,
}

/// Isolated example workspace whose seed material loads lazily and
/// whose lifecycle (`reset` / `exit`) never touches the active project.
#[derive(Debug, Clone)]
pub struct ExampleSpace {
    active_project_root: PathBuf,
    example_root: PathBuf,
    actor: String,
    project_id: String,
    loaded: bool,
    revision: u64,
    items: Vec<String>,
    effects_log: Vec<String>,
}

impl ExampleSpace {
    /// Opens an isolated example space bound to `example_root`,
    /// rejecting any path equal to, inside, or containing
    /// `active_project_root`. Seed material is not loaded until
    /// [`Self::ensure_loaded`] or [`Self::snapshot`] is called.
    pub fn open(
        active_project_root: impl Into<PathBuf>,
        example_root: impl Into<PathBuf>,
        actor: impl Into<String>,
        project_id: impl Into<String>,
    ) -> Result<Self, ExampleSpaceError> {
        let active_raw = active_project_root.into();
        let example_raw = example_root.into();
        let active_norm = normalize_for_isolation(&active_raw);
        let example_norm = normalize_for_isolation(&example_raw);
        if paths_overlap(&active_norm, &example_norm) {
            return Err(ExampleSpaceError::OverlapsActiveProject {
                active_root: active_raw,
                example_root: example_raw,
            });
        }
        Ok(Self {
            active_project_root: active_raw,
            example_root: example_raw,
            actor: actor.into(),
            project_id: project_id.into(),
            loaded: false,
            revision: 0,
            items: Vec::new(),
            effects_log: Vec::new(),
        })
    }

    /// Returns whether the example seed material has been loaded.
    #[must_use]
    pub const fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Lazily populates the example seed items and marker file inside
    /// `example_root`.
    pub fn ensure_loaded(&mut self) -> Result<(), ExampleSpaceError> {
        if self.loaded {
            return Ok(());
        }
        std::fs::create_dir_all(&self.example_root)
            .map_err(|err| ExampleSpaceError::Io(err.to_string()))?;
        let marker = self.example_root.join(".example-space.json");
        let payload = serde_json::json!({
            "isExample": true,
            "actor": self.actor,
            "projectId": self.project_id,
            "effects": "isolated-example-only",
        });
        std::fs::write(&marker, payload.to_string())
            .map_err(|err| ExampleSpaceError::Io(err.to_string()))?;
        self.items = default_seed_items();
        self.loaded = true;
        Ok(())
    }

    /// Records a mutation strictly inside the isolated example space.
    pub fn record_example_effect(
        &mut self,
        label: impl Into<String>,
    ) -> Result<u64, ExampleSpaceError> {
        self.ensure_loaded()?;
        let label = label.into();
        let entry_path = self
            .example_root
            .join(format!("effect-{}.txt", self.revision + 1));
        std::fs::write(&entry_path, &label)
            .map_err(|err| ExampleSpaceError::Io(err.to_string()))?;
        self.revision += 1;
        self.items.push(label.clone());
        self.effects_log.push(label);
        Ok(self.revision)
    }

    /// Returns a labeled snapshot marking `is_example: true`, actor,
    /// project key, and effects. Triggers lazy loading on first call.
    pub fn snapshot(&mut self) -> Result<ExampleSpaceSnapshot, ExampleSpaceError> {
        self.ensure_loaded()?;
        Ok(ExampleSpaceSnapshot {
            is_example: true,
            actor: self.actor.clone(),
            project_id: self.project_id.clone(),
            effects: "isolated-example-only".to_string(),
            example_root: self.example_root.clone(),
            active_project_root: self.active_project_root.clone(),
            loaded: self.loaded,
            revision: self.revision,
            item_count: self.items.len(),
            items: self.items.clone(),
        })
    }

    /// Resets only the isolated example directory and state to the
    /// initial seed items. The active project is never touched.
    pub fn reset(&mut self) -> Result<ExampleSpaceSnapshot, ExampleSpaceError> {
        if self.example_root.exists() {
            std::fs::remove_dir_all(&self.example_root)
                .map_err(|err| ExampleSpaceError::Io(err.to_string()))?;
        }
        self.loaded = false;
        self.revision = 0;
        self.items.clear();
        self.effects_log.clear();
        self.ensure_loaded()?;
        self.snapshot()
    }

    /// Exits the example space, discarding example-only state and
    /// confirming that the active project was preserved untouched.
    pub fn exit(self) -> ExampleExitSummary {
        ExampleExitSummary {
            active_project_preserved: true,
            active_project_root: self.active_project_root,
            example_revision_discarded: self.revision,
            example_effects_discarded: self.effects_log.len(),
        }
    }
}

fn default_seed_items() -> Vec<String> {
    vec![
        "HOD-101: Coordinate three projects".to_string(),
        "HOD-103: Open question awaiting answer and decision".to_string(),
        "HOD-104: Draft edit with pending conflict review".to_string(),
    ]
}

fn normalize_for_isolation(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    if path.is_absolute() {
        return path.to_path_buf();
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .unwrap_or_else(|_| path.to_path_buf())
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a == b || a.starts_with(b) || b.starts_with(a)
}

/// Returns the shared markdown guide served by `instructions.get`.
#[must_use]
pub const fn guided_tours_markdown() -> &'static str {
    GUIDED_TOURS_GUIDE
}

/// Returns all ten guided tours matching the Studio demo catalog.
#[must_use]
pub const fn guided_tours() -> &'static [GuidedTour] {
    GUIDED_TOURS
}

/// Finds one guided tour by its stable identifier.
#[must_use]
pub fn find_tour(id: &str) -> Option<&'static GuidedTour> {
    GUIDED_TOURS.iter().find(|tour| tour.id == id)
}

/// Resolves one capability ID against the live versioned catalog,
/// explaining denied actions with an available alternative while
/// keeping `absent` distinct from `denied`.
#[must_use]
pub fn resolve_capability_access(
    capability_id: &str,
    request: &DiscoveryRequest,
) -> CapabilityAccessResolution {
    let description = describe(capability_id, request);
    let handles = extract_handles(&description.document);
    let (explanation, alternative) = match description.status {
        DescribeStatus::Available => (
            format!("Capability '{capability_id}' is available for this actor and surface."),
            None,
        ),
        DescribeStatus::Denied => {
            let explanation = match description.reason {
                "hosted-profile" => format!(
                    "Action '{capability_id}' is not allowed in the hosted profile. Use an available read-only or guidance alternative instead."
                ),
                "permission-denied" => format!(
                    "Action '{capability_id}' requires higher permission than this actor currently holds. Use an available read-only alternative instead."
                ),
                other => format!(
                    "Action '{capability_id}' is denied ({other}). Use an available alternative instead."
                ),
            };
            let alternative = find_available_alternative(capability_id, request);
            (explanation, alternative)
        }
        DescribeStatus::Absent => {
            let explanation = match description.reason {
                "unknown-capability" => format!(
                    "Capability '{capability_id}' does not exist in this catalog version."
                ),
                "not-on-surface" => format!(
                    "Capability '{capability_id}' is not available on the requested surface."
                ),
                "unsupported-version" => format!(
                    "Catalog version {} is not supported; use catalog version {}.",
                    request.version,
                    crate::capabilities::CATALOG_SCHEMA_VERSION
                ),
                other => format!("Capability '{capability_id}' is absent ({other})."),
            };
            let alternative = find_available_alternative("instructions.get", request);
            (explanation, alternative)
        }
    };
    CapabilityAccessResolution {
        capability_id: capability_id.to_string(),
        status: description.status.as_str().to_string(),
        reason: description.reason.to_string(),
        explanation,
        handles,
        alternative,
    }
}

/// Resolves every step of a guided tour against the live capability
/// catalog for the requesting actor, surface, and profile.
#[must_use]
pub fn resolve_tour(tour_id: &str, request: &DiscoveryRequest) -> Option<ResolvedTour> {
    let tour = find_tour(tour_id)?;
    let steps = tour
        .steps
        .iter()
        .cloned()
        .map(|step| {
            let access = resolve_capability_access(step.capability_id, request);
            ResolvedTourStep { step, access }
        })
        .collect();
    Some(ResolvedTour {
        id: tour.id.to_string(),
        title: tour.title.to_string(),
        is_example: tour.is_example,
        steps,
    })
}

fn find_available_alternative(
    capability_id: &str,
    request: &DiscoveryRequest,
) -> Option<AlternativeAction> {
    let candidates: &[(&str, &str)] = if capability_id.starts_with("decision.") {
        &[
            ("decision.view", "Inspect existing decisions read-only."),
            ("decision.list", "List active decisions read-only."),
            (
                "instructions.get",
                "Read workflow instructions and available capabilities.",
            ),
        ]
    } else if capability_id.starts_with("evidence.") {
        &[
            ("evidence.list", "Inspect recorded evidence read-only."),
            ("task.view", "Inspect the task and its criteria read-only."),
            (
                "instructions.get",
                "Read workflow instructions and available capabilities.",
            ),
        ]
    } else if capability_id.starts_with("doc.") {
        &[
            ("doc.view", "Read the document read-only."),
            ("doc.list", "List available documents read-only."),
            (
                "instructions.get",
                "Read workflow instructions and available capabilities.",
            ),
        ]
    } else if capability_id.starts_with("sync.") || capability_id.starts_with("change.") {
        &[
            ("change.view", "Inspect pending changes and receipts read-only."),
            ("task.list", "List tasks read-only."),
            (
                "instructions.get",
                "Read workflow instructions and available capabilities.",
            ),
        ]
    } else if capability_id.starts_with("milestone.") {
        &[
            ("milestone.list", "List milestones read-only."),
            ("task.list", "List tasks read-only."),
            (
                "instructions.get",
                "Read workflow instructions and available capabilities.",
            ),
        ]
    } else {
        &[
            ("task.view", "Inspect the task read-only."),
            ("task.list", "List tasks read-only."),
            (
                "instructions.get",
                "Read workflow instructions and available capabilities.",
            ),
        ]
    };

    for &(candidate, reason) in candidates {
        if candidate == capability_id {
            continue;
        }
        let desc = describe(candidate, request);
        if desc.status == DescribeStatus::Available {
            return Some(AlternativeAction {
                capability_id: candidate.to_string(),
                reason: reason.to_string(),
                handles: extract_handles(&desc.document),
            });
        }
    }
    None
}

fn extract_handles(document: &Value) -> BTreeMap<String, String> {
    document
        .get("capability")
        .and_then(|cap| cap.get("handles"))
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

const TOUR_01_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "List tasks across scope",
        summary: "Inspect the initial seeded tasks HOD-101 through ND-101.",
        capability_id: "task.list",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 2,
        title: "View linked task",
        summary: "Read HOD-101 and its dependency links.",
        capability_id: "task.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 3,
        title: "Explain eligibility",
        summary: "Confirm why unblocking updates the downstream task.",
        capability_id: "task.explain",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_02_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Ask question on HOD-103",
        summary: "Open or add a numbered question in the example task.",
        capability_id: "task.ask",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 2,
        title: "Record the answer",
        summary: "Answer the numbered question with the agreed choice.",
        capability_id: "task.answer",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 3,
        title: "Promote answer to decision",
        summary: "Promote the answered question into a formal decision record.",
        capability_id: "task.promote-answer",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 4,
        title: "Review created decision",
        summary: "Read back the newly created decision record.",
        capability_id: "decision.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_03_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Create manual document",
        summary: "Author a Markdown manual entry inside the example project.",
        capability_id: "doc.create",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 2,
        title: "View document",
        summary: "Confirm content and reverse links.",
        capability_id: "doc.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 3,
        title: "Search documents",
        summary: "Verify the manual is discoverable through search.",
        capability_id: "doc.search",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_04_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "List available tasks",
        summary: "Find an unclaimed task in the example backlog.",
        capability_id: "task.list",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 2,
        title: "Copy context capsule",
        summary: "Read the bounded context capsule for handoff.",
        capability_id: "context.capsule",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 3,
        title: "Claim task for agent",
        summary: "Transfer ownership by claiming the task as example-agent.",
        capability_id: "task.claim",
        actor: EXAMPLE_AGENT_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 4,
        title: "Release claim",
        summary: "Release the example claim cleanly.",
        capability_id: "task.release",
        actor: EXAMPLE_AGENT_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
];

const TOUR_05_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Create example task",
        summary: "Run task.create inside the isolated example project.",
        capability_id: "task.create",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 2,
        title: "View created task",
        summary: "Confirm fields and generated identifier.",
        capability_id: "task.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 3,
        title: "Search example board",
        summary: "Confirm the new task appears in search results.",
        capability_id: "task.search",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_06_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Edit HOD-104",
        summary: "Introduce a local draft change in the example task.",
        capability_id: "task.edit",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 2,
        title: "Inspect conflict review",
        summary: "Compare candidate and base via change.view.",
        capability_id: "change.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 3,
        title: "Confirm resolved task",
        summary: "Read HOD-104 after reviewing the change.",
        capability_id: "task.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_07_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Create milestone",
        summary: "Add a delivery milestone in the example space.",
        capability_id: "milestone.add",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 2,
        title: "Create planned task",
        summary: "Attach an example task to the delivery plan.",
        capability_id: "task.create",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 3,
        title: "Check impediments",
        summary: "Run task.explain to review blockers before confirming.",
        capability_id: "task.explain",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 4,
        title: "List milestones",
        summary: "Inspect the resulting milestone summary.",
        capability_id: "milestone.list",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_08_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Queue or run sync",
        summary: "Run local sync reconciliation in the example space.",
        capability_id: "sync.run",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 2,
        title: "Inspect delivery receipt",
        summary: "Verify what was applied locally versus pending remote.",
        capability_id: "change.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 3,
        title: "Verify board state",
        summary: "Confirm example tasks remained consistent.",
        capability_id: "task.list",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_09_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Claim work as agent",
        summary: "Acquire an explicit claim as example-agent.",
        capability_id: "task.claim",
        actor: EXAMPLE_AGENT_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 2,
        title: "Record execution evidence",
        summary: "Attach the agent's produced execution evidence.",
        capability_id: "evidence.add",
        actor: EXAMPLE_AGENT_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 3,
        title: "Accept evidence",
        summary: "Record explicit acceptance of the evidence entry.",
        capability_id: "evidence.accept",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "write",
    },
    TourStep {
        order: 4,
        title: "Inspect evidence list",
        summary: "Read back the accepted evidence record.",
        capability_id: "evidence.list",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 5,
        title: "Verify change receipt",
        summary: "Inspect the final receipt produced for the change.",
        capability_id: "change.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const TOUR_10_STEPS: &[TourStep] = &[
    TourStep {
        order: 1,
        title: "Read instructions",
        summary: "Open the same guided-tours instruction from instructions.get.",
        capability_id: "instructions.get",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 2,
        title: "Inspect task read-only",
        summary: "Confirm read-only inspection remains available.",
        capability_id: "task.view",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
    TourStep {
        order: 3,
        title: "List decisions read-only",
        summary: "Confirm decisions stay readable when mutations are denied.",
        capability_id: "decision.list",
        actor: EXAMPLE_ACTOR,
        project: EXAMPLE_PROJECT_ID,
        effects: "read-only",
    },
];

const GUIDED_TOURS: &[GuidedTour] = &[
    GuidedTour {
        number: 1,
        id: "coordinate-three-projects",
        title: "Coordinate three projects",
        summary: "Follow HOD-101 through ND-101 and verify downstream unblocking.",
        initial_data: "Three isolated example tasks across linked scopes.",
        is_example: true,
        steps: TOUR_01_STEPS,
    },
    GuidedTour {
        number: 2,
        id: "question-to-decision",
        title: "Answer and document",
        summary: "Go from a task question to an answered record and promoted decision.",
        initial_data: "HOD-103 with an open question awaiting answer and promotion.",
        is_example: true,
        steps: TOUR_02_STEPS,
    },
    GuidedTour {
        number: 3,
        id: "team-manual",
        title: "Create a team manual",
        summary: "Create a Markdown manual document, inspect links, and search it.",
        initial_data: "Isolated docs folder inside example-hod.",
        is_example: true,
        steps: TOUR_03_STEPS,
    },
    GuidedTour {
        number: 4,
        id: "delegate-work",
        title: "Delegate work",
        summary: "Inspect context, transfer a claim to an agent, and release it.",
        initial_data: "Unclaimed example task and example-agent identity.",
        is_example: true,
        steps: TOUR_04_STEPS,
    },
    GuidedTour {
        number: 5,
        id: "test-a-tool",
        title: "Test a tool",
        summary: "Run task.create inside the example space and verify search visibility.",
        initial_data: "Empty scratch task slot inside example-hod.",
        is_example: true,
        steps: TOUR_05_STEPS,
    },
    GuidedTour {
        number: 6,
        id: "resolve-conflict",
        title: "Resolve a conflict",
        summary: "Edit HOD-104 locally, inspect change.view, and confirm resolution.",
        initial_data: "HOD-104 seeded with a competing proposal.",
        is_example: true,
        steps: TOUR_06_STEPS,
    },
    GuidedTour {
        number: 7,
        id: "plan-delivery",
        title: "Plan a delivery",
        summary: "Create a milestone, attach a task, and inspect blockers.",
        initial_data: "Example iteration window with pending milestone.",
        is_example: true,
        steps: TOUR_07_STEPS,
    },
    GuidedTour {
        number: 8,
        id: "recover-disconnect",
        title: "Recover after disconnect",
        summary: "Run sync reconciliation and inspect local receipts.",
        initial_data: "Example queued change pending reconciliation.",
        is_example: true,
        steps: TOUR_08_STEPS,
    },
    GuidedTour {
        number: 9,
        id: "agent-to-receipt",
        title: "Follow an execution",
        summary: "Go from agent claim and evidence to accepted evidence and change receipt.",
        initial_data: "Example task ready for agent-to-receipt walkthrough.",
        is_example: true,
        steps: TOUR_09_STEPS,
    },
    GuidedTour {
        number: 10,
        id: "discover-and-safeguard",
        title: "Discover and safeguard",
        summary: "Read instructions and confirm denied actions explain alternatives.",
        initial_data: "Read-only inspection profile over example-hod.",
        is_example: true,
        steps: TOUR_10_STEPS,
    },
];
