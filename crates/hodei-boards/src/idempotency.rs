//! Uniform retry keys for mutating operations (agent contract).
//!
//! A caller that may lose a mutation response can attach a key to
//! the call: an MCP `idempotency_key` argument, a CLI
//! `--idempotency-key` option, or an HTTP `Idempotency-Key` header.
//! The composition layer records one receipt per scoped key in the
//! project's backlog directory (`.idempotency/ledger.jsonl`): the
//! operation, the scope actor, the key, a fingerprint of the
//! canonical content and the original result. Repeating the same
//! key with the same content replays that result without applying
//! effects twice; the same key with different content is a typed
//! conflict that applies nothing and names the safe next action.
//!
//! Scope is `(operation, actor)` inside one project ledger file,
//! so the same key under another tool or actor is a different
//! retry identity. Retention is the ledger file's lifetime in the
//! project; deleting the record forgets the key. Only successful
//! results are recorded: a failed validation or refusal applies
//! nothing and may be corrected and resent under the same key.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hodei_boards_backlog::locks::sha256_hex;
use serde_json::{json, Map, Value};

/// MCP argument and CLI option carrying the retry key.
pub(crate) const KEY_NAME: &str = "idempotency_key";

/// Stable conflict code for a key reused with different content.
pub(crate) const CONFLICT_CODE: &str = "IDEMPOTENCY_CONFLICT";

/// Safe next action reported with every typed conflict.
pub(crate) const CONFLICT_NEXT_ACTION: &str =
    "Resend the original payload with the same key, or mint a new idempotency key for a different change; no effects were applied for the conflicting call.";

/// One recorded mutation receipt.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Record {
    /// Operation identity, for example `mcp:task_claim`.
    pub(crate) operation: String,
    /// Scope actor, normalized; empty when the surface has none.
    pub(crate) scope_actor: String,
    /// Caller-supplied retry key inside its scope.
    pub(crate) key: String,
    /// Fingerprint of the canonical content without the key.
    pub(crate) fingerprint: String,
    /// Original result, replayed verbatim on a matching retry.
    pub(crate) result: Value,
}

/// Append-only receipt ledger of one project.
pub(crate) struct Ledger {
    path: PathBuf,
}

impl Ledger {
    /// Opens the ledger living in one backlog directory.
    pub(crate) fn for_backlog(backlog_path: &Path) -> Self {
        Self {
            path: backlog_path.join(".idempotency").join("ledger.jsonl"),
        }
    }

    /// Finds the last receipt for one scoped key, if any.
    pub(crate) fn lookup(
        &self,
        operation: &str,
        scope_actor: &str,
        key: &str,
    ) -> Result<Option<Record>, String> {
        let Ok(file) = std::fs::File::open(&self.path) else {
            return Ok(None);
        };
        let mut found = None;
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else { continue };
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("operation").and_then(Value::as_str) == Some(operation)
                && value
                    .get("scopeActor")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    == scope_actor
                && value.get("key").and_then(Value::as_str) == Some(key)
            {
                found = Some(Record {
                    operation: operation.to_string(),
                    scope_actor: scope_actor.to_string(),
                    key: key.to_string(),
                    fingerprint: value
                        .get("fingerprint")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    result: value.get("result").cloned().unwrap_or(Value::Null),
                });
            }
        }
        Ok(found)
    }

    /// Appends one receipt under the ledger file lock, so two
    /// sessions recording at once cannot interleave a torn line.
    pub(crate) fn store(&self, record: &Record) -> Result<(), String> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| "idempotency ledger has no parent directory".to_string())?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        let _guard = FileLock::acquire(&self.path)?;
        let line = json!({
            "operation": record.operation,
            "scopeActor": record.scope_actor,
            "key": record.key,
            "fingerprint": record.fingerprint,
            "result": record.result,
        })
        .to_string();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| format!("cannot open {}: {error}", self.path.display()))?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.write_all(b"\n"))
            .map_err(|error| format!("cannot write {}: {error}", self.path.display()))
    }
}

/// Exclusive lock file beside the ledger, held only for one append.
struct FileLock {
    path: PathBuf,
}

