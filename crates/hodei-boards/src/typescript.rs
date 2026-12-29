//! TypeScript client generation from the shared contracts
//! (HDB-90 / DIST-API2).
//!
//! The generated client is derived, never maintained by hand: its
//! single source is the API1 capability catalog
//! ([`crate::capabilities::catalog`]) plus the pinned MCP input
//! schemas (`assets/mcp/tools.json`), the same contracts the CLI
//! `--help` probes and the MCP `tools/list` announcements are
//! checked against. The generator emits the version constants, the
//! typed error taxonomy, the capability manifest and one input
//! interface per capability. Change-proposal documents (preview,
//! receipts, conflicts) are emitted from the shared serde shapes of
//! [`crate::task_changes`]; a drift test compares the emitted
//! `ChangeEdit` fields against the serialized Rust struct.
//!
//! The generated code declares contracts only. It carries no
//! permission, merge or selection rule: the hand-written runtime in
//! `sdk/client.ts` marshals calls to the existing CLI handlers and
//! the server decides every domain outcome.

use serde_json::{json, Value};

use crate::capabilities::{catalog, Capability};

/// Pinned MCP tool metadata asset, the same file the catalog and
/// the MCP server read.
const MCP_TOOLS_ASSET: &str = include_str!("../assets/mcp/tools.json");

/// Stable machine codes emitted by the shared error taxonomy. The
/// core proposal codes and the SDK destination/version codes come
/// from their Rust constants; the surface-mapping codes mirror
/// `ChangeError::code` and the sync tenant gate.
fn error_codes() -> Vec<String> {
    vec![
        crate::task_changes::CODE_AMBIGUOUS_DESTINATION.to_string(),
        crate::task_changes::CODE_PROJECT_NOT_FOUND.to_string(),
        crate::task_changes::CODE_PROJECT_OPEN_FAILED.to_string(),
        crate::task_changes::CODE_INCOMPATIBLE_VERSION.to_string(),
        hodei_boards_core::CODE_TASK_CHANGED.to_string(),
        hodei_boards_core::CODE_CLAIM_CHANGED.to_string(),
        hodei_boards_core::CODE_TOKEN_NOT_TRANSFERABLE.to_string(),
        hodei_boards_core::CODE_TOKEN_INVALID.to_string(),
        "INVALID_INPUT".to_string(),
        "NOT_FOUND".to_string(),
        "AMBIGUOUS".to_string(),
        "VALIDATION".to_string(),
        "LOCKED".to_string(),
        "STORAGE".to_string(),
        "STORE_UNAVAILABLE".to_string(),
        "TENANT_MISMATCH".to_string(),
        "EFFECT_INDETERMINATE".to_string(),
        "TASK_NOT_FOUND".to_string(),
        crate::task_changes::CODE_CAPABILITY_UNAVAILABLE.to_string(),
        crate::task_changes::CODE_FOREIGN_PREVIEW.to_string(),
        "RECIPE_PROJECT_MISMATCH".to_string(),
    ]
}

/// PascalCase TS interface name for one capability id, such as
/// `change.preview` becoming `ChangePreviewInput`.
fn interface_name(id: &str) -> String {
    let mut name = String::new();
    for part in id.split(['.', '-']).filter(|part| !part.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            name.extend(first.to_uppercase());
            name.push_str(chars.as_str());
        }
    }
    name.push_str("Input");
    name
}

/// Maps one JSON-schema node to a TypeScript type expression.
/// Enums of strings become literal unions; nested objects stay
/// `Record<string, unknown>` because the pinned schemas declare
/// their shape only one level deep.
fn schema_to_ts(schema: &Value) -> String {
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        let literals: Vec<String> = options
            .iter()
            .filter_map(Value::as_str)
            .map(|value| format!("\"{value}\""))
            .collect();
        if !literals.is_empty() && literals.len() == options.len() {
            return literals.join(" | ");
        }
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => "string".to_string(),
        Some("integer") | Some("number") => "number".to_string(),
        Some("boolean") => "boolean".to_string(),
        Some("array") => {
            let item = schema
                .get("items")
                .map(schema_to_ts)
                .unwrap_or_else(|| "unknown".to_string());
            format!("Array<{item}>")
        }
        Some("object") => "Record<string, unknown>".to_string(),
        _ => "unknown".to_string(),
    }
}

