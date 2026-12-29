//! Scoped view preferences, local/confirmed/compensation history, reversible
//! schema migration, and privacy-preserving view export (HDB-252 / S26).
//!
//! Preferences are stored strictly per `(account, origin, project)` scope as
//! small atomic JSON files so changing theme, density, or location never reads
//! or serializes the whole project. Local drafts, confirmed revisions, and
//! post-confirmation compensations are tracked separately: undoing a confirmed
//! change always requires a new revision and optimistic concurrency check.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use hodei_boards_backlog::project::ProjectContext;

use super::{build_snapshot, Sections};

/// Legacy preference record format version (flat object).
pub const LEGACY_SCHEMA_VERSION: u32 = 1;
/// Current preference record format version (scoped envelope).
pub const CURRENT_SCHEMA_VERSION: u32 = 2;
/// Manifest version emitted by authorized browser exports.
pub const EXPORT_MANIFEST_VERSION: u32 = 1;

const DEFAULT_LOCATION: &str = "/tasks";

/// Isolation scope for persisted view preferences.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PreferenceScope {
    /// Account identifier.
    pub account: String,
    /// Normalized origin (lowercase, without trailing slash).
    pub origin: String,
    /// Project identifier or key.
    pub project: String,
}

impl PreferenceScope {
    /// Creates a validated, normalized scope tuple.
    pub fn new(account: &str, origin: &str, project: &str) -> Result<Self, String> {
        let account = account.trim();
        let origin = origin.trim().trim_end_matches('/').to_ascii_lowercase();
        let project = project.trim();
        if account.is_empty() {
            return Err("preference scope requires a non-empty account".to_string());
        }
        if origin.is_empty() {
            return Err("preference scope requires a non-empty origin".to_string());
        }
        if project.is_empty() {
            return Err("preference scope requires a non-empty project".to_string());
        }
        for (label, value) in [
            ("account", account),
            ("origin", origin.as_str()),
            ("project", project),
        ] {
            if value.contains('\0') || value.contains('\n') || value.contains('\r') {
                return Err(format!("preference scope {label} contains invalid characters"));
            }
        }
        Ok(Self {
            account: account.to_string(),
            origin,
            project: project.to_string(),
        })
    }

    /// Deterministic storage key unique to `(account, origin, project)`.
    /// Uses length-prefixed hashing so boundary shifts cannot collide.
    #[must_use]
    pub fn storage_key(&self) -> String {
        let mut h1 = DefaultHasher::new();
        let mut h2 = DefaultHasher::new();
        ("hdb-pref-v2", self.account.len(), &self.account).hash(&mut h1);
        (self.origin.len(), &self.origin, self.project.len(), &self.project).hash(&mut h1);
        (self.project.len(), &self.project, "salt-b").hash(&mut h2);
        (self.origin.len(), &self.origin, self.account.len(), &self.account).hash(&mut h2);
        format!("pref-{:016x}{:016x}", h1.finish(), h2.finish())
    }
}

/// Supported UI themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Light theme.
    Light,
    /// Dark theme.
    Dark,
    /// Follow system appearance.
    #[default]
    System,
}

impl Theme {
    fn from_str_lossy(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            "system" => Ok(Self::System),
            other => Err(format!("unsupported theme '{other}'")),
        }
    }
}

/// Supported task/list density modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    /// Standard spacing.
    #[default]
    Comfortable,
    /// Tighter row spacing.
    Compact,
}

impl Density {
    fn from_str_lossy(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "comfortable" => Ok(Self::Comfortable),
            "compact" => Ok(Self::Compact),
            other => Err(format!("unsupported density '{other}'")),
        }
    }
}

/// Minimal user view preferences persisted per scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewPreferences {
    /// Selected UI theme.
    pub theme: Theme,
    /// Selected list/board density.
    pub density: Density,
    /// Sanitized relative route location.
    pub location: String,
}

