//! Borrowed Markdown line spans with fenced-code awareness (HDB-137).
//!
//! This reader answers one question for both managed-section consumers:
//! which lines of a Markdown source sit outside a fenced code block, and
//! where exactly each line lies in the original bytes. It never copies and
//! never interprets sections: `questions.rs` decides what a
//! `SECTION:QUESTIONS` marker or a `### Qn` heading means, and
//! `decisions_sections.rs` decides what a decision heading or marker means.
//! Spans slice the source directly, so a consumer can rewrite one span and
//! keep every other byte (CRLF included) untouched.
//!
//! Fence semantics pinned here (previously duplicated verbatim in both
//! consumers, with zero measured divergence over the battery in the tests):
//!
//! - A fence marker is a run of at least three backticks or at least three
//!   tildes after arbitrary leading whitespace (`trim_start`, so tabs and
//!   even U+00A0 count; there is no three-space CommonMark limit).
//! - The opener may carry an info string, including one containing
//!   backticks; there is no info-string validation.
//! - A closer must use the same character, a run at least as long as the
//!   opener, and nothing else on the line after trimming. A shorter run, a
//!   different character, or trailing text does not close the fence.
//! - Opener and closer lines belong to the outside set; interior lines do
//!   not. An unclosed fence keeps the rest of the file inside.
//! - Lines split on `\n`; the content view excludes a `\r` immediately
//!   before the newline (and a trailing `\r` on the last line), while the
//!   span still covers the original bytes.
//!
//! Legitimate differences stay with the consumers, outside this reader:
//! `questions.rs` additionally tracks HTML comments in
//! `has_unclosed_markup` to decide whether appending at EOF is safe, and
//! both consumers normalize CRLF to LF when reading section *values* and
//! re-emit the detected newline when writing. The reader itself stays
//! byte-faithful. `structured.rs` (CommonMark containers and info rules)
//! and the title scan in `documents.rs` keep their own readers; they do
//! not locate managed markers and are out of scope here. The old
//! `decisions_sections` span lacked `content_end`; that was accidental
//! drift, now unified.

/// Byte span of one source line.
///
/// `start..content_end` is the line content (without the newline and
/// without a CR right before it), `start..next` covers the original bytes
/// including the line terminator when present. All three offsets fall on
/// char boundaries of the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineSpan {
    /// Byte offset where the line starts.
    pub(crate) start: usize,
    /// Byte offset where the line content ends, before CR/LF.
    pub(crate) content_end: usize,
    /// Byte offset where the next line starts (after the LF, if any).
    pub(crate) next: usize,
}

/// Splits source into borrowed lines keeping byte offsets.
///
/// Only `\n` ends a line; a lone `\r` stays in the content except for the
/// CR right before a `\n` (or at EOF), which the content view excludes
/// while the span still covers it. Concatenating `source[start..next]`
/// over every returned span reproduces the source exactly.
pub(crate) fn scan_lines(content: &str) -> Vec<(LineSpan, &str)> {
    let mut lines = Vec::new();
    let bytes = content.as_bytes();
    let mut start = 0usize;
    loop {
        if start >= bytes.len() {
            break;
        }
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'\n' {
            end += 1;
        }
        let content_end = if end > start && bytes[end - 1] == b'\r' {
            end - 1
        } else {
            end
        };
        let next = if end < bytes.len() { end + 1 } else { end };
        lines.push((
            LineSpan {
                start,
                content_end,
                next,
            },
            &content[start..content_end],
        ));
        start = next;
    }
    lines
}

/// Returns the fence character and run length when a line, after leading
/// whitespace, starts with at least three backticks or tildes.
pub(crate) fn fence_marker(line: &str) -> Option<(char, usize)> {
    let trimmed = line.trim_start();
    let mut chars = trimmed.chars();
    let first = chars.next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|ch| *ch == first).count();
    if count < 3 {
        return None;
    }
    Some((first, count))
}

