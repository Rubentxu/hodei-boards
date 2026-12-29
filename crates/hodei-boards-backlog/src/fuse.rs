//! Fuse-compatible fuzzy search core.
//!
//! This module is a Rust port of the scoring core of Fuse.js v7.5.0
//! (<https://github.com/krisk/Fuse.js>), so the port can reproduce the ranking,
//! the scores and the match ranges of the pinned Backlog.md snapshot without
//! executing JavaScript.
//!
//! Fuse.js is distributed under the Apache License 2.0
//! (<https://www.apache.org/licenses/LICENSE-2.0>); the algorithm reproduced
//! here keeps that license and its notice:
//!
//! Fuse.js v7.5.0 - Lightweight fuzzy-search (<http://fusejs.io>)
//! Copyright (c) 2026 Kiro Risk (<http://kiro.me>)
//! All Rights Reserved. Apache Software License 2.0
//!
//! The port keeps the observable behaviour of the original for the option set
//! used by Backlog.md: threshold, ignoreLocation, minMatchCharLength,
//! includeMatches, weighted keys and the field norm. Text is processed in
//! UTF-16 code units because the original indexes JavaScript strings, so match
//! ranges are UTF-16 offsets exactly like upstream.
//!
//! The port does not cover the extended search, the token search or the
//! inverted index of the original; those options are outside the profile this
//! port supports.

use std::collections::HashMap;

/// Longest pattern the Bitap algorithm accepts, matching the original limit.
const MAX_PATTERN_LENGTH: usize = 32;

/// Search options mirroring the Fuse.js options used by Backlog.md.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FuseOptions {
    /// Maximum error ratio a candidate may reach to count as a match.
    pub threshold: f64,
    /// Proximity window used when the location is not ignored.
    pub distance: i64,
    /// Expected match location.
    pub location: i64,
    /// Ignores the match location when scoring, as Backlog.md does.
    pub ignore_location: bool,
    /// Shortest run of characters reported as a match.
    pub min_match_char_length: usize,
    /// Collects the match ranges of every hit.
    pub include_matches: bool,
    /// Searches the whole text instead of a window around the location.
    pub find_all_matches: bool,
    /// Keeps the case of the pattern and the text.
    pub is_case_sensitive: bool,
    /// Removes diacritics before matching.
    pub ignore_diacritics: bool,
    /// Weight of the field norm in the final score.
    pub field_norm_weight: f64,
}

impl Default for FuseOptions {
    fn default() -> Self {
        Self {
            threshold: 0.6,
            distance: 100,
            location: 0,
            ignore_location: false,
            min_match_char_length: 1,
            include_matches: false,
            find_all_matches: false,
            is_case_sensitive: false,
            ignore_diacritics: false,
            field_norm_weight: 1.0,
        }
    }
}

/// One weighted field of the index.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    /// Public identifier of the field, reported with every match.
    pub id: String,
    /// Relative importance of the field before normalization.
    pub weight: f64,
}

/// One indexed value of a field: a single text or a list of alternatives.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    /// One text value.
    Text(String),
    /// Several text values, each one indexed and matched on its own.
    List(Vec<String>),
}

impl FieldValue {
    /// Returns the indexed texts of the field.
    #[must_use]
    pub fn values(&self) -> Vec<&str> {
        match self {
            Self::Text(text) => vec![text.as_str()],
            Self::List(values) => values.iter().map(String::as_str).collect(),
        }
    }
}

/// One matched field of one document.
#[derive(Clone, Debug, PartialEq)]
pub struct FuseMatch {
    /// Identifier of the matched key.
    pub key: String,
    /// Matched ranges as UTF-16 code unit offsets.
    pub indices: Vec<(usize, usize)>,
    /// Matched text.
    pub value: String,
    /// Position of the matched element inside a list field.
    pub ref_index: Option<usize>,
}

/// One ranked document.
#[derive(Clone, Debug, PartialEq)]
pub struct FuseHit {
    /// Position of the document in the indexed collection.
    pub index: usize,
    /// Relevance score, lower is better.
    pub score: f64,
    /// Matched fields in key order.
    pub matches: Vec<FuseMatch>,
}

