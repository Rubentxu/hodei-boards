//! Surgical planning patch: value and shape validation plus the
//! byte-preserving rewrite of the `planning` sub-block.
//!
//! This module performs no policy redaction and no filesystem writes.
//! Validation fails closed before any line is rewritten, and callers
//! coordinate persistence around the returned document.

use hodei_boards_core::extension::{PlanningFields, EXTENSION_KEY};

use crate::mutate::decode_yaml_key;

use super::{parse_extension, yaml_string, ExtensionStatus};

/// Patch of the `planning` sub-block of the portable extension
/// (HDB-40 / UX-02). Outer `None` keeps the current value,
/// `Some(None)` clears it and `Some(Some(value))` sets the
/// trimmed value. Only these three fields are ever touched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanningPatch {
    /// Team patch.
    pub team: Option<Option<String>>,
    /// Work-type patch.
    pub work_type: Option<Option<String>>,
    /// Iteration patch.
    pub iteration: Option<Option<String>>,
}

impl PlanningPatch {
    /// A patch that only sets the iteration.
    #[must_use]
    pub fn iteration(value: impl Into<String>) -> Self {
        Self {
            team: None,
            work_type: None,
            iteration: Some(Some(value.into())),
        }
    }

    /// Whether every field is kept as-is.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.team.is_none() && self.work_type.is_none() && self.iteration.is_none()
    }
}

/// Refusal to patch planning fields. Every variant is a clear,
/// fail-closed refusal: the caller writes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanningPatchError {
    /// The block declares a version this build does not interpret.
    UnsupportedVersion(u32),
    /// The block could not be parsed as the versioned subset.
    Unparseable,
    /// A planning value uses flow style this writer does not edit.
    FlowStyle,
    /// A planning field appears more than once.
    DuplicateKey(String),
    /// A touched field has nested/block content under its line.
    UnsupportedShape(String),
    /// A new value does not satisfy the planning contract.
    InvalidValue(String),
    /// The document has no usable YAML frontmatter.
    NoFrontmatter,
}

impl std::fmt::Display for PlanningPatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedVersion(version) => write!(
                f,
                "cannot update planning: portable extension schemaVersion {version} is not interpreted by this build; the task was left unchanged"
            ),
            Self::Unparseable => write!(
                f,
                "cannot update planning: portable extension block could not be parsed; the task was left unchanged"
            ),
            Self::FlowStyle => write!(
                f,
                "cannot update planning: the planning block uses flow style; rewrite it as a block mapping (team:/workType:/iteration:) and try again; the task was left unchanged"
            ),
            Self::DuplicateKey(field) => write!(
                f,
                "cannot update planning: duplicate planning field '{field}'; fix the task file and try again; the task was left unchanged"
            ),
            Self::UnsupportedShape(field) => write!(
                f,
                "cannot update planning: planning field '{field}' has nested or block content this writer does not edit; the task was left unchanged"
            ),
            Self::InvalidValue(message) => {
                write!(f, "invalid planning value: {message}")
            }
            Self::NoFrontmatter => write!(
                f,
                "cannot update planning: task has no YAML frontmatter; the task was left unchanged"
            ),
        }
    }
}

impl std::error::Error for PlanningPatchError {}

/// Planning fields read from one task document, with the
/// extension state declared instead of guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanningRead {
    /// No extension block present.
    Absent,
    /// Version-1 block interpreted.
    Known(PlanningFields),
    /// Block declares an unsupported version.
    UnknownVersion(u32),
    /// Block could not be parsed.
    Unparseable,
}

