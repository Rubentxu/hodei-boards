//! Milestone filter resolution shared by \`task list --milestone\`.
//!
//! Queries resolve IDs and titles deterministically before falling back to the
//! closest normalized title, so an exact ID never fuzzy-matches a different
//! milestone and a typo still selects the intended bucket.

use std::collections::HashMap;

use crate::milestones::Milestone;

/// Resolves stored milestone values and queries to IDs or titles.
#[derive(Debug, Clone, Default)]
pub struct MilestoneFilterResolver {
    records: Vec<(String, String)>,
    by_id: HashMap<String, usize>,
}

fn normalize_query_text(value: &str) -> String {
    value.trim().to_lowercase()
}

fn canonical_numeric_alias(value: &str) -> String {
    let stripped = value.trim_start_matches('0');
    if stripped.is_empty() {
        "0".to_string()
    } else {
        stripped.to_string()
    }
}

impl MilestoneFilterResolver {
    /// Builds a resolver from active and archived milestone records.
    #[must_use]
    pub fn new(milestones: &[Milestone]) -> Self {
        let mut records: Vec<(String, String)> = Vec::new();
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for milestone in milestones {
            let id = milestone.id.trim().to_string();
            let title = milestone.title.trim().to_string();
            if id.is_empty() || title.is_empty() {
                continue;
            }
            let key = id.to_lowercase();
            if by_id.contains_key(&key) {
                continue;
            }
            by_id.insert(key, records.len());
            records.push((id, title));
        }
        Self { records, by_id }
    }

    /// Resolves an exact ID (including numeric and \`m-N\` aliases).
    #[must_use]
    pub fn resolve_exact_id(&self, value: &str) -> Option<String> {
        let normalized = normalize_query_text(value);
        if normalized.is_empty() {
            return None;
        }
        if let Some(index) = self.by_id.get(&normalized) {
            return Some(self.records[*index].0.clone());
        }
        let (digits, is_id_shape) = if let Some(rest) = normalized.strip_prefix("m-") {
            (rest, rest.chars().all(|ch| ch.is_ascii_digit()))
        } else {
            (
                normalized.as_str(),
                normalized.chars().all(|ch| ch.is_ascii_digit()),
            )
        };
        if !is_id_shape || digits.is_empty() {
            return None;
        }
        let numeric = canonical_numeric_alias(digits);
        if let Some(index) = self.by_id.get(&format!("m-{numeric}")) {
            return Some(self.records[*index].0.clone());
        }
        self.records
            .iter()
            .find(|(id, _)| {
                let lower = id.to_lowercase();
                let Some(rest) = lower.strip_prefix("m-") else {
                    return false;
                };
                rest.chars().all(|ch| ch.is_ascii_digit())
                    && canonical_numeric_alias(rest) == numeric
            })
            .map(|(id, _)| id.clone())
    }

    /// Resolves an exact title.
    #[must_use]
    pub fn resolve_exact_title(&self, value: &str) -> Option<String> {
        let normalized = normalize_query_text(value);
        self.records
            .iter()
            .find(|(_, title)| title.to_lowercase() == normalized)
            .map(|(_, title)| title.clone())
    }

    /// Resolves a stored value to the milestone ID it names, when unambiguous.
    #[must_use]
    pub fn resolve_id(&self, value: &str) -> Option<String> {
        if let Some(exact) = self.resolve_exact_id(value) {
            return Some(exact);
        }
        let normalized = normalize_query_text(value);
        let matches: Vec<&(String, String)> = self
            .records
            .iter()
            .filter(|(_, title)| title.to_lowercase() == normalized)
            .collect();
        let unique_ids: std::collections::HashSet<String> =
            matches.iter().map(|(id, _)| id.to_lowercase()).collect();
        if unique_ids.len() == 1 {
            matches.first().map(|(id, _)| id.clone())
        } else {
            None
        }
    }

    /// Resolves a value to its display title, or returns it unchanged.
    #[must_use]
    pub fn resolve(&self, value: &str) -> String {
        let normalized = value.trim();
        if normalized.is_empty() {
            return value.to_string();
        }
        if let Some(exact_id) = self.resolve_exact_id(normalized) {
            let key = exact_id.to_lowercase();
            if let Some(index) = self.by_id.get(&key) {
                return self.records[*index].1.clone();
            }
            return value.to_string();
        }
        self.resolve_exact_title(normalized)
            .unwrap_or_else(|| value.to_string())
    }
}

/// Normalizes a milestone filter value: lowercase, punctuation to spaces.
#[must_use]
pub fn normalize_milestone_filter_value(value: &str) -> String {
    let normalized = value.trim().to_lowercase();
    if normalized.is_empty() {
        return normalized;
    }
    let mut searchable = String::new();
    let mut pending_space = false;
    for ch in normalized.chars() {
        if ch.is_alphanumeric() {
            if pending_space && !searchable.is_empty() {
                searchable.push(' ');
            }
            pending_space = false;
            searchable.push(ch);
        } else {
            pending_space = true;
        }
    }
    let trimmed = searchable.trim().to_string();
    if trimmed.is_empty() {
        normalized
    } else {
        trimmed
    }
}

fn compact_filter_value(value: &str) -> String {
    value.chars().filter(|ch| !ch.is_whitespace()).collect()
}