/// Raw score of one matched field, kept apart from the public match.
#[derive(Clone, Debug)]
struct ScoredMatch {
    key_index: usize,
    raw_score: f64,
    value: String,
    indices: Vec<(usize, usize)>,
    ref_index: Option<usize>,
}

/// Searches the documents for a query and returns the hits in relevance order.
///
/// The fields of every document hold one value per key, in the same order as
/// the keys. The score and the match ranges reproduce Fuse.js for the same
/// inputs.
#[must_use]
pub fn search(
    docs: &[Vec<FieldValue>],
    query: &str,
    keys: &[Key],
    options: &FuseOptions,
) -> Vec<FuseHit> {
    let weights = normalized_weights(keys);
    let pattern = prepare_pattern(query, options);
    let mut hits = Vec::new();

    for (index, fields) in docs.iter().enumerate() {
        let mut scored: Vec<ScoredMatch> = Vec::new();
        for (key_index, field) in fields.iter().enumerate() {
            for (element_index, text) in field.values().iter().enumerate() {
                if let Some(found) = search_in(text, &pattern, options) {
                    scored.push(ScoredMatch {
                        key_index,
                        raw_score: found.score,
                        value: (*text).to_string(),
                        indices: found.indices,
                        ref_index: match field {
                            FieldValue::Text(_) => None,
                            FieldValue::List(_) => Some(element_index),
                        },
                    });
                }
            }
        }
        if scored.is_empty() {
            continue;
        }
        let score = compute_score(&scored, &weights, options);
        let matches = scored
            .into_iter()
            .map(|found| FuseMatch {
                key: keys[found.key_index].id.clone(),
                indices: found.indices,
                value: found.value,
                ref_index: found.ref_index,
            })
            .collect();
        hits.push(FuseHit {
            index,
            score,
            matches,
        });
    }

    sort_hits(&mut hits);
    hits
}

/// Normalizes the key weights so they add up to one, like the original does.
fn normalized_weights(keys: &[Key]) -> Vec<f64> {
    let total: f64 = keys.iter().map(|key| key.weight).sum();
    keys.iter()
        .map(|key| if total > 0.0 { key.weight / total } else { 1.0 })
        .collect()
}

/// Prepares the query pattern the way the original prepares it.
fn prepare_pattern(query: &str, options: &FuseOptions) -> Vec<u16> {
    let text = if options.is_case_sensitive {
        query.to_string()
    } else {
        query.to_lowercase()
    };
    let text = if options.ignore_diacritics {
        strip_diacritics(&text)
    } else {
        text
    };
    text.encode_utf16().collect()
}

/// Prepares one indexed text the way the original prepares it.
fn prepare_text(text: &str, options: &FuseOptions) -> Vec<u16> {
    let lowered = if options.is_case_sensitive {
        text.to_string()
    } else {
        text.to_lowercase()
    };
    let lowered = if options.ignore_diacritics {
        strip_diacritics(&lowered)
    } else {
        lowered
    };
    lowered.encode_utf16().collect()
}

/// Outcome of searching one text against the pattern.
struct SearchOutcome {
    /// True when the text matched.
    is_match: bool,
    /// Raw score, lower is better.
    score: f64,
    /// Matched ranges as UTF-16 code unit offsets.
    indices: Vec<(usize, usize)>,
}