/// Reads the planning fields of one task document.
///
/// A version-1 block whose `planning` shape the surgical
/// writer cannot edit safely (flow style, duplicated planning
/// block or fields, nested values under known fields, tab
/// indentation or a duplicated top-level extension key) is
/// declared `Unparseable` instead of being guessed as known
/// or empty planning: what the surgical reader cannot patch
/// with certainty is declared, never invented. Unknown
/// extension fields beside a well-formed planning block stay
/// `Known` and are preserved verbatim by the writer.
#[must_use]
pub fn read_planning_fields(content: &str) -> PlanningRead {
    let parsed = parse_extension(content);
    match parsed.status {
        ExtensionStatus::Absent => PlanningRead::Absent,
        ExtensionStatus::Known => match parsed.document {
            Some(document) => {
                if planning_shape_uninterpretable(content) {
                    PlanningRead::Unparseable
                } else {
                    PlanningRead::Known(document.planning)
                }
            }
            None => PlanningRead::Unparseable,
        },
        ExtensionStatus::UnknownVersion(version) => PlanningRead::UnknownVersion(version),
        ExtensionStatus::Unparseable => PlanningRead::Unparseable,
    }
}

fn patch_line_body(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .unwrap_or(line)
}

fn patch_line_eol(line: &str) -> &str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

fn patch_indent(body: &str) -> usize {
    body.chars()
        .take_while(|ch| *ch == ' ' || *ch == '\t')
        .count()
}

fn patch_is_fence(body: &str) -> bool {
    !body.starts_with(' ') && !body.starts_with('\t') && body.trim_end() == "---"
}

fn patch_normalized_key(raw_key: &str) -> String {
    decode_yaml_key(raw_key)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

/// Splits one mapping line into (raw key text, value part after
/// the colon). The key is read from the trimmed-start remainder.
fn patch_split_key(body: &str) -> Option<(String, String)> {
    let rest = body.trim_start_matches([' ', '\t']);
    let (raw_key, value) = rest.split_once(':')?;
    Some((raw_key.to_string(), value.to_string()))
}

/// Trailing YAML comment of a value part, if any, keeping the
/// whitespace before `#`. `#` inside quotes is not a comment.
fn patch_comment_suffix(value: &str) -> String {
    let mut quote: Option<char> = None;
    let mut previous = '\0';
    let bytes: Vec<char> = value.chars().collect();
    for (index, ch) in bytes.iter().enumerate() {
        match quote {
            Some('\'') => {
                if *ch == '\'' {
                    quote = None;
                }
            }
            Some('"') => {
                if *ch == '"' && previous != '\\' {
                    quote = None;
                }
            }
            _ => match ch {
                '\'' | '"' => quote = Some(*ch),
                '#' if index > 0 && (previous == ' ' || previous == '\t') => {
                    let start = value
                        .char_indices()
                        .nth(index)
                        .map(|(position, _)| position)
                        .unwrap_or(value.len());
                    let mut suffix_start = start;
                    while suffix_start > 0
                        && matches!(
                            value.as_bytes().get(suffix_start - 1),
                            Some(b' ') | Some(b'\t')
                        )
                    {
                        suffix_start -= 1;
                    }
                    return value[suffix_start..].to_string();
                }
                _ => {}
            },
        }
        previous = *ch;
    }
    String::new()
}

fn patch_value_without_comment(value: &str) -> &str {
    let suffix = patch_comment_suffix(value);
    if suffix.is_empty() {
        value
    } else {
        &value[..value.len() - suffix.len()]
    }
}

/// Canonical planning fields in render order:
/// (normalized key, wire key, patch slot).
const PLANNING_FIELD_ORDER: [(&str, &str); 3] = [
    ("team", "team"),
    ("worktype", "workType"),
    ("iteration", "iteration"),
];

fn patch_field_value<'a>(patch: &'a PlanningPatch, normalized: &str) -> Option<&'a Option<String>> {
    match normalized {
        "team" => patch.team.as_ref(),
        "worktype" => patch.work_type.as_ref(),
        "iteration" => patch.iteration.as_ref(),
        _ => None,
    }
}