fn approximate_substring_score(pattern: &str, text: &str) -> Option<f64> {
    let pattern_chars: Vec<char> = pattern.chars().collect();
    let text_chars: Vec<char> = text.chars().collect();
    if pattern_chars.len() < 2 {
        return None;
    }
    let m = pattern_chars.len();
    let n = text_chars.len();
    let mut previous: Vec<usize> = vec![0; n + 1];
    let mut current: Vec<usize> = vec![0; n + 1];
    for i in 1..=m {
        current[0] = i;
        for j in 1..=n {
            let cost = usize::from(pattern_chars[i - 1] != text_chars[j - 1]);
            current[j] = (previous[j] + 1)
                .min(current[j - 1] + 1)
                .min(previous[j - 1] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    let best = previous[1..].iter().copied().min().unwrap_or(m);
    Some(best as f64 / m as f64)
}

fn fuse_score(pattern: &str, candidate: &str) -> f64 {
    let value_score = approximate_substring_score(pattern, candidate).unwrap_or(1.0);
    let compact_candidate = compact_filter_value(candidate);
    let compact_score = approximate_substring_score(pattern, &compact_candidate).unwrap_or(1.0);
    value_score * 0.7 + compact_score * 0.3
}

fn search_closest(pattern: &str, candidates: &[String]) -> Option<String> {
    const THRESHOLD: f64 = 0.45;
    let mut best: Option<(f64, &String)> = None;
    for candidate in candidates {
        let score = fuse_score(pattern, candidate);
        if score <= THRESHOLD {
            match best {
                Some((best_score, _)) if score >= best_score => {}
                _ => best = Some((score, candidate)),
            }
        }
    }
    best.map(|(_, candidate)| candidate.clone())
}

/// Resolves a query to the closest normalized milestone value.
#[must_use]
pub fn resolve_closest_milestone_filter_value(query: &str, milestone_values: &[String]) -> String {
    let normalized_query = normalize_milestone_filter_value(query);
    if normalized_query.is_empty() {
        return normalized_query;
    }
    let mut normalized_candidates: Vec<String> = milestone_values
        .iter()
        .map(|value| normalize_milestone_filter_value(value))
        .filter(|value| !value.is_empty())
        .collect();
    normalized_candidates.sort();
    normalized_candidates.dedup();
    if normalized_candidates.is_empty() {
        return normalized_query;
    }
    if normalized_candidates.contains(&normalized_query) {
        return normalized_query;
    }
    let compact_query = compact_filter_value(&normalized_query);
    search_closest(&normalized_query, &normalized_candidates)
        .or_else(|| {
            if compact_query.is_empty() {
                None
            } else {
                search_closest(&compact_query, &normalized_candidates)
            }
        })
        .unwrap_or(normalized_query)
}

/// Resolves a milestone query to the title-based value used by filters.
#[must_use]
pub fn resolve_milestone_filter_title(
    query: &str,
    milestone_values: &[String],
    resolver: &MilestoneFilterResolver,
) -> String {
    let normalized_query = query.trim();
    let resolved_query = resolver.resolve(query);
    let exact_id = resolver.resolve_exact_id(query);
    let exact_title = resolver.resolve_exact_title(query);
    if exact_id.is_some()
        || exact_title.is_some()
        || resolved_query.trim().to_lowercase() != normalized_query.to_lowercase()
    {
        return resolved_query;
    }
    let candidates: Vec<String> = milestone_values
        .iter()
        .map(|value| resolver.resolve(value))
        .filter(|value| !value.trim().is_empty())
        .collect();
    let closest = resolve_closest_milestone_filter_value(&resolved_query, &candidates);
    candidates
        .iter()
        .find(|candidate| normalize_milestone_filter_value(candidate) == closest)
        .map(|candidate| candidate.trim().to_string())
        .unwrap_or(resolved_query)
}

/// Compiled milestone matcher for one filter query.
#[derive(Debug, Clone)]
pub struct MilestoneFilterMatcher {
    kind: MatcherKind,
}

#[derive(Debug, Clone)]
enum MatcherKind {
    ExactId(String),
    ExactTitle(String),
    Normalized(String),
}

impl MilestoneFilterMatcher {
    /// Compiles a matcher for the query against the corpus milestone values.
    #[must_use]
    pub fn new(
        query: &str,
        milestone_values: &[String],
        resolver: &MilestoneFilterResolver,
    ) -> Self {
        if let Some(exact_id) = resolver.resolve_exact_id(query) {
            return Self {
                kind: MatcherKind::ExactId(exact_id.to_lowercase()),
            };
        }
        if let Some(exact_title) = resolver.resolve_exact_title(query) {
            return Self {
                kind: MatcherKind::ExactTitle(exact_title.trim().to_lowercase()),
            };
        }
        let resolved = resolve_milestone_filter_title(query, milestone_values, resolver);
        Self {
            kind: MatcherKind::Normalized(normalize_milestone_filter_value(&resolved)),
        }
    }

    /// Returns whether a stored task milestone value matches the query.
    #[must_use]
    pub fn matches(&self, value: &str, resolver: &MilestoneFilterResolver) -> bool {
        match &self.kind {
            MatcherKind::ExactId(target) => resolver
                .resolve_id(value)
                .is_some_and(|id| id.to_lowercase() == *target),
            MatcherKind::ExactTitle(target) => {
                resolver.resolve(value).trim().to_lowercase() == *target
            }
            MatcherKind::Normalized(target) => {
                normalize_milestone_filter_value(&resolver.resolve(value)) == *target
            }
        }
    }
}