impl Default for ViewPreferences {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            density: Density::default(),
            location: DEFAULT_LOCATION.to_string(),
        }
    }
}

impl ViewPreferences {
    /// Returns a copy with a sanitized relative route location.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        Self {
            theme: self.theme,
            density: self.density,
            location: sanitize_location(&self.location),
        }
    }
}

/// Strips external origins, fragments, and query parameters from a saved route
/// so session tokens or OAuth codes in URLs never persist or export.
#[must_use]
pub fn sanitize_location(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_LOCATION.to_string();
    }
    if trimmed.contains("://") || trimmed.starts_with("//") {
        return DEFAULT_LOCATION.to_string();
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed).trim();
    if without_query.is_empty() || without_query.contains('\\') || without_query.contains('\0') {
        return DEFAULT_LOCATION.to_string();
    }
    let normalized = if without_query.starts_with('/') {
        without_query.to_string()
    } else {
        format!("/{without_query}")
    };
    if normalized.contains("..") {
        return DEFAULT_LOCATION.to_string();
    }
    normalized
}

/// Versioned preference envelope written to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferenceRecord {
    /// Schema format version of this envelope.
    pub schema_version: u32,
    /// Scope that owns these preferences.
    pub scope: PreferenceScope,
    /// Monotonic revision counter for optimistic concurrency.
    pub revision: u64,
    /// Persisted preference values.
    pub preferences: ViewPreferences,
}

impl PreferenceRecord {
    /// Builds a default unpersisted record (revision 0) for `scope`.
    #[must_use]
    pub fn default_for(scope: PreferenceScope) -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            scope,
            revision: 0,
            preferences: ViewPreferences::default(),
        }
    }
}

/// File-backed store keeping one tiny JSON file per `(account, origin, project)`
/// scope. Writing a preference never reads or serializes project records.
#[derive(Debug, Clone)]
pub struct PreferenceStore {
    root: PathBuf,
}

impl PreferenceStore {
    /// Opens a preference store rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Path to the JSON file storing `scope`.
    #[must_use]
    pub fn path_for(&self, scope: &PreferenceScope) -> PathBuf {
        self.root.join(format!("{}.json", scope.storage_key()))
    }

    /// Loads preferences for `scope`. Returns defaults (revision 0) when absent,
    /// transparently migrates legacy v1 records in memory, and fails closed if
    /// the stored file belongs to a different scope.
    pub fn load(&self, scope: &PreferenceScope) -> Result<PreferenceRecord, String> {
        let path = self.path_for(scope);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(PreferenceRecord::default_for(scope.clone()));
            }
            Err(error) => return Err(error.to_string()),
        };
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid preference file {}: {error}", path.display()))?;
        let record = parse_any_record(&value)?;
        if &record.scope != scope {
            return Err(format!(
                "preference scope mismatch in {}: expected {:?}/{:?}/{:?}",
                path.display(),
                scope.account,
                scope.origin,
                scope.project
            ));
        }
        Ok(record)
    }

    /// Saves `preferences` atomically for `scope`, enforcing optimistic
    /// concurrency against `expected_revision` and incrementing the revision.
    pub fn save(
        &self,
        scope: &PreferenceScope,
        preferences: &ViewPreferences,
        expected_revision: u64,
    ) -> Result<PreferenceRecord, String> {
        let current = self.load(scope)?;
        if current.revision != expected_revision {
            return Err(format!(
                "stale preference revision: expected {expected_revision}, current is {}",
                current.revision
            ));
        }
        let next = PreferenceRecord {
            schema_version: CURRENT_SCHEMA_VERSION,
            scope: scope.clone(),
            revision: current.revision + 1,
            preferences: preferences.sanitized(),
        };
        self.write_raw(&self.path_for(scope), &serde_json::to_value(&next).map_err(|e| e.to_string())?)?;
        Ok(next)
    }

    /// Migrates a persisted legacy v1 file for `scope` to v2, writing a `.v1.bak`
    /// backup so `rollback_to_v1` can restore the previous representation.
    pub fn migrate_to_v2(&self, scope: &PreferenceScope) -> Result<PreferenceRecord, String> {
        let path = self.path_for(scope);
        let text = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid preference file {}: {error}", path.display()))?;
        let record = migrate_record_v1_to_v2(&value)?;
        if &record.scope != scope {
            return Err("preference scope mismatch during migration".to_string());
        }
        let backup = self.backup_path_for(scope);
        self.write_raw(&backup, &value)?;
        self.write_raw(&path, &serde_json::to_value(&record).map_err(|e| e.to_string())?)?;
        Ok(record)
    }

    /// Reverts a persisted v2 file for `scope` back to the legacy v1 schema.
    pub fn rollback_to_v1(&self, scope: &PreferenceScope) -> Result<Value, String> {
        let record = self.load(scope)?;
        let legacy = downgrade_record_v2_to_v1(&record);
        self.write_raw(&self.path_for(scope), &legacy)?;
        Ok(legacy)
    }

    fn backup_path_for(&self, scope: &PreferenceScope) -> PathBuf {
        self.root.join(format!("{}.v1.bak", scope.storage_key()))
    }

    fn write_raw(&self, path: &Path, value: &Value) -> Result<(), String> {
        std::fs::create_dir_all(&self.root).map_err(|error| error.to_string())?;
        let unique = format!(
            "{:x}{:x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            std::process::id()
        );
        let temporary = PathBuf::from(format!("{}.{unique}.tmp", path.display()));
        let bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
        let result = (|| -> Result<(), String> {
            std::fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
            std::fs::rename(&temporary, path).map_err(|error| error.to_string())
        })();
        let _ = std::fs::remove_file(&temporary);
        result
    }
}

