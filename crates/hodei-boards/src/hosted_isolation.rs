//! Hosted-profile isolation (HDB-33 / HST-05): per-tenant quotas,
//! cancellation, write-path confinement and safe server-side
//! rendering for untrusted repository content.
//!
//! Everything in this module is composition for the hosted profile
//! only. The local compatible profile never calls it: local status
//! callbacks, git hooks, the editor launcher and evidence `--run`
//! keep their observed behaviour there, while every hosted surface
//! fails closed through the seams wired in `hosted.rs` and
//! `interfaces::local_api`.
//!
//! Tenant identity for quotas always comes from the verified
//! principal account, never from a client-supplied value.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Per-tenant hosted limits. Defaults are generous production
/// bounds; tests override them through the `with_*` builders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedLimits {
    /// Maximum admitted requests per tenant per window.
    pub max_requests_per_window: u64,
    /// Rate window length.
    pub window: Duration,
    /// Maximum simultaneously in-flight requests per tenant.
    pub max_concurrent: usize,
    /// Maximum request payload bytes, counted on the actual body
    /// bytes (declared Content-Length or chunked frames alike).
    pub max_payload_bytes: u64,
    /// Maximum files one indexing operation may scan.
    pub max_index_files_per_op: usize,
    /// Maximum bytes one indexing operation may scan.
    pub max_index_bytes_per_op: u64,
    /// Maximum cumulative indexed bytes charged to one tenant.
    pub max_index_accumulated_bytes: u64,
}

impl Default for HostedLimits {
    fn default() -> Self {
        Self {
            max_requests_per_window: 10_000,
            window: Duration::from_secs(60),
            max_concurrent: 64,
            max_payload_bytes: 8 * 1024 * 1024,
            max_index_files_per_op: 100_000,
            max_index_bytes_per_op: 64 * 1024 * 1024,
            max_index_accumulated_bytes: 1024 * 1024 * 1024,
        }
    }
}

impl HostedLimits {
    /// Small bounds for tests that exercise exhaustion quickly.
    #[must_use]
    pub fn for_tests() -> Self {
        Self {
            max_requests_per_window: 3,
            window: Duration::from_secs(60),
            max_concurrent: 1,
            max_payload_bytes: 64,
            max_index_files_per_op: 2,
            max_index_bytes_per_op: 128,
            max_index_accumulated_bytes: 256,
        }
    }

    /// Overrides the per-window request bound.
    #[must_use]
    pub fn with_max_requests(mut self, value: u64) -> Self {
        self.max_requests_per_window = value;
        self
    }

    /// Overrides the concurrency bound.
    #[must_use]
    pub fn with_max_concurrent(mut self, value: usize) -> Self {
        self.max_concurrent = value;
        self
    }

    /// Overrides the payload bound in bytes.
    #[must_use]
    pub fn with_max_payload_bytes(mut self, value: u64) -> Self {
        self.max_payload_bytes = value;
        self
    }

    /// Overrides the per-operation indexing bounds.
    #[must_use]
    pub fn with_index_per_op(mut self, files: usize, bytes: u64) -> Self {
        self.max_index_files_per_op = files;
        self.max_index_bytes_per_op = bytes;
        self
    }

    /// Overrides the accumulated indexing bound in bytes.
    #[must_use]
    pub fn with_index_accumulated_bytes(mut self, value: u64) -> Self {
        self.max_index_accumulated_bytes = value;
        self
    }

    /// Observable JSON form of the limits (safe to expose and log).
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "maxRequestsPerWindow": self.max_requests_per_window,
            "windowSeconds": self.window.as_secs(),
            "maxConcurrent": self.max_concurrent,
            "maxPayloadBytes": self.max_payload_bytes,
            "maxIndexFilesPerOp": self.max_index_files_per_op,
            "maxIndexBytesPerOp": self.max_index_bytes_per_op,
            "maxIndexAccumulatedBytes": self.max_index_accumulated_bytes,
        })
    }
}

/// Hard bound on tenants tracked by one [`TenantQuota`] (HDB-307).
/// At the bound, expired idle tenants are purged first (hot path);
/// if none expired, the least recently seen idle tenant is evicted
/// (its accumulated indexing charge resets, as on a restart) and,
/// when every tracked tenant is busy, new tenants are rejected
/// with [`QuotaError::TenantCapacityExceeded`].
pub const TENANT_QUOTA_MAX_TENANTS: usize = 10_000;

