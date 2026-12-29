//! Structured Markdown section handling compatible with Backlog.md.
//!
//! Task bodies carry managed sections (description, plan, notes, final
//! summary, acceptance criteria, Definition of Done and comments) delimited by
//! whole-line sentinel markers. This module locates, parses and rewrites those
//! sections while preserving outside bytes, honoring CommonMark code fences and
//! HTML blocks for blank-line normalization, and protecting legacy sections
//! without markers from destructive rewrites.
//!
//! The implementation is split by reason to change into private submodules:
//! `spans` (byte ranges and CommonMark scanning), `sections` (managed section
//! location and extraction), `criteria` (checklists), `comments` (comment
//! blocks) and `patch` (insertion search). This module keeps the public
//! facade and the update orchestration that coordinates them.

mod comments;
mod criteria;
mod patch;
mod sections;
mod spans;

use crate::task::ChecklistItem;

pub use comments::{parse_comments, validate_comment_input, TaskComment};
pub use criteria::{
    assert_valid_checklist_marks, parse_all_checklist_items, parse_checklist, ChecklistKind,
};
pub use sections::{
    assert_section_input_has_no_marker_lines, get_structured_sections, StructuredKey,
    StructuredSections,
};
pub use spans::collapse_blank_lines;

use comments::{format_comments_section, parse_comments_lf, strip_comments_section};
use criteria::{
    assert_unambiguous_checklist_sentinels, find_checklist_section_ranges,
    format_checklist_section, parse_all_checklist_items_lf, resolve_checklist_sentinels,
    ChecklistSectionRange,
};
use patch::{append_block, insert_after_section, insert_at_start, insert_before_section};
use sections::{
    build_section_block, get_structured_sections_lf, strip_section_instances, structured_ranges_lf,
    ACCEPTANCE_CRITERIA_TITLE, COMMENTS_TITLE, DEFINITION_OF_DONE_TITLE,
};
use spans::{lf_cow, normalize_lf, restore_line_endings, tokenize_known_sentinels, TextRange};

/// Sections, checklists and comments extracted from one task body
/// within a single read invocation.
pub(crate) struct TaskBodyAnalysis {
    /// Managed structured sections.
    pub(crate) sections: StructuredSections,
    /// Acceptance criteria items.
    pub(crate) acceptance_criteria_items: Vec<ChecklistItem>,
    /// Definition of done items.
    pub(crate) definition_of_done_items: Vec<ChecklistItem>,
    /// Task comments.
    pub(crate) comments: Vec<TaskComment>,
}

/// Analyzes one task body sharing one LF normalization, the managed
/// section ranges (sections extraction and comments protection) and
/// one sentinel tokenization (both checklists) within this single
/// invocation. No state survives the call.
#[must_use]
pub(crate) fn analyze_task_body(body: &str) -> TaskBodyAnalysis {
    let lf = lf_cow(body);
    let tokens = tokenize_known_sentinels(&lf);
    let (ranges, questions_range) = structured_ranges_lf(&lf);
    let protected: Vec<TextRange> = ranges
        .iter()
        .map(|range| TextRange {
            start: range.start,
            end: range.end,
        })
        .collect();
    let sections = get_structured_sections_lf(&lf, &ranges, questions_range);
    let acceptance_criteria_items =
        parse_all_checklist_items_lf(&lf, ChecklistKind::AcceptanceCriteria, &tokens);
    let definition_of_done_items =
        parse_all_checklist_items_lf(&lf, ChecklistKind::DefinitionOfDone, &tokens);
    let comments = parse_comments_lf(&lf, &protected);
    TaskBodyAnalysis {
        sections,
        acceptance_criteria_items,
        definition_of_done_items,
        comments,
    }
}

/// Rewrites the four managed structured sections, preserving outside bytes.
///
/// Missing or empty values remove the corresponding section. Legacy sections
/// without markers are only replaced when their boundary is unambiguous and
/// migrated to the marked format.
pub fn update_structured_sections(
    content: &str,
    sections: &StructuredSections,
) -> Result<String, String> {
    for key in StructuredKey::ORDER {
        assert_section_input_has_no_marker_lines(sections.value(key), key)?;
    }
    let (src, use_crlf) = normalize_lf(content);
    let mut working = src;
    let mut legacy_sections: Vec<StructuredKey> = Vec::new();
    for key in StructuredKey::ORDER {
        let next = sections
            .value(key)
            .unwrap_or("")
            .replace("\r\n", "\n")
            .trim()
            .to_string();
        let (content, preserve_legacy) = strip_section_instances(&working, key, &next)?;
        working = content;
        if preserve_legacy {
            legacy_sections.push(key);
        }
    }
    let working = working.trim().to_string();
    let description = sections.description.as_deref().map(str::trim).unwrap_or("");
    let plan = sections
        .implementation_plan
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let notes = sections
        .implementation_notes
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    let final_summary = sections
        .final_summary
        .as_deref()
        .map(str::trim)
        .unwrap_or("");

    let mut tail = working;
    if !plan.is_empty() {
        let block = build_section_block(
            StructuredKey::ImplementationPlan,
            plan,
            legacy_sections.contains(&StructuredKey::ImplementationPlan),
        );
        let mut result = insert_after_section(&tail, DEFINITION_OF_DONE_TITLE, &block);
        if !result.0 {
            result = insert_after_section(&tail, ACCEPTANCE_CRITERIA_TITLE, &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, "Description", &block);
        }
        if result.0 {
            tail = result.1;
        } else {
            tail = insert_at_start(&tail, &block);
        }
    }
    if !notes.is_empty() {
        let block = build_section_block(
            StructuredKey::ImplementationNotes,
            notes,
            legacy_sections.contains(&StructuredKey::ImplementationNotes),
        );
        let mut result = insert_after_section(&tail, "Implementation Plan", &block);
        if !result.0 {
            result = insert_after_section(&tail, DEFINITION_OF_DONE_TITLE, &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, ACCEPTANCE_CRITERIA_TITLE, &block);
        }
        if !result.0 {
            result = insert_before_section(&tail, COMMENTS_TITLE, &block);
        }
        if !result.0 {
            result = insert_before_section(&tail, "Final Summary", &block);
        }
        if result.0 {
            tail = result.1;
        } else {
            tail = append_block(&tail, &block);
        }
    }
    if !final_summary.is_empty() {
        let block = build_section_block(
            StructuredKey::FinalSummary,
            final_summary,
            legacy_sections.contains(&StructuredKey::FinalSummary),
        );
        let mut result = insert_after_section(&tail, COMMENTS_TITLE, &block);
        if !result.0 {
            result = insert_after_section(&tail, "Implementation Notes", &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, "Implementation Plan", &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, DEFINITION_OF_DONE_TITLE, &block);
        }
        if !result.0 {
            result = insert_after_section(&tail, ACCEPTANCE_CRITERIA_TITLE, &block);
        }
        if result.0 {
            tail = result.1;
        } else {
            tail = append_block(&tail, &block);
        }
    }
    let output = if !description.is_empty() {
        let block = build_section_block(
            StructuredKey::Description,
            description,
            legacy_sections.contains(&StructuredKey::Description),
        );
        insert_at_start(&tail, &block)
    } else {
        tail
    };
    let final_output = collapse_blank_lines(&output).trim().to_string();
    Ok(restore_line_endings(&final_output, use_crlf))
}