/// Parses either a v2 scoped envelope or a legacy v1 flat preference record.
pub fn parse_any_record(value: &Value) -> Result<PreferenceRecord, String> {
    if value.get("schemaVersion").and_then(Value::as_u64) == Some(u64::from(CURRENT_SCHEMA_VERSION))
    {
        let mut record: PreferenceRecord = serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid v2 preference record: {error}"))?;
        record.scope = PreferenceScope::new(
            &record.scope.account,
            &record.scope.origin,
            &record.scope.project,
        )?;
        record.preferences = record.preferences.sanitized();
        return Ok(record);
    }
    migrate_record_v1_to_v2(value)
}

/// Upgrades a legacy v1 flat record into a v2 scoped envelope, ignoring any
/// unknown or sensitive keys (such as tokens or secrets).
pub fn migrate_record_v1_to_v2(value: &Value) -> Result<PreferenceRecord, String> {
    let version = value
        .get("version")
        .or_else(|| value.get("schemaVersion"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if version != u64::from(LEGACY_SCHEMA_VERSION) && version != u64::from(CURRENT_SCHEMA_VERSION) {
        return Err(format!("unsupported preference schema version {version}"));
    }
    if version == u64::from(CURRENT_SCHEMA_VERSION) {
        let mut record: PreferenceRecord = serde_json::from_value(value.clone())
            .map_err(|error| format!("invalid v2 preference record: {error}"))?;
        record.scope = PreferenceScope::new(
            &record.scope.account,
            &record.scope.origin,
            &record.scope.project,
        )?;
        record.preferences = record.preferences.sanitized();
        return Ok(record);
    }
    let account = value
        .get("account")
        .and_then(Value::as_str)
        .ok_or_else(|| "legacy v1 preference record missing 'account'".to_string())?;
    let origin = value
        .get("origin")
        .and_then(Value::as_str)
        .ok_or_else(|| "legacy v1 preference record missing 'origin'".to_string())?;
    let project = value
        .get("project")
        .and_then(Value::as_str)
        .ok_or_else(|| "legacy v1 preference record missing 'project'".to_string())?;
    let scope = PreferenceScope::new(account, origin, project)?;
    let theme = match value.get("theme").and_then(Value::as_str) {
        Some(raw) => Theme::from_str_lossy(raw)?,
        None => Theme::default(),
    };
    let density = match value.get("density").and_then(Value::as_str) {
        Some(raw) => Density::from_str_lossy(raw)?,
        None => Density::default(),
    };
    let route = value
        .get("route")
        .or_else(|| value.get("location"))
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_LOCATION);
    let revision = value.get("revision").and_then(Value::as_u64).unwrap_or(1);
    Ok(PreferenceRecord {
        schema_version: CURRENT_SCHEMA_VERSION,
        scope,
        revision,
        preferences: ViewPreferences {
            theme,
            density,
            location: sanitize_location(route),
        },
    })
}

/// Downgrades a v2 scoped envelope back to the legacy v1 flat format.
#[must_use]
pub fn downgrade_record_v2_to_v1(record: &PreferenceRecord) -> Value {
    let clean = record.preferences.sanitized();
    json!({
        "version": LEGACY_SCHEMA_VERSION,
        "account": record.scope.account,
        "origin": record.scope.origin,
        "project": record.scope.project,
        "revision": record.revision,
        "theme": clean.theme,
        "density": clean.density,
        "route": clean.location,
    })
}

/// Distinguishes uncommitted local history, confirmed changes, and
/// post-confirmation compensations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// Uncommitted local draft edit.
    LocalDraft,
    /// Persisted confirmed change with a new revision.
    Confirmed,
    /// New revision that reverts an earlier confirmed change.
    Compensation,
}