/// Clean quota or cancellation rejection of one hosted request
/// or indexing charge. Carries no payload, tenant content or
/// credential material.
///
/// Scope is always one tenant (the verified account): every
/// bound counts only that tenant's usage, never other tenants'
/// or a process-wide total — except
/// [`QuotaError::TenantCapacityExceeded`], which bounds how many
/// tenants one [`TenantQuota`] tracks at all. Units are those
/// of [`HostedLimits`]: a request count per fixed window
/// (`window` seconds), a count of simultaneously in-flight
/// requests, payload bytes counted on the actual body, files
/// per indexing operation, bytes scanned per indexing
/// operation, and cumulative indexed bytes per tenant.
///
/// Recovery differs per variant and never involves partial
/// admission: a rejection charges nothing (no window slot, no
/// concurrency slot, no indexing bytes), so retrying the same
/// request is safe once its own condition clears. The HTTP
/// status and audit token for each variant are
/// [`QuotaError::http_status`] and [`QuotaError::audit_outcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaError {
    /// The tenant exhausted its per-window request budget
    /// (count of requests within one `window`). Recovery: wait
    /// for the fixed window to expire, then retry; the rejected
    /// request consumed no budget.
    RateLimited,
    /// The tenant already has the maximum in-flight requests
    /// (count of admitted, not yet released permits). Recovery:
    /// retry once an in-flight request of the same tenant
    /// finishes or is cancelled and releases its slot.
    ConcurrencyLimit,
    /// The payload exceeds the size bound (counted in bytes on
    /// the actual body). Recovery: send a smaller payload; the
    /// same payload can never succeed unchanged.
    PayloadTooLarge,
    /// One indexing operation exceeded its per-operation bound
    /// (files count and/or scanned bytes) or the tenant's
    /// cumulative indexed-byte budget. Recovery: for the
    /// per-operation bound, index fewer files or bytes at once;
    /// for the cumulative bound, the charge resets only when
    /// the tenant's idle state is purged or evicted (see
    /// [`TenantQuota::purge_expired_tenants`]) or the process
    /// restarts — smaller operations do not help until then.
    IndexBudgetExceeded,
    /// The operation was cancelled by its owner (scope: that
    /// one operation, not the tenant). Recovery: none for the
    /// cancelled operation itself; start a new operation if
    /// still wanted.
    Cancelled,
    /// The tracked-tenant bound ([`TENANT_QUOTA_MAX_TENANTS`],
    /// a count of tenants) is reached with no idle tenant to
    /// purge or evict (HDB-307). Recovery: retry later, once a
    /// tracked tenant goes idle and is purged or evicted; busy
    /// tenants are never displaced.
    TenantCapacityExceeded,
}

impl QuotaError {
    /// Fixed audit outcome token for this rejection.
    #[must_use]
    pub const fn audit_outcome(self) -> &'static str {
        match self {
            Self::RateLimited
            | Self::ConcurrencyLimit
            | Self::IndexBudgetExceeded
            | Self::TenantCapacityExceeded => "quota_denied",
            Self::PayloadTooLarge => "payload_too_large",
            Self::Cancelled => "cancelled",
        }
    }

    /// HTTP status a hosted guard maps this rejection to.
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            Self::PayloadTooLarge => 413,
            Self::RateLimited
            | Self::ConcurrencyLimit
            | Self::IndexBudgetExceeded
            | Self::TenantCapacityExceeded => 429,
            Self::Cancelled => 499,
        }
    }
}

impl std::fmt::Display for QuotaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::RateLimited => "tenant request quota exceeded",
            Self::ConcurrencyLimit => "tenant concurrency quota exceeded",
            Self::PayloadTooLarge => "request payload too large",
            Self::IndexBudgetExceeded => "tenant indexing quota exceeded",
            Self::Cancelled => "operation cancelled",
            Self::TenantCapacityExceeded => "tenant tracking capacity exceeded",
        })
    }
}

impl std::error::Error for QuotaError {}

#[derive(Default)]
struct TenantState {
    window_start: Option<Instant>,
    requests_in_window: u64,
    concurrent: usize,
    indexed_bytes_accumulated: u64,
    /// Last hot-path activity (HDB-307 purge/eviction recency).
    last_seen: Option<Instant>,
}

impl TenantState {
    fn window_expired(&self, limits: &HostedLimits, now: Instant) -> bool {
        self.window_start
            .is_none_or(|start| now.duration_since(start) >= limits.window)
    }