/// True when the frontmatter header (lines before `closing`)
/// indents with a tab or repeats the top-level extension key:
/// forms a YAML reader cannot read at all, so the baseline
/// cannot find the task either. Declared, never guessed.
fn header_shape_uninterpretable(lines: &[String], closing: usize) -> bool {
    let mut hodei_keys = 0usize;
    for index in 1..closing {
        let body = patch_line_body(&lines[index]);
        let mut has_tab = false;
        for ch in body.chars() {
            if ch == '\t' {
                has_tab = true;
                break;
            }
            if ch != ' ' {
                break;
            }
        }
        if has_tab {
            return true;
        }
        if patch_indent(body) == 0 && !body.trim().is_empty() && !body.trim_start().starts_with('#')
        {
            if let Some((raw_key, _)) = patch_split_key(body) {
                if decode_yaml_key(&raw_key) == EXTENSION_KEY {
                    hodei_keys += 1;
                }
            }
        }
    }
    hodei_keys > 1
}

/// True when the `hodei.planning` shape of the document is one
/// the surgical writer cannot interpret safely: flow-style or
/// otherwise non-empty planning value, a duplicated planning
/// block, a duplicated known planning field, or nested/block
/// content under a known planning field. Mirrors the scans in
/// [`apply_planning_patch`] without a patch to touch.
fn planning_shape_uninterpretable(content: &str) -> bool {
    let lines: Vec<String> = content.split_inclusive('\n').map(str::to_string).collect();
    if lines.is_empty() {
        return false;
    }
    let first_body = patch_line_body(&lines[0])
        .strip_prefix('\u{feff}')
        .unwrap_or_else(|| patch_line_body(&lines[0]));
    if !patch_is_fence(first_body) {
        return false;
    }
    let Some(closing_offset) = lines
        .iter()
        .skip(1)
        .position(|line| patch_is_fence(patch_line_body(line)))
    else {
        return false;
    };
    let closing = closing_offset + 1;
    if header_shape_uninterpretable(&lines, closing) {
        return true;
    }
    let mut block_start: Option<usize> = None;
    for index in 1..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != 0 {
            continue;
        }
        if body.trim().is_empty() || body.trim_start().starts_with('#') {
            continue;
        }
        if let Some((raw_key, _)) = patch_split_key(body) {
            if decode_yaml_key(&raw_key) == EXTENSION_KEY {
                block_start = Some(index);
                break;
            }
        }
    }
    let Some(block_start) = block_start else {
        return false;
    };
    let mut block_end = closing;
    for index in (block_start + 1)..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) == 0 && !body.trim().is_empty() && !body.trim_start().starts_with('#')
        {
            block_end = index;
            break;
        }
    }
    let inner_indent = ((block_start + 1)..block_end)
        .map(|index| patch_line_body(&lines[index]))
        .find(|body| !body.trim().is_empty())
        .map_or(2, patch_indent);
    let mut planning_lines: Vec<usize> = Vec::new();
    for index in (block_start + 1)..block_end {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != inner_indent {
            continue;
        }
        if let Some((raw_key, value)) = patch_split_key(body) {
            if patch_normalized_key(&raw_key) == "planning" {
                if !patch_value_without_comment(&value).trim().is_empty() {
                    return true;
                }
                planning_lines.push(index);
            }
        }
    }
    if planning_lines.len() > 1 {
        return true;
    }
    let Some(&planning_index) = planning_lines.first() else {
        return false;
    };
    let mut range_end = block_end;
    for index in (planning_index + 1)..block_end {
        let body = patch_line_body(&lines[index]);
        if !body.trim().is_empty() && patch_indent(body) <= inner_indent {
            range_end = index;
            break;
        }
    }
    let mut existing: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    let mut sub_indent: Option<usize> = None;
    for index in (planning_index + 1)..range_end {
        let body = patch_line_body(&lines[index]);
        if body.trim().is_empty() || body.trim_start().starts_with('#') {
            continue;
        }
        let indent = patch_indent(body);
        if sub_indent.is_none() {
            sub_indent = Some(indent);
        }
        if Some(indent) == sub_indent {
            if let Some((raw_key, _)) = patch_split_key(body) {
                let normalized = patch_normalized_key(&raw_key);
                if PLANNING_FIELD_ORDER
                    .iter()
                    .any(|(key, _)| *key == normalized)
                {
                    existing.entry(normalized).or_default().push(index);
                }
            }
        }
    }
    if existing.values().any(|indexes| indexes.len() > 1) {
        return true;
    }
    let sub_indent = sub_indent.unwrap_or(inner_indent + 2);
    for indexes in existing.values() {
        for &line_index in indexes {
            for look in (line_index + 1)..range_end {
                let look_body = patch_line_body(&lines[look]);
                if look_body.trim().is_empty() {
                    continue;
                }
                if patch_indent(look_body) > sub_indent {
                    return true;
                }
                break;
            }
        }
    }
    false
}