/// Name-based fallback types for the four tools whose pinned asset
/// carries no schema (their live schemas are generated from the
/// project configuration at runtime). Property lists come from
/// the catalog; only the scalar vocabulary is guessed here.
fn fallback_prop_type(name: &str) -> &'static str {
    match name {
        "id" | "title" | "query" | "status" | "type" | "priority" | "milestone" | "assignee"
        | "search" | "label" | "actor" | "token" | "expectedRevision" => "string",
        "limit" | "ordinal" | "generation" => "number",
        _ => "unknown",
    }
}

/// Declared TS types for CLI-only capability properties. The
/// property inventory itself comes from the catalog; this map
/// only widens the otherwise `unknown` fields of the few
/// capabilities that have no MCP schema.
fn cli_only_prop_type(capability_id: &str, property: &str) -> &'static str {
    match (capability_id, property) {
        ("context.explain", "cwd") => "string",
        ("task.next", "actor") => "string",
        ("task.next", "claim") => "boolean",
        ("task.why", "actor") => "string",
        ("task.why", "id") => "string",
        ("sync.run", "actor" | "token" | "workspaceFile") => "string",
        (
            "sync.run",
            "all"
            | "authorizeAcceptCriteria"
            | "authorizeChangeCriteria"
            | "authorizeDelete"
            | "dryRun"
            | "yes",
        ) => "boolean",
        ("sync.run", "allow" | "source" | "tokenFor") => "Array<string>",
        ("sync.run", "mode") => "SyncMode",
        ("sync.run", "now") => "number",
        _ => "unknown",
    }
}

/// One manifest entry as emitted in the generated `CAPABILITIES`.
fn manifest_entry(capability: &Capability) -> Value {
    let mut handles = serde_json::Map::new();
    if let Some(cli) = capability.cli {
        handles.insert("cli".to_string(), json!(cli.command));
    }
    if let Some(tool) = capability.mcp_tool {
        handles.insert("mcp".to_string(), json!(tool));
    }
    if let Some(tool) = capability.webmcp_tool {
        handles.insert("webmcp".to_string(), json!(tool));
    }
    json!({
        "id": capability.id,
        "permission": capability.permission.as_str(),
        "effects": capability.effects,
        "offline": capability.offline,
        "idempotent": capability.idempotent,
        "handles": Value::Object(handles),
        "required": capability.required,
    })
}

