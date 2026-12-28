//! Insertion search: where a rewritten section belongs in the body.
//!
//! Resolves section end/start across structured, checklist and comment
//! sections and splices blocks around them. Depends on `sections`,
//! `criteria` and `comments`; nothing depends back on this module
//! except the facade orchestration.

use super::comments::{comments_legacy_match, find_comments_sentinel};
use super::criteria::{find_checklist_section_ranges, ChecklistKind};
use super::sections::{
    find_sentinel_blocks, legacy_matches, SentinelBlock, StructuredKey, ACCEPTANCE_CRITERIA_TITLE,
    COMMENTS_TITLE, DEFINITION_OF_DONE_TITLE,
};
use super::spans::{
    is_index_within_ranges, resolve_known_sentinel_ranges, tokenize_known_sentinels, TextRange,
};

fn find_section_end_index(content: &str, title: &str) -> Option<usize> {
    let lower = title.trim().to_ascii_lowercase();
    if lower == ACCEPTANCE_CRITERIA_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::AcceptanceCriteria,
            None,
            false,
        )
        .first()
        .map(|range| range.end);
    }
    if lower == DEFINITION_OF_DONE_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::DefinitionOfDone,
            None,
            false,
        )
        .first()
        .map(|range| range.end);
    }
    let sentinel_ranges = resolve_known_sentinel_ranges(&tokenize_known_sentinels(content));
    if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        if let Some((_, end, _)) = find_comments_sentinel(content, &sentinel_ranges) {
            return Some(end);
        }
    } else if let Some(block) = find_sentinel_block_for_title(content, title, &sentinel_ranges) {
        return Some(block.end);
    }
    let legacy = if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        comments_legacy_match(content, &sentinel_ranges)
    } else {
        legacy_matches(content, title.trim(), &sentinel_ranges, None)
            .into_iter()
            .next()
    };
    legacy.map(|found| found.end)
}

fn find_sentinel_block_for_title(
    content: &str,
    title: &str,
    masked_ranges: &[TextRange],
) -> Option<SentinelBlock> {
    let normalized = title.trim().to_ascii_lowercase();
    for key in StructuredKey::ORDER {
        if key.title().to_ascii_lowercase() == normalized {
            return find_sentinel_blocks(content, key)
                .into_iter()
                .find(|block| !is_index_within_ranges(block.start, masked_ranges));
        }
    }
    None
}

fn find_section_start_index(content: &str, title: &str) -> Option<usize> {
    let lower = title.trim().to_ascii_lowercase();
    if lower == ACCEPTANCE_CRITERIA_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::AcceptanceCriteria,
            None,
            false,
        )
        .first()
        .map(|range| range.start);
    }
    if lower == DEFINITION_OF_DONE_TITLE.to_ascii_lowercase() {
        return find_checklist_section_ranges(
            content,
            ChecklistKind::DefinitionOfDone,
            None,
            false,
        )
        .first()
        .map(|range| range.start);
    }
    let sentinel_ranges = resolve_known_sentinel_ranges(&tokenize_known_sentinels(content));
    if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        if let Some((start, _, _)) = find_comments_sentinel(content, &sentinel_ranges) {
            return Some(start);
        }
    } else if let Some(block) = find_sentinel_block_for_title(content, title, &sentinel_ranges) {
        return Some(block.start);
    }
    let legacy = if lower == COMMENTS_TITLE.to_ascii_lowercase() {
        comments_legacy_match(content, &sentinel_ranges)
    } else {
        legacy_matches(content, title.trim(), &sentinel_ranges, None)
            .into_iter()
            .next()
    };
    legacy.map(|found| found.start)
}
pub(super) fn insert_after_section(content: &str, title: &str, block: &str) -> (bool, String) {
    if block.trim().is_empty() {
        return (false, content.to_string());
    }
    let Some(position) = find_section_end_index(content, title) else {
        return (false, content.to_string());
    };
    let before = content[..position].trim_end();
    let after = content[position..].trim_start();
    let mut result = String::new();
    result.push_str(before);
    if !before.is_empty() {
        result.push_str("\n\n");
    }
    result.push_str(block);
    if !after.is_empty() {
        result.push_str("\n\n");
        result.push_str(after);
    }
    (true, result)
}

pub(super) fn insert_before_section(content: &str, title: &str, block: &str) -> (bool, String) {
    if block.trim().is_empty() {
        return (false, content.to_string());
    }
    let Some(position) = find_section_start_index(content, title) else {
        return (false, content.to_string());
    };
    let before = content[..position].trim_end();
    let after = content[position..].trim_start();
    let mut result = String::new();
    result.push_str(before);
    if !before.is_empty() {
        result.push_str("\n\n");
    }
    result.push_str(block);
    if !after.is_empty() {
        result.push_str("\n\n");
        result.push_str(after);
    }
    (true, result)
}

pub(super) fn insert_at_start(content: &str, block: &str) -> String {
    let trimmed_block = block.trim();
    if trimmed_block.is_empty() {
        return content.to_string();
    }
    let trimmed_content = content.trim();
    if trimmed_content.is_empty() {
        return trimmed_block.to_string();
    }
    format!("{trimmed_block}\n\n{trimmed_content}")
}

pub(super) fn append_block(content: &str, block: &str) -> String {
    let trimmed_block = block.trim();
    if trimmed_block.is_empty() {
        return content.to_string();
    }
    let trimmed_content = content.trim();
    if trimmed_content.is_empty() {
        return trimmed_block.to_string();
    }
    format!("{trimmed_content}\n\n{trimmed_block}")
}
