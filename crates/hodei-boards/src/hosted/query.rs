//! Authorized read queries over the filtered corpus: search hits,
//! counts/facets, readiness explanations and the principal-keyed
//! query cache. Split verbatim from `hosted.rs` (HDB-157).

use std::collections::BTreeMap;
use std::sync::Mutex;

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::search::{
    document_key, search as fuse_search, SearchCorpus, SearchEntity, SearchMatch, SearchTypes,
    TaskFilterOptions,
};
use hodei_boards_backlog::task::{self, Task};
use hodei_hrn::Hrn;

use super::authorization::{HostedAuthorizer, TrustedScope};
use super::corpus::{filter_owned, HostedCorpus, WithheldCounts};

/// One authorized search hit. Snippets (`matches`) only ever come from
/// records that passed the filter before the search ran.
#[derive(Debug, Clone)]
pub struct HostedSearchHit {
    /// Record kind: `task`, `document` or `decision`.
    pub kind: &'static str,
    /// Record identifier or document key.
    pub id: String,
    /// Record title.
    pub title: String,
    /// Relevance score, absent for an empty query.
    pub score: Option<f64>,
    /// Matched-field snippets of the visible record only.
    pub matches: Vec<SearchMatch>,
}

/// Searches only the filtered corpus: withheld records contribute no
/// result, snippet, score or count to the answer (AC1/AC2).
#[must_use]
pub fn hosted_search(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    corpus: &HostedCorpus,
    query: &str,
    types: SearchTypes,
    filters: &TaskFilterOptions,
    limit: Option<usize>,
) -> Vec<HostedSearchHit> {
    let filtered = filter_owned(authorizer, context, scope, corpus);
    let search_corpus = SearchCorpus {
        tasks: &filtered.tasks,
        documents: &filtered.documents,
        decisions: &filtered.decisions,
    };
    fuse_search(&search_corpus, query, types, filters, limit)
        .into_iter()
        .map(|result| {
            let (kind, id, title) = match result.entity {
                SearchEntity::Task(task) => ("task", task.id.clone(), task.title.clone()),
                SearchEntity::Document(document) => {
                    ("document", document_key(document), document.title.clone())
                }
                SearchEntity::Decision(decision) => {
                    ("decision", decision.id.clone(), decision.title.clone())
                }
            };
            HostedSearchHit {
                kind,
                id,
                title,
                score: result.score,
                matches: result.matches.unwrap_or_default(),
            }
        })
        .collect()
}

/// Counts and facets computed only over visible tasks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedCounts {
    /// Visible task total.
    pub total_tasks: usize,
    /// Visible tasks per status, as written.
    pub by_status: BTreeMap<String, usize>,
    /// Visible tasks per priority label (`none` when unset).
    pub by_priority: BTreeMap<String, usize>,
    /// Anonymous withheld counts for the whole corpus.
    pub withheld: WithheldCounts,
}

/// Computes counts/facets after filtering, so withheld records move
/// no facet (AC1).
#[must_use]
pub fn hosted_counts(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    corpus: &HostedCorpus,
) -> HostedCounts {
    let filtered = filter_owned(authorizer, context, scope, corpus);
    let mut counts = HostedCounts {
        withheld: filtered.withheld,
        ..HostedCounts::default()
    };
    for task in &filtered.tasks {
        counts.total_tasks += 1;
        *counts.by_status.entry(task.status.clone()).or_default() += 1;
        let priority = task
            .priority
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "none".to_string());
        *counts.by_priority.entry(priority).or_default() += 1;
    }
    counts
}

/// Readiness explanation over the visible corpus only (AC5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedReadiness {
    /// Whether the task can start now.
    pub is_ready: bool,
    /// Whether any dependency blocks it.
    pub is_blocked: bool,
    /// IDs of visible, unfinished dependencies. These are identifiers
    /// inside the visible task itself, already readable by the caller.
    pub visible_blocking: Vec<String>,
    /// Count of dependencies with no visible resolution. Their IDs and
    /// titles are never exposed here.
    pub hidden_or_missing_count: usize,
    /// Human explanation without denied identifiers or titles.
    pub explanation: String,
}

