//! Document storage: the Markdown task format (frontmatter view,
//! section and checklist rendering, preserving edits), the
//! atomic file write, and scanning/loading the stored task files.
//! Pure format rules live here; the journaled mutation flow that
//! persists through them stays coordinated in the facade.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::paths::valid_task_id;
use super::{invalid, io, ChecklistEntry, LocalProject, LocalProjectError, TaskEdit};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Civil date (proleptic Gregorian) from days since 1970-01-01
/// (Howard Hinnant's algorithm), so no date dependency is needed.
pub(super) fn ymd_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

fn today_string() -> String {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or(0);
    let (year, month, day) = ymd_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Writes `bytes` through a same-directory temp file and rename, so a
/// reader never observes a partial document.
pub(super) fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), LocalProjectError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".tmp-{}-{}-{}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "doc".to_string()),
        std::process::id(),
        counter
    ));
    fs::write(&temp, bytes).map_err(|e| io(&temp, e))?;
    fs::rename(&temp, path).map_err(|e| {
        let _ = fs::remove_file(&temp);
        io(path, e)
    })
}

/// Minimal frontmatter view of one stored document.
#[derive(Debug, Clone, Default)]
pub(super) struct DocView {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) status: String,
    pub(super) dependencies: Vec<String>,
}

fn unquote_scalar(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    } else if let Some(inner) = trimmed
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
    {
        inner.replace("''", "'")
    } else {
        trimmed.to_string()
    }
}

/// Splits a document into lines and locates the frontmatter span
/// `(open, close)` (the `---` lines). Returns `None` without one.
fn frontmatter_span(lines: &[String]) -> Option<(usize, usize)> {
    let first = lines.first()?;
    let first = first.strip_prefix('\u{feff}').unwrap_or(first);
    if first.trim_end() != "---" {
        return None;
    }
    for (index, line) in lines.iter().enumerate().skip(1) {
        if line.trim_end() == "---" {
            return Some((0, index));
        }
    }
    None
}

fn parse_dependency_value(lines: &[String], key_index: usize, rest: &str) -> Vec<String> {
    let value = rest.trim();
    if let Some(flow) = value.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return flow
            .split(',')
            .map(unquote_scalar)
            .filter(|item| !item.is_empty())
            .collect();
    }
    if !value.is_empty() {
        return vec![unquote_scalar(value)];
    }
    let mut out = Vec::new();
    let mut index = key_index + 1;
    while index < lines.len() {
        let line = &lines[index];
        let trimmed = line.trim();
        if trimmed.starts_with("- ") || trimmed == "-" {
            if let Some(item) = trimmed.strip_prefix('-') {
                let item = unquote_scalar(item);
                if !item.is_empty() {
                    out.push(item);
                }
            }
            index += 1;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            index += 1;
            continue;
        }
        break;
    }
    out
}

/// Reads the minimal view (id/title/status/dependencies) of a document.
pub(super) fn parse_view(document: &str, origin: &Path) -> Result<DocView, LocalProjectError> {
    let lines: Vec<String> = document.lines().map(str::to_string).collect();
    let Some((_, close)) = frontmatter_span(&lines) else {
        return Err(invalid(format!(
            "{}: missing frontmatter",
            origin.display()
        )));
    };
    let mut view = DocView::default();
    for index in 1..close {
        let line = &lines[index];
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim();
        let rest = &line[colon + 1..];
        match key {
            "id" => view.id = unquote_scalar(rest),
            "title" => view.title = unquote_scalar(rest),
            "status" => view.status = unquote_scalar(rest),
            "dependencies" => view.dependencies = parse_dependency_value(&lines, index, rest),
            _ => {}
        }
    }
    Ok(view)
}