    /// Idle and expired: purgeable without dropping in-flight work.
    fn purgeable(&self, limits: &HostedLimits, now: Instant) -> bool {
        self.concurrent == 0 && self.window_expired(limits, now)
    }
}

/// Per-tenant quota accounting shared by one hosted gate.
pub struct TenantQuota {
    limits: HostedLimits,
    tenants: Mutex<HashMap<String, TenantState>>,
}

impl std::fmt::Debug for TenantQuota {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TenantQuota")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl TenantQuota {
    /// Builds quota accounting over the given limits.
    #[must_use]
    pub fn new(limits: HostedLimits) -> Self {
        Self {
            limits,
            tenants: Mutex::new(HashMap::new()),
        }
    }

    /// Limits currently enforced.
    #[must_use]
    pub fn limits(&self) -> &HostedLimits {
        &self.limits
    }

    /// Admits one request for `tenant` (the verified account).
    ///
    /// Checks payload size, the fixed-window request budget and the
    /// in-flight bound atomically; a rejection charges nothing. The
    /// returned permit releases its concurrency slot on drop, which
    /// includes cancellation of the owning future.
    pub fn try_acquire(
        self: &Arc<Self>,
        tenant: &str,
        payload_len: Option<u64>,
    ) -> Result<RequestPermit, QuotaError> {
        if let Some(len) = payload_len {
            if len > self.limits.max_payload_bytes {
                return Err(QuotaError::PayloadTooLarge);
            }
        }
        let mut tenants = self.tenants.lock().expect("quota lock");
        let now = Instant::now();
        self.make_room_for(&mut tenants, tenant, now)?;
        let state = tenants.entry(tenant.to_string()).or_default();
        state.last_seen = Some(now);
        let window_expired = state.window_expired(&self.limits, now);
        if window_expired {
            state.window_start = Some(now);
            state.requests_in_window = 0;
        }
        if state.requests_in_window >= self.limits.max_requests_per_window {
            return Err(QuotaError::RateLimited);
        }
        if state.concurrent >= self.limits.max_concurrent {
            return Err(QuotaError::ConcurrencyLimit);
        }
        state.requests_in_window += 1;
        state.concurrent += 1;
        Ok(RequestPermit {
            quota: Arc::clone(self),
            tenant: tenant.to_string(),
        })
    }

    /// Charges one indexing operation (files + bytes scanned) to
    /// `tenant`. Per-operation and accumulated bounds are checked
    /// before charging, so a rejection has no partial effect.
    pub fn charge_indexing(
        &self,
        tenant: &str,
        files: usize,
        bytes: u64,
    ) -> Result<(), QuotaError> {
        if files > self.limits.max_index_files_per_op || bytes > self.limits.max_index_bytes_per_op
        {
            return Err(QuotaError::IndexBudgetExceeded);
        }
        let mut tenants = self.tenants.lock().expect("quota lock");
        self.make_room_for(&mut tenants, tenant, Instant::now())?;
        let state = tenants.entry(tenant.to_string()).or_default();
        state.last_seen = Some(Instant::now());
        let accumulated = state
            .indexed_bytes_accumulated
            .checked_add(bytes)
            .ok_or(QuotaError::IndexBudgetExceeded)?;
        if accumulated > self.limits.max_index_accumulated_bytes {
            return Err(QuotaError::IndexBudgetExceeded);
        }
        state.indexed_bytes_accumulated = accumulated;
        Ok(())
    }

    /// Tenants currently tracked (HDB-307 diagnostics/tests).
    /// Never exceeds [`TENANT_QUOTA_MAX_TENANTS`] plus tenants
    /// already being admitted when the bound was hit.
    #[must_use]
    pub fn tracked_tenants(&self) -> usize {
        self.tenants.lock().expect("quota lock").len()
    }

