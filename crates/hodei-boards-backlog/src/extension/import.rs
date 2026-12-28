//! Import preparation for portable extension documents.
//!
//! The coordinator validates the document through the `schema` module,
//! builds the typed document and reports preserved, omitted and
//! non-representable fields. It performs no writes.

use hodei_boards_core::extension::{
    is_operational_authority_key, ExtensionDocument, ExtensionError, ImportExportReport,
    PlanningFields, TaskIdentity, TypedLink, EXTENSION_VERSION,
};
use serde_json::Value;

use crate::mutate::split_document;

use super::schema::{
    scan_unknown_keys, strict_schema_version, validate_export_schema, validate_namespace,
};
use super::{
    find_extension_block, line_info, normalize_key, parse_extension, ExtensionStatus, ImportOutcome,
};

/// Field names of the extension block that the typed model manages.
const MANAGED_EXTENSION_KEYS: &[&str] = &["schemaversion", "identity", "links", "planning"];

/// Parses a portable export document for import, applying the portability
/// policy and failing closed on unknown versions or incomplete identity.
pub fn prepare_import(value: &Value) -> Result<ImportOutcome, ExtensionError> {
    let Some(root) = value.as_object() else {
        return Err(ExtensionError::InvalidField("input"));
    };
    let mut report = ImportExportReport::new();

    if let Some(schema) = root.get("schema") {
        validate_export_schema(schema)?;
    }
    if let Some(namespace) = root.get("namespace") {
        validate_namespace(namespace)?;
    }
    if let Some(schema_version) = root.get("schemaVersion") {
        strict_schema_version(schema_version, "schemaVersion")?;
    }

    let extension_value = if let Some(extension) = root.get("extension") {
        scan_unknown_keys(
            value,
            "input",
            &[
                "schema",
                "namespace",
                "baseline",
                "extension",
                "identityResolution",
                "report",
            ],
            &mut report,
        );
        scan_unknown_keys(
            extension,
            "extension",
            &["status", "identity", "links", "planning", "rawPreserved"],
            &mut report,
        );
        extension
    } else {
        scan_unknown_keys(
            value,
            "input",
            &["schemaVersion", "identity", "links", "planning"],
            &mut report,
        );
        value
    };

    if let Some(schema_version) = extension_value.get("schemaVersion") {
        strict_schema_version(schema_version, "extension.schemaVersion")?;
    }
    if let Some(status) = extension_value.get("status").and_then(Value::as_str) {
        if status != "known" && status != "absent" {
            return Err(ExtensionError::InvalidField("extension.status"));
        }
    }
    let Some(identity_value) = extension_value.get("identity") else {
        return Err(ExtensionError::InvalidField("identity"));
    };
    scan_unknown_keys(
        identity_value,
        "extension.identity",
        &["account", "sourceId", "taskId", "incarnation"],
        &mut report,
    );
    let identity: TaskIdentity = serde_json::from_value(identity_value.clone())
        .map_err(|_| ExtensionError::InvalidField("identity"))?;
    identity.validate_resolved()?;

    let links_value = extension_value
        .get("links")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    if let Some(items) = links_value.as_array() {
        for (index, item) in items.iter().enumerate() {
            scan_unknown_keys(
                item,
                &format!("extension.links[{index}]"),
                &["relation", "target", "provenance", "revision"],
                &mut report,
            );
        }
    }
    let links: Vec<TypedLink> =
        serde_json::from_value(links_value).map_err(|_| ExtensionError::InvalidField("links"))?;
    for link in &links {
        link.validate()?;
    }
    let planning_value = extension_value
        .get("planning")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    scan_unknown_keys(
        &planning_value,
        "extension.planning",
        &["team", "workType", "iteration"],
        &mut report,
    );
    let planning: PlanningFields = serde_json::from_value(planning_value)
        .map_err(|_| ExtensionError::InvalidField("planning"))?;
    planning.validate()?;

    let document = ExtensionDocument {
        schema_version: EXTENSION_VERSION,
        identity: Some(identity.clone()),
        links,
        planning,
    };
    document.validate_for_storage()?;

    if identity.incarnation.is_some() {
        report.preserved.push("extension.identity".to_string());
    }
    if !document.links.is_empty() {
        report.preserved.push("extension.links".to_string());
    }
    if !document.planning.is_empty() {
        report.preserved.push("extension.planning".to_string());
    }
    if let Some(raw) = extension_value.get("rawPreserved") {
        let _ = raw;
        report
            .not_representable
            .push("extension.rawPreserved".to_string());
    }
    report.normalize();
    Ok(ImportOutcome { document, report })
}