/// Emits a YAML scalar, quoting when a plain scalar would not round-trip.
fn yaml_scalar(value: &str) -> String {
    let needs_quote = value.is_empty()
        || value.trim() != value
        || value.contains(": ")
        || value.contains(" #")
        || value.starts_with(|c: char| {
            matches!(
                c,
                '!' | '&'
                    | '*'
                    | '?'
                    | '|'
                    | '>'
                    | '%'
                    | '@'
                    | '`'
                    | '"'
                    | '\''
                    | '#'
                    | ','
                    | '['
                    | ']'
                    | '{'
                    | '}'
            )
        })
        || value.starts_with("- ");
    if needs_quote {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

fn dependency_block(dependencies: &[String]) -> Vec<String> {
    let mut lines = vec!["dependencies:".to_string()];
    for dependency in dependencies {
        lines.push(format!("  - {}", yaml_scalar(dependency)));
    }
    lines
}

/// Replaces (or inserts before the closing delimiter) one scalar
/// frontmatter line, leaving every other line byte-identical.
fn set_frontmatter_scalar(lines: &mut Vec<String>, key: &str, rendered: &str) {
    let Some((_, close)) = frontmatter_span(lines) else {
        return;
    };
    let prefix = format!("{key}:");
    for line in lines.iter_mut().take(close).skip(1) {
        if line.starts_with(&prefix) {
            *line = rendered.to_string();
            return;
        }
    }
    lines.insert(close, rendered.to_string());
}

/// Replaces the `dependencies` block (flow or list form) or inserts it.
fn set_frontmatter_dependencies(lines: &mut Vec<String>, dependencies: &[String]) {
    let Some((_, close)) = frontmatter_span(lines) else {
        return;
    };
    let block = dependency_block(dependencies);
    for index in 1..close {
        if lines[index].starts_with("dependencies:") {
            let rest = lines[index]["dependencies:".len()..].trim_start();
            let mut end = index + 1;
            if rest.is_empty() {
                while end < lines.len() {
                    let line = &lines[end];
                    let trimmed = line.trim();
                    if trimmed.starts_with("- ") || trimmed == "-" {
                        end += 1;
                        continue;
                    }
                    if line.starts_with(' ') || line.starts_with('\t') {
                        end += 1;
                        continue;
                    }
                    break;
                }
            }
            lines.splice(index..end, block);
            return;
        }
    }
    lines.splice(close..close, block);
}

/// Locates a managed section as `(content_start, content_end)` line
/// range: marker-delimited when markers exist, else the legacy
/// `## <heading>` span up to the next heading or the end.
fn section_range(
    lines: &[String],
    begin: &str,
    end: &str,
    heading: &str,
) -> Option<(usize, usize)> {
    let mut begin_at = None;
    for (index, line) in lines.iter().enumerate() {
        if line.trim() == begin {
            begin_at = Some(index);
            break;
        }
    }
    if let Some(start) = begin_at {
        for (index, line) in lines.iter().enumerate().skip(start + 1) {
            if line.trim() == end {
                return Some((start + 1, index));
            }
        }
        return Some((start + 1, lines.len()));
    }
    let heading_line = format!("## {heading}");
    let mut start = None;
    for (index, line) in lines.iter().enumerate() {
        if line.trim_end() == heading_line {
            start = Some(index + 1);
            break;
        }
    }
    let start = start?;
    let mut stop = lines.len();
    for (index, line) in lines.iter().enumerate().skip(start) {
        if line.starts_with("## ") {
            stop = index;
            break;
        }
    }
    Some((start, stop))
}

pub(super) fn extract_section(
    lines: &[String],
    begin: &str,
    end: &str,
    heading: &str,
) -> Option<String> {
    let (start, stop) = section_range(lines, begin, end, heading)?;
    let text = lines[start..stop].join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub(super) fn parse_criteria(lines: &[String]) -> Vec<ChecklistEntry> {
    let Some((start, stop)) = section_range(
        lines,
        "<!-- AC:BEGIN -->",
        "<!-- AC:END -->",
        "Acceptance Criteria",
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in &lines[start..stop] {
        let trimmed = line.trim();
        for (marker, checked) in [("- [ ]", false), ("- [x]", true), ("- [X]", true)] {
            if let Some(rest) = trimmed.strip_prefix(marker) {
                let text = rest.trim();
                // Marked sections number items (`#1 text`, the
                // Backlog.md form); plain legacy items carry no
                // number. Both read back as the bare criterion text.
                let text = text
                    .strip_prefix('#')
                    .and_then(|after| {
                        let digits = after.chars().take_while(char::is_ascii_digit).count();
                        if digits > 0 {
                            after[digits..].strip_prefix(' ')
                        } else {
                            None
                        }
                    })
                    .unwrap_or(text)
                    .to_string();
                if !text.is_empty() {
                    out.push(ChecklistEntry { text, checked });
                }
                break;
            }
        }
    }
    out
}

fn checklist_lines(entries: &[ChecklistEntry]) -> Vec<String> {
    // Marked sections use the Backlog.md numbered form
    // (`- [ ] #1 text`); a `#n ` prefix already on the text is
    // renumbered rather than duplicated.
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let text = entry.text.trim();
            let text = text
                .strip_prefix('#')
                .and_then(|rest| {
                    let digits = rest.chars().take_while(char::is_ascii_digit).count();
                    if digits > 0 {
                        rest[digits..].strip_prefix(' ')
                    } else {
                        None
                    }
                })
                .unwrap_or(text);
            format!(
                "- [{}] #{} {}",
                if entry.checked { "x" } else { " " },
                index + 1,
                text
            )
        })
        .collect()
}

fn text_lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_string).collect()
}