    /// Hot-path room for a possibly-new tenant (HDB-307 AC6):
    /// at the hard bound, purge expired idle tenants; failing
    /// that, evict the least recently seen idle tenant; failing
    /// that, reject the new tenant. Existing tenants never pay.
    fn make_room_for(
        &self,
        tenants: &mut HashMap<String, TenantState>,
        tenant: &str,
        now: Instant,
    ) -> Result<(), QuotaError> {
        if tenants.contains_key(tenant) || tenants.len() < TENANT_QUOTA_MAX_TENANTS {
            return Ok(());
        }
        self.purge_expired(tenants, now);
        if tenants.len() < TENANT_QUOTA_MAX_TENANTS {
            return Ok(());
        }
        let oldest_idle = tenants
            .iter()
            .filter(|(_, state)| state.concurrent == 0)
            .min_by_key(|(_, state)| state.last_seen)
            .map(|(key, _)| key.clone());
        match oldest_idle {
            Some(key) => {
                tenants.remove(&key);
                Ok(())
            }
            None => Err(QuotaError::TenantCapacityExceeded),
        }
    }

    /// Drops every idle tenant whose rate window has expired
    /// (HDB-307 AC6). Busy tenants are never purged. Returns the
    /// number removed.
    fn purge_expired(&self, tenants: &mut HashMap<String, TenantState>, now: Instant) -> usize {
        let before = tenants.len();
        tenants.retain(|_, state| !state.purgeable(&self.limits, now));
        before - tenants.len()
    }

    /// Purges expired idle tenants now (HDB-307 AC6); also runs
    /// opportunistically on the hot path at the tracked bound.
    /// Returns the number removed.
    pub fn purge_expired_tenants(&self) -> usize {
        let mut tenants = self.tenants.lock().expect("quota lock");
        self.purge_expired(&mut tenants, Instant::now())
    }

    /// Currently in-flight admitted requests of one tenant.
    #[must_use]
    pub fn concurrent(&self, tenant: &str) -> usize {
        self.tenants
            .lock()
            .expect("quota lock")
            .get(tenant)
            .map_or(0, |state| state.concurrent)
    }

    /// Cumulative indexed bytes charged to one tenant.
    #[must_use]
    pub fn indexed_bytes_accumulated(&self, tenant: &str) -> u64 {
        self.tenants
            .lock()
            .expect("quota lock")
            .get(tenant)
            .map_or(0, |state| state.indexed_bytes_accumulated)
    }
}

/// RAII concurrency slot of one admitted hosted request. Dropping
/// it (normal completion or cancellation) frees the slot.
pub struct RequestPermit {
    quota: Arc<TenantQuota>,
    tenant: String,
}

impl std::fmt::Debug for RequestPermit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RequestPermit")
            .field("tenant", &self.tenant)
            .finish_non_exhaustive()
    }
}

impl Drop for RequestPermit {
    fn drop(&mut self) {
        if let Ok(mut tenants) = self.quota.tenants.lock() {
            if let Some(state) = tenants.get_mut(&self.tenant) {
                state.concurrent = state.concurrent.saturating_sub(1);
            }
        }
    }
}

/// Cooperative cancellation flag for long hosted queries. Holders
/// check it between work units; cancellation releases every permit
/// through ordinary drop and never fabricates a success result.
#[derive(Debug, Clone, Default)]
pub struct CancellationFlag(Arc<AtomicBool>);