/// Searches one text against the prepared pattern.
fn search_in(text: &str, pattern: &[u16], options: &FuseOptions) -> Option<SearchOutcome> {
    if pattern.is_empty() {
        return None;
    }
    let prepared = prepare_text(text, options);
    if prepared == pattern {
        if prepared.len() < options.min_match_char_length {
            return None;
        }
        return Some(SearchOutcome {
            is_match: true,
            score: 0.0,
            indices: if options.include_matches {
                vec![(0, prepared.len().saturating_sub(1))]
            } else {
                Vec::new()
            },
        });
    }

    let chunks = chunk_pattern(pattern);
    let mut total_score = 0.0;
    let mut has_match = false;
    let mut all_indices: Vec<(usize, usize)> = Vec::new();

    for chunk in &chunks {
        let outcome = bitap_search(
            &prepared,
            &chunk.pattern,
            &chunk.alphabet,
            options.location + chunk.start_index as i64,
            options,
        );
        if outcome.is_match {
            has_match = true;
        }
        total_score += outcome.score;
        if outcome.is_match && options.include_matches {
            all_indices.extend(outcome.indices);
        }
    }

    if !has_match {
        return None;
    }
    Some(SearchOutcome {
        is_match: true,
        score: total_score / chunks.len() as f64,
        indices: if options.include_matches {
            merge_indices(all_indices)
        } else {
            Vec::new()
        },
    })
}

/// One chunk of a pattern longer than the Bitap limit.
struct PatternChunk {
    /// Pattern units of the chunk.
    pattern: Vec<u16>,
    /// Bit mask of the characters of the chunk.
    alphabet: HashMap<u16, u32>,
    /// Offset of the chunk inside the whole pattern.
    start_index: usize,
}

/// Splits a long pattern into the chunks the original uses.
fn chunk_pattern(pattern: &[u16]) -> Vec<PatternChunk> {
    let mut chunks = Vec::new();
    if pattern.len() <= MAX_PATTERN_LENGTH {
        chunks.push(PatternChunk {
            pattern: pattern.to_vec(),
            alphabet: create_pattern_alphabet(pattern),
            start_index: 0,
        });
        return chunks;
    }
    let length = pattern.len();
    let remainder = length % MAX_PATTERN_LENGTH;
    let end = length - remainder;
    let mut index = 0;
    while index < end {
        let slice = &pattern[index..index + MAX_PATTERN_LENGTH];
        chunks.push(PatternChunk {
            pattern: slice.to_vec(),
            alphabet: create_pattern_alphabet(slice),
            start_index: index,
        });
        index += MAX_PATTERN_LENGTH;
    }
    if remainder > 0 {
        let start = length - MAX_PATTERN_LENGTH;
        let slice = &pattern[start..];
        chunks.push(PatternChunk {
            pattern: slice.to_vec(),
            alphabet: create_pattern_alphabet(slice),
            start_index: start,
        });
    }
    chunks
}

/// Builds the bit mask of the characters of a pattern.
fn create_pattern_alphabet(pattern: &[u16]) -> HashMap<u16, u32> {
    let mut alphabet: HashMap<u16, u32> = HashMap::new();
    let length = pattern.len();
    for (index, unit) in pattern.iter().enumerate() {
        let bit = 1u32 << (length - index - 1);
        let entry = alphabet.entry(*unit).or_insert(0);
        *entry |= bit;
    }
    alphabet
}

