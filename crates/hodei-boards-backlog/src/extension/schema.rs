//! Schema and namespace validation of portable export documents.
//!
//! These checks fail closed on unknown schema identifiers, namespaces and
//! versions, and scan JSON documents for unknown or authority-carrying
//! keys into the import/export report. They build no typed document and
//! perform no writes.

use hodei_boards_core::extension::{
    is_operational_authority_key, ExtensionError, ImportExportReport, EXTENSION_NAMESPACE,
    EXTENSION_VERSION,
};
use serde_json::Value;

use super::EXPORT_SCHEMA;

/// Prefix of the export schema identifier; the suffix carries the version.
const EXPORT_SCHEMA_PREFIX: &str = "hodei-boards/extension-export@";

fn collect_nested_authority(value: &Value, path: &str, report: &mut ImportExportReport) {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                let child_path = format!("{path}.{key}");
                if is_operational_authority_key(key) {
                    report.omitted_by_policy.push(child_path);
                } else {
                    collect_nested_authority(child, &child_path, report);
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_nested_authority(item, &format!("{path}[{index}]"), report);
            }
        }
        _ => {}
    }
}

pub(super) fn scan_unknown_keys(
    value: &Value,
    path: &str,
    allowed: &[&str],
    report: &mut ImportExportReport,
) {
    let Some(object) = value.as_object() else {
        return;
    };
    for (key, child) in object {
        if allowed.contains(&key.as_str()) {
            continue;
        }
        let child_path = format!("{path}.{key}");
        if is_operational_authority_key(key) {
            report.omitted_by_policy.push(child_path);
        } else {
            report.not_representable.push(child_path.clone());
            collect_nested_authority(child, &child_path, report);
        }
    }
}

/// Validates the export schema identifier of a portable document.
///
/// Only the schema this build produces is interpreted. Any other identifier
/// fails closed instead of being read as a permission.
pub(super) fn validate_export_schema(value: &Value) -> Result<(), ExtensionError> {
    let Some(schema) = value.as_str() else {
        return Err(ExtensionError::InvalidField("schema"));
    };
    if schema == EXPORT_SCHEMA {
        return Ok(());
    }
    if let Some(version) = schema.strip_prefix(EXPORT_SCHEMA_PREFIX) {
        if let Ok(version) = version.parse::<u32>() {
            return Err(ExtensionError::UnsupportedVersion(version));
        }
    }
    Err(ExtensionError::InvalidField("schema"))
}

/// Validates the namespace descriptor of a portable document.
///
/// A namespace that is not a mapping, or that does not carry the version this
/// build interprets, fails closed.
pub(super) fn validate_namespace(value: &Value) -> Result<(), ExtensionError> {
    let Some(namespace) = value.as_object() else {
        return Err(ExtensionError::InvalidField("namespace"));
    };
    if let Some(name) = namespace.get("name") {
        let Some(name) = name.as_str() else {
            return Err(ExtensionError::InvalidField("namespace.name"));
        };
        if name != EXTENSION_NAMESPACE {
            return Err(ExtensionError::InvalidField("namespace.name"));
        }
    }
    let Some(version) = namespace.get("version") else {
        return Err(ExtensionError::InvalidField("namespace.version"));
    };
    strict_schema_version(version, "namespace.version")?;
    Ok(())
}

pub(super) fn strict_schema_version(
    value: &Value,
    field: &'static str,
) -> Result<u32, ExtensionError> {
    let Some(number) = value.as_u64() else {
        return Err(ExtensionError::InvalidField(field));
    };
    let Ok(number) = u32::try_from(number) else {
        return Err(ExtensionError::InvalidField(field));
    };
    if number != EXTENSION_VERSION {
        return Err(ExtensionError::UnsupportedVersion(number));
    }
    Ok(number)
}