/// One entry in a preference session's audit/undo history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreferenceHistoryEntry {
    /// Classification of the history entry.
    pub kind: ChangeKind,
    /// Assigned revision for confirmed or compensation entries.
    pub revision: Option<u64>,
    /// Confirmed revision this entry was based upon.
    pub base_revision: u64,
    /// Preferences before the change.
    pub previous: ViewPreferences,
    /// Preferences after the change.
    pub next: ViewPreferences,
    /// Required explanation for post-confirmation compensations.
    pub reason: Option<String>,
}

/// Stateful editing session that separates local undoable drafts from
/// confirmed revisions and post-confirmation compensations.
#[derive(Debug, Clone)]
pub struct PreferenceSession {
    scope: PreferenceScope,
    confirmed: ViewPreferences,
    confirmed_revision: u64,
    current: ViewPreferences,
    local_undo_stack: Vec<PreferenceHistoryEntry>,
    journal: Vec<PreferenceHistoryEntry>,
}

impl PreferenceSession {
    /// Opens a session initialized from the persisted state in `store`.
    pub fn open(store: &PreferenceStore, scope: PreferenceScope) -> Result<Self, String> {
        let record = store.load(&scope)?;
        Ok(Self {
            scope,
            confirmed: record.preferences.clone(),
            confirmed_revision: record.revision,
            current: record.preferences,
            local_undo_stack: Vec::new(),
            journal: Vec::new(),
        })
    }

    /// Returns the scope managed by this session.
    #[must_use]
    pub fn scope(&self) -> &PreferenceScope {
        &self.scope
    }

    /// Returns the latest confirmed revision number.
    #[must_use]
    pub fn confirmed_revision(&self) -> u64 {
        self.confirmed_revision
    }

    /// Returns the latest confirmed preferences.
    #[must_use]
    pub fn confirmed_preferences(&self) -> &ViewPreferences {
        &self.confirmed
    }

    /// Returns the current preferences, including uncommitted local edits.
    #[must_use]
    pub fn current_preferences(&self) -> &ViewPreferences {
        &self.current
    }

    /// Returns true when local draft edits have not yet been confirmed.
    #[must_use]
    pub fn has_unconfirmed_changes(&self) -> bool {
        !self.local_undo_stack.is_empty() || self.current != self.confirmed
    }

    /// Returns the confirmed and compensation history entries.
    #[must_use]
    pub fn journal(&self) -> &[PreferenceHistoryEntry] {
        &self.journal
    }