/// Runs the Bitap search of one pattern chunk against one text.
fn bitap_search(
    text: &[u16],
    pattern: &[u16],
    alphabet: &HashMap<u16, u32>,
    location: i64,
    options: &FuseOptions,
) -> SearchOutcome {
    let pattern_len = pattern.len();
    let text_len = text.len();
    let expected_location = location.max(0).min(text_len as i64);
    let mut current_threshold = options.threshold;
    let compute_matches = options.min_match_char_length > 1 || options.include_matches;
    let mut match_mask = vec![false; text_len];

    let calc_score = |errors: usize, current_location: i64| -> f64 {
        let accuracy = errors as f64 / pattern_len as f64;
        if options.ignore_location {
            return accuracy;
        }
        let proximity = (expected_location - current_location).abs();
        if options.distance == 0 {
            return if proximity != 0 { 1.0 } else { accuracy };
        }
        accuracy + proximity as f64 / options.distance as f64
    };

    let mut cursor = expected_location;
    while let Some(index) = index_of(text, pattern, cursor) {
        let score = calc_score(0, index as i64);
        current_threshold = score.min(current_threshold);
        cursor = index as i64 + pattern_len as i64;
        if compute_matches {
            for offset in 0..pattern_len {
                if let Some(slot) = match_mask.get_mut(index + offset) {
                    *slot = true;
                }
            }
        }
    }

    let mut best_location: i64 = -1;
    let mut last_bit_arr: Vec<u32> = Vec::new();
    let mut final_score = 1.0;
    let mut best_errors = 0usize;
    let mut bin_max = (pattern_len + text_len) as i64;
    let mask = 1u32 << (pattern_len - 1);

    for errors in 0..pattern_len {
        let mut bin_min = 0i64;
        let mut bin_mid = bin_max;
        while bin_min < bin_mid {
            if calc_score(errors, expected_location + bin_mid) <= current_threshold {
                bin_min = bin_mid;
            } else {
                bin_max = bin_mid;
            }
            bin_mid = (bin_max - bin_min) / 2 + bin_min;
        }
        bin_max = bin_mid;

        let mut start = (expected_location - bin_mid + 1).max(1);
        let finish = if options.find_all_matches {
            text_len as i64
        } else {
            (expected_location + bin_mid).min(text_len as i64) + pattern_len as i64
        };
        let mut bit_arr = vec![0u32; (finish + 2) as usize];
        bit_arr[(finish + 1) as usize] = (1u32 << errors).wrapping_sub(1);

        let mut position = finish;
        while position >= start {
            let current_location = position - 1;
            let char_match = if current_location >= 0 && (current_location as usize) < text_len {
                alphabet
                    .get(&text[current_location as usize])
                    .copied()
                    .unwrap_or(0)
            } else {
                0
            };
            let mut value = (bit_arr[(position + 1) as usize].wrapping_shl(1) | 1) & char_match;
            if errors > 0 {
                value |= (last_bit_arr[(position + 1) as usize] | last_bit_arr[position as usize])
                    .wrapping_shl(1)
                    | 1
                    | last_bit_arr[(position + 1) as usize];
            }
            bit_arr[position as usize] = value;
            if value & mask != 0 {
                final_score = calc_score(errors, current_location);
                if final_score <= current_threshold {
                    current_threshold = final_score;
                    best_location = current_location;
                    best_errors = errors;
                    if best_location <= expected_location {
                        break;
                    }
                    start = (2 * expected_location - best_location).max(1);
                }
            }
            position -= 1;
        }

        if calc_score(errors + 1, expected_location) > current_threshold {
            break;
        }
        last_bit_arr = bit_arr;
    }

    if compute_matches && best_location >= 0 {
        let match_end =
            (text_len as i64 - 1).min(best_location + pattern_len as i64 - 1 + best_errors as i64);
        let mut position = best_location;
        while position <= match_end {
            if let Some(unit) = text.get(position as usize) {
                if alphabet.get(unit).copied().unwrap_or(0) != 0 {
                    if let Some(slot) = match_mask.get_mut(position as usize) {
                        *slot = true;
                    }
                }
            }
            position += 1;
        }
    }

    let mut is_match = best_location >= 0;
    let mut indices = Vec::new();
    if compute_matches {
        indices = convert_mask_to_indices(&match_mask, options.min_match_char_length);
        if indices.is_empty() {
            is_match = false;
        }
    }
    SearchOutcome {
        is_match,
        score: final_score.max(0.001),
        indices,
    }
}

/// Finds the first occurrence of a pattern in a text at or after a position.
fn index_of(text: &[u16], pattern: &[u16], from: i64) -> Option<usize> {
    if pattern.is_empty() || from < 0 {
        return None;
    }
    let start = from as usize;
    if start >= text.len() || pattern.len() > text.len() {
        return None;
    }
    let last = text.len() - pattern.len();
    let mut index = start;
    while index <= last {
        if text[index..index + pattern.len()] == *pattern {
            return Some(index);
        }
        index += 1;
    }
    None
}