/// Replaces the managed checklist section, or creates it when criteria exist.
pub fn update_checklist_content(
    content: &str,
    criteria: &[ChecklistItem],
    kind: ChecklistKind,
) -> Result<String, String> {
    let (src, use_crlf) = normalize_lf(content);
    let resolution = resolve_checklist_sentinels(&src, kind);
    assert_unambiguous_checklist_sentinels(&resolution, kind)?;
    let existing_ranges = find_checklist_section_ranges(&src, kind, Some(resolution), true);
    let mut mutable_ranges: Vec<ChecklistSectionRange> = existing_ranges
        .into_iter()
        .filter(|range| range.marked || range.has_checklist_items)
        .collect();
    if criteria.is_empty() && mutable_ranges.is_empty() {
        return Ok(content.to_string());
    }
    let existing = mutable_ranges.first().cloned();
    let new_section = format_checklist_section(
        criteria,
        kind,
        existing.as_ref().map(|range| range.body.as_str()),
        existing
            .as_ref()
            .map(|range| range.masked_ranges.as_slice()),
    )?;
    mutable_ranges.sort_by(|a, b| b.start.cmp(&a.start));
    let mut stripped = src.clone();
    for range in &mutable_ranges {
        let before = stripped[..range.start].trim_end();
        let after = stripped[range.end..].trim_start();
        stripped = if !before.is_empty() && !after.is_empty() {
            format!("{before}\n\n{after}")
        } else {
            format!("{before}{after}")
        };
    }
    let stripped = stripped.trim().to_string();
    if new_section.is_empty() {
        return Ok(restore_line_endings(&stripped, use_crlf));
    }
    let preceding_titles: &[&str] = if kind == ChecklistKind::AcceptanceCriteria {
        &["Description"]
    } else {
        &["Acceptance Criteria", "Description"]
    };
    for title in preceding_titles {
        let (inserted, content) = insert_after_section(&stripped, title, &new_section);
        if inserted {
            return Ok(restore_line_endings(content.trim(), use_crlf));
        }
    }
    let following_titles: &[&str] = if kind == ChecklistKind::AcceptanceCriteria {
        &[
            "Definition of Done",
            "Implementation Plan",
            "Implementation Notes",
            "Comments",
            "Final Summary",
        ]
    } else {
        &[
            "Implementation Plan",
            "Implementation Notes",
            "Comments",
            "Final Summary",
        ]
    };
    for title in following_titles {
        let (inserted, content) = insert_before_section(&stripped, title, &new_section);
        if inserted {
            return Ok(restore_line_endings(content.trim(), use_crlf));
        }
    }
    Ok(restore_line_endings(
        append_block(&stripped, &new_section).trim(),
        use_crlf,
    ))
}

/// Rewrites the managed Comments section, inserting it at the upstream position.
pub fn update_comments_content(content: &str, comments: &[TaskComment]) -> Result<String, String> {
    let (src, use_crlf) = normalize_lf(content);
    let stripped = strip_comments_section(&src).trim().to_string();
    let new_section = format_comments_section(comments)?;
    if new_section.is_empty() {
        return Ok(restore_line_endings(&stripped, use_crlf));
    }
    let mut result = insert_after_section(&stripped, "Implementation Notes", &new_section);
    if !result.0 {
        result = insert_after_section(&stripped, "Implementation Plan", &new_section);
    }
    if !result.0 {
        result = insert_before_section(&stripped, "Final Summary", &new_section);
    }
    if !result.0 {
        result = insert_after_section(&stripped, DEFINITION_OF_DONE_TITLE, &new_section);
    }
    if !result.0 {
        result = insert_after_section(&stripped, ACCEPTANCE_CRITERIA_TITLE, &new_section);
    }
    if !result.0 {
        result = insert_after_section(&stripped, "Description", &new_section);
    }
    let output = if result.0 {
        result.1
    } else {
        append_block(&stripped, &new_section)
    };
    Ok(restore_line_endings(
        collapse_blank_lines(&output).trim(),
        use_crlf,
    ))
}

#[cfg(test)]
mod tests;