/// Computes readiness for a visible task against visible tasks only.
/// A dependency that exists only in another tenant, or that this
/// principal may not read, never counts as resolved and never leaks
/// its title or ID into the explanation.
#[must_use]
pub fn hosted_readiness(
    task: &Task,
    visible_tasks: &[Task],
    config: &BacklogConfig,
) -> HostedReadiness {
    let empty = HostedReadiness {
        is_ready: false,
        is_blocked: false,
        visible_blocking: Vec::new(),
        hidden_or_missing_count: 0,
        explanation: "terminal or archived".to_string(),
    };
    if task.archived || task::is_terminal_status(&task.status, config) {
        return empty;
    }
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut visible_blocking = Vec::new();
    let mut hidden_or_missing_count = 0usize;
    for dependency in &task.dependencies {
        let matches: Vec<&Task> = visible_tasks
            .iter()
            .filter(|candidate| task::task_ids_equal(dependency, &candidate.id, &prefix))
            .collect();
        if matches.len() != 1 {
            hidden_or_missing_count += 1;
        } else if !task::is_terminal_status(&matches[0].status, config) {
            visible_blocking.push(matches[0].id.clone());
        }
    }
    let is_blocked = !visible_blocking.is_empty() || hidden_or_missing_count > 0;
    let explanation = if !is_blocked {
        "ready".to_string()
    } else {
        let mut parts: Vec<String> = Vec::new();
        if !visible_blocking.is_empty() {
            parts.push(format!(
                "blocked by {} visible unfinished dependencies",
                visible_blocking.len()
            ));
        }
        if hidden_or_missing_count > 0 {
            parts.push(format!(
                "{} dependencies are not visible or missing",
                hidden_or_missing_count
            ));
        }
        parts.join("; ")
    };
    HostedReadiness {
        is_ready: !is_blocked && task::is_initial_status(&task.status, config),
        is_blocked,
        visible_blocking,
        hidden_or_missing_count,
        explanation,
    }
}

/// Default entry bound of the hosted query cache (HDB-307).
pub const HOSTED_QUERY_CACHE_MAX_ENTRIES: usize = 1024;

/// Default estimated-byte bound of the hosted query cache
/// (HDB-307). The estimate charges key, principal, revision and
/// value bytes of every retained entry.
pub const HOSTED_QUERY_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Default)]
struct CacheInner {
    entries: BTreeMap<String, CacheEntry>,
    total_bytes: usize,
    tick: u64,
}

/// In-memory hosted query cache. Keys embed account, principal,
/// source, bundle revision and query fingerprint (AC3), so no entry
/// is ever shared across principals and a revision change makes every
/// prior entry unreachable before the explicit purge runs.
///
/// Bounded (HDB-307): at most `max_entries` entries and
/// `max_bytes` estimated bytes are retained; overflow evicts the
/// least recently used entry (reads refresh recency). An entry
/// estimated above the byte bound alone is never stored.
#[derive(Debug)]
pub struct HostedQueryCache {
    inner: Mutex<CacheInner>,
    max_entries: usize,
    max_bytes: usize,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    principal: String,
    bundle_revision: String,
    value: String,
    last_used: u64,
}

impl CacheEntry {
    fn estimated_bytes(&self, key: &str) -> usize {
        key.len() + self.principal.len() + self.bundle_revision.len() + self.value.len()
    }
}

impl Default for HostedQueryCache {
    fn default() -> Self {
        Self::with_limits(
            HOSTED_QUERY_CACHE_MAX_ENTRIES,
            HOSTED_QUERY_CACHE_MAX_BYTES,
        )
    }
}

impl HostedQueryCache {
    /// Builds an empty cache with the default bounds.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds an empty cache with explicit bounds (HDB-307).
    /// A zero bound is clamped to one entry / one byte so the
    /// cache stays usable in tests.
    #[must_use]
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(CacheInner::default()),
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(1),
        }
    }

    /// Entry bound currently enforced.
    #[must_use]
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Estimated-byte bound currently enforced.
    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Estimated bytes currently retained (diagnostics/tests).
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.inner.lock().expect("cache lock").total_bytes
    }

    /// number of live entries (diagnostics/tests).
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().expect("cache lock").entries.len()
    }

    /// Whether the cache holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Derives the cache key for one hosted query.
    #[must_use]
    pub fn key(
        account: &str,
        principal_subject: &str,
        bundle_revision: &str,
        source_hrn: &Hrn,
        query_fingerprint: &str,
    ) -> String {
        sha256_hex(
            format!(
                "{account}|{principal_subject}|{bundle_revision}|{}|{query_fingerprint}",
                source_hrn.canonical()
            )
            .as_bytes(),
        )
    }

    /// Reads an entry only when it was stored under the same revision
    /// and principal the key was derived for. A hit refreshes
    /// recency for LRU eviction (HDB-307).
    #[must_use]
    pub fn get(&self, key: &str, principal_subject: &str, bundle_revision: &str) -> Option<String> {
        let mut inner = self.inner.lock().expect("cache lock");
        inner.tick += 1;
        let tick = inner.tick;
        inner.entries.get_mut(key).and_then(|entry| {
            if entry.principal == principal_subject && entry.bundle_revision == bundle_revision {
                entry.last_used = tick;
                Some(entry.value.clone())
            } else {
                None
            }
        })
    }

    /// Stores a serialized hosted answer under its derived key.
    /// Bounded (HDB-307): overflow evicts least recently used
    /// entries; an entry estimated above the byte bound alone
    /// is not stored and removes any previous value under the
    /// same key (matching `ShellState::put`).
    pub fn put(&self, key: &str, principal_subject: &str, bundle_revision: &str, value: String) {
        let mut inner = self.inner.lock().expect("cache lock");
        inner.tick += 1;
        let entry = CacheEntry {
            principal: principal_subject.to_string(),
            bundle_revision: bundle_revision.to_string(),
            value,
            last_used: inner.tick,
        };
        let estimated = entry.estimated_bytes(key);
        if estimated > self.max_bytes {
            if let Some(previous) = inner.entries.remove(key) {
                inner.total_bytes = inner
                    .total_bytes
                    .saturating_sub(previous.estimated_bytes(key));
            }
            return;
        }
        if let Some(previous) = inner
            .entries
            .insert(key.to_string(), entry)
        {
            inner.total_bytes = inner
                .total_bytes
                .saturating_sub(previous.estimated_bytes(key));
        }
        inner.total_bytes += estimated;
        while inner.entries.len() > self.max_entries || inner.total_bytes > self.max_bytes {
            let Some(oldest_key) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(removed) = inner.entries.remove(&oldest_key) {
                inner.total_bytes = inner
                    .total_bytes
                    .saturating_sub(removed.estimated_bytes(&oldest_key));
            }
        }
    }

    /// Drops every entry bound to another principal (revocation).
    pub fn purge_principal(&self, principal_subject: &str) -> usize {
        let mut inner = self.inner.lock().expect("cache lock");
        let before = inner.entries.len();
        inner
            .entries
            .retain(|_, entry| entry.principal != principal_subject);
        inner.total_bytes = inner
            .entries
            .iter()
            .map(|(key, entry)| entry.estimated_bytes(key))
            .sum();
        before - inner.entries.len()
    }

    /// Drops every entry not bound to `bundle_revision` (publication).
    pub fn purge_except_revision(&self, bundle_revision: &str) -> usize {
        let mut inner = self.inner.lock().expect("cache lock");
        let before = inner.entries.len();
        inner
            .entries
            .retain(|_, entry| entry.bundle_revision == bundle_revision);
        inner.total_bytes = inner
            .entries
            .iter()
            .map(|(key, entry)| entry.estimated_bytes(key))
            .sum();
        before - inner.entries.len()
    }
}