impl CancellationFlag {
    /// Creates an unset flag.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the operation cancelled.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether cancellation was requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Fails with [`QuotaError::Cancelled`] once cancelled.
    pub fn check(&self) -> Result<(), QuotaError> {
        if self.is_cancelled() {
            Err(QuotaError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Canonical form of `root`, when it exists.
#[must_use]
pub fn canonical_root(root: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(root).ok()
}

/// Confines an existing path to `root`: the canonical candidate
/// (symlinks resolved) must stay inside the canonical root.
/// Returns the canonical path to use for the actual access.
#[must_use]
pub fn confine_existing(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let canonical_root = canonical_root(root)?;
    let canonical = std::fs::canonicalize(candidate).ok()?;
    if canonical == canonical_root || canonical.starts_with(&canonical_root) {
        Some(canonical)
    } else {
        None
    }
}

/// Confines a write destination to `root` before any byte is
/// written. The nearest existing ancestor is canonicalized (so a
/// planted directory symlink pointing outside fails), the remaining
/// suffix must be plain normal components, and a final component
/// that already exists as a symlink is refused outright. Returns
/// the resolved destination inside the root.
#[must_use]
pub fn confine_write(root: &Path, destination: &Path) -> Option<PathBuf> {
    let canonical_root = canonical_root(root)?;
    let absolute = if destination.is_absolute() {
        destination.to_path_buf()
    } else {
        root.join(destination)
    };
    // A planted symlink at the final component is never followed
    // or replaced silently in the hosted profile.
    if let Ok(metadata) = std::fs::symlink_metadata(&absolute) {
        if metadata.file_type().is_symlink() {
            return None;
        }
    }
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut current = absolute;
    let canonical_ancestor = loop {
        if let Ok(canonical) = std::fs::canonicalize(&current) {
            break canonical;
        }
        let name = current.file_name()?;
        if name.to_string_lossy().contains('\\') {
            return None;
        }
        suffix.push(name.to_os_string());
        current = current.parent()?.to_path_buf();
    };
    let mut resolved = canonical_ancestor;
    for part in suffix.iter().rev() {
        resolved.push(part);
    }
    // No traversal component may hide in the rebuilt suffix.
    for component in resolved.components() {
        match component {
            Component::Normal(_) | Component::RootDir | Component::Prefix(_) => {}
            Component::CurDir | Component::ParentDir => return None,
        }
    }
    if resolved.starts_with(&canonical_root) {
        Some(resolved)
    } else {
        None
    }
}

/// Whether `dir` exists and canonicalizes inside `root`. Used to
/// refuse a store directory (docs, evidence, tasks) that a hostile
/// checkout replaced with a symlink to the outside.
#[must_use]
pub fn dir_within_root(root: &Path, dir: &Path) -> bool {
    confine_existing(root, dir).is_some()
}

/// Whether `dir` may be used as a hosted store directory: an
/// existing directory (including a planted symlink, broken or not)
/// must canonicalize inside `root`, while a not-yet-created
/// directory passes only when its nearest existing ancestor
/// canonicalizes inside `root` (the [`confine_write`] test), so a
/// first write that creates the directory stays inside the scope
/// and a symlinked parent outside refuses before anything is made.
#[must_use]
pub fn dir_confined_or_creatable(root: &Path, dir: &Path) -> bool {
    if std::fs::symlink_metadata(dir).is_ok() {
        dir_within_root(root, dir)
    } else {
        confine_write(root, dir).is_some()
    }
}

/// One canonical read criterion for a hosted record file,
/// shared by the compat-API visible loaders and the hosted
/// corpus loader (fourth HDB-33 fix wave): the final component
/// must not be a symlink, the canonical file and its canonical
/// containing directory must stay inside the canonical project
/// root, and the canonical file must live under one of the
/// canonical allowed store directories (each itself inside the
/// root). A record reached through a symlinked subdirectory of
/// an allowed directory fails the containing/canonical tests
/// even when its final component is a regular file. Callers
/// apply it only in the hosted profile; local loads stay
/// untouched. A hardlink planted inside the root still passes
/// this canonical test (declared residual: planting one needs
/// write access to the server filesystem and git does not
/// transport hardlinks).
#[must_use]
pub fn file_confined_to_root(root: &Path, file_path: &Path, allowed_dirs: &[PathBuf]) -> bool {
    if std::fs::symlink_metadata(file_path).is_ok_and(|metadata| metadata.file_type().is_symlink())
    {
        return false;
    }
    let Some(canonical_root) = canonical_root(root) else {
        return false;
    };
    let Ok(canonical) = std::fs::canonicalize(file_path) else {
        return false;
    };
    if !canonical.starts_with(&canonical_root) {
        return false;
    }
    match canonical.parent() {
        Some(parent) if parent.starts_with(&canonical_root) => {}
        _ => return false,
    }
    allowed_dirs.iter().any(|dir| {
        std::fs::canonicalize(dir).is_ok_and(|canonical_dir| {
            canonical_dir.starts_with(&canonical_root) && canonical.starts_with(&canonical_dir)
        })
    })
}

/// Returns `Some(url)` only for inert link targets: http, https and
/// mailto URLs plus scheme-less relative references. Executable
/// schemes (`javascript:`, `data:`, `vbscript:`, `file:`),
/// protocol-relative URLs, backslash tricks and whitespace/control
/// smuggling are refused.
#[must_use]
pub fn safe_url(raw_url: &str) -> Option<String> {
    let url = raw_url.trim();
    if url.is_empty()
        || url.chars().any(|ch| {
            ch <= ' ' || ch == '\\' || ch == '"' || ch == '<' || ch == '>' || ch == '\u{7f}'
        })
    {
        return None;
    }
    if url.starts_with("//") {
        return None;
    }
    let scheme_end = url.find(':');
    let first_delimiter = url.find(['/', '?', '#']).unwrap_or(usize::MAX);
    if let Some(end) = scheme_end {
        if end < first_delimiter {
            let scheme = url[..end].to_ascii_lowercase();
            if !matches!(scheme.as_str(), "http" | "https" | "mailto") {
                return None;
            }
        }
    }
    Some(url.to_string())
}

fn escape_html(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
}

fn render_inline(text: &str, out: &mut String) {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < text.len() {
        let rest = &text[index..];
        if rest.starts_with('`') {
            if let Some(close) = rest[1..].find('`') {
                out.push_str("<code>");
                escape_html(&rest[1..1 + close], out);
                out.push_str("</code>");
                index += 1 + close + 1;
                continue;
            }
        }
        let image = rest.starts_with("![");
        if image || rest.starts_with('[') {
            let label_start = if image { index + 2 } else { index + 1 };
            if let Some(label_end_rel) = text[label_start..].find("](") {
                let label_end = label_start + label_end_rel;
                let url_start = label_end + 2;
                if let Some(url_end_rel) = text[url_start..].find(')') {
                    let url_end = url_start + url_end_rel;
                    let label = &text[label_start..label_end];
                    let url = &text[url_start..url_end];
                    match (image, safe_url(url)) {
                        (true, Some(safe)) => {
                            out.push_str("<img src=\"");
                            escape_html(&safe, out);
                            out.push_str("\" alt=\"");
                            escape_html(label, out);
                            out.push_str("\">");
                        }
                        (true, None) => escape_html(label, out),
                        (false, Some(safe)) => {
                            out.push_str("<a href=\"");
                            escape_html(&safe, out);
                            out.push_str("\" rel=\"noopener noreferrer nofollow\">");
                            escape_html(label, out);
                            out.push_str("</a>");
                        }
                        (false, None) => escape_html(label, out),
                    }
                    index = url_end + 1;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap_or('\0');
        let mut buffer = [0u8; 4];
        escape_html(ch.encode_utf8(&mut buffer), out);
        index += ch.len_utf8();
        let _ = bytes;
    }
}

/// Renders untrusted Markdown to server-side HTML that cannot
/// execute active content: raw HTML is escaped, scripts, event
/// handlers and `javascript:`/`data:` links never survive, and
/// only inert link targets become anchors. Task text rendered
/// here stays data; it grants nothing.
#[must_use]
pub fn render_safe_markdown_html(markdown: &str) -> String {
    let mut out = String::new();
    let mut in_code_fence = false;
    let mut paragraph: Vec<&str> = Vec::new();
    let flush_paragraph = |paragraph: &mut Vec<&str>, out: &mut String| {
        if !paragraph.is_empty() {
            out.push_str("<p>");
            for (position, line) in paragraph.iter().enumerate() {
                if position > 0 {
                    out.push('\n');
                }
                render_inline(line, out);
            }
            out.push_str("</p>\n");
            paragraph.clear();
        }
    };
    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_code_fence {
                out.push_str("</code></pre>\n");
                in_code_fence = false;
            } else {
                flush_paragraph(&mut paragraph, &mut out);
                out.push_str("<pre><code>");
                in_code_fence = true;
            }
            continue;
        }
        if in_code_fence {
            escape_html(line, &mut out);
            out.push('\n');
            continue;
        }
        if line.trim().is_empty() {
            flush_paragraph(&mut paragraph, &mut out);
            continue;
        }
        let heading = line
            .trim_start()
            .strip_prefix('#')
            .map(|rest| (line.trim_start().len() - rest.len(), rest));
        if let Some((level, rest)) = heading.filter(|(_, rest)| rest.starts_with(' ')) {
            flush_paragraph(&mut paragraph, &mut out);
            let level = level.min(6).max(1);
            out.push_str(&format!("<h{level}>"));
            render_inline(rest.trim_start(), &mut out);
            out.push_str(&format!("</h{level}>\n"));
            continue;
        }
        paragraph.push(line);
    }
    flush_paragraph(&mut paragraph, &mut out);
    if in_code_fence {
        out.push_str("</code></pre>\n");
    }
    out
}

/// Strips terminal escape and C0/C1 control characters (except
/// newline and tab) so hostile record text rendered to a terminal
/// stays inert data.
#[must_use]
pub fn strip_terminal_controls(text: &str) -> String {
    text.chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || (!ch.is_control() && *ch != '\u{9b}'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hdb33-isolation-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("temp root");
        root
    }

    #[test]
    fn quota_isolates_tenants_and_releases_on_drop() {
        let quota = Arc::new(TenantQuota::new(
            HostedLimits::for_tests().with_max_concurrent(1),
        ));
        let permit = quota.try_acquire("acme", None).expect("first permit");
        assert_eq!(
            quota.try_acquire("acme", None).err(),
            Some(QuotaError::ConcurrencyLimit)
        );
        // Another tenant is unaffected by the exhausted one.
        let other = quota.try_acquire("other", None).expect("other tenant");
        drop(other);
        drop(permit);
        assert_eq!(quota.concurrent("acme"), 0);
        quota.try_acquire("acme", None).expect("slot freed");
    }

    #[test]
    fn quota_rate_and_payload_reject_without_charging() {
        let quota = Arc::new(TenantQuota::new(HostedLimits::for_tests()));
        assert_eq!(
            quota.try_acquire("acme", Some(65)).err(),
            Some(QuotaError::PayloadTooLarge)
        );
        for _ in 0..3 {
            drop(quota.try_acquire("acme", None).expect("within budget"));
        }
        assert_eq!(
            quota.try_acquire("acme", None).err(),
            Some(QuotaError::RateLimited)
        );
        assert_eq!(quota.concurrent("acme"), 0);
    }

    #[test]
    fn indexing_budget_is_atomic_per_operation_and_accumulated() {
        let quota = TenantQuota::new(HostedLimits::for_tests());
        quota.charge_indexing("acme", 2, 128).expect("first charge");
        assert_eq!(
            quota.charge_indexing("acme", 3, 1),
            Err(QuotaError::IndexBudgetExceeded)
        );
        assert_eq!(
            quota.charge_indexing("acme", 1, 129),
            Err(QuotaError::IndexBudgetExceeded)
        );
        assert_eq!(
            quota.charge_indexing("acme", 1, 129),
            Err(QuotaError::IndexBudgetExceeded),
            "accumulated 128 + 129 exceeds 256"
        );
        assert_eq!(quota.indexed_bytes_accumulated("acme"), 128);
        quota
            .charge_indexing("other", 2, 128)
            .expect("other tenant");
    }

    #[test]
    fn cancellation_flag_rejects_and_permits_release() {
        let quota = Arc::new(TenantQuota::new(
            HostedLimits::for_tests().with_max_concurrent(1),
        ));
        let flag = CancellationFlag::new();
        let permit = quota.try_acquire("acme", None).expect("permit");
        flag.cancel();
        assert_eq!(flag.check(), Err(QuotaError::Cancelled));
        drop(permit);
        assert_eq!(quota.concurrent("acme"), 0);
    }

    #[test]
    fn confine_write_refuses_symlink_escape_and_accepts_inside() {
        let root = temp_root("confine");
        let outside = temp_root("outside");
        std::fs::write(outside.join("secret.md"), "secret").expect("outside file");
        std::fs::create_dir_all(root.join("docs")).expect("docs");
        std::os::unix::fs::symlink(outside.join("secret.md"), root.join("docs/link.md"))
            .expect("file symlink");
        std::os::unix::fs::symlink(&outside, root.join("escape")).expect("dir symlink");
        assert_eq!(confine_write(&root, &root.join("docs/link.md")), None);
        assert_eq!(confine_write(&root, &root.join("escape/new.md")), None);
        assert_eq!(confine_write(&root, &outside.join("secret.md")), None);
        assert_eq!(
            confine_write(&root, &root.join("docs/new/../evil.md")),
            None
        );
        assert!(confine_write(&root, &root.join("docs/ok.md")).is_some());
        assert!(confine_write(&root, &root.join("docs/sub/deep.md")).is_some());
        assert_eq!(confine_existing(&root, &root.join("docs/link.md")), None);
        assert!(dir_within_root(&root, &root.join("docs")));
        assert!(!dir_within_root(&root, &root.join("escape")));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn dir_confined_or_creatable_accepts_missing_inside_rejects_escape() {
        let root = temp_root("dir-confined");
        let outside = temp_root("dir-confined-outside");
        std::fs::create_dir_all(root.join("backlog")).expect("backlog");
        std::os::unix::fs::symlink(&outside, root.join("backlog/tasks")).expect("tasks link");
        // Existing directory inside passes; escaping symlink dir fails.
        assert!(dir_confined_or_creatable(&root, &root.join("backlog")));
        assert!(!dir_confined_or_creatable(
            &root,
            &root.join("backlog/tasks")
        ));
        // Missing directory under a confined parent may be created.
        assert!(dir_confined_or_creatable(
            &root,
            &root.join("backlog/.locks")
        ));
        assert!(dir_confined_or_creatable(
            &root,
            &root.join("backlog/.locks/create")
        ));
        // Missing directory under an escaping parent may not.
        assert!(!dir_confined_or_creatable(
            &root,
            &root.join("backlog/tasks/task-1")
        ));
        // Broken symlink: lstat sees it, canonicalization fails closed.
        std::os::unix::fs::symlink(root.join("nowhere"), root.join("backlog/broken"))
            .expect("broken link");
        assert!(!dir_confined_or_creatable(
            &root,
            &root.join("backlog/broken")
        ));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn file_confined_to_root_rejects_symlink_file_and_subdir_escape() {
        let root = temp_root("file-confined");
        let outside = temp_root("file-confined-outside");
        let docs = root.join("backlog/docs");
        std::fs::create_dir_all(docs.join("real")).expect("real subdir");
        std::fs::write(docs.join("ok.md"), "ok").expect("ok doc");
        std::fs::write(docs.join("real/ok2.md"), "ok").expect("ok2 doc");
        std::fs::write(outside.join("doc.md"), "secret").expect("outside doc");
        std::os::unix::fs::symlink(docs.join("ok.md"), docs.join("alias-inside.md"))
            .expect("inside alias");
        std::os::unix::fs::symlink(outside.join("doc.md"), docs.join("link.md"))
            .expect("file link");
        std::os::unix::fs::symlink(&outside, docs.join("link")).expect("subdir link");
        let allowed = vec![docs.clone()];
        assert!(file_confined_to_root(&root, &docs.join("ok.md"), &allowed));
        assert!(file_confined_to_root(
            &root,
            &docs.join("real/ok2.md"),
            &allowed
        ));
        // Final symlink is refused even when it points back inside.
        assert!(!file_confined_to_root(
            &root,
            &docs.join("alias-inside.md"),
            &allowed
        ));
        assert!(!file_confined_to_root(
            &root,
            &docs.join("link.md"),
            &allowed
        ));
        // Regular file reached through a symlinked subdirectory.
        assert!(!file_confined_to_root(
            &root,
            &docs.join("link/doc.md"),
            &allowed
        ));
        assert!(!file_confined_to_root(
            &root,
            &outside.join("doc.md"),
            &allowed
        ));
        assert!(!file_confined_to_root(
            &root,
            &docs.join("missing.md"),
            &allowed
        ));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn safe_markdown_neutralizes_active_content() {
        let hostile = "# Title <script>alert(1)</script>\n\n\
            <img src=x onerror=alert(1)> and [click](javascript:alert(1)) \
            and [data](data:text/html;base64,PHNjcmlwdD4=) \
            and [ok](https://example.invalid/path) \
            and ![pic](data:image/svg+xml,<svg onload=alert(1)>) `code <b>`";
        let html = render_safe_markdown_html(hostile);
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(!html.contains("<img src=x"), "{html}");
        assert!(!html.contains("href=\"data:"), "{html}");
        assert!(!html.contains("src=\"data:"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(
            html.contains("href=\"https://example.invalid/path\""),
            "{html}"
        );
        assert!(html.contains("<code>code &lt;b&gt;</code>"), "{html}");
    }

    #[test]
    fn safe_url_rejects_executable_schemes() {
        assert_eq!(safe_url("javascript:alert(1)"), None);
        assert_eq!(safe_url("JaVaScRiPt:alert(1)"), None);
        assert_eq!(safe_url("data:text/html,x"), None);
        assert_eq!(safe_url("vbscript:x"), None);
        assert_eq!(safe_url("//evil.invalid/x"), None);
        assert_eq!(
            safe_url("https://example.invalid"),
            Some("https://example.invalid".to_string())
        );
        assert_eq!(safe_url("/tasks/TASK-1"), Some("/tasks/TASK-1".to_string()));
        assert_eq!(safe_url("docs/note.md"), Some("docs/note.md".to_string()));
    }

    #[test]
    fn terminal_controls_are_stripped() {
        let cleaned = strip_terminal_controls("a\u{1b}[31mred\u{07}\u{9b}b\nc\td");
        assert_eq!(cleaned, "a[31mredb\nc\td");
    }
}