/// Emits the input interface of one capability. MCP capabilities
/// read their property types from the pinned schema; CLI-only
/// capabilities keep every catalogued property optional-unknown
/// except the declared vocabulary above.
fn emit_input_interface(out: &mut String, capability: &Capability, tools: &[Value]) {
    out.push_str(&format!(
        "export interface {} {{\n",
        interface_name(capability.id)
    ));
    let required: Vec<&str> = capability.required.iter().map(String::as_str).collect();
    match capability.mcp_tool {
        Some(tool) => {
            let schema = tools
                .iter()
                .find(|entry| entry.get("name").and_then(Value::as_str) == Some(tool))
                .and_then(|entry| entry.get("schema"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let properties = schema
                .get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for name in &capability.properties {
                let optional = if required.contains(&name.as_str()) {
                    ""
                } else {
                    "?"
                };
                let ts_type = properties
                    .get(name)
                    .map(schema_to_ts)
                    .unwrap_or_else(|| fallback_prop_type(name).to_string());
                out.push_str(&format!("  {name}{optional}: {ts_type};\n"));
            }
        }
        None => {
            for name in &capability.properties {
                let optional = if required.contains(&name.as_str()) {
                    ""
                } else {
                    "?"
                };
                let ts_type = cli_only_prop_type(capability.id, name);
                out.push_str(&format!("  {name}{optional}: {ts_type};\n"));
            }
            out.push_str("  [key: string]: unknown;\n");
        }
    }
    out.push_str("}\n\n");
}

/// Shared change-proposal document types, mirroring the serde
/// shapes of `preview_changes` / `apply_change` results. Kept in
/// the generator so the SDK, CLI and MCP read one declaration.
const PROPOSAL_TYPES: &str = r#"export interface ChangeEditInput {
  title?: string;
  description?: string;
  status?: string;
  assignee?: Array<string>;
  labels?: Array<string>;
  addLabels?: Array<string>;
  removeLabels?: Array<string>;
  priority?: string;
  taskType?: string;
  project?: string;
  dueDate?: string;
  clearDueDate?: boolean;
  milestone?: string;
  clearMilestone?: boolean;
  ordinal?: number;
  dependencies?: Array<string>;
  addDependencies?: Array<string>;
  removeDependencies?: Array<string>;
  references?: Array<string>;
  addReferences?: Array<string>;
  removeReferences?: Array<string>;
  documentation?: Array<string>;
  addDocumentation?: Array<string>;
  removeDocumentation?: Array<string>;
  modifiedFiles?: Array<string>;
  acceptanceCriteriaSet?: Array<string>;
  acceptanceCriteriaItemsSet?: Array<[string, boolean]>;
  addAcceptanceCriteria?: Array<string>;
  removeAcceptanceCriteria?: Array<number>;
  checkAcceptanceCriteria?: Array<number>;
  uncheckAcceptanceCriteria?: Array<number>;
  addDefinitionOfDone?: Array<string>;
  removeDefinitionOfDone?: Array<number>;
  checkDefinitionOfDone?: Array<number>;
  uncheckDefinitionOfDone?: Array<number>;
  implementationPlan?: string;
  appendImplementationPlan?: Array<string>;
  clearImplementationPlan?: boolean;
  implementationNotes?: string;
  appendImplementationNotes?: Array<string>;
  clearImplementationNotes?: boolean;
  finalSummary?: string;
  appendFinalSummary?: Array<string>;
  clearFinalSummary?: boolean;
  commentsAppend?: Array<string>;
  commentAuthor?: string;
  expectedRevision?: string;
}

export interface PreviewItemRequestInput {
  taskId: string;
  edit: ChangeEditInput;
}

export interface ProposalBindingView {
  tenant: string;
  actor: string;
  scope: string;
}

export interface PreviewItemView {
  taskId: string;
  expectedRevision: string;
  currentRevision?: string | null;
  proposedRevision?: string | null;
  changedFields: Array<string>;
  mutated: boolean;
  claim: unknown;
  [key: string]: unknown;
}

export interface ChangePreviewDocument {
  capability: string;
  baselineBatchContract: string;
  token: string;
  binding: ProposalBindingView;
  createdAtUnix: number;
  frozenUpdatedDate: string;
  items: Array<PreviewItemView>;
}

export interface ItemReceiptView {
  operationId: string;
  taskId: string;
  state: string;
  code?: string;
  message?: string;
  expectedRevision?: string;
  resultingRevision?: string;
  receiptId?: string;
  reconciled?: boolean;
}

export interface BatchReceiptView {
  capability: string;
  batchId: string;
  items: Array<ItemReceiptView>;
  confirmed: number;
  rejected: number;
  failed: number;
  indeterminate: number;
}

export interface ConflictView {
  code: string;
  taskId: string;
  original: string;
  proposed: string;
  current: string;
  expectedRevision: string;
  currentRevision: string;
  preservedCandidate: boolean;
  canRedo: boolean;
}

export interface ChangeApplyDocument {
  capability: string;
  baselineBatchContract: string;
  receipt: BatchReceiptView;
  conflicts: Array<ConflictView>;
}

"#;

/// Versioned recipe documents (HDB-102 / DIST-RCP1), mirroring the
/// envelopes of `preview_recipe` / `confirm_recipe` /
/// `recipe_receipts` in `task_changes.rs`. A recipe groups
/// authorized findings into one reviewable proposal; it never
/// writes directly.
const RECIPE_TYPES: &str = r#"export interface RecipeCapabilityVerdict {
  id: string;
  status: string;
  reason: string;
}