/// Applies a [`PlanningPatch`] to one task document, editing
/// only lines of the `hodei.planning` sub-block (or inserting
/// that block). Every other byte — foreign frontmatter, the rest
/// of the extension block including unknown fields, body
/// sections, statuses and criteria — is preserved verbatim, so
/// arming or changing planning never rewrites the baseline
/// document. Unknown extension versions, unparseable blocks,
/// flow-style planning, duplicated touched fields, nested
/// values under a touched field, tab-indented headers and a
/// duplicated top-level extension key are refused without
/// changes.
pub fn apply_planning_patch(
    content: &str,
    patch: &PlanningPatch,
) -> Result<String, PlanningPatchError> {
    // Validate the values being set, trimmed, against the same
    // contract the versioned model enforces.
    let mut validated = PlanningFields::default();
    for (slot, target) in [
        (patch.team.as_ref(), &mut validated.team),
        (patch.work_type.as_ref(), &mut validated.work_type),
        (patch.iteration.as_ref(), &mut validated.iteration),
    ] {
        if let Some(Some(value)) = slot {
            *target = Some(value.trim().to_string());
        }
    }
    validated
        .validate()
        .map_err(|error| PlanningPatchError::InvalidValue(error.to_string()))?;
    let set_values: Vec<Option<String>> = vec![
        validated.team.clone(),
        validated.work_type.clone(),
        validated.iteration.clone(),
    ];
    let has_set = set_values.iter().any(Option::is_some);

    // Gate on the parsed extension status, not on the
    // shape-adjusted planning read: flow, duplicated and
    // nested shapes keep their specific surgical refusals
    // below, and a shape problem under a field this patch
    // does not touch still patches safely.
    match parse_extension(content).status {
        ExtensionStatus::UnknownVersion(version) => {
            return Err(PlanningPatchError::UnsupportedVersion(version));
        }
        ExtensionStatus::Unparseable => return Err(PlanningPatchError::Unparseable),
        ExtensionStatus::Absent | ExtensionStatus::Known => {}
    }
    if patch.is_noop() {
        return Ok(content.to_string());
    }

    let eol: &str = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines: Vec<String> = content.split_inclusive('\n').map(str::to_string).collect();
    if lines.is_empty() {
        return Err(PlanningPatchError::NoFrontmatter);
    }
    let first_body = patch_line_body(&lines[0])
        .strip_prefix('\u{feff}')
        .unwrap_or_else(|| patch_line_body(&lines[0]));
    if !patch_is_fence(first_body) {
        return Err(PlanningPatchError::NoFrontmatter);
    }
    let Some(closing_offset) = lines
        .iter()
        .skip(1)
        .position(|line| patch_is_fence(patch_line_body(line)))
    else {
        return Err(PlanningPatchError::NoFrontmatter);
    };
    let closing = closing_offset + 1;

    // Tab indentation or a duplicated top-level extension key
    // make the header unreadable as YAML for the baseline too;
    // refuse through this writer instead of patching a block
    // the original cannot read.
    if header_shape_uninterpretable(&lines, closing) {
        return Err(PlanningPatchError::Unparseable);
    }

    // Locate the top-level `hodei` block, if any.
    let mut block_start: Option<usize> = None;
    for index in 1..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != 0 {
            continue;
        }
        let trimmed = body.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((raw_key, _)) = patch_split_key(body) {
            if decode_yaml_key(&raw_key) == EXTENSION_KEY {
                block_start = Some(index);
                break;
            }
        }
    }

    let Some(block_start) = block_start else {
        if !has_set {
            return Ok(content.to_string());
        }
        let mut block: Vec<String> = vec![format!("{EXTENSION_KEY}:{eol}")];
        block.push(format!("  schemaVersion: 1{eol}"));
        block.push(format!("  planning:{eol}"));
        for ((_, wire_key), value) in PLANNING_FIELD_ORDER.iter().zip(set_values.iter()) {
            if let Some(value) = value {
                block.push(format!("    {wire_key}: {}{eol}", yaml_string(value)));
            }
        }
        let mut out: Vec<String> = Vec::with_capacity(lines.len() + block.len());
        out.extend_from_slice(&lines[..closing]);
        out.extend(block);
        out.extend_from_slice(&lines[closing..]);
        return Ok(out.join(""));
    };

    let mut block_end = closing;
    for index in (block_start + 1)..closing {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) == 0 && !body.trim().is_empty() && !body.trim_start().starts_with('#')
        {
            block_end = index;
            break;
        }
    }

    let inner_indent = ((block_start + 1)..block_end)
        .map(|index| patch_line_body(&lines[index]))
        .find(|body| !body.trim().is_empty())
        .map_or(2, patch_indent);

    // Locate the single `planning:` line at the inner indent.
    let mut planning_line: Option<usize> = None;
    for index in (block_start + 1)..block_end {
        let body = patch_line_body(&lines[index]);
        if patch_indent(body) != inner_indent {
            continue;
        }
        if let Some((raw_key, value)) = patch_split_key(body) {
            if patch_normalized_key(&raw_key) == "planning" {
                if planning_line.is_some() {
                    return Err(PlanningPatchError::DuplicateKey("planning".to_string()));
                }
                if !patch_value_without_comment(&value).trim().is_empty() {
                    return Err(PlanningPatchError::FlowStyle);
                }
                planning_line = Some(index);
            }
        }
    }

    let mut replacements: std::collections::BTreeMap<usize, String> =
        std::collections::BTreeMap::new();
    let mut deletions: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut insertions: std::collections::BTreeMap<usize, Vec<String>> =
        std::collections::BTreeMap::new();
    let mut missing_sets: Vec<(&str, String)> = Vec::new();

    if let Some(planning_index) = planning_line {
        let planning_indent = inner_indent;
        let mut range_end = block_end;
        for index in (planning_index + 1)..block_end {
            let body = patch_line_body(&lines[index]);
            if !body.trim().is_empty() && patch_indent(body) <= planning_indent {
                range_end = index;
                break;
            }
        }
        // Existing subfield lines: normalized key -> line indexes.
        let mut existing: std::collections::BTreeMap<String, Vec<usize>> =
            std::collections::BTreeMap::new();
        let mut sub_indent: Option<usize> = None;
        for index in (planning_index + 1)..range_end {
            let body = patch_line_body(&lines[index]);
            if body.trim().is_empty() || body.trim_start().starts_with('#') {
                continue;
            }
            let indent = patch_indent(body);
            if sub_indent.is_none() {
                sub_indent = Some(indent);
            }
            if Some(indent) == sub_indent {
                if let Some((raw_key, _)) = patch_split_key(body) {
                    let normalized = patch_normalized_key(&raw_key);
                    if PLANNING_FIELD_ORDER
                        .iter()
                        .any(|(key, _)| *key == normalized)
                    {
                        existing.entry(normalized).or_default().push(index);
                    }
                }
            }
        }
        let sub_indent = sub_indent.unwrap_or(planning_indent + 2);

        let mut remaining_subfields = 0usize;
        for (line_indexes) in existing.values() {
            remaining_subfields += line_indexes.len();
        }

        for (slot_index, (normalized, wire_key)) in PLANNING_FIELD_ORDER.iter().enumerate() {
            let Some(action) = patch_field_value(patch, normalized).cloned() else {
                continue;
            };
            let found = existing.get(*normalized).cloned().unwrap_or_default();
            if found.len() > 1 {
                return Err(PlanningPatchError::DuplicateKey((*wire_key).to_string()));
            }
            match action {
                Some(_) => {
                    let value = set_values[slot_index].clone().expect("validated set value");
                    if let Some(&line_index) = found.first() {
                        // Refuse nested/block content under the line.
                        for look in (line_index + 1)..range_end {
                            let look_body = patch_line_body(&lines[look]);
                            if look_body.trim().is_empty() {
                                continue;
                            }
                            if patch_indent(look_body) > sub_indent {
                                return Err(PlanningPatchError::UnsupportedShape(
                                    (*wire_key).to_string(),
                                ));
                            }
                            break;
                        }
                        let body = patch_line_body(&lines[line_index]).to_string();
                        let indent_text = " ".repeat(sub_indent);
                        let (raw_key, value_part) =
                            patch_split_key(&body).expect("planning field line");
                        let suffix = patch_comment_suffix(&value_part);
                        let line_eol = patch_line_eol(&lines[line_index]);
                        let line_eol = if line_eol.is_empty() { eol } else { line_eol };
                        replacements.insert(
                            line_index,
                            format!(
                                "{indent_text}{raw_key}: {}{suffix}{line_eol}",
                                yaml_string(&value)
                            ),
                        );
                    } else {
                        missing_sets.push((wire_key, value));
                    }
                }
                None => {
                    if let Some(&line_index) = found.first() {
                        for look in (line_index + 1)..range_end {
                            let look_body = patch_line_body(&lines[look]);
                            if look_body.trim().is_empty() {
                                continue;
                            }
                            if patch_indent(look_body) > sub_indent {
                                return Err(PlanningPatchError::UnsupportedShape(
                                    (*wire_key).to_string(),
                                ));
                            }
                            break;
                        }
                        deletions.insert(line_index);
                        remaining_subfields -= 1;
                    }
                }
            }
        }

        let insert_at = {
            let mut position = range_end;
            while position > planning_index + 1
                && patch_line_body(&lines[position - 1]).trim().is_empty()
            {
                position -= 1;
            }
            position
        };
        if !missing_sets.is_empty() {
            let pad = " ".repeat(sub_indent);
            let new_lines: Vec<String> = missing_sets
                .iter()
                .map(|(wire_key, value)| format!("{pad}{wire_key}: {}{eol}", yaml_string(value)))
                .collect();
            insertions.entry(insert_at).or_default().extend(new_lines);
            remaining_subfields += missing_sets.len();
        }

        if remaining_subfields == 0 {
            // The planning block becomes empty: drop it entirely
            // unless it carries comments worth keeping.
            let has_comment = ((planning_index + 1)..range_end)
                .any(|index| patch_line_body(&lines[index]).trim_start().starts_with('#'));
            if !has_comment {
                deletions.insert(planning_index);
                for index in (planning_index + 1)..range_end {
                    deletions.insert(index);
                }
                insertions.remove(&insert_at);
            }
        }
    } else {
        // No planning block yet: add one at the end of the hodei
        // block (before its trailing blank lines) when setting.
        if has_set {
            let mut insert_at = block_end;
            while insert_at > block_start + 1
                && patch_line_body(&lines[insert_at - 1]).trim().is_empty()
            {
                insert_at -= 1;
            }
            let sub_pad = " ".repeat(inner_indent + 2);
            let inner_pad = " ".repeat(inner_indent);
            let mut new_lines: Vec<String> = vec![format!("{inner_pad}planning:{eol}")];
            for ((_, wire_key), value) in PLANNING_FIELD_ORDER.iter().zip(set_values.iter()) {
                if let Some(value) = value {
                    new_lines.push(format!("{sub_pad}{wire_key}: {}{eol}", yaml_string(value)));
                }
            }
            insertions.insert(insert_at, new_lines);
        }
    }

    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if let Some(new_lines) = insertions.get(&index) {
            out.extend(new_lines.iter().cloned());
        }
        if deletions.contains(&index) {
            continue;
        }
        if let Some(replacement) = replacements.get(&index) {
            out.push(replacement.clone());
        } else {
            out.push(line.clone());
        }
    }
    if let Some(new_lines) = insertions.get(&lines.len()) {
        out.extend(new_lines.iter().cloned());
    }
    Ok(out.join(""))
}