impl FileLock {
    fn acquire(ledger_path: &Path) -> Result<Self, String> {
        let path = ledger_path.with_extension("lock");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(_) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "timed out waiting for the idempotency ledger lock at {}",
                            path.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => {
                    return Err(format!(
                        "cannot lock the idempotency ledger at {}: {error}",
                        path.display()
                    ));
                }
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Canonical form with object keys sorted at every depth, so the
/// fingerprint depends on content, not on member order.
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            Value::Object(
                sorted
                    .into_iter()
                    .map(|(key, entry)| (key.clone(), canonical(entry)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(canonical).collect()),
        other => other.clone(),
    }
}

/// Fingerprint of one canonical content value.
#[must_use]
pub(crate) fn fingerprint(value: &Value) -> String {
    sha256_hex(canonical(value).to_string().as_bytes())
}

/// Fingerprint of tool arguments without the retry key itself.
#[must_use]
pub(crate) fn fingerprint_without_key(args: &Map<String, Value>) -> String {
    let content: Value = Value::Object(
        args.iter()
            .filter(|(name, _)| name.as_str() != KEY_NAME)
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    );
    fingerprint(&content)
}

/// Normalized scope actor from the actor-like argument a tool
/// takes, when it takes one; empty otherwise. Normalization
/// mirrors the surfaces: trim whitespace and a leading `@`, then
/// lowercase, so `Alice`, `@alice` and `alice` are one scope.
#[must_use]
pub(crate) fn actor_scope(args: &Map<String, Value>) -> String {
    for field in [
        "actor",
        "author",
        "claimant",
        "holder",
        "acceptBy",
        "accept_by",
        "byActor",
        "producer",
    ] {
        if let Some(actor) = args.get(field).and_then(Value::as_str) {
            return normalize_actor(actor);
        }
    }
    String::new()
}

/// Normalizes one actor name for a retry scope.
#[must_use]
pub(crate) fn normalize_actor(actor: &str) -> String {
    actor.trim().trim_start_matches('@').trim().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_backlog(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-idem-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|delta| delta.as_nanos())
                .unwrap_or_default()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp backlog");
        root
    }

    fn record(key: &str, fingerprint: &str, result: Value) -> Record {
        Record {
            operation: "mcp:task_create".to_string(),
            scope_actor: "alice".to_string(),
            key: key.to_string(),
            fingerprint: fingerprint.to_string(),
            result,
        }
    }

    #[test]
    fn fingerprint_ignores_key_and_member_order() {
        let mut args = Map::new();
        args.insert("title".to_string(), json!("One"));
        args.insert(KEY_NAME.to_string(), json!("k-1"));
        args.insert("status".to_string(), json!("To Do"));
        let mut reordered = Map::new();
        reordered.insert("status".to_string(), json!("To Do"));
        reordered.insert("title".to_string(), json!("One"));
        reordered.insert(KEY_NAME.to_string(), json!("k-1"));
        assert_eq!(fingerprint_without_key(&args), fingerprint_without_key(&reordered));
        assert_ne!(
            fingerprint_without_key(&args),
            fingerprint(&json!({"title": "Two", "status": "To Do"}))
        );
    }

    #[test]
    fn ledger_round_trips_one_receipt_per_scope() {
        let backlog = temp_backlog("roundtrip");
        let ledger = Ledger::for_backlog(&backlog);
        assert!(ledger.lookup("mcp:task_create", "alice", "k-1").expect("lookup").is_none());
        ledger
            .store(&record("k-1", "fp-1", json!({"id": "TASK-1"})))
            .expect("store");
        let found = ledger
            .lookup("mcp:task_create", "alice", "k-1")
            .expect("lookup")
            .expect("receipt");
        assert_eq!(found.fingerprint, "fp-1");
        assert_eq!(found.result, json!({"id": "TASK-1"}));
        // Another actor, operation or key is a different scope.
        assert!(ledger.lookup("mcp:task_create", "bob", "k-1").expect("lookup").is_none());
        assert!(ledger.lookup("mcp:task_edit", "alice", "k-1").expect("lookup").is_none());
        assert!(ledger.lookup("mcp:task_create", "alice", "k-2").expect("lookup").is_none());
        std::fs::remove_dir_all(&backlog).ok();
    }

    #[test]
    fn actor_scope_normalizes_surface_spellings() {
        let mut args = Map::new();
        args.insert("actor".to_string(), json!(" @Alice "));
        assert_eq!(actor_scope(&args), "alice");
        let mut evidence = Map::new();
        evidence.insert("acceptBy".to_string(), json!("Bob"));
        assert_eq!(actor_scope(&evidence), "bob");
        assert_eq!(actor_scope(&Map::new()), "");
    }
}