/// Parses a portable document for import and binds its identity to the
/// destination task visible ID.
///
/// A document that names another task fails closed so an imported identity
/// can never point evidence at a task different from the one being written.
pub fn prepare_import_for_task(
    value: &Value,
    expected_task_id: &str,
) -> Result<ImportOutcome, ExtensionError> {
    let outcome = prepare_import(value)?;
    if let Some(identity) = &outcome.document.identity {
        if identity.task_id != expected_task_id {
            return Err(ExtensionError::IdentityConflict {
                recorded: identity_label(identity),
                requested: format!(
                    "{}/{}/{}",
                    identity.account, identity.source_id, expected_task_id
                ),
            });
        }
    }
    Ok(outcome)
}

/// Returns a fail-closed reason when replacing the extension block of a task
/// would silently destroy an unknown or unparseable block.
#[must_use]
pub fn extension_import_blocker(content: &str) -> Option<String> {
    match parse_extension(content).status {
        ExtensionStatus::UnknownVersion(version) => Some(format!(
            "existing extension schemaVersion {version} is not interpreted and would be overwritten"
        )),
        ExtensionStatus::Unparseable => {
            Some("existing extension block is unparseable and would be overwritten".to_string())
        }
        ExtensionStatus::Absent | ExtensionStatus::Known => None,
    }
}

/// Fields of an existing extension block that an import would replace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExistingExtensionFields {
    /// Field paths the import replaces without carrying them over.
    pub dropped: Vec<String>,
    /// Field paths the import omits because they carry operational authority.
    pub omitted: Vec<String>,
}

/// Returns the fields of an existing extension block that an import replaces.
///
/// The typed model manages `schemaVersion`, `identity`, `links` and
/// `planning`. Every other field of the block is either operational authority,
/// which the policy omits, or a field the typed model cannot carry, which the
/// import reports instead of losing it silently.
#[must_use]
pub fn existing_extension_fields(content: &str) -> ExistingExtensionFields {
    let mut fields = ExistingExtensionFields::default();
    let Some(split) = split_document(content) else {
        return fields;
    };
    let Some(raw) = find_extension_block(split.header) else {
        return fields;
    };
    let lines: Vec<&str> = raw.lines().collect();
    let mut base_indent: Option<usize> = None;
    for line in lines.iter().skip(1) {
        if let Some((indent, _)) = line_info(line) {
            base_indent = Some(base_indent.map_or(indent, |current| current.min(indent)));
        }
    }
    let Some(base_indent) = base_indent else {
        return fields;
    };
    for line in lines.iter().skip(1) {
        let Some((indent, trimmed)) = line_info(line) else {
            continue;
        };
        if indent != base_indent {
            continue;
        }
        let Some((raw_key, _)) = trimmed.split_once(':') else {
            continue;
        };
        let key = normalize_key(raw_key);
        if key.is_empty() {
            continue;
        }
        let compacted: String = key
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .map(|ch| ch.to_ascii_lowercase())
            .collect();
        if MANAGED_EXTENSION_KEYS.contains(&compacted.as_str()) {
            continue;
        }
        let path = format!("existing.extension.{key}");
        if is_operational_authority_key(&key) {
            fields.omitted.push(path);
        } else {
            fields.dropped.push(path);
        }
    }
    fields
}

/// Maps an extension-core result into a redacted display representation.
#[must_use]
pub fn identity_label(identity: &TaskIdentity) -> String {
    format!(
        "{}/{}/{}",
        identity.account, identity.source_id, identity.task_id
    )
}