    /// Applies a local draft edit without persisting or creating a revision.
    pub fn apply_local(&mut self, next: ViewPreferences) {
        let sanitized = next.sanitized();
        let entry = PreferenceHistoryEntry {
            kind: ChangeKind::LocalDraft,
            revision: None,
            base_revision: self.confirmed_revision,
            previous: self.current.clone(),
            next: sanitized.clone(),
            reason: None,
        };
        self.current = sanitized;
        self.local_undo_stack.push(entry);
    }

    /// Reverts the latest uncommitted local edit. Confirmed changes cannot be
    /// undone through local history.
    pub fn undo_local(&mut self) -> Result<ViewPreferences, String> {
        let Some(entry) = self.local_undo_stack.pop() else {
            return Err(
                "no uncommitted local changes to undo; use compensate_after_confirm for confirmed revisions"
                    .to_string(),
            );
        };
        self.current = entry.previous;
        Ok(self.current.clone())
    }

    /// Persists the current local draft as a new confirmed revision and clears
    /// the local undo stack.
    pub fn confirm(&mut self, store: &PreferenceStore) -> Result<PreferenceRecord, String> {
        let record = store.save(&self.scope, &self.current, self.confirmed_revision)?;
        let entry = PreferenceHistoryEntry {
            kind: ChangeKind::Confirmed,
            revision: Some(record.revision),
            base_revision: self.confirmed_revision,
            previous: self.confirmed.clone(),
            next: record.preferences.clone(),
            reason: None,
        };
        self.confirmed = record.preferences.clone();
        self.current = record.preferences.clone();
        self.confirmed_revision = record.revision;
        self.local_undo_stack.clear();
        self.journal.push(entry);
        Ok(record)
    }

    /// Reverts to the state before a confirmed revision by appending a new
    /// **compensation** entry at a new revision. Fails if `expected_revision`
    /// is stale or if `target_revision` is not a confirmed revision in history.
    pub fn compensate_after_confirm(
        &mut self,
        store: &PreferenceStore,
        target_revision: u64,
        expected_revision: u64,
        reason: &str,
    ) -> Result<PreferenceRecord, String> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err("compensation requires a non-empty reason".to_string());
        }
        if expected_revision != self.confirmed_revision {
            return Err(format!(
                "stale revision for compensation: expected {expected_revision}, current is {}",
                self.confirmed_revision
            ));
        }
        let target = self
            .journal
            .iter()
            .find(|entry| entry.kind == ChangeKind::Confirmed && entry.revision == Some(target_revision))
            .ok_or_else(|| format!("confirmed revision {target_revision} not found for compensation"))?
            .previous
            .clone();
        let record = store.save(&self.scope, &target, expected_revision)?;
        let entry = PreferenceHistoryEntry {
            kind: ChangeKind::Compensation,
            revision: Some(record.revision),
            base_revision: expected_revision,
            previous: self.confirmed.clone(),
            next: record.preferences.clone(),
            reason: Some(reason.to_string()),
        };
        self.confirmed = record.preferences.clone();
        self.current = record.preferences.clone();
        self.confirmed_revision = record.revision;
        self.local_undo_stack.clear();
        self.journal.push(entry);
        Ok(record)
    }
}

/// Returns true when a JSON object key is sensitive and must never be exported.
#[must_use]
pub fn is_sensitive_key(key: &str) -> bool {
    let normalized: String = key
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    matches!(
        normalized.as_str(),
        "token"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "authtoken"
            | "sessiontoken"
            | "csrftoken"
            | "bearertoken"
            | "secret"
            | "clientsecret"
            | "password"
            | "passwd"
            | "apikey"
            | "authorization"
            | "cookie"
            | "setcookie"
            | "credential"
            | "credentials"
            | "privatekey"
    )
}