/// Query fingerprint helper: callers hash their normalized query
/// parameters so caches never conflate distinct queries.
#[must_use]
pub fn query_fingerprint(parts: &[&str]) -> String {
    sha256_hex(parts.join("\u{1f}").as_bytes())
}

/// Whether this process is marked as hosted-mode
/// (`HODEI_BOARDS_HOSTED_MODE`). Local-profile surfaces that cannot
/// authenticate principals (stdio MCP, the `browser` command) refuse
/// to serve records in that mode instead of silently bypassing the
/// hosted filter; the on-disk HDB-21 cache is bypassed as well.
#[must_use]
pub fn hosted_mode_requested() -> bool {
    std::env::var_os("HODEI_BOARDS_HOSTED_MODE")
        .is_some_and(|value| !value.is_empty() && value != "0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_stays_bounded_under_massive_inserts() {
        // HDB-307 AC1: entry and byte bounds hold; LRU evicts.
        let cache = HostedQueryCache::new();
        for index in 0..(HOSTED_QUERY_CACHE_MAX_ENTRIES * 4) {
            cache.put(&format!("key-{index}"), "alice", "rev-1", "value".to_string());
        }
        assert_eq!(cache.len(), HOSTED_QUERY_CACHE_MAX_ENTRIES);
        assert!(cache.total_bytes() <= HOSTED_QUERY_CACHE_MAX_BYTES);
        let newest = format!("key-{}", HOSTED_QUERY_CACHE_MAX_ENTRIES * 4 - 1);
        assert_eq!(
            cache.get(&newest, "alice", "rev-1"),
            Some("value".to_string())
        );
        assert_eq!(cache.get("key-0", "alice", "rev-1"), None);
    }

    #[test]
    fn cache_enforces_byte_bound_and_lru_refresh() {
        // HDB-307 AC1: oversized single entry rejected; reads
        // refresh recency; replacement keeps byte accounting exact.
        let cache = HostedQueryCache::with_limits(3, 100);
        cache.put("big", "alice", "r", "x".repeat(101));
        assert!(cache.is_empty());
        // HDB-307 F3: an oversized put removes the previous value
        // under the same key (matching ShellState::put).
        cache.put("a", "alice", "r", "v1".to_string());
        assert_eq!(cache.get("a", "alice", "r"), Some("v1".to_string()));
        cache.put("a", "alice", "r", "x".repeat(101));
        assert_eq!(cache.get("a", "alice", "r"), None);
        assert!(cache.is_empty());
        assert_eq!(cache.total_bytes(), 0);
        cache.put("a", "alice", "r", "v1".to_string());
        cache.put("b", "alice", "r", "v2".to_string());
        cache.put("c", "alice", "r", "v3".to_string());
        assert_eq!(cache.get("a", "alice", "r"), Some("v1".to_string()));
        cache.put("d", "alice", "r", "v4".to_string());
        assert_eq!(cache.get("b", "alice", "r"), None, "LRU victim");
        assert_eq!(cache.get("a", "alice", "r"), Some("v1".to_string()));
        cache.put("a", "alice", "r", "v1-longer".to_string());
        assert_eq!(cache.get("a", "alice", "r"), Some("v1-longer".to_string()));
        assert!(cache.total_bytes() <= 100);
        assert_eq!(cache.purge_principal("alice"), 3);
        assert_eq!(cache.total_bytes(), 0);
    }
}