/// Replaces one managed section's content, or appends the section
/// (heading plus markers) when the document has neither form yet.
/// Unknown sections and frontmatter are never touched.
fn replace_section(
    lines: &mut Vec<String>,
    begin: &str,
    end: &str,
    heading: &str,
    content: &[String],
) {
    if let Some((start, stop)) = section_range(lines, begin, end, heading) {
        lines.splice(start..stop, content.iter().cloned());
        return;
    }
    if !lines.is_empty() && !lines.last().is_some_and(|l| l.is_empty()) {
        lines.push(String::new());
    }
    lines.push(format!("## {heading}"));
    lines.push(begin.to_string());
    lines.extend(content.iter().cloned());
    lines.push(end.to_string());
}

/// Natural order for task identifiers: numeric suffix compares
/// numerically, so `TASK-2` precedes `TASK-10`.
pub(super) fn compare_task_ids(left: &str, right: &str) -> std::cmp::Ordering {
    fn split(value: &str) -> (&str, u64) {
        let digits_from = value
            .rfind('-')
            .map(|at| at + 1)
            .filter(|at| *at < value.len() && value[*at..].chars().all(|c| c.is_ascii_digit()));
        match digits_from {
            Some(at) => (&value[..at], value[at..].parse::<u64>().unwrap_or(0)),
            None => (value, 0),
        }
    }
    let (lp, ln) = split(left);
    let (rp, rn) = split(right);
    lp.cmp(rp)
        .then_with(|| ln.cmp(&rn))
        .then_with(|| left.cmp(right))
}