/// Recursively removes sensitive keys from a JSON value in place.
pub fn scrub_sensitive_values(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|key, _| !is_sensitive_key(key));
            for entry in map.values_mut() {
                scrub_sensitive_values(entry);
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_sensitive_values(item);
            }
        }
        _ => {}
    }
}

/// Exports an authorized view artifact backed by the exact same
/// `build_snapshot` pipeline as `browser export`:
/// - manifests `manifestVersion` and `productVersion`
/// - includes only confirmed preferences for `scope` (never unconfirmed local drafts)
/// - excludes tokens, secrets, drafts, archived records, and foreign-scope data
pub fn export_authorized_view(
    project: &ProjectContext,
    sections: Sections,
    scope: &PreferenceScope,
    store: &PreferenceStore,
) -> Result<Value, String> {
    let (mut snapshot, _markdowns) = build_snapshot(project, sections)?;
    scrub_sensitive_values(&mut snapshot);
    let record = store.load(scope)?;
    let clean_prefs = record.preferences.sanitized();

    let mut manifest = Map::new();
    manifest.insert("manifestVersion".to_string(), json!(EXPORT_MANIFEST_VERSION));
    manifest.insert("productVersion".to_string(), json!(env!("CARGO_PKG_VERSION")));
    manifest.insert("exportSource".to_string(), json!("browser_export"));
    manifest.insert(
        "scope".to_string(),
        json!({
            "project": scope.project,
        }),
    );
    manifest.insert("includesUnconfirmedChanges".to_string(), json!(false));
    manifest.insert(
        "preferences".to_string(),
        json!({
            "schemaVersion": record.schema_version,
            "revision": record.revision,
            "theme": clean_prefs.theme,
            "density": clean_prefs.density,
            "location": clean_prefs.location,
        }),
    );
    manifest.insert("snapshot".to_string(), snapshot);
    Ok(Value::Object(manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hdb252-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn preferences_persist_across_restart_only_within_their_scope() {
        let dir = temp_dir("scope-isolation");
        let scope_a = PreferenceScope::new("alice", "https://app.example", "HOD").unwrap();
        let scope_diff_account =
            PreferenceScope::new("bob", "https://app.example", "HOD").unwrap();
        let scope_diff_origin =
            PreferenceScope::new("alice", "https://staging.example", "HOD").unwrap();
        let scope_diff_project =
            PreferenceScope::new("alice", "https://app.example", "OPS").unwrap();

        {
            let store = PreferenceStore::new(&dir);
            let prefs = ViewPreferences {
                theme: Theme::Dark,
                density: Density::Compact,
                location: "/board?token=secret-123#frag".to_string(),
            };
            let saved = store.save(&scope_a, &prefs, 0).expect("save scope_a");
            assert_eq!(saved.revision, 1);
            assert_eq!(saved.preferences.location, "/board");
        }

        // Simulate restart with a brand new store instance.
        let reopened = PreferenceStore::new(&dir);
        let loaded_a = reopened.load(&scope_a).expect("load scope_a");
        assert_eq!(loaded_a.revision, 1);
        assert_eq!(loaded_a.preferences.theme, Theme::Dark);
        assert_eq!(loaded_a.preferences.density, Density::Compact);
        assert_eq!(loaded_a.preferences.location, "/board");

        for foreign in [scope_diff_account, scope_diff_origin, scope_diff_project] {
            let loaded = reopened.load(&foreign).expect("load foreign scope");
            assert_eq!(loaded.revision, 0);
            assert_eq!(loaded.preferences, ViewPreferences::default());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_undo_confirmed_change_and_compensation_are_distinct() {
        let dir = temp_dir("history-compensation");
        let store = PreferenceStore::new(&dir);
        let scope = PreferenceScope::new("alice", "https://app.example", "HOD").unwrap();
        let mut session = PreferenceSession::open(&store, scope.clone()).unwrap();

        // Local draft change can be undone without touching disk or revision.
        session.apply_local(ViewPreferences {
            theme: Theme::Dark,
            density: Density::Compact,
            location: "/settings".to_string(),
        });
        assert!(session.has_unconfirmed_changes());
        assert_eq!(session.confirmed_revision(), 0);
        assert_eq!(store.load(&scope).unwrap().revision, 0);

        let reverted = session.undo_local().unwrap();
        assert_eq!(reverted, ViewPreferences::default());
        assert!(!session.has_unconfirmed_changes());

        // Confirmed change produces revision 1 and clears local undo stack.
        session.apply_local(ViewPreferences {
            theme: Theme::Dark,
            density: Density::Compact,
            location: "/board".to_string(),
        });
        let r1 = session.confirm(&store).unwrap();
        assert_eq!(r1.revision, 1);
        assert_eq!(session.journal().len(), 1);
        assert_eq!(session.journal()[0].kind, ChangeKind::Confirmed);

        // Local undo refuses to undo a confirmed change.
        assert!(session.undo_local().is_err());

        // Stale revision for compensation is rejected.
        assert!(session
            .compensate_after_confirm(&store, 1, 99, "revert theme")
            .is_err());

        // Valid compensation appends a new revision (2) and records reason.
        let r2 = session
            .compensate_after_confirm(&store, 1, 1, "revert theme after review")
            .unwrap();
        assert_eq!(r2.revision, 2);
        assert_eq!(r2.preferences, ViewPreferences::default());
        assert_eq!(session.journal().len(), 2);
        assert_eq!(session.journal()[1].kind, ChangeKind::Compensation);
        assert_eq!(
            session.journal()[1].reason.as_deref(),
            Some("revert theme after review")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_v1_to_v2_is_reversible_and_strips_sensitive_fields() {
        let dir = temp_dir("migration");
        let store = PreferenceStore::new(&dir);
        let scope = PreferenceScope::new("alice", "https://app.example", "HOD").unwrap();
        let legacy = json!({
            "version": 1,
            "account": "alice",
            "origin": "https://app.example",
            "project": "HOD",
            "revision": 3,
            "theme": "dark",
            "density": "compact",
            "route": "/milestones?access_token=topsecret",
            "token": "should-not-migrate",
            "apiKey": "also-secret"
        });
        std::fs::write(
            store.path_for(&scope),
            serde_json::to_string_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let migrated = store.migrate_to_v2(&scope).expect("migrate v1->v2");
        assert_eq!(migrated.schema_version, CURRENT_SCHEMA_VERSION);
        assert_eq!(migrated.revision, 3);
        assert_eq!(migrated.preferences.theme, Theme::Dark);
        assert_eq!(migrated.preferences.density, Density::Compact);
        assert_eq!(migrated.preferences.location, "/milestones");

        let downgraded = store.rollback_to_v1(&scope).expect("rollback v2->v1");
        assert_eq!(downgraded["version"], 1);
        assert_eq!(downgraded["account"], "alice");
        assert_eq!(downgraded["origin"], "https://app.example");
        assert_eq!(downgraded["project"], "HOD");
        assert_eq!(downgraded["theme"], "dark");
        assert_eq!(downgraded["density"], "compact");
        assert_eq!(downgraded["route"], "/milestones");
        assert!(downgraded.get("token").is_none());
        assert!(downgraded.get("apiKey").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scrub_sensitive_values_removes_tokens_recursively() {
        let mut payload = json!({
            "title": "public task",
            "token": "secret",
            "nested": {
                "api_key": "k",
                "authorization": "Bearer xyz",
                "keep": "value"
            },
            "items": [
                { "password": "pw", "ok": true }
            ]
        });
        scrub_sensitive_values(&mut payload);
        assert!(payload.get("token").is_none());
        assert!(payload["nested"].get("api_key").is_none());
        assert!(payload["nested"].get("authorization").is_none());
        assert_eq!(payload["nested"]["keep"], "value");
        assert!(payload["items"][0].get("password").is_none());
        assert_eq!(payload["items"][0]["ok"], true);
    }
}