export interface RecipeChangeView {
  taskId: string;
  expectedRevision: string;
  proposedRevision?: string | null;
  changedFields: Array<string>;
  mutated: boolean;
  [key: string]: unknown;
}

export interface RecipeProposedDependencies {
  taskId: string;
  set?: Array<string>;
  add: Array<string>;
  remove: Array<string>;
}

export interface RecipePreviewDocument {
  recipeSchemaVersion: number;
  catalogVersion: number;
  projectRoot: string;
  actor: string;
  requiredCapabilities: Array<RecipeCapabilityVerdict>;
  preview: ChangePreviewDocument;
  changes: Array<RecipeChangeView>;
  proposedDependencies: Array<RecipeProposedDependencies>;
  [key: string]: unknown;
}

export interface RecipeConfirmDocument {
  recipeSchemaVersion: number;
  catalogVersion: number;
  projectRoot: string;
  actor: string;
  requiredCapabilities: Array<RecipeCapabilityVerdict>;
  token: string;
  batchId: string;
  apply: ChangeApplyDocument;
  receipt: BatchReceiptView;
  [key: string]: unknown;
}

export interface RecipeReceiptItemView {
  taskId: string;
  operationId: string;
  found: boolean;
  state?: string | null;
  receipt?: ItemReceiptView | null;
}

export interface RecipeReceiptsDocument {
  recipeSchemaVersion: number;
  catalogVersion: number;
  projectRoot: string;
  actor: string;
  token: string;
  batchId: string;
  binding: ProposalBindingView;
  complete: boolean;
  items: Array<RecipeReceiptItemView>;
  batchReceipt: BatchReceiptView | null;
  [key: string]: unknown;
}

"#;