/// Converts a match mask into the merged ranges the original reports.
fn convert_mask_to_indices(mask: &[bool], min_match_char_length: usize) -> Vec<(usize, usize)> {
    let mut indices = Vec::new();
    let mut start: Option<usize> = None;
    for (index, matched) in mask.iter().enumerate() {
        if *matched && start.is_none() {
            start = Some(index);
        } else if !*matched {
            if let Some(begin) = start.take() {
                let end = index - 1;
                if end - begin + 1 >= min_match_char_length {
                    indices.push((begin, end));
                }
            }
        }
    }
    if let Some(begin) = start {
        if mask.len() - begin >= min_match_char_length {
            indices.push((begin, mask.len() - 1));
        }
    }
    indices
}

/// Merges overlapping ranges, like the original does.
fn merge_indices(indices: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if indices.len() <= 1 {
        return indices;
    }
    let mut sorted = indices;
    sorted.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let mut merged = vec![sorted[0]];
    for current in sorted.into_iter().skip(1) {
        let last = merged.last_mut().expect("merged holds the first range");
        if current.0 <= last.1 + 1 {
            last.1 = last.1.max(current.1);
        } else {
            merged.push(current);
        }
    }
    merged
}

/// Combines the field scores into the score of one document.
fn compute_score(matches: &[ScoredMatch], weights: &[f64], options: &FuseOptions) -> f64 {
    let mut total = 1.0;
    for found in matches {
        let weight = weights.get(found.key_index).copied().unwrap_or(1.0);
        let base = if found.raw_score == 0.0 && weight != 0.0 {
            f64::EPSILON
        } else {
            found.raw_score
        };
        let norm = field_norm(&found.value, options.field_norm_weight);
        total *= base.powf(weight * norm);
    }
    total
}

/// Computes the norm of one field, the length bias of the original.
fn field_norm(value: &str, field_norm_weight: f64) -> f64 {
    let tokens = count_tokens(value);
    let tokens = if tokens == 0 { 1 } else { tokens };
    let mantissa = 1000f64;
    (mantissa / (tokens as f64).powf(0.5 * field_norm_weight)).round() / mantissa
}

/// Sorts hits by score and then by document order, like the original.
fn sort_hits(hits: &mut [FuseHit]) {
    hits.sort_by(|left, right| {
        if left.score == right.score {
            left.index.cmp(&right.index)
        } else if left.score < right.score {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        }
    });
}

/// Removes diacritics the way the original does before matching.
///
/// The option is off in the configuration Backlog.md uses, so the difference
/// against the original is not observable there.
fn strip_diacritics(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if let Some(folded) = fold_latin(character) {
            out.push_str(folded);
        } else {
            out.push(character);
        }
    }
    out
}