pub(super) fn build_document(
    id: &str,
    title: &str,
    status: &str,
    dependencies: &[String],
    description: Option<&str>,
    criteria: &[ChecklistEntry],
    notes: Option<&str>,
) -> String {
    let mut out = String::from("---\n");
    out.push_str(&format!("id: {}\n", yaml_scalar(id)));
    out.push_str(&format!("title: {}\n", yaml_scalar(title)));
    out.push_str(&format!("status: {}\n", yaml_scalar(status)));
    out.push_str(&format!("created_date: {}\n", today_string()));
    if !dependencies.is_empty() {
        for line in dependency_block(dependencies) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.push_str("---\n");
    let mut sections: Vec<String> = Vec::new();
    if let Some(text) = description.filter(|t| !t.trim().is_empty()) {
        let mut section = String::from("\n## Description\n\n<!-- SECTION:DESCRIPTION:BEGIN -->\n");
        for line in text_lines(text) {
            section.push_str(&line);
            section.push('\n');
        }
        section.push_str("<!-- SECTION:DESCRIPTION:END -->");
        sections.push(section);
    }
    if !criteria.is_empty() {
        let mut section = String::from("\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n");
        for line in checklist_lines(criteria) {
            section.push_str(&line);
            section.push('\n');
        }
        section.push_str("<!-- AC:END -->");
        sections.push(section);
    }
    if let Some(text) = notes.filter(|t| !t.trim().is_empty()) {
        let mut section =
            String::from("\n## Implementation Notes\n\n<!-- SECTION:NOTES:BEGIN -->\n");
        for line in text_lines(text) {
            section.push_str(&line);
            section.push('\n');
        }
        section.push_str("<!-- SECTION:NOTES:END -->");
        sections.push(section);
    }
    if sections.is_empty() {
        out.push('\n');
    } else {
        out.push_str(&sections.join("\n\n"));
        out.push('\n');
    }
    out
}

/// Applies one preserving edit to a stored document. Owned fields
/// are rewritten in place; unknown frontmatter lines and unknown
/// body sections keep their bytes (line endings normalize to `\n`).
pub(super) fn apply_edit(document: &str, edit: &TaskEdit) -> String {
    let mut lines: Vec<String> = document.lines().map(str::to_string).collect();
    if let Some(title) = &edit.title {
        set_frontmatter_scalar(
            &mut lines,
            "title",
            &format!("title: {}", yaml_scalar(title)),
        );
    }
    if let Some(status) = &edit.status {
        set_frontmatter_scalar(
            &mut lines,
            "status",
            &format!("status: {}", yaml_scalar(status)),
        );
    }
    if let Some(dependencies) = &edit.dependencies {
        set_frontmatter_dependencies(&mut lines, dependencies);
    }
    set_frontmatter_scalar(
        &mut lines,
        "updated_date",
        &format!("updated_date: {}", today_string()),
    );
    if let Some(description) = &edit.description {
        replace_section(
            &mut lines,
            "<!-- SECTION:DESCRIPTION:BEGIN -->",
            "<!-- SECTION:DESCRIPTION:END -->",
            "Description",
            &text_lines(description),
        );
    }
    if let Some(criteria) = &edit.acceptance_criteria {
        replace_section(
            &mut lines,
            "<!-- AC:BEGIN -->",
            "<!-- AC:END -->",
            "Acceptance Criteria",
            &checklist_lines(criteria),
        );
    }
    if let Some(notes) = &edit.notes {
        replace_section(
            &mut lines,
            "<!-- SECTION:NOTES:BEGIN -->",
            "<!-- SECTION:NOTES:END -->",
            "Implementation Notes",
            &text_lines(notes),
        );
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

impl LocalProject {
    /// Stored task files, sorted by path. A missing `tasks/` folder
    /// reads as an empty project.
    pub(super) fn task_files(&self) -> Result<Vec<PathBuf>, LocalProjectError> {
        let dir = self.tasks_dir();
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| io(&dir, e))? {
            let entry = entry.map_err(|e| io(&dir, e))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "md") {
                files.push(path);
            }
        }
        files.sort();
        Ok(files)
    }

    /// `(path, document, view)` for every stored task, in ID order.
    pub(super) fn load_all(&self) -> Result<Vec<(PathBuf, String, DocView)>, LocalProjectError> {
        let mut loaded = Vec::new();
        for path in self.task_files()? {
            let bytes = fs::read(&path).map_err(|e| io(&path, e))?;
            let document = String::from_utf8(bytes)
                .map_err(|_| invalid(format!("{}: not valid UTF-8", path.display())))?;
            let view = parse_view(&document, &path)?;
            if !valid_task_id(&view.id) {
                return Err(invalid(format!(
                    "{}: invalid task id {:?}",
                    path.display(),
                    view.id
                )));
            }
            loaded.push((path, document, view));
        }
        loaded.sort_by(|a, b| compare_task_ids(&a.2.id, &b.2.id));
        Ok(loaded)
    }
}