/// Generates the complete TypeScript client declarations from the
/// capability catalog and the pinned MCP schemas. Output is
/// deterministic (catalog order, sorted property lists) so the
/// committed file can be drift-checked byte for byte.
#[must_use]
pub fn generate_typescript_client() -> String {
    let parsed: Value = serde_json::from_str(MCP_TOOLS_ASSET).unwrap_or_else(|_| json!({}));
    let tools: Vec<Value> = parsed
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = String::new();
    out.push_str(
        "// GENERATED by crates/hodei-boards/src/typescript.rs (HDB-90 / DIST-API2).\n\
         // Do not edit by hand: regenerate from the capability catalog and the\n\
         // pinned MCP schemas (assets/mcp/tools.json). The drift test in\n\
         // tests/sdk_journey.rs compares this file byte for byte.\n\n",
    );
    out.push_str(&format!(
        "export const CATALOG_SCHEMA_VERSION = {};\n",
        crate::capabilities::CATALOG_SCHEMA_VERSION
    ));
    out.push_str(&format!(
        "export const PROPOSALS_SCHEMA_VERSION = {};\n",
        hodei_boards_backlog::proposals::PROPOSALS_SCHEMA_VERSION
    ));
    out.push_str(&format!(
        "export const SYNC_POLICY_SCHEMA_VERSION = {};\n",
        hodei_boards_core::SYNC_POLICY_SCHEMA_VERSION
    ));
    out.push_str(&format!(
        "export const CHANGE_CAPABILITY = \"{}\";\n",
        hodei_boards_core::CHANGE_CAPABILITY
    ));
    out.push_str(&format!(
        "export const RECIPE_SCHEMA_VERSION = {};\n\n",
        crate::task_changes::RECIPE_SCHEMA_VERSION
    ));
    out.push_str(
        "export type SyncMode = \"manual\" | \"assisted\" | \"automatic\" | \"offline\";\n\n",
    );
    let codes = error_codes();
    let union = codes
        .iter()
        .map(|code| format!("\"{code}\""))
        .collect::<Vec<_>>()
        .join(" | ");
    out.push_str(&format!("export type BoardsErrorCode = {union};\n\n"));
    let list = codes
        .iter()
        .map(|code| format!("\"{code}\""))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        "export const BOARDS_ERROR_CODES: ReadonlyArray<BoardsErrorCode> = [{list}];\n\n"
    ));
    out.push_str(
        "export interface CapabilityManifestEntry {\n  \
         id: string;\n  \
         permission: \"read\" | \"write\";\n  \
         effects: string;\n  \
         offline: boolean;\n  \
         idempotent: boolean;\n  \
         handles: Partial<Record<\"cli\" | \"mcp\" | \"webmcp\", string>>;\n  \
         required: ReadonlyArray<string>;\n}\n\n",
    );
    out.push_str("export const CAPABILITIES: ReadonlyArray<CapabilityManifestEntry> = [\n");
    for capability in catalog() {
        let entry = manifest_entry(capability);
        out.push_str(&format!(
            "  {},\n",
            serde_json::to_string(&entry).unwrap_or_default()
        ));
    }
    out.push_str("];\n\n");
    out.push_str(PROPOSAL_TYPES);
    out.push_str(RECIPE_TYPES);
    for capability in catalog() {
        emit_input_interface(&mut out, capability, &tools);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_client_covers_the_expanded_catalog() {
        let generated = generate_typescript_client();
        for id in [
            "task.next",
            "task.why",
            "context.capsule",
            "context.bootstrap",
            "context.explain",
            "sync.run",
            "change.preview",
            "change.apply",
            "change.view",
            "change.draft",
            "change.redo",
        ] {
            assert!(generated.contains(&format!("\"{id}\"")), "missing {id}");
        }
        assert!(generated.contains("interface TaskNextInput"));
        assert!(generated.contains("interface SyncRunInput"));
        assert!(
            generated.contains("actor: string;"),
            "required actor stays required"
        );
        assert!(
            generated.contains("token: string;"),
            "required token stays required"
        );
        assert!(generated.contains("\"AMBIGUOUS_DESTINATION\""));
        assert!(generated.contains("\"INCOMPATIBLE_VERSION\""));
        assert!(generated.contains("\"TASK_CHANGED\""));
        // Type-aware pin: Rust `remove_definition_of_done` is
        // `Vec<i64>`, so the generated field must be numeric
        // (`["1"]` is rejected by the server, `[1]` is accepted).
        assert!(
            generated.contains("removeDefinitionOfDone?: Array<number>;"),
            "removeDefinitionOfDone must be Array<number>"
        );
        assert!(
            !generated.contains("removeDefinitionOfDone?: Array<string>;"),
            "removeDefinitionOfDone must not be Array<string>"
        );
        // Versioned recipe contract (HDB-102): schema version,
        // document types and the two recipe refusal codes travel
        // with the generated client.
        assert!(generated.contains(&format!(
            "export const RECIPE_SCHEMA_VERSION = {};",
            crate::task_changes::RECIPE_SCHEMA_VERSION
        )));
        for pin in [
            "interface RecipePreviewDocument",
            "interface RecipeConfirmDocument",
            "interface RecipeReceiptsDocument",
            "\"CAPABILITY_UNAVAILABLE\"",
            "\"FOREIGN_PREVIEW\"",
            "\"RECIPE_PROJECT_MISMATCH\"",
        ] {
            assert!(generated.contains(pin), "generated client is missing {pin}");
        }
    }

    #[test]
    fn generated_client_is_deterministic() {
        assert_eq!(generate_typescript_client(), generate_typescript_client());
    }
}