/// Folds the Latin letters that carry diacritics into their base letter.
///
/// The original folds every combining mark of the Unicode decomposition. This
/// port folds the Latin range only.
pub(crate) fn fold_latin(character: char) -> Option<&'static str> {
    Some(match character {
        '\u{00C0}' | '\u{00C1}' | '\u{00C2}' | '\u{00C3}' | '\u{00C5}' | '\u{0100}'
        | '\u{0102}' | '\u{0104}' => "A",
        '\u{00E0}' | '\u{00E1}' | '\u{00E2}' | '\u{00E3}' | '\u{00E5}' | '\u{0101}'
        | '\u{0103}' | '\u{0105}' => "a",
        '\u{00C6}' => "AE",
        '\u{00E6}' => "ae",
        '\u{00C7}' | '\u{0106}' | '\u{0108}' | '\u{010A}' | '\u{010C}' => "C",
        '\u{00E7}' | '\u{0107}' | '\u{0109}' | '\u{010B}' | '\u{010D}' => "c",
        '\u{00D0}' | '\u{010E}' | '\u{0110}' => "D",
        '\u{00F0}' | '\u{010F}' | '\u{0111}' => "d",
        '\u{00C8}' | '\u{00C9}' | '\u{00CA}' | '\u{00CB}' | '\u{0112}' | '\u{0114}'
        | '\u{0116}' | '\u{0118}' | '\u{011A}' => "E",
        '\u{00E8}' | '\u{00E9}' | '\u{00EA}' | '\u{00EB}' | '\u{0113}' | '\u{0115}'
        | '\u{0117}' | '\u{0119}' | '\u{011B}' => "e",
        '\u{011C}' | '\u{011E}' | '\u{0120}' | '\u{0122}' => "G",
        '\u{011D}' | '\u{011F}' | '\u{0121}' | '\u{0123}' => "g",
        '\u{0124}' | '\u{0126}' => "H",
        '\u{0125}' | '\u{0127}' => "h",
        '\u{00CC}' | '\u{00CD}' | '\u{00CE}' | '\u{00CF}' | '\u{0128}' | '\u{012A}'
        | '\u{012C}' | '\u{012E}' | '\u{0130}' => "I",
        '\u{00EC}' | '\u{00ED}' | '\u{00EE}' | '\u{00EF}' | '\u{0129}' | '\u{012B}'
        | '\u{012D}' | '\u{012F}' | '\u{0131}' => "i",
        '\u{0134}' => "J",
        '\u{0135}' => "j",
        '\u{0136}' => "K",
        '\u{0137}' => "k",
        '\u{0139}' | '\u{013B}' | '\u{013D}' | '\u{013F}' | '\u{0141}' => "L",
        '\u{013A}' | '\u{013C}' | '\u{013E}' | '\u{0140}' | '\u{0142}' => "l",
        '\u{00D1}' | '\u{0143}' | '\u{0145}' | '\u{0147}' => "N",
        '\u{00F1}' | '\u{0144}' | '\u{0146}' | '\u{0148}' => "n",
        '\u{00D2}' | '\u{00D3}' | '\u{00D4}' | '\u{00D5}' | '\u{00D6}' | '\u{00D8}'
        | '\u{014C}' | '\u{014E}' | '\u{0150}' => "O",
        '\u{00F2}' | '\u{00F3}' | '\u{00F4}' | '\u{00F5}' | '\u{00F6}' | '\u{00F8}'
        | '\u{014D}' | '\u{014F}' | '\u{0151}' => "o",
        '\u{0152}' => "OE",
        '\u{0153}' => "oe",
        '\u{0154}' | '\u{0156}' | '\u{0158}' => "R",
        '\u{0155}' | '\u{0157}' | '\u{0159}' => "r",
        '\u{015A}' | '\u{015C}' | '\u{015E}' | '\u{0160}' => "S",
        '\u{015B}' | '\u{015D}' | '\u{015F}' | '\u{0161}' => "s",
        '\u{0162}' | '\u{0164}' | '\u{0166}' => "T",
        '\u{0163}' | '\u{0165}' | '\u{0167}' => "t",
        '\u{00D9}' | '\u{00DA}' | '\u{00DB}' | '\u{00DC}' | '\u{0168}' | '\u{016A}'
        | '\u{016C}' | '\u{016E}' | '\u{0170}' | '\u{0172}' => "U",
        '\u{00F9}' | '\u{00FA}' | '\u{00FB}' | '\u{00FC}' | '\u{0169}' | '\u{016B}'
        | '\u{016D}' | '\u{016F}' | '\u{0171}' | '\u{0173}' => "u",
        '\u{0174}' => "W",
        '\u{0175}' => "w",
        '\u{00DD}' | '\u{0176}' | '\u{0178}' => "Y",
        '\u{00FD}' | '\u{0177}' | '\u{00FF}' => "y",
        '\u{0179}' | '\u{017B}' | '\u{017D}' => "Z",
        '\u{017A}' | '\u{017C}' | '\u{017E}' => "z",
        '\u{00DF}' => "ss",
        _ => return None,
    })
}

/// Counts the words of a value the way the field norm does.
#[must_use]
pub fn count_tokens(value: &str) -> usize {
    let mut tokens = 0usize;
    let mut in_word = false;
    for unit in value.encode_utf16() {
        let code = u32::from(unit);
        let separator = (9..=13).contains(&code) || code == 32 || code == 160;
        if !separator {
            if !in_word {
                tokens += 1;
                in_word = true;
            }
        } else {
            in_word = false;
        }
    }
    tokens
}
