//! The `project.toml` manifest record: fixed at creation as the
//! single authority identity of the project, parsed back verbatim
//! on reopen. Nothing here rewrites `profile` or `source_key`.

use std::path::Path;

use crate::journal::SourceProfile;

use super::LocalProjectError;

fn escape_toml(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let inner = trimmed.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => return None,
            }
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

/// Manifest record fixed at creation: the single authority identity
/// of the project. Reopening reads it back verbatim; nothing rewrites
/// `profile` or `source_key` afterwards.
#[derive(Debug, Clone)]
pub(super) struct Manifest {
    pub(super) slug: String,
    pub(super) source_key: String,
    pub(super) profile: SourceProfile,
    pub(super) ref_name: String,
    pub(super) task_prefix: String,
    pub(super) writer_id: String,
}

impl Manifest {
    pub(super) fn render(&self) -> String {
        format!(
            "version = 1\nslug = \"{}\"\nsource_key = \"{}\"\nprofile = \"{}\"\nref_name = \"{}\"\ntask_prefix = \"{}\"\nwriter_id = \"{}\"\n",
            escape_toml(&self.slug),
            escape_toml(&self.source_key),
            self.profile.as_str(),
            escape_toml(&self.ref_name),
            escape_toml(&self.task_prefix),
            escape_toml(&self.writer_id)
        )
    }

    pub(super) fn parse(content: &str, path: &Path) -> Result<Self, LocalProjectError> {
        let bad = |message: String| LocalProjectError::Manifest {
            path: path.display().to_string(),
            message,
        };
        let mut fields: std::collections::BTreeMap<String, String> = Default::default();
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(eq) = line.find('=') else {
                return Err(bad(format!("expected `key = value`, found {line:?}")));
            };
            let key = line[..eq].trim().to_string();
            let raw_value = line[eq + 1..].trim();
            let value = if key == "version" && !raw_value.starts_with('"') {
                raw_value.to_string()
            } else {
                parse_toml_string(raw_value)
                    .ok_or_else(|| bad(format!("value of {key} is not a quoted string")))?
            };
            if fields.insert(key.clone(), value).is_some() {
                return Err(bad(format!("duplicate key {key:?}")));
            }
        }
        if fields.get("version").map(String::as_str) != Some("1") {
            return Err(bad(
                "unsupported or missing manifest version: expected 1".to_string()
            ));
        }
        let mut take = |key: &str| -> Result<String, LocalProjectError> {
            fields
                .remove(key)
                .ok_or_else(|| bad(format!("missing {key}")))
        };
        let slug = take("slug")?;
        let source_key = take("source_key")?;
        let profile_raw = take("profile")?;
        let profile = SourceProfile::parse(&profile_raw)
            .ok_or_else(|| bad(format!("unknown profile {profile_raw:?}")))?;
        Ok(Self {
            slug,
            source_key,
            profile,
            ref_name: take("ref_name")?,
            task_prefix: take("task_prefix")?,
            writer_id: take("writer_id")?,
        })
    }
}