/// Returns the lines outside fenced code blocks as borrowed spans.
///
/// Opener and closer lines are included; interior lines are excluded. A
/// fence that never closes keeps every following line out of the result.
pub(crate) fn lines_outside_fences(content: &str) -> Vec<(LineSpan, &str)> {
    let mut result = Vec::new();
    let mut active: Option<(char, usize)> = None;
    for (span, line) in scan_lines(content) {
        if let Some((fence, length)) = fence_marker(line) {
            match active {
                None => {
                    active = Some((fence, length));
                    result.push((span, line));
                    continue;
                }
                Some((open_char, open_len))
                    if open_char == fence
                        && length >= open_len
                        && line.trim().trim_end_matches(fence).is_empty() =>
                {
                    active = None;
                    result.push((span, line));
                    continue;
                }
                _ => {}
            }
        }
        if active.is_none() {
            result.push((span, line));
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outside_texts(input: &str) -> Vec<&str> {
        lines_outside_fences(input)
            .iter()
            .map(|(_, line)| *line)
            .collect()
    }

    /// Battery shared by the section consumers: every fence shape below
    /// must classify identically for questions and decisions (HDB-137).
    #[test]
    fn outside_fences_battery_matches_pinned_semantics() {
        let cases: Vec<(&str, &str, Vec<&str>)> = vec![
            (
                "backtick_basic",
                "a\n```\n## Heading\n```\nb\n",
                vec!["a", "```", "```", "b"],
            ),
            (
                "tilde_basic",
                "a\n~~~\n## Heading\n~~~\nb\n",
                vec!["a", "~~~", "~~~", "b"],
            ),
            (
                "info_string_opener",
                "a\n```rust\nx\n```\nb\n",
                vec!["a", "```rust", "```", "b"],
            ),
            (
                "info_like_line_inside_does_not_close",
                "a\n```\n``` rust\nstill\n```\nb\n",
                vec!["a", "```", "```", "b"],
            ),
            (
                "longer_closer_closes",
                "a\n```\nx\n``````\nb\n",
                vec!["a", "```", "``````", "b"],
            ),
            (
                "shorter_run_does_not_close",
                "a\n````\nx\n```\nstill\n````\nb\n",
                vec!["a", "````", "````", "b"],
            ),
            (
                "mismatched_character_does_not_close",
                "a\n```\nx\n~~~\nstill\n```\nb\n",
                vec!["a", "```", "```", "b"],
            ),
            (
                "fence_indented_ten_spaces_opens",
                "a\n          ```\nx\n          ```\nb\n",
                vec!["a", "          ```", "          ```", "b"],
            ),
            (
                "tab_indented_tilde_fence",
                "a\n\t~~~\nx\n\t~~~\nb\n",
                vec!["a", "\t~~~", "\t~~~", "b"],
            ),
            (
                "closer_with_trailing_spaces_closes",
                "a\n```\nx\n```   \nb\n",
                vec!["a", "```", "```   ", "b"],
            ),
            (
                "unclosed_fence_swallows_rest_of_file",
                "a\n```\nx\ny\n",
                vec!["a", "```"],
            ),
            (
                "two_character_run_is_not_a_fence",
                "a\n``\nx\n``\nb\n",
                vec!["a", "``", "x", "``", "b"],
            ),
            (
                "crlf_lines",
                "a\r\n```\r\n## H\r\n```\r\nb\r\n",
                vec!["a", "```", "```", "b"],
            ),
            (
                "crlf_without_final_newline",
                "a\r\n```\r\nx\r\n```\r\nb",
                vec!["a", "```", "```", "b"],
            ),
            (
                "unicode_multibyte_content",
                "e\u{301} \u{20ac} \u{1f600} \u{4e2d}\n```\n\u{1f600} in fence\n```\n\u{4e2d}\n",
                vec![
                    "e\u{301} \u{20ac} \u{1f600} \u{4e2d}",
                    "```",
                    "```",
                    "\u{4e2d}",
                ],
            ),
            (
                "unicode_whitespace_indent_opens",
                "a\n\u{a0}```\nx\n\u{a0}```\nb\n",
                vec!["a", "\u{a0}```", "\u{a0}```", "b"],
            ),
            ("empty_input_has_no_lines", "", vec![]),
            ("only_an_unclosed_fence", "```\n", vec!["```"]),
            (
                "blank_lines_inside_fence_stay_inside",
                "a\n```\n\n\n```\nb\n",
                vec!["a", "```", "```", "b"],
            ),
            (
                "fence_at_eof_without_newline",
                "a\n```\nx\n```",
                vec!["a", "```", "```"],
            ),
            (
                "tilde_open_with_backticks_after_run",
                "a\n~~~``\nx\n~~~\nb\n",
                vec!["a", "~~~``", "~~~", "b"],
            ),
            (
                "backtick_in_info_string_still_opens",
                "a\n```x`y\nx\n```\nb\n",
                vec!["a", "```x`y", "```", "b"],
            ),
        ];
        for (name, input, expected) in &cases {
            assert_eq!(
                outside_texts(input),
                *expected,
                "case {name} diverged from pinned semantics"
            );
            for (span, line) in lines_outside_fences(input) {
                assert_eq!(&input[span.start..span.content_end], line, "case {name}");
                assert!(span.start <= span.content_end);
                assert!(span.content_end <= span.next);
                assert!(span.next <= input.len());
            }
            let rejoined: String = scan_lines(input)
                .iter()
                .map(|(span, _)| &input[span.start..span.next])
                .collect();
            assert_eq!(rejoined, *input, "case {name} spans must partition source");
        }
    }

    #[test]
    fn fence_marker_recognizes_only_leading_runs() {
        assert_eq!(fence_marker(""), None);
        assert_eq!(fence_marker("``"), None);
        assert_eq!(fence_marker("``a"), None);
        assert_eq!(fence_marker("x```"), None);
        assert_eq!(fence_marker("```"), Some(('`', 3)));
        assert_eq!(fence_marker("  ~~~~rust"), Some(('~', 4)));
        assert_eq!(fence_marker("\t```x`y"), Some(('`', 3)));
    }

    #[test]
    fn scan_lines_keeps_crlf_in_spans_but_out_of_content() {
        let input = "a\r\nb\nc\r";
        let lines = scan_lines(input);
        let texts: Vec<&str> = lines.iter().map(|(_, line)| *line).collect();
        assert_eq!(texts, vec!["a", "b", "c"]);
        assert_eq!(lines[0].0.content_end, 1);
        assert_eq!(lines[0].0.next, 3);
        assert_eq!(&input[lines[0].0.start..lines[0].0.next], "a\r\n");
        assert_eq!(lines[2].0.next, input.len());
        assert_eq!(&input[lines[2].0.start..lines[2].0.next], "c\r");
    }
}
